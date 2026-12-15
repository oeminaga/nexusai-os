//! Medical signal bus (2026-11-04, medical GUI phase 1, Task 3).
//!
//! One slot per catalog signal (index = catalog order), written by the
//! producer (simulator now, device drivers later) and read by the GUI.  Pure
//! leaf: `alloc` + `medical_catalog` only, so `tests/medical_gui_tests.rs`
//! mounts the REAL module.
//!
//! Allocation: every slot and every wave ring is allocated in `Bus::new`; the
//! publish/read hot path never allocates (a stalled heap must not freeze a
//! patient waveform - IEC 62304 §5.5 unit verification).
//!
//! Quality is what the latest publish said (`Ok`, `LeadOff`, ...) except that
//! the bus itself derives `Stale` (no publish within the catalog's `stale_ms`)
//! and `Disconnected` (never published).  A reader therefore can never show
//! the last value of a dead sensor as live: the GUI renders `---` plus a text
//! tag for anything but `Ok`.
//!
//! Time: all ages use `u32` wrapping arithmetic.  The monotonic ms counter
//! wraps after ~49.7 days and a monitoring window must survive that.
//!
//! Waves: `i16` samples in the signal's own scale (the producer maps the
//! catalog range onto i16; the bus never converts).  The ring head is a `u64`
//! absolute sample counter, so a reader that fell behind by more than the
//! capacity (window opened after a minute of simulation, a 2 s GUI stall) gets
//! the newest `capacity` samples plus an exact `skipped` count instead of
//! overwritten garbage.

use super::medical_catalog::{Catalog, Limit, Prio, SignalKind};
use super::medical_units::{DisplayUnits, UnitView};
use super::vitals_trend::GAP;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    #[default]
    Ok,
    Stale,
    Disconnected,
    LeadOff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Sim,
    Device,
    /// A sensor the operator connected (2026-11-30, sensor sources).  Shown
    /// only: such a reading is never limit-checked and never alarms
    /// (`violation_from`), and the screen and the export say `UNVERIFIED`.
    /// `Device` stays reserved for the safety MCU.
    Sensor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub value: i32,
    pub quality: Quality,
    pub origin: Origin,
    pub age_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveRead {
    /// Samples copied into `out`.
    pub n: usize,
    /// Samples between `from` and the first returned one that were lost
    /// (overwritten in the ring because the reader fell behind).
    pub skipped: u64,
    pub quality: Quality,
}

struct Slot {
    id: String,
    kind: SignalKind,
    stale_ms: u32,
    published: bool,
    last_ms: u32,
    quality: Quality,
    origin: Origin,
    seq: u32,
    /// Numeric: one value.  Group: one per catalog part.
    vals: Vec<i32>,
    /// Wave ring (empty for other kinds).
    ring: Vec<i16>,
    head: u64,
    /// Table signals (phase 3): the latest published rows, allocated on the
    /// first publish only (never on the read path).
    table: Option<Vec<TableRow>>,
    /// Frame signals (phase 4): the latest grayscale frame + sequence.
    frame: Option<Frame>,
}

/// One results-table row: analyte, value (with its sample time when
/// relevant), flag ("ok" | "H" | "L" | "C").
pub type TableRow = (String, String, String);

/// A grayscale frame (phase 4: ultrasound B-mode, photo, DICOM still).
pub struct Frame {
    pub w: u16,
    pub h: u16,
    /// Monotonic per signal; a widget notices a new frame by it.
    pub seq: u32,
    pub data: Vec<u8>,
}

pub struct Bus {
    slots: Vec<Slot>,
}

