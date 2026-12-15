//! 24 h vitals trend store (2026-11-04, medical GUI phase 2a, Task 2).
//!
//! One `Series` (ring of `i32` x10 values) per numeric signal and per group
//! part, in catalog order, sampled at 1 sample / 5 s -> 17 280 samples = 24 h.
//! Pure leaf (`alloc` + `medical_catalog` + `vitals_bus`) so
//! `tests/medical_gui_tests.rs` mounts the REAL module.
//!
//! Gaps: a sample taken while the signal is not `Quality::Ok` is stored as
//! `GAP` (`i32::MIN`) and the renderer breaks the line there.  It is never
//! stored as 0: a flat zero would read as a real (lethal) value on a trend
//! (IEC 62304 §5.5, ISO 14971 hazard "stale value shown as live").
//!
//! Catch-up: the bus keeps no history, so when `sample` is called late it
//! repeats the current reading for the missed ticks - unless the lateness
//! exceeds the signal's `stale_ms`, in which case the missed ticks are `GAP`
//! (the sensor was by definition dead for part of that span).  Catch-up is
//! capped at the ring capacity, so a window opened 30 h after the sim started
//! costs 17 280 pushes at most and keeps the newest 24 h.
//!
//! Allocation: only `Series::new` / `Trend::new`; `push`, `window`,
//! `at_interval` and `sample` never allocate (a stalled heap must not stall
//! the monitor).  Time uses `u32` wrapping arithmetic (49.7-day counter wrap).

use super::medical_catalog::{Catalog, SignalKind};
use super::medical_units::{DisplayUnits, UnitView};
use super::vitals_bus::{
    display_safe, trend_header_text, trend_row_text, trend_time_label, units_line, Bus, Origin,
    Quality,
};
use super::vitals_events::{elapsed_text, EventLog};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const TREND_PERIOD_MS: u32 = 5_000;
pub const TREND_SAMPLES: usize = 17_280;
pub const GAP: i32 = i32::MIN;

pub struct Series {
    ring: Vec<i32>,
    /// Absolute index of the next sample to be written.
    head: u64,
}

impl Default for Series {
    fn default() -> Self {
        Self::new()
    }
}

impl Series {
    pub fn new() -> Series {
        Series {
            ring: vec![GAP; TREND_SAMPLES],
            head: 0,
        }
    }

    pub fn push(&mut self, v: Option<i32>) {
        let i = (self.head % TREND_SAMPLES as u64) as usize;
        self.ring[i] = v.unwrap_or(GAP);
        self.head += 1;
    }

    pub fn head(&self) -> u64 {
        self.head
    }

    /// Number of samples actually held (head until the ring has wrapped).
    fn held(&self) -> usize {
        self.head.min(TREND_SAMPLES as u64) as usize
    }

    fn at(&self, abs: u64) -> i32 {
        self.ring[(abs % TREND_SAMPLES as u64) as usize]
    }

    /// Newest `samples` (bounded by `out.len()` and what is held), oldest
    /// first.  Returns the count written.
    pub fn window(&self, samples: usize, out: &mut [i32]) -> usize {
        let n = samples.min(out.len()).min(self.held());
        let start = self.head - n as u64;
        for (k, o) in out[..n].iter_mut().enumerate() {
            *o = self.at(start + k as u64);
        }
        n
    }

    /// Newest `rows` points spaced `every` samples apart (the newest sample
    /// first picked, then every `every`-th going back), written oldest first.
    /// Returns the count written (fewer when history is shorter).
    pub fn at_interval(&self, every: usize, rows: usize, out: &mut [i32]) -> usize {
        let every = every.max(1) as u64;
        let held = self.held() as u64;
        let mut n = 0usize;
        let max = rows.min(out.len());
        while n < max && (n as u64) * every < held {
            n += 1;
        }
        for (k, o) in out[..n].iter_mut().enumerate() {
            // k = 0 is the oldest of the chosen points.
            let back = (n - 1 - k) as u64 * every;
            *o = self.at(self.head - 1 - back);
        }
        n
    }
}