impl Bus {
    /// Allocates every slot and ring; ring capacity = `rate_hz * wave_seconds`
    /// (at least 1 so a malformed rate cannot divide by zero).
    pub fn new(cat: &Catalog, wave_seconds: u32) -> Bus {
        let slots = cat
            .signals
            .iter()
            .map(|s| {
                let cap = (u32::from(s.rate_hz) * wave_seconds).max(1) as usize;
                Slot {
                    id: s.id.clone(),
                    kind: s.kind,
                    stale_ms: s.stale_ms,
                    published: false,
                    last_ms: 0,
                    quality: Quality::Disconnected,
                    origin: Origin::Sim,
                    seq: 0,
                    vals: match s.kind {
                        SignalKind::Numeric | SignalKind::State => vec![0; 1],
                        SignalKind::Group => vec![0; s.parts.len()],
                        SignalKind::Wave | SignalKind::Table | SignalKind::Frame => Vec::new(),
                    },
                    ring: if s.kind == SignalKind::Wave {
                        vec![0; cap]
                    } else {
                        Vec::new()
                    },
                    head: 0,
                    table: None,
                    frame: None,
                }
            })
            .collect();
        Bus { slots }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.id == id)
    }

    fn stamp(s: &mut Slot, q: Quality, o: Origin, now_ms: u32) {
        s.published = true;
        s.last_ms = now_ms;
        s.quality = q;
        s.origin = o;
        s.seq = s.seq.wrapping_add(1);
    }

    /// Wrong kind or out-of-range index is ignored, never a panic: a producer
    /// bug must not take the monitoring display down.
    pub fn publish_numeric(&mut self, i: usize, v: i32, q: Quality, o: Origin, now_ms: u32) {
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        // A state is a numeric code on the bus (its map lives in the catalog).
        if !matches!(s.kind, SignalKind::Numeric | SignalKind::State) {
            return;
        }
        s.vals[0] = v;
        Self::stamp(s, q, o, now_ms);
    }

    /// Publish a results table (whole, replacing).  Off the per-second hot
    /// path: labs change per sample, not per second.
    pub fn publish_table(
        &mut self,
        i: usize,
        rows: &[TableRow],
        q: Quality,
        o: Origin,
        now_ms: u32,
    ) {
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        if s.kind != SignalKind::Table {
            return;
        }
        let t = s.table.get_or_insert_with(Vec::new);
        t.clear();
        t.extend_from_slice(rows);
        Self::stamp(s, q, o, now_ms);
    }

    /// Publish a frame (phase 4).  `data` is w*h grayscale bytes; a wrong
    /// size or kind is ignored, like every other publish.
    pub fn publish_frame(
        &mut self,
        i: usize,
        w: u16,
        h: u16,
        data: &[u8],
        q: Quality,
        o: Origin,
        now_ms: u32,
    ) {
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        if s.kind != SignalKind::Frame || data.len() != usize::from(w) * usize::from(h) {
            return;
        }
        let seq = s.frame.as_ref().map_or(0, |f| f.seq) + 1;
        match s.frame.as_mut() {
            Some(f) if f.w == w && f.h == h => {
                f.seq = seq;
                f.data.copy_from_slice(data);
            }
            _ => {
                s.frame = Some(Frame {
                    w,
                    h,
                    seq,
                    data: data.to_vec(),
                });
            }
        }
        Self::stamp(s, q, o, now_ms);
    }

    /// The latest frame of slot `i`, with quality.
    pub fn frame(&self, i: usize, now_ms: u32) -> Option<(&Frame, Quality)> {
        let s = self.slots.get(i)?;
        if s.kind != SignalKind::Frame {
            return None;
        }
        let (quality, _) = Self::quality_at(s, now_ms);
        Some((s.frame.as_ref()?, quality))
    }

    /// The latest table rows of slot `i`, with quality.
    pub fn table(&self, i: usize, now_ms: u32) -> Option<(&[TableRow], Quality)> {
        let s = self.slots.get(i)?;
        if s.kind != SignalKind::Table {
            return None;
        }
        let (quality, _) = Self::quality_at(s, now_ms);
        Some((s.table.as_deref().unwrap_or(&[]), quality))
    }

    /// A publish whose length is not the catalog's part count is ignored
    /// whole (final review I8, 2026-11-04): copying a prefix kept the old
    /// members, so `sys/dia (map)` could mix two cuff readings on screen.
    pub fn publish_group(&mut self, i: usize, parts: &[i32], q: Quality, o: Origin, now_ms: u32) {
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        if s.kind != SignalKind::Group || parts.len() != s.vals.len() {
            return;
        }
        s.vals.copy_from_slice(parts);
        Self::stamp(s, q, o, now_ms);
    }

    pub fn publish_wave(&mut self, i: usize, samples: &[i16], q: Quality, o: Origin, now_ms: u32) {
        let Some(s) = self.slots.get_mut(i) else {
            return;
        };
        if s.kind != SignalKind::Wave {
            return;
        }
        let cap = s.ring.len() as u64;
        for &v in samples {
            s.ring[(s.head % cap) as usize] = v;
            s.head += 1;
        }
        Self::stamp(s, q, o, now_ms);
    }

    fn quality_at(s: &Slot, now_ms: u32) -> (Quality, u32) {
        if !s.published {
            return (Quality::Disconnected, 0);
        }
        let age = now_ms.wrapping_sub(s.last_ms);
        if age > s.stale_ms {
            (Quality::Stale, age)
        } else {
            (s.quality, age)
        }
    }

    pub fn numeric(&self, i: usize, now_ms: u32) -> Reading {
        let dead = Reading {
            value: 0,
            quality: Quality::Disconnected,
            origin: Origin::Sim,
            age_ms: 0,
        };
        match self.slots.get(i) {
            Some(s) if matches!(s.kind, SignalKind::Numeric | SignalKind::State) => {
                let (quality, age_ms) = Self::quality_at(s, now_ms);
                Reading {
                    value: s.vals[0],
                    quality,
                    origin: s.origin,
                    age_ms,
                }
            }
            _ => dead,
        }
    }

    /// Fills `out` with up to `min(out.len(), parts)` members; `value` of the
    /// returned reading is 0 (a group has no single value).
    pub fn group(&self, i: usize, now_ms: u32, out: &mut [i32]) -> Reading {
        match self.slots.get(i) {
            Some(s) if s.kind == SignalKind::Group => {
                let n = out.len().min(s.vals.len());
                out[..n].copy_from_slice(&s.vals[..n]);
                let (quality, age_ms) = Self::quality_at(s, now_ms);
                Reading {
                    value: 0,
                    quality,
                    origin: s.origin,
                    age_ms,
                }
            }
            _ => Reading {
                value: 0,
                quality: Quality::Disconnected,
                origin: Origin::Sim,
                age_ms: 0,
            },
        }
    }

    /// Absolute index of the next sample to be written.
    pub fn wave_head(&self, i: usize) -> u64 {
        self.slots.get(i).map_or(0, |s| s.head)
    }

    /// Copies samples `from..` (oldest first) into `out`.  If `from` is older
    /// than the ring holds, starts at the oldest retained sample and reports
    /// the gap in `skipped`.  A `from` beyond the head returns nothing.
    /// `quality` is the latest publish's (no clock here); use `wave_quality`
    /// for the time-derived `Stale`.
    pub fn wave_read(&self, i: usize, from: u64, out: &mut [i16]) -> WaveRead {
        let Some(s) = self.slots.get(i).filter(|s| s.kind == SignalKind::Wave) else {
            return WaveRead {
                n: 0,
                skipped: 0,
                quality: Quality::Disconnected,
            };
        };
        let quality = if s.published {
            s.quality
        } else {
            Quality::Disconnected
        };
        let cap = s.ring.len() as u64;
        let oldest = s.head.saturating_sub(cap);
        let start = from.max(oldest);
        let skipped = start - from.min(start);
        if start >= s.head {
            return WaveRead {
                n: 0,
                skipped,
                quality,
            };
        }
        let n = ((s.head - start) as usize).min(out.len());
        for (k, o) in out[..n].iter_mut().enumerate() {
            *o = s.ring[((start + k as u64) % cap) as usize];
        }
        WaveRead {
            n,
            skipped,
            quality,
        }
    }

    /// Time-aware wave quality: same `stale_ms` rule as numerics (2026-11-04
    /// Ruling 4 - a flat-lined ECG must not look live); `Disconnected` if never
    /// published, not a wave slot, or bad index.
    /// Quality of slot `i` whatever its kind (`monitor <preset> sources`).
    pub fn quality_any(&self, i: usize, now_ms: u32) -> Quality {
        self.slots
            .get(i)
            .map_or(Quality::Disconnected, |s| Self::quality_at(s, now_ms).0)
    }

    pub fn wave_quality(&self, i: usize, now_ms: u32) -> Quality {
        match self.slots.get(i) {
            Some(s) if s.kind == SignalKind::Wave => Self::quality_at(s, now_ms).0,
            _ => Quality::Disconnected,
        }
    }

    /// Ring capacity of a wave slot (0 for other kinds / bad index): the
    /// simulator bounds its catch-up by it (2026-11-04, Task 4).
    pub fn wave_capacity(&self, i: usize) -> usize {
        self.slots.get(i).map_or(0, |s| s.ring.len())
    }

    /// Bumps on every publish (wrapping).
    pub fn seq(&self, i: usize) -> u32 {
        self.slots.get(i).map_or(0, |s| s.seq)
    }

    /// Origin of the latest publish; `None` if never published (or bad
    /// index).  The monitoring footer shows `SIMULATED` when any bound signal
    /// says `Sim` (2026-11-04, Task 7) - a never-published slot's default
    /// origin must not count, or an empty screen would claim a simulator.
    pub fn origin(&self, i: usize) -> Option<Origin> {
        self.slots.get(i).filter(|s| s.published).map(|s| s.origin)
    }

    /// True when the latest publish of any slot came from an
    /// operator-connected sensor: the footer then says `UNVERIFIED`.
    pub fn has_sensor(&self) -> bool {
        self.slots
            .iter()
            .any(|s| s.published && s.origin == Origin::Sensor)
    }
}

// ── Display helpers (2026-11-04, Task 7) ───────────────────────────────────
// Pure so the strings the engine paints are pinned by host tests; the
// engine (`ui_engine`) and the `vitals` console verbs both print through
// them, so the screen and the serial transcript can never disagree.

/// Sweep columns covered by `samples` samples of a `rate_hz` trace drawn at
/// `speed_x100` / 100 mm/s on a `px_per_mm` display (25 mm/s, 250 Hz, 4 px/mm:
/// 250 samples -> 100 px).  Floors; the engine keeps an absolute sample count
/// and draws the difference of two calls, so fractional columns never drift.
/// A zero rate is treated as 1 Hz rather than dividing by zero.
pub fn wave_px(samples: u64, rate_hz: u16, speed_x100: u16, px_per_mm: u16) -> u32 {
    let num = u128::from(samples) * u128::from(speed_x100) * u128::from(px_per_mm);
    let den = 100 * u128::from(rate_hz.max(1));
    u32::try_from(num / den).unwrap_or(u32::MAX)
}

/// x10 fixed point -> text with `digits` decimals (catalog `digits`).  The
/// value carries one decimal; more digits print trailing zeros, zero digits
/// round half away from zero (`72.5` -> `73`), matching the catalog parser.
pub fn fmt_x10(v: i32, digits: u8) -> String {
    let neg = v < 0;
    let a = v.unsigned_abs();
    let mut out = String::new();
    if digits == 0 {
        let r = (a + 5) / 10;
        if neg && r != 0 {
            out.push('-');
        }
        let _ = core::fmt::write(&mut out, format_args!("{r}"));
        return out;
    }
    if neg {
        out.push('-');
    }
    let _ = core::fmt::write(&mut out, format_args!("{}.{}", a / 10, a % 10));
    for _ in 1..digits {
        out.push('0');
    }
    out
}

/// Stable lowercase name (`vitals show` / `vitals status`).
pub fn quality_name(q: Quality) -> &'static str {
    match q {
        Quality::Ok => "ok",
        Quality::Stale => "stale",
        Quality::Disconnected => "disconnected",
        Quality::LeadOff => "lead_off",
    }
}