pub struct Trend {
    /// Parallel to `cat.signals`: numeric -> 1 series, group -> one per part,
    /// wave -> none.
    series: Vec<Vec<Series>>,
    last_ms: Option<u32>,
    /// Sticky origin of everything this bed ever published (fix round 1,
    /// 2026-11-06): once a `Sim` sample has been seen the bed is simulated
    /// for good, even after the simulator stops.
    saw_sim: bool,
    saw_device: bool,
    saw_sensor: bool,
}

/// Record banner word.  `DEVICE` only when every sample ever published came
/// from `Origin::Device`; anything else - including a bed that never
/// published - reads `SIMULATED`, so a demo export cannot pass for a device
/// record (ISO 14971: simulated data presented as patient data).
pub fn origin_label(saw_sim: bool, saw_device: bool) -> &'static str {
    if saw_device && !saw_sim {
        "DEVICE"
    } else {
        "SIMULATED"
    }
}

impl Trend {
    pub fn new(cat: &Catalog) -> Trend {
        let series = cat
            .signals
            .iter()
            .map(|s| {
                let n = match s.kind {
                    SignalKind::Numeric | SignalKind::State => 1,
                    SignalKind::Group => s.parts.len(),
                    SignalKind::Wave | SignalKind::Table | SignalKind::Frame => 0,
                };
                (0..n).map(|_| Series::new()).collect()
            })
            .collect();
        Trend {
            series,
            last_ms: None,
            saw_sim: false,
            saw_device: false,
            saw_sensor: false,
        }
    }

    /// `DEVICE` / `SIMULATED` for this bed's whole history.
    /// A bed an operator-connected sensor ever fed reads `SENSOR -
    /// UNVERIFIED` (2026-11-30), unless a simulator fed it too.
    pub fn origin_label(&self) -> &'static str {
        if self.saw_sensor && !self.saw_sim {
            return "SENSOR - UNVERIFIED";
        }
        origin_label(self.saw_sim, self.saw_device)
    }

    pub fn series(&self, signal: usize, part: usize) -> Option<&Series> {
        self.series.get(signal)?.get(part)
    }

    /// Pushes the samples due since the last call (`floor(dt / 5 s)`, capped at
    /// the ring capacity).  The first call pushes one sample and anchors the
    /// cadence.
    pub fn sample(&mut self, bus: &Bus, cat: &Catalog, now_ms: u32) {
        // Before the cadence early-return: a publish between samples counts.
        for i in 0..cat.signals.len() {
            match bus.origin(i) {
                Some(Origin::Sim) => self.saw_sim = true,
                Some(Origin::Device) => self.saw_device = true,
                Some(Origin::Sensor) => self.saw_sensor = true,
                None => {}
            }
        }
        // (ticks due, ms since the previous anchor); the first call is never late.
        let (due, dt) = match self.last_ms {
            None => {
                self.last_ms = Some(now_ms);
                (1u64, 0u32)
            }
            Some(last) => {
                let dt = now_ms.wrapping_sub(last);
                let n = dt / TREND_PERIOD_MS;
                if n == 0 {
                    return;
                }
                // Advance by whole periods so the cadence never drifts.
                self.last_ms = Some(last.wrapping_add(n * TREND_PERIOD_MS));
                (u64::from(n), dt)
            }
        };
        let pushes = due.min(TREND_SAMPLES as u64) as usize;
        for (i, sig) in cat.signals.iter().enumerate() {
            let stale_gap = due > 1 && dt > sig.stale_ms;
            match sig.kind {
                SignalKind::Numeric | SignalKind::State => {
                    let r = bus.numeric(i, now_ms);
                    let v = (r.quality == Quality::Ok && !stale_gap).then_some(r.value);
                    if let Some(s) = self.series.get_mut(i).and_then(|v| v.get_mut(0)) {
                        for _ in 0..pushes {
                            s.push(v);
                        }
                    }
                }
                SignalKind::Group => {
                    let mut buf = [0i32; 8];
                    let np = sig.parts.len().min(buf.len());
                    let r = bus.group(i, now_ms, &mut buf[..np]);
                    let ok = r.quality == Quality::Ok && !stale_gap;
                    if let Some(ss) = self.series.get_mut(i) {
                        for (p, s) in ss.iter_mut().enumerate().take(np) {
                            let v = ok.then_some(buf[p]);
                            for _ in 0..pushes {
                                s.push(v);
                            }
                        }
                    }
                }
                SignalKind::Wave | SignalKind::Table | SignalKind::Frame => {}
            }
        }
    }
}