/// On-screen tag shown with `---` (Global Constraint: a dead sensor shows
/// text, never its last value); empty for `Ok`.
pub fn quality_tag(q: Quality) -> &'static str {
    match q {
        Quality::Ok => "",
        Quality::Stale | Quality::Disconnected => "NO SIGNAL",
        Quality::LeadOff => "LEAD OFF",
    }
}

/// A limit the current value is outside of.  `limit` is x10.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Violation {
    pub prio: Prio,
    pub low: bool,
    pub limit: i32,
}

/// `violation` for a reading of origin `o`: an operator-connected sensor is
/// display only, so it never violates a limit (2026-11-30; the host must not
/// alarm on a source nobody verified - ISO 14971).  Every GUI limit check
/// goes through here, never through `violation` directly.
pub fn violation_from(
    o: Origin,
    limits: &[Limit],
    part: Option<&str>,
    value: i32,
    doc_lo: Option<i32>,
    doc_hi: Option<i32>,
) -> Option<Violation> {
    if o == Origin::Sensor {
        return None;
    }
    violation(limits, part, value, doc_lo, doc_hi)
}

/// The most severe limit `value` (x10) violates.  Candidates: the document's
/// `lo`/`hi` (x10, already narrowed-or-equal by `medical_policy`), checked at
/// the least-severe catalog priority on that side (med when the catalog has
/// none), then every catalog limit whose `part` equals `part`.  A higher
/// priority wins; on a tie the earlier candidate (the document's) wins, so
/// the screen quotes the limit it was configured with.
pub fn violation(
    limits: &[Limit],
    part: Option<&str>,
    value: i32,
    doc_lo: Option<i32>,
    doc_hi: Option<i32>,
) -> Option<Violation> {
    let mine = || limits.iter().filter(|l| l.part.as_deref() == part);
    let side_prio = |low: bool| {
        mine()
            .filter(|l| if low { l.lo.is_some() } else { l.hi.is_some() })
            .map(|l| l.prio)
            .min()
            .unwrap_or(Prio::Med)
    };
    let mut best: Option<Violation> = None;
    let mut offer = |v: Violation| {
        if best.is_none_or(|b| v.prio > b.prio) {
            best = Some(v);
        }
    };
    if let Some(lo) = doc_lo.filter(|&lo| value < lo) {
        offer(Violation {
            prio: side_prio(true),
            low: true,
            limit: lo,
        });
    }
    if let Some(hi) = doc_hi.filter(|&hi| value > hi) {
        offer(Violation {
            prio: side_prio(false),
            low: false,
            limit: hi,
        });
    }
    for l in mine() {
        if let Some(lo) = l.lo.filter(|&lo| value < lo) {
            offer(Violation {
                prio: l.prio,
                low: true,
                limit: lo,
            });
        }
        if let Some(hi) = l.hi.filter(|&hi| value > hi) {
            offer(Violation {
                prio: l.prio,
                low: false,
                limit: hi,
            });
        }
    }
    best
}

/// A converted view names its unit at the end of a self-contained string;
/// a base-unit view adds nothing (the text is what it was before settings).
fn converted_suffix(view: &UnitView) -> String {
    if view.is_converted() {
        alloc::format!(" {}", view.label())
    } else {
        String::new()
    }
}

/// Roles of the fixed monitor surface (board request 2026-11-06).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceRole {
    WindowBg,
    InputBg,
    Text,
    Hint,
    Border,
    Accent,
}

/// Colours of a monitoring screen: pure black behind everything, whatever the
/// desktop theme (the clinical tokens are defined against black and would
/// vanish on a light theme).  Text roles keep a WCAG 2.x contrast ratio of at
/// least 7:1 on the black window (hint 4.5:1 on the panel); the host tests
/// compute it.  IEC 60601-1-8 fixes alarm colours and timing, not the
/// background, so contrast ratio is the quantitative bar used here.
pub fn monitor_surface_color(role: SurfaceRole) -> u32 {
    match role {
        SurfaceRole::WindowBg => 0xFF00_0000,
        SurfaceRole::InputBg => 0xFF16_1B22,
        SurfaceRole::Text => 0xFFFF_FFFF,
        SurfaceRole::Hint => 0xFFB0_B0B0,
        SurfaceRole::Border => 0xFF3A_3F47,
        SurfaceRole::Accent => 0xFF4C_A0FF,
    }
}

/// Clinical colour tokens (spec §4: ecg green, spo2 cyan, art red, pap and
/// co2 yellow, cvp blue, resp/temp white, eeg violet).  `high` is the
/// `display.contrast=high` palette: the same meanings at full brightness
/// (every colour >= 50 % luminance, all distinct), colour mapping only.
pub fn clinical_color(token: &str, high: bool) -> u32 {
    if high {
        return match token {
            "ecg" => 0xFF40_FF80,
            "spo2" => 0xFF00_FFFF,
            "art" => 0xFFFF_5959,
            "pap" | "co2" => 0xFFFF_FF00,
            "cvp" => 0xFF33_99FF,
            "resp" | "temp" => 0xFFFF_FFFF,
            "eeg" => 0xFFD0_A0FF,
            _ => 0xFFFF_FFFF,
        };
    }
    match token {
        "ecg" => 0xFF00_E676,
        "spo2" => 0xFF00_E5FF,
        "art" => 0xFFFF_5252,
        "pap" | "co2" => 0xFFFF_EB3B,
        "cvp" => 0xFF44_8AFF,
        "resp" | "temp" => 0xFFFF_FFFF,
        "eeg" => 0xFFB3_88FF,
        _ => 0xFF9E_9E9E,
    }
}

/// A wave's sweep speed (x100 mm/s): the document's, unless the operator
/// forced a speed and the wave's signal is an ECG lead (catalog colour
/// `ecg` - data, so a new lead needs no code).
pub fn effective_wave_speed(doc_x100: u16, color_token: &str, force_x100: Option<u16>) -> u16 {
    match force_x100 {
        Some(f) if color_token == "ecg" => f,
        _ => doc_x100,
    }
}

/// Tighter wins; an absent bound is neutral.  (`lo`: the higher one.)
pub fn merge_lo(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

/// (`hi`: the lower one.)
pub fn merge_hi(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

/// x10 canonical value -> text in the view's unit and decimals.
pub fn fmt_view(v: i32, view: &UnitView) -> String {
    fmt_x10(view.convert(v), view.digits())
}

/// `SpO2 86 < 90` - the limit in text under an out-of-range value (Global
/// Constraint: never colour only).  `value` and `v.limit` are canonical; both
/// are converted for display (the comparison already happened in canonical
/// units), and a converted view appends its unit label.
pub fn limit_note(label: &str, value: i32, view: &UnitView, v: Violation) -> String {
    alloc::format!(
        "{label} {} {} {}{}",
        fmt_view(value, view),
        if v.low { '<' } else { '>' },
        fmt_view(v.limit, view),
        converted_suffix(view)
    )
}

/// `SpO2 LOW 86 < 90` - one alarm-bar entry (spec §4: the text repeats the
/// colour cue).
pub fn alarm_text(label: &str, value: i32, view: &UnitView, v: Violation) -> String {
    alloc::format!(
        "{label} {} {} {} {}{}",
        if v.low { "LOW" } else { "HIGH" },
        fmt_view(value, view),
        if v.low { '<' } else { '>' },
        fmt_view(v.limit, view),
        converted_suffix(view)
    )
}

/// Inverse of the producer's range -> i16 mapping (`vitals_sim::to_i16`):
/// a wave sample back to x10 display units, rounded (Ruling 2: `vitals show
/// <wave>` prints the latest sample in display units).
pub fn wave_sample_x10(s: i16, range: (i32, i32)) -> i32 {
    let pos = i64::from(s) + 32768;
    let span = i64::from(range.1) - i64::from(range.0);
    let off = (pos * span * 2 + 65535).div_euclid(2 * 65535);
    i32::try_from(i64::from(range.0) + off).unwrap_or(range.0)
}

/// A wave's latest sample as text in the view's unit (`ui.get` of a wave).
pub fn wave_shown_text(s: i16, range: (i32, i32), view: &UnitView) -> String {
    fmt_x10(view.convert(wave_sample_x10(s, range)), 1)
}

/// `-25.0..25.0 mV`: a wave's display range in the view's unit (the plot
/// itself maps canonical samples; only this label converts).
pub fn wave_range_text(range: (i32, i32), view: &UnitView) -> String {
    alloc::format!(
        "{}..{} {}",
        fmt_x10(view.convert(range.0), 1),
        fmt_x10(view.convert(range.1), 1),
        view.label()
    )
}

/// `units,pressure=kPa,co2=mmHg,temperature=F,glucose=mg/dL` - the unit line
/// of an exported record, so a record is self-describing about what every
/// number in it means.  `None` when no unit table is loaded.
pub fn units_line(du: &DisplayUnits) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for (q, label) in du.quantities() {
        parts.push(alloc::format!("{q}={}", display_safe(label)));
    }
    if parts.is_empty() {
        return None;
    }
    Some(alloc::format!("units,{}", parts.join(",")))
}

/// `sys/dia (map)` for `bp`, `a / b` for `pair`, `a / b / c` otherwise - the
/// shapes `vital_group` draws and `vitals show` prints (2026-11-04, Task 7).
/// Missing members print as 0; the caller shows `---` for any non-`Ok` group.
pub fn group_text(layout: &str, vals: &[i32], view: &UnitView) -> String {
    let f = |i: usize| fmt_view(vals.get(i).copied().unwrap_or(0), view);
    match layout {
        "bp" => alloc::format!("{}/{} ({})", f(0), f(1), f(2)),
        "pair" => alloc::format!("{} / {}", f(0), f(1)),
        _ => alloc::format!("{} / {} / {}", f(0), f(1), f(2)),
    }
}

/// The `vital_group` layout a group signal shows in when the document gives
/// none (and always on the console): `bp` for a sys/dia/map triple, `pair`
/// for two parts, else `triple`.
pub fn default_group_layout(parts: &[String]) -> &'static str {
    if parts.len() == 2 {
        "pair"
    } else if parts.first().is_some_and(|p| p == "sys") {
        "bp"
    } else {
        "triple"
    }
}

/// Text scales a vital value tries, largest first (2026-11-04 final review
/// I3): `size=l` starts at 5, the rest at 3.  A clinical value is never cut -
/// `120/80 (93)` losing its `(93)` MAP at 1280 px was a review finding - so
/// the engine steps down until the whole text fits and shows `###` if not
/// even scale 1 does.
pub fn value_scales(big: bool) -> &'static [usize] {
    if big {
        &[5, 3, 2, 1]
    } else {
        &[3, 2, 1]
    }
}