/// The anesthesia record as text (2026-11-06, phase 2a Task 8): a banner
/// line, the trend table (one row per `interval_samples`, newest `rows`,
/// oldest first, `---` for a gap - never 0) and one `event,<label>,<mm:ss
/// since case start>` line per logged event.  Columns are the catalog's
/// numeric signals and group parts that have a series (waves, state, table
/// and frame signals have none and are skipped).  Only catalog labels, the
/// numbers and operator event labels appear: no patient identity exists in
/// this module to leak (HIPAA minimum necessary).  `simulated` marks the
/// banner (sticky per bed, `Trend::origin_label`) so a demo export can never
/// pass for a device record.
pub fn record_text(
    cat: &Catalog,
    du: &DisplayUnits,
    trend: &Trend,
    events: &EventLog,
    interval_samples: usize,
    rows: usize,
    now_ms: u32,
) -> String {
    let mut out = alloc::format!(
        "NOT FOR PRIMARY MONITORING - {} - exported {}\n",
        trend.origin_label(),
        elapsed_text(Some(0), now_ms)
    );
    // Self-describing units (settings design): converted values below are in
    // exactly these units.
    if let Some(l) = units_line(du) {
        out.push_str(&l);
        out.push('\n');
    }
    let mut labels: Vec<String> = Vec::new();
    let mut views: Vec<UnitView> = Vec::new();
    let mut cols: Vec<&Series> = Vec::new();
    for (si, sig) in cat.signals.iter().enumerate() {
        match sig.kind {
            SignalKind::Numeric => {
                if let Some(s) = trend.series(si, 0) {
                    labels.push(display_safe(&sig.label));
                    views.push(du.view(sig));
                    cols.push(s);
                }
            }
            SignalKind::Group => {
                for (pi, part) in sig.parts.iter().enumerate() {
                    if let Some(s) = trend.series(si, pi) {
                        labels.push(display_safe(&alloc::format!("{} {part}", sig.label)));
                        views.push(du.view(sig));
                        cols.push(s);
                    }
                }
            }
            _ => {}
        }
    }
    let nc = cols.len();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    out.push_str(&trend_header_text(&label_refs));
    out.push('\n');
    let mut buf = vec![GAP; rows.max(1)];
    let mut got = vec![0usize; nc];
    let mut cells = vec![GAP; nc * rows.max(1)];
    for (ci, s) in cols.iter().enumerate() {
        got[ci] = s.at_interval(interval_samples, rows, &mut buf);
        for k in 0..got[ci] {
            // Newest at row 0 (`now`), like the on-screen table.
            cells[(got[ci] - 1 - k) * nc + ci] = buf[k];
        }
    }
    let held = got.iter().copied().max().unwrap_or(0);
    let minutes = interval_samples * (TREND_PERIOD_MS as usize) / 60_000;
    // Oldest row first.
    for r in (0..held).rev() {
        let vals: Vec<Option<i32>> = (0..nc)
            .map(|ci| Some(cells[r * nc + ci]).filter(|&v| v != GAP))
            .collect();
        out.push_str(&trend_row_text(
            &trend_time_label(r, minutes),
            &vals,
            &views,
        ));
        out.push('\n');
    }
    let start = events.case_start();
    for e in events.events() {
        out.push_str(&alloc::format!(
            "event,{},{}\n",
            display_safe(&e.label),
            elapsed_text(start, e.t_ms)
        ));
    }
    out
}