/// `value_scales` for a tile that the screen-fill layout made taller than its
/// default (`120` px, `180` for `size=l`): the largest scale grows in
/// proportion to the tile's height (never above 8), so a number keeps its
/// share of the tile.  At the default height this is exactly `value_scales`.
pub fn value_scales_for(big: bool, tile_h: i32) -> Vec<usize> {
    let base = value_scales(big);
    let default_h: i64 = if big { 180 } else { 120 };
    let top0 = i64::try_from(base[0]).unwrap_or(3);
    let top = (top0 * i64::from(tile_h.max(0)) / default_h).clamp(top0, 8);
    let top = usize::try_from(top).unwrap_or(base[0]);
    let mut out: Vec<usize> = (base[0] + 1..=top).rev().collect();
    out.extend_from_slice(base);
    out
}

/// First scale in `scales` at which `s` is at most `max_w` px wide, measured
/// with `width(s, scale)` (the font's own metric on device); `None` when
/// none fits.
pub fn fit_scale(
    s: &str,
    max_w: i32,
    scales: &[usize],
    width: impl Fn(&str, usize) -> i32,
) -> Option<usize> {
    scales.iter().copied().find(|&sc| width(s, sc) <= max_w)
}

/// Scale (2 then 1) at which the whole note line fits `avail_px`, `None` when
/// even scale 1 does not (phase-2a Task 1, 2026-11-04: phase 1 drew the note
/// through a truncating `fit_text`, so `SpO2 LOW 86 < 9` misquoted the limit).
/// The engine then shows `LIMIT`; the alarm bar carries the full text.
pub fn note_fit(note: &str, avail_px: i32, width: impl Fn(&str, usize) -> i32) -> Option<usize> {
    fit_scale(note, avail_px, &[2, 1], width)
}

/// `+N more` - the alarm bar's overflow marker.
pub fn more_text(n: usize) -> String {
    alloc::format!("+{n} more")
}

/// How many alarm-bar entries (most severe first) to draw in `avail` px
/// (2026-11-04 final review I4): each entry is drawn whole or not at all -
/// a clipped `SpO2 LOW 86 < 9` misquotes the limit - with `gap` px between
/// entries, and when any entry is left out the `+N more` marker must still
/// fit after the shown ones.  `width` measures a string at the bar's scale.
pub fn alarm_fit(texts: &[&str], avail: i32, gap: i32, width: impl Fn(&str) -> i32) -> usize {
    let n = texts.len();
    let mut x = 0i32;
    for (k, t) in texts.iter().enumerate() {
        let rest = n - k - 1;
        let mut need = width(t);
        if rest > 0 {
            need = need
                .saturating_add(gap)
                .saturating_add(width(&more_text(rest)));
        }
        if x.saturating_add(need) > avail {
            return k;
        }
        x = x.saturating_add(width(t)).saturating_add(gap);
    }
    n
}

/// Text the medical widgets paint, made safe for the device font
/// (2026-11-04 final review I5): the Unifont blob in an image may lack `°`,
/// `µ` and `·` and paints a notdef box instead, which turned `°C` into a
/// box and garbled the footer disclaimer.  One mapping for units, labels,
/// wave headers, alarm text and the footer: `°` is dropped (`°C` -> `C`),
/// `µ` (either code point) -> `u`, `·` -> `-`.  Everything else is kept.
pub fn display_safe(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{b0}' => {}
            '\u{b5}' | '\u{3bc}' => out.push('u'),
            '\u{b7}' => out.push('-'),
            c => out.push(c),
        }
    }
    out
}

// ── Phase 2a draw helpers (2026-11-04, Task 6) ─────────────────────────────
// Trend, trend table, bed tile and fluid texts/geometry, pure so the host
// tests pin what the engine paints.  Trend samples carry the `vitals_trend`
// gap sentinel; a gap is never read as a value (never drawn as 0).

/// Points of a trend line in a `w` x `h` rect (rect-relative), one per
/// sample: sample `k` of `n` sits at `x = k * (w-1) / (n-1)` (a single
/// sample at the right edge, i.e. "now"), value `lo` on the bottom row and
/// `hi` on the top, clamped into the rect.  `None` at a `GAP`: the renderer
/// breaks the line there.  A degenerate rect or scale never panics.
pub fn trend_points(samples: &[i32], w: i32, h: i32, lo: i32, hi: i32) -> Vec<Option<(i32, i32)>> {
    let last = i64::try_from(samples.len()).unwrap_or(i64::MAX) - 1;
    let (w1, h1) = (i64::from((w - 1).max(0)), i64::from((h - 1).max(0)));
    let span = (i64::from(hi) - i64::from(lo)).max(1);
    samples
        .iter()
        .zip(0i64..)
        .map(|(&v, k)| {
            if v == GAP {
                return None;
            }
            let col = if last <= 0 { w1 } else { k * w1 / last };
            let off = ((i64::from(v) - i64::from(lo)) * h1 / span).clamp(0, h1);
            let row = h1 - off;
            Some((
                i32::try_from(col).unwrap_or(0),
                i32::try_from(row).unwrap_or(0),
            ))
        })
        .collect()
}

/// Vertical axis `(lo, hi)` (x10) of a trend: it covers every non-gap
/// sample and the limits shown as the band, plus 10 % headroom (at least 1
/// LSB) each side; an all-equal series gets +-1 display unit (10 x10).
/// With no data and no limits it falls back to the catalog `range` when
/// that is a real range, else +-1 unit around 0.
pub fn trend_scale(
    samples: &[i32],
    cat_range: Option<(i32, i32)>,
    limits: (Option<i32>, Option<i32>),
) -> (i32, i32) {
    let vals = samples
        .iter()
        .copied()
        .filter(|&v| v != GAP)
        .chain(limits.0)
        .chain(limits.1);
    let mut mm: Option<(i32, i32)> = None;
    for v in vals {
        mm = Some(mm.map_or((v, v), |(a, b)| (a.min(v), b.max(v))));
    }
    let Some((a, b)) = mm else {
        return match cat_range {
            Some((l, h)) if l < h => (l, h),
            _ => (-10, 10),
        };
    };
    if a == b {
        return (a.saturating_sub(10), b.saturating_add(10));
    }
    let pad = ((i64::from(b) - i64::from(a)) / 10).max(1);
    let pad = i32::try_from(pad).unwrap_or(i32::MAX);
    (a.saturating_sub(pad), b.saturating_add(pad))
}

/// Decimate a trend window to `cols` columns for drawing, into `out`
/// (cleared first; no other allocation once `out` has grown): a window that
/// already fits in `2 * cols` samples is copied as is, otherwise each column
/// becomes its `(min, max)` pair - a spike never disappears between pixels.
/// A column that holds any `GAP` becomes `(GAP, GAP)`: the trend never draws
/// a line through missing data, at the cost of hiding up to one column of
/// valid samples next to a gap (IEC 62304 §5.5: stale shown as live is the
/// hazard; a short visible break is not).
pub fn trend_columns(samples: &[i32], cols: usize, out: &mut Vec<i32>) {
    out.clear();
    if cols == 0 {
        return;
    }
    let n = samples.len();
    if n <= 2 * cols {
        out.extend_from_slice(samples);
        return;
    }
    for c in 0..cols {
        let bucket = &samples[c * n / cols..(c + 1) * n / cols];
        if bucket.is_empty() || bucket.contains(&GAP) {
            out.extend_from_slice(&[GAP, GAP]);
            continue;
        }
        let lo = bucket.iter().copied().min().unwrap_or(GAP);
        let hi = bucket.iter().copied().max().unwrap_or(GAP);
        out.extend_from_slice(&[lo, hi]);
    }
}

/// Trend-table row label: `now` for the newest row, then `-<k*minutes>m`.
pub fn trend_time_label(k: usize, minutes: usize) -> String {
    if k == 0 {
        String::from("now")
    } else {
        alloc::format!("-{}m", k.saturating_mul(minutes))
    }
}

/// Trend-table column width (cells), and the row-label width.  Monospace
/// for ASCII (`font::CHAR_W` per char), so padded text lines up as columns.
const TABLE_CELL: usize = 8;
const TABLE_LABEL: usize = 6;

/// One trend-table row: the time label, then each column's value right
/// aligned, `---` for a gap (never 0).
pub fn trend_row_text(t_label: &str, vals: &[Option<i32>], views: &[UnitView]) -> String {
    let mut out = alloc::format!("{t_label:<TABLE_LABEL$}");
    for (k, v) in vals.iter().enumerate() {
        let cell = v.map_or_else(
            || String::from("---"),
            |v| match views.get(k) {
                Some(view) => fmt_view(v, view),
                None => fmt_x10(v, 0),
            },
        );
        let _ = core::fmt::write(&mut out, format_args!("{cell:>TABLE_CELL$}"));
    }
    out
}

/// The trend-table header: column labels in the same cells as
/// `trend_row_text`, each cut to one cell less a separating blank.
pub fn trend_header_text(labels: &[&str]) -> String {
    let mut out = alloc::format!("{:<TABLE_LABEL$}", "");
    for l in labels {
        let cut: String = l.chars().take(TABLE_CELL - 1).collect();
        let _ = core::fmt::write(&mut out, format_args!("{cut:>TABLE_CELL$}"));
    }
    out
}

/// The unit labels of the converted columns, in the table's cells, or `None`
/// when every column is in its base unit (the common case: no extra line).
/// The cells of `trend_row_text` are bare numbers; this line is what names
/// their unit once any of them is converted.
pub fn trend_units_line(views: &[UnitView]) -> Option<String> {
    if !views.iter().any(UnitView::is_converted) {
        return None;
    }
    let mut out = alloc::format!("{:<TABLE_LABEL$}", "");
    for v in views {
        let cell = if v.is_converted() {
            display_safe(v.label())
        } else {
            String::new()
        };
        let _ = core::fmt::write(&mut out, format_args!("{cell:>TABLE_CELL$}"));
    }
    Some(out)
}

/// The table's head lines: the column labels, plus the unit line when any
/// column is converted (so no number in the table is unlabelled).
pub fn table_head(labels: &[&str], views: &[UnitView]) -> Vec<String> {
    let mut v = alloc::vec![trend_header_text(labels)];
    v.extend(trend_units_line(views));
    v
}

/// A bed-grid tile: `[name, values, note]`.  The values line shows `---` for
/// every reading that is not `Ok`, and the note is the worst limit
/// violation, else the quality tag of a dead sensor (`NO SIGNAL` when the bed
/// has nothing live - a bed without a source reads Disconnected and never
/// another bed's data), else empty.  hr / spo2 / nibp print with 0 digits
/// (their catalog `digits`).
pub fn bed_tile_lines(
    bed: usize,
    hr: Reading,
    spo2: Reading,
    nibp: (Reading, [i32; 3]),
    nibp_view: &UnitView,
    worst: Option<&str>,
) -> [String; 3] {
    let num = |r: Reading| {
        if r.quality == Quality::Ok {
            fmt_x10(r.value, 0)
        } else {
            String::from("---")
        }
    };
    let bp = if nibp.0.quality == Quality::Ok {
        alloc::format!(
            "{}{}",
            group_text("bp", &nibp.1, nibp_view),
            converted_suffix(nibp_view)
        )
    } else {
        String::from("---")
    };
    let values = alloc::format!("HR {}  SpO2 {}  NIBP {bp}", num(hr), num(spo2));
    let live = [hr.quality, spo2.quality, nibp.0.quality].contains(&Quality::Ok);
    let note = match worst {
        Some(w) => String::from(w),
        None if !live => {
            let tag = quality_tag(hr.quality);
            String::from(if tag.is_empty() { "NO SIGNAL" } else { tag })
        }
        None if hr.quality != Quality::Ok => alloc::format!("HR {}", quality_tag(hr.quality)),
        None if spo2.quality != Quality::Ok => {
            alloc::format!("SpO2 {}", quality_tag(spo2.quality))
        }
        None => String::new(),
    };
    [alloc::format!("Bed {bed}"), values, note]
}

/// `IN 1200  OUT 450  NET +750` (mL; a positive net balance carries `+`).
pub fn fluid_text(in_ml: i32, out_ml: i32) -> String {
    let net = i64::from(in_ml) - i64::from(out_ml);
    let sign = if net > 0 { "+" } else { "" };
    alloc::format!("IN {in_ml}  OUT {out_ml}  NET {sign}{net}")
}

/// `fluid_text` when both sides are known; otherwise the unknown side and
/// the net read `---` (an un-entered intake is not 0 mL).
pub fn fluid_line(in_ml: Option<i32>, out_ml: Option<i32>) -> String {
    if let (Some(i), Some(o)) = (in_ml, out_ml) {
        return fluid_text(i, o);
    }
    let f = |v: Option<i32>| v.map_or_else(|| String::from("---"), |v| alloc::format!("{v}"));
    alloc::format!("IN {}  OUT {}  NET ---", f(in_ml), f(out_ml))
}

/// `Propofol  5.0 mL/h  12.3 mL` from an infusion group's `(rate, total)`
/// (x10), or `---` for both when the pump reading is not `Ok`.  The widget
/// labels its parts itself (the catalog unit is `mL/h` for both parts) and
/// always prints one decimal: catalog `digits` is numeric-only, and a pump
/// rate rounded to whole mL/h would misreport 12.5 as 13.
pub fn infusion_text(label: &str, rate_total: Option<(i32, i32)>) -> String {
    match rate_total {
        Some((r, t)) => alloc::format!("{label}  {} mL/h  {} mL", fmt_x10(r, 1), fmt_x10(t, 1)),
        None => alloc::format!("{label}  --- mL/h  --- mL"),
    }
}

/// Largest note scale (2, then 1) that fits between `top` (just below the
/// value) and `bottom` with glyphs `char_h` px tall at scale 1, and for which
/// `fits_w(scale)` says the text is narrow enough; `None` when neither does.
/// Phase-1 carry-in (Task 1 review): in a short box a scale-2 note painted
/// over the value, so the note now sits below the value or not at all.
pub fn note_below(
    top: i32,
    bottom: i32,
    char_h: i32,
    fits_w: impl Fn(usize) -> bool,
) -> Option<usize> {
    [2usize, 1].into_iter().find(|&sc| {
        let h = char_h.saturating_mul(i32::try_from(sc).unwrap_or(1));
        fits_w(sc) && top.saturating_add(h) <= bottom
    })
}

/// Mirrors `medical.max_name` in `tools/agentic_schema.json` (EFS2 32-byte
/// path components, `.json` included).
pub const NAME_MAX: usize = 24;

/// Scenario / preset name: `^[a-z0-9][a-z0-9_]*$` (schema `name_pattern`),
/// at most `NAME_MAX` bytes.  It is spliced into a device path and a Python
/// string literal, so nothing else (no `.`, `/`, quote) may pass.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= NAME_MAX
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// Directory the anesthesia-record export writes under (2026-11-06, phase
/// 2a Task 8).  The only place `vitals export` may create files.
pub const RECORDS_DIR: &str = "/var/medical/records";

/// `/var/medical/records/<case>.txt` for a valid case name, else `None`
/// (Review Focus 5): `valid_name` admits only `[a-z0-9_]`, so no `/`, `.`
/// or `..` can reach the path - a crafted name can never leave the directory.
pub fn record_path(case: &str) -> Option<String> {
    valid_name(case).then(|| alloc::format!("{RECORDS_DIR}/{case}.txt"))
}
