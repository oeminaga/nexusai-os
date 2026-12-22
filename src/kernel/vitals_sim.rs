//! Deterministic vitals simulator (2026-11-04, medical GUI phase 1, Task 4).
//!
//! Pure leaf (`alloc` + `json_lite` + `medical_catalog` + `vitals_bus`): turns
//! a data scenario (`.agents/nexusai/medical/scenarios/*.json`) into bus
//! traffic, so the GUI, the alarm logic and the host tests all run against the
//! same bit-identical stream on host and aarch64.  Origin is always `Sim`;
//! the footer shows `SIMULATED` for it.
//!
//! Integer / fixed-point only - no f32/f64 anywhere in the generator.  The
//! only float is the JSON number read by `json_lite` (f32) and it is rounded
//! to x10 once, exactly like `medical_catalog`.  Rounding differences between
//! hosts therefore cannot reach a sample.
//!
//! Which signals are produced (Review Focus 3): numerics/groups only if the
//! scenario names them; a wave only if its driver is present (ECG/pleth <-
//! `hr` or `pr`, `abp_wave` <- `abp`, co2/resp <- `rr`, EEG <- `bis`, EMG <-
//! `tof_ratio`).  Everything else is never published and reads Disconnected,
//! never 0.  Catalog index == bus slot index (`Bus::new` keeps catalog order).
//!
//! Time: `advance` integrates `now_ms.wrapping_sub(prev)` into a u64 elapsed
//! counter, so the u32 monotonic wrap (~49.7 days) cannot rewind a scenario.
//!
//! Catch-up (Review Focus 2): a wave that is behind by more than the ring
//! capacity (sim started, nobody looked for an hour) generates only the last
//! `capacity` samples; the skipped span only advances the phase.  Samples are
//! produced into a 256-sample stack chunk, so `advance` never touches the heap.

use super::json_lite::{self, Value};
use super::medical_catalog::{Catalog, CatalogError, SignalKind};
use super::vitals_bus::{Bus, Origin, Quality};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// NIBP is an intermittent cuff reading: one publish per cycle, first at t=0.
/// The cycle is catalog data (`cycle_s`); this is only the fallback for a
/// catalog entry that names none (phase 2a Task 4, 2026-11-04).
const NIBP_CYCLE_DEFAULT_MS: u64 = 300_000;
/// Scripted events held per scenario, and the occurrences of one looped event
/// replayed after a long gap (older ones are history nobody can still act on).
const MAX_EVENTS: usize = 64;
const MAX_CATCHUP_FIRES: u64 = 16;
const NUMERIC_PERIOD_MS: u64 = 1000;
const CHUNK: usize = 256;
/// Group parts we can hold on the stack (catalog groups have 3).
const MAX_PARTS: usize = 8;

#[derive(Debug)]
pub struct Ramp {
    pub id: String,
    /// x10 fixed point, same shape as the base entry.
    pub to: Vec<i32>,
    pub start_s: u32,
    pub dur_s: u32,
}

#[derive(Debug)]
pub struct Fault {
    pub id: String,
    pub quality: Quality,
    pub start_s: u32,
    pub dur_s: u32,
}

#[derive(Debug)]
pub struct Scenario {
    pub name: String,
    pub seed: u32,
    /// x10 fixed point; a group has several values.
    pub base: Vec<(String, Vec<i32>)>,
    pub ramps: Vec<Ramp>,
    pub faults: Vec<Fault>,
    /// Demo mode (Task 10, 2026-11-04): when set, ramps, faults and the NIBP
    /// cycle are evaluated at `elapsed % loop_s`, so the scenario repeats
    /// forever.  Waves are NOT looped - their phase keeps running - so the
    /// trace is continuous across the boundary.
    pub loop_s: Option<u32>,
    /// Scripted case events `(label, at_s)` (phase 2a Task 4): the sim hands
    /// each to the bed's event log when its time comes, once per loop
    /// iteration when `loop_s` is set.
    pub events: Vec<(String, u32)>,
    /// Results tables (phase 3): `labs` etc., published once at start.
    /// Rows are (analyte, value, flag).
    pub tables: Vec<(String, Vec<Vec<String>>)>,
    /// Frame sources (phase 4): signal id -> style ("us" ultrasound sector,
    /// "photo" test card; 2026-11-07: "`endo_gi`" / "`endo_uro`" scripted scope
    /// video).  The sim generates them at 5 fps (scope video: 10 fps, 320x240).
    pub frames: Vec<(String, String)>,
    /// Demo video stream (2026-11-21): `"stream": {"id": <frame id>, "res":
    /// "1080p"|"2k"|"4k", "fps": 30|60}` offers the scripted scope picture of
    /// frame `id` as a native-size video stream in that format.  The frame
    /// still goes over the bus at 10 fps as before; the stream is produced
    /// beside it by `demo_stream_hd`.  Absent = no stream (the default).
    pub stream: Option<(String, super::demo_stream_fmt::Format)>,
}

/// The sim seed of bed `bed`: scenario seed + bed index, so beds running one
/// scenario differ in numeric jitter and wave phase.  Pure so the host tests
/// pin it (phase 2a Task 4, from the Task 3 review).
pub fn bed_seed(seed: u32, bed: usize) -> u32 {
    seed.wrapping_add(u32::try_from(bed).unwrap_or(u32::MAX))
}

fn err<T>(code: &'static str, detail: impl Into<String>) -> Result<T, CatalogError> {
    Err(CatalogError {
        code,
        detail: detail.into(),
    })
}

/// Same rounding as `medical_catalog::fx10`: half away from zero.
fn fx10(x: f32) -> i32 {
    let s = x * 10.0;
    (if s >= 0.0 { s + 0.5 } else { s - 0.5 }) as i32
}

fn fx_list(v: &Value) -> Option<Vec<i32>> {
    match v {
        Value::Num(n) => Some(alloc::vec![fx10(*n)]),
        Value::Arr(a) if !a.is_empty() => a.iter().map(|e| e.as_f32().map(fx10)).collect(),
        _ => None,
    }
}

fn secs(v: Option<&Value>) -> Option<u32> {
    let n = v?.as_f32()?;
    (n >= 0.0 && n <= 86_400.0 * 30.0).then_some(n as u32)
}

fn parse_quality(s: &str) -> Option<Quality> {
    match s {
        "ok" => Some(Quality::Ok),
        "stale" => Some(Quality::Stale),
        "disconnected" => Some(Quality::Disconnected),
        "lead_off" => Some(Quality::LeadOff),
        _ => None,
    }
}

impl Scenario {
    pub fn parse(json: &[u8]) -> Result<Scenario, CatalogError> {
        let text = core::str::from_utf8(json).map_err(|_| CatalogError {
            code: "bad-json",
            detail: "not UTF-8".to_string(),
        })?;
        let doc = json_lite::parse(text).map_err(|e| CatalogError {
            code: "bad-json",
            detail: alloc::format!("{e:?}"),
        })?;
        let Some(name) = doc.get("name").and_then(Value::as_str) else {
            return err("bad-scenario", "name must be a string");
        };
        let seed = doc
            .get("seed")
            .and_then(Value::as_f32)
            .map_or(1, |n| n as u32);
        let Some(sigs) = doc.get("signals").and_then(Value::as_obj) else {
            return err("bad-scenario", "signals must be an object");
        };
        let mut base = Vec::with_capacity(sigs.len());
        for (k, v) in sigs {
            let Some(vals) = fx_list(v) else {
                return err(
                    "bad-scenario",
                    alloc::format!("signal {k:?}: number or number list"),
                );
            };
            base.push((k.clone(), vals));
        }
        // Whole seconds 30..=3600; anything else (wrong type, fraction) is
        // refused so a typo cannot silently disable the loop.
        let loop_s = match doc.get("loop_s") {
            None => None,
            Some(v) => match v.as_f32() {
                Some(n) if (30.0..=3600.0).contains(&n) && n == (n as u32) as f32 => Some(n as u32),
                _ => return err("bad-loop", "loop_s must be an integer 30..3600"),
            },
        };
        // Scripted events: exactly {label, at_s}; with loop_s each must lie
        // inside one loop or it could never fire.  Same codes as the packer.
        let mut events: Vec<(String, u32)> = Vec::new();
        if let Some(list) = doc.get("events") {
            let Some(list) = list.as_arr() else {
                return err("bad-event", "events must be a list");
            };
            if list.len() > MAX_EVENTS {
                return err("bad-event", "at most 64 events");
            }
            for e in list {
                let exact = e.as_obj().is_some_and(|o| {
                    o.len() == 2 && o.iter().all(|(k, _)| k == "label" || k == "at_s")
                });
                let label = e.get("label").and_then(Value::as_str);
                let at = e.get("at_s").and_then(Value::as_f32);
                let (true, Some(label), Some(at)) = (exact, label, at) else {
                    return err("bad-event", "entries take exactly label and at_s");
                };
                if !super::vitals_events::valid_label(label) {
                    return err(
                        "bad-event",
                        "label must be 1..24 printable ASCII characters",
                    );
                }
                if at < 0.0 || at > 86_400.0 * 30.0 || at != (at as u32) as f32 {
                    return err("bad-event", "at_s must be a non-negative integer");
                }
                if loop_s.is_some_and(|l| at as u32 >= l) {
                    return err("bad-event", "at_s must be below loop_s");
                }
                events.push((label.to_string(), at as u32));
            }
        }
        let mut ramps = Vec::new();
        if let Some(list) = doc.get("ramps") {
            let Some(list) = list.as_arr() else {
                return err("bad-scenario", "ramps must be a list");
            };
            for r in list {
                let id = r.get("id").and_then(Value::as_str).unwrap_or("");
                let (Some(to), Some(start_s), Some(dur_s)) = (
                    r.get("to").and_then(fx_list),
                    secs(r.get("start_s")),
                    secs(r.get("dur_s")),
                ) else {
                    return err(
                        "bad-scenario",
                        alloc::format!("ramp {id:?}: id/to/start_s/dur_s"),
                    );
                };
                // A ramp of a signal the scenario does not produce could never
                // be seen: reject it instead of silently ignoring a typo.
                match base.iter().find(|(k, _)| k == id) {
                    Some((_, b)) if b.len() == to.len() => {}
                    _ => {
                        return err(
                            "bad-scenario",
                            alloc::format!("ramp {id:?}: not in signals or wrong arity"),
                        )
                    }
                }
                ramps.push(Ramp {
                    id: id.to_string(),
                    to,
                    start_s,
                    dur_s,
                });
            }
        }
        let mut faults = Vec::new();
        if let Some(list) = doc.get("faults") {
            let Some(list) = list.as_arr() else {
                return err("bad-scenario", "faults must be a list");
            };
            for f in list {
                let id = f.get("id").and_then(Value::as_str).unwrap_or("");
                let quality = f
                    .get("quality")
                    .and_then(Value::as_str)
                    .and_then(parse_quality);
                let (Some(quality), Some(start_s), Some(dur_s)) =
                    (quality, secs(f.get("start_s")), secs(f.get("dur_s")))
                else {
                    return err(
                        "bad-scenario",
                        alloc::format!("fault {id:?}: id/quality/start_s/dur_s"),
                    );
                };
                faults.push(Fault {
                    id: id.to_string(),
                    quality,
                    start_s,
                    dur_s,
                });
            }
        }
        // Results tables (phase 3): `{"labs": [["K", "4.1", "ok"], ...]}` —
        // each row exactly (analyte, value, flag), flag ok|H|L|C.
        let mut tables: Vec<(String, Vec<Vec<String>>)> = Vec::new();
        if let Some(tabs) = doc.get("tables") {
            let Some(obj) = tabs.as_obj() else {
                return err("bad-table", "tables must be an object");
            };
            for (id, rows) in obj {
                let Some(rows) = rows.as_arr() else {
                    return err("bad-table", "table must be a list of rows");
                };
                let mut out: Vec<Vec<String>> = Vec::new();
                for r in rows {
                    let Some(cells) = r.as_arr() else {
                        return err("bad-table", "row must be a 3-cell list");
                    };
                    if cells.len() != 3 {
                        return err("bad-table", "row must be a 3-cell list");
                    }
                    let mut row: Vec<String> = Vec::new();
                    for c in cells {
                        let Some(s) = c.as_str() else {
                            return err("bad-table", "cells must be strings");
                        };
                        if s.is_empty() || s.len() > 24 {
                            return err("bad-table", "cells must be 1..24 chars");
                        }
                        row.push(s.to_string());
                    }
                    if !matches!(row[2].as_str(), "ok" | "H" | "L" | "C") {
                        return err("bad-table", "flag must be ok|H|L|C");
                    }
                    out.push(row);
                }
                tables.push((id.clone(), out));
            }
        }
        // Frame sources (phase 4): {"frames": {"us_frame": "us"}}.
        let mut frames: Vec<(String, String)> = Vec::new();
        if let Some(f) = doc.get("frames") {
            let Some(obj) = f.as_obj() else {
                return err("bad-frame", "frames must be an object of id -> style");
            };
            for (id, style) in obj {
                let Some(st) = style.as_str() else {
                    return err("bad-frame", "frame style must be a string");
                };
                if !matches!(
                    st,
                    "us" | "photo"
                        | "endo_gi"
                        | "endo_uro"
                        | "endo_gastro"
                        | "endo_colon"
                        | "endo_cysto"
                        | "endo_turbt"
                        | "endo_turp"
                ) {
                    return err("bad-frame", "frame style must be us|photo|endo_gi|endo_uro|endo_gastro|endo_colon|endo_cysto|endo_turbt|endo_turp");
                }
                frames.push((id.clone(), st.to_string()));
            }
        }
        let stream = match doc.get("stream") {
            None => None,
            Some(v) => {
                let (Some(id), Some(res), Some(fps)) = (
                    v.get("id").and_then(Value::as_str),
                    v.get("res").and_then(Value::as_str),
                    v.get("fps").and_then(Value::as_f32),
                ) else {
                    return err("bad-stream", "stream needs id, res and fps");
                };
                // Only the scripted scope styles have a sized render.
                if !frames
                    .iter()
                    .any(|(fid, st)| fid == id && st.starts_with("endo_"))
                {
                    return err("bad-stream", "stream id must name an endo_* frame");
                }
                let fps = if fps == 30.0 {
                    "30"
                } else if fps == 60.0 {
                    "60"
                } else {
                    return err("bad-stream", "stream fps must be 30 or 60");
                };
                let Some(f) = super::demo_stream_fmt::parse_format(res, fps) else {
                    return err("bad-stream", "stream res must be 1080p|2k|4k");
                };
                Some((id.to_string(), f))
            }
        };
        Ok(Scenario {
            name: name.to_string(),
            seed,
            base,
            ramps,
            faults,
            loop_s,
            events,
            tables,
            frames,
            stream,
        })
    }

    /// Component `comp` of `id` at `t_ms` after start, x10 units.  Ramps apply
    /// in list order, each interpolating from the value the previous ones left.
    fn value_at(&self, base_idx: usize, comp: usize, t_ms: u64) -> i32 {
        let t_ms = self.loop_ms(t_ms);
        let (id, b) = &self.base[base_idx];
        let mut cur = i64::from(b.get(comp).copied().unwrap_or(0));
        for r in self.ramps.iter().filter(|r| &r.id == id) {
            let start = u64::from(r.start_s) * 1000;
            if t_ms <= start {
                break;
            }
            let dur = u64::from(r.dur_s) * 1000;
            let to = i64::from(r.to.get(comp).copied().unwrap_or(0));
            if dur == 0 || t_ms >= start + dur {
                cur = to;
            } else {
                cur += (to - cur) * (t_ms - start) as i64 / dur as i64;
            }
        }
        cur as i32
    }

    /// Scenario-local time: `t_ms` folded into the demo loop when one is set.
    fn loop_ms(&self, t_ms: u64) -> u64 {
        match self.loop_s {
            Some(l) => t_ms % (u64::from(l) * 1000),
            None => t_ms,
        }
    }

    fn base_idx(&self, id: &str) -> Option<usize> {
        self.base.iter().position(|(k, _)| k == id)
    }

    fn fault_at(&self, id: &str, t_ms: u64) -> Option<Quality> {
        let t_ms = self.loop_ms(t_ms);
        self.faults
            .iter()
            .filter(|f| f.id == id)
            .find(|f| {
                let s = u64::from(f.start_s) * 1000;
                t_ms >= s && t_ms < s + u64::from(f.dur_s) * 1000
            })
            .map(|f| f.quality)
    }
}

// ---- integer sine ------------------------------------------------------

/// sin(pi * h / 4096) for h in 0..=4096, Q15 (0..=32768).  Bhaskara I's
/// rational approximation (max error ~0.2 %): 16 q / (5 - 4 q), q = t(1-t).
fn sin_half_q15(h: i64) -> i64 {
    let h = h.clamp(0, 4096);
    let a = h * (4096 - h);
    16 * a * 32768 / (5 * 4096 * 4096 - 4 * a)
}

/// sin(2 pi * phase / 2^32), Q15 (-32768..=32768).
fn sin_q15(phase: u32) -> i64 {
    let h = i64::from((phase & 0x7fff_ffff) >> 19);
    let s = sin_half_q15(h);
    if phase >> 31 == 1 {
        -s
    } else {
        s
    }
}

/// Smooth hump of height `amp` centred at `c`, half-width `w` (permille).
fn hump(p: i64, c: i64, w: i64, amp: i64) -> i64 {
    if p <= c - w || p >= c + w {
        return 0;
    }
    amp * sin_half_q15((p - c + w) * 4096 / (2 * w)) / 32768
}

/// `hump` squared: a bell that leaves and rejoins the baseline with no
/// corner (the P and T waves; the half-sine `hump` meets zero at an angle,
/// which read as a kink at the end of the T wave).
fn bell(p: i64, c: i64, w: i64, amp: i64) -> i64 {
    let h = hump(p, c, w, 32768);
    amp * h / 32768 * h / 32768
}

/// Triangle of height `amp` centred at `c`, half-width `w` (permille).
fn tri(p: i64, c: i64, w: i64, amp: i64) -> i64 {
    let d = (p - c).abs();
    if d >= w {
        0
    } else {
        amp * (w - d) / w
    }
}

fn permille(phase: u32) -> i64 {
    ((u64::from(phase) * 1000) >> 32) as i64
}

// ---- wave shapes (value in display units x1000) --------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Ecg,
    Pleth,
    Abp,
    Cvp,
    Co2,
    Resp,
    Eeg,
    Emg,
    // Phase 3 (2026-11-05): ventilator (Paw/Flow/Vol per breath), ICP pulse,
    // fetal (FHR wander / TOCO bumps), EOG drift+blink.
    VentPaw,
    VentFlow,
    VentVol,
    Icp,
    Fhr,
    Toco,
    Eog,
    Flat,
}

fn style_of(id: &str) -> Style {
    if id.starts_with("ecg") {
        Style::Ecg
    } else if id.starts_with("pleth") {
        Style::Pleth
    } else if id.starts_with("abp") {
        Style::Abp
    } else if id.starts_with("cvp") {
        Style::Cvp
    } else if id.starts_with("co2") {
        Style::Co2
    } else if id.starts_with("resp") {
        Style::Resp
    } else if id.starts_with("eeg") {
        Style::Eeg
    } else if id.starts_with("emg") {
        Style::Emg
    } else if id.starts_with("paw") {
        Style::VentPaw
    } else if id.starts_with("flow") {
        Style::VentFlow
    } else if id.starts_with("vol_") {
        Style::VentVol
    } else if id.starts_with("icp") {
        Style::Icp
    } else if id.starts_with("fhr") {
        Style::Fhr
    } else if id.starts_with("toco") {
        Style::Toco
    } else if id.starts_with("eog") {
        Style::Eog
    } else {
        Style::Flat
    }
}

/// Wave amplitudes of one ECG lead in microvolts: P, Q, R, S, T.
type LeadAmp = [i64; 5];

/// Leads I and II of a normal adult beat (frontal axis about +45 degrees).
/// R in II is 1.5 mV so it sits at 80 % of the catalog's +-2.5 mV range (the
/// GUI trace needs headroom).  Every other limb lead is DERIVED from these
/// two, as on a real electrocardiograph.
const LEAD_I: LeadAmp = [90, -60, 1000, -180, 250];
const LEAD_II: LeadAmp = [150, -100, 1500, -250, 350];

/// Per-lead morphology (2026-11-27, replaces one PQRST template scaled by a
/// hash of the lead name: a 12-lead grid then showed the same beat twelve
/// times at random heights).  Limb leads follow Einthoven and Goldberger:
/// III = II - I, aVR = -(I + II) / 2, aVL = I - II / 2, aVF = II - I / 2, so
/// aVR is inverted and aVL small.  The chest leads carry the normal R-wave
/// progression: a small r and deep S in V1-V2, transition at V3-V4, a tall R
/// with a small q in V5-V6, and a T that is inverted only in V1.  An unknown
/// `ecg_*` id reads as lead II.
fn lead_amp(id: &str) -> LeadAmp {
    let mix = |ni: i64, di: i64, nii: i64, dii: i64| -> LeadAmp {
        core::array::from_fn(|k| LEAD_I[k] * ni / di + LEAD_II[k] * nii / dii)
    };
    match id.strip_prefix("ecg_").unwrap_or("") {
        "i" => LEAD_I,
        "iii" => mix(-1, 1, 1, 1),
        "avr" => mix(-1, 2, -1, 2),
        "avl" => mix(1, 1, -1, 2),
        "avf" => mix(-1, 2, 1, 1),
        "v1" => [50, 0, 300, -1200, -80],
        "v2" => [60, 0, 500, -1600, 450],
        "v3" => [70, 0, 900, -1100, 500],
        "v4" => [80, -50, 1600, -500, 500],
        "v5" => [80, -80, 1300, -200, 400],
        "v6" => [80, -80, 1000, -100, 300],
        _ => LEAD_II,
    }
}

/// How long after the R peak the arterial pulse starts, ms.  The cardiac
/// waves share one beat phase and the pulse upstroke sits at phase 0, so the
/// R peak is placed this long BEFORE the end of the cycle: pleth and ABP then
/// rise after the QRS, as they do at the bedside (2026-11-27; the upstroke
/// used to come 280 permille of a beat before the R wave).
const PULSE_DELAY_MS: i64 = 200;

/// One beat, microvolts, at `d` ms from the R peak (negative = before it) of
/// a beat lasting `rr` ms.
///
/// The intervals are in MILLISECONDS, not fractions of the beat (2026-11-27):
/// the old template stretched with the RR interval, so at 40 bpm the QRS was
/// 150 ms wide and at 150 bpm 40 ms.  Here the QRS is 80 ms at every rate,
/// the PR interval shortens a little as the rate rises (120..200 ms) and the
/// QT interval follows the rate linearly (Framingham: 0.154 s per second of
/// RR), so a fast rhythm brings the T wave up against the next P as it does
/// in a patient.  The T wave rises slowly and falls faster.
fn ecg_uv(d: i64, rr: i64, a: &LeadAmp) -> i64 {
    let pr = (120 + rr / 20).clamp(120, 200);
    let qt = (250 + rr * 154 / 1000).clamp(260, 460);
    // QRS onset is 40 ms before the R peak; the T wave ends `qt` after it.
    let t_pk = qt - 40 - 90;
    let t_wave = |d: i64| {
        if d < t_pk {
            bell(d, t_pk, (t_pk - 50).clamp(60, 170), a[4])
        } else {
            bell(d, t_pk, 90, a[4])
        }
    };
    bell(d, -(pr - 10), 50, a[0])
        + tri(d, -28, 12, a[1])
        + tri(d, 0, 20, a[2])
        + tri(d, 26, 14, a[3])
        // This beat's T, and the tail of the previous beat's T when the
        // rate is fast enough for it to run into this beat's P.
        + t_wave(d)
        + t_wave(d + rr)
}

/// Arterial/pleth pulse 0..=1000: fast rise, quadratic decay, dicrotic notch.
fn pulse(p: i64) -> i64 {
    if p < 130 {
        return sin_half_q15(p * 2048 / 130) / 32;
    }
    let d = (1000 - p) * 1000 / 870;
    (d * d / 1000 + hump(p, 350, 50, 60)).clamp(0, 1000)
}

/// Square-ish capnogram, mmHg x1000: inspiration 0, fast rise, sloped
/// plateau at `level`, fast fall.
fn capno(c: i64, level: i64) -> i64 {
    match c {
        0..=379 => 0,
        380..=419 => level * (c - 380) / 40,
        420..=939 => level * (950 + (c - 420) * 50 / 520) / 1000,
        940..=979 => level * (979 - c) / 40,
        _ => 0,
    }
}

struct WaveGen {
    id: String,
    cat_idx: usize,
    style: Style,
    rate: u64,
    lo: i64,
    hi: i64,
    /// Next absolute sample index to generate.
    next: u64,
    /// Cycle phase, 2^32 per cycle (beat / breath / alpha).
    phase: u32,
    rng: u32,
    lp: i64,
    /// ECG: this lead's wave amplitudes (uV); unused by the other styles.
    lead: LeadAmp,
    /// Scenario indices of the signals that drive it (`usize::MAX` = none).
    rate_src: usize,
    amp_src: usize,
}

fn xorshift(s: &mut u32) -> u32 {
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *s = x;
    x
}

/// x1000 value -> i16, catalog range lo..hi (x10 units, so x100 = x1000)
/// mapped onto the full i16 span.
fn to_i16(v1000: i64, lo: i64, hi: i64) -> i16 {
    let span = ((hi - lo) * 100).max(1);
    let pos = ((v1000 - lo * 100) * 65535 / span).clamp(0, 65535);
    (pos - 32768) as i16
}

pub struct Sim {
    sc: Scenario,
    prev_ms: u32,
    elapsed: u64,
    waves: Vec<WaveGen>,
    /// (catalog index, scenario base index) of every numeric/group we publish.
    sigs: Vec<(usize, usize)>,
    next_num_ms: u64,
    nibp_cycle: Option<u64>,
    /// Operator "NIBP now" (phase 2a Task 3): the next `advance` publishes a
    /// cuff reading stamped at its own `now`, outside the 5-min cycle.
    nibp_now: bool,
    /// NIBP automatic cycle, ms (catalog `cycle_s`, else the default).
    nibp_cycle_ms: u64,
    /// First elapsed ms not yet scanned for scripted events.
    ev_next: u64,
    /// Fired, not yet taken: (label, stamp ms).
    ev_out: Vec<(String, u32)>,
    /// Results tables to publish on the first advance (phase 3).
    tables_pending: Vec<(usize, Vec<super::vitals_bus::TableRow>)>,
    /// Frame generators (phase 4): (catalog index, style, frame buffer,
    /// next frame at elapsed ms).
    frame_gens: Vec<FrameGen>,
}

/// A synthetic frame source (phase 4): 160x120 grayscale at 5 fps; the
/// scripted scope styles are 320x240 at 10 fps (`endo_demo`).
struct FrameGen {
    cat_idx: usize,
    us: bool,
    endo: Option<super::endo_demo::Style>,
    buf: Vec<u8>,
    next_ms: u64,
    frame: u32,
}

const NONE: usize = usize::MAX;

impl Sim {
    /// `Err(bad-scenario)` when a numeric base is not one value or a group
    /// base does not have the catalog's part count (final review I8,
    /// 2026-11-04): the bus ignores a wrong-arity publish, so such a
    /// scenario would silently never show that signal.  Ramps match their
    /// base already (`Scenario::parse`).  The packer applies the same rule.
    pub fn new(sc: Scenario, cat: &Catalog, start_ms: u32) -> Result<Sim, CatalogError> {
        let mut waves = Vec::new();
        let mut sigs = Vec::new();
        for (ci, s) in cat.signals.iter().enumerate() {
            match s.kind {
                SignalKind::Numeric | SignalKind::Group | SignalKind::State => {
                    if let Some(bi) = sc.base_idx(&s.id) {
                        let want = if s.kind == SignalKind::Group {
                            s.parts.len()
                        } else {
                            1
                        };
                        let got = sc.base[bi].1.len();
                        if got != want || got > MAX_PARTS {
                            return err(
                                "bad-scenario",
                                alloc::format!(
                                    "signal {:?}: {got} value(s), catalog has {want}",
                                    s.id
                                ),
                            );
                        }
                        sigs.push((ci, bi));
                    }
                }
                SignalKind::Table | SignalKind::Frame => {}
                SignalKind::Wave => {
                    let style = style_of(&s.id);
                    let hr_or_pr = sc.base_idx("hr").or_else(|| sc.base_idx("pr"));
                    // (rate source, amplitude/driver that must exist)
                    let (rate_src, amp_src) = match style {
                        Style::Ecg | Style::Pleth => (hr_or_pr, hr_or_pr),
                        Style::Abp => (hr_or_pr, sc.base_idx("abp")),
                        Style::Cvp => (hr_or_pr, sc.base_idx("cvp")),
                        Style::Co2 => (sc.base_idx("rr"), sc.base_idx("etco2")),
                        Style::Resp => (sc.base_idx("rr"), sc.base_idx("rr")),
                        Style::Eeg => (sc.base_idx("bis"), sc.base_idx("bis")),
                        Style::Emg => (sc.base_idx("tof_ratio"), sc.base_idx("tof_ratio")),
                        // Phase 3: ventilator waves breathe at rr (Paw reads
                        // pip, Flow/Vol read vte); ICP pulses at hr around the
                        // icp mean; FHR/TOCO/EOG free-run.
                        Style::VentPaw => (sc.base_idx("rr"), sc.base_idx("pip")),
                        Style::VentFlow | Style::VentVol => (sc.base_idx("rr"), sc.base_idx("vte")),
                        Style::Icp => (hr_or_pr, sc.base_idx("icp")),
                        Style::Fhr | Style::Toco | Style::Eog => (None, None),
                        Style::Flat => (None, None),
                    };
                    // Driver present or not at all (a co2 trace without etco2
                    // still needs rr; abp needs both).
                    let ok = match style {
                        Style::Co2 => rate_src.is_some(),
                        Style::Abp | Style::Cvp | Style::Icp => {
                            rate_src.is_some() && amp_src.is_some()
                        }
                        Style::VentPaw | Style::VentFlow | Style::VentVol => rate_src.is_some(),
                        Style::Fhr | Style::Toco | Style::Eog => true,
                        Style::Flat => false,
                        _ => rate_src.is_some(),
                    };
                    if !ok {
                        continue;
                    }
                    waves.push(WaveGen {
                        id: s.id.clone(),
                        cat_idx: ci,
                        style,
                        rate: u64::from(s.rate_hz).max(1),
                        lo: i64::from(s.range.0),
                        hi: i64::from(s.range.1),
                        next: 0,
                        // Seed-derived start phase (phase 2a Task 3,
                        // 2026-11-04): beds run the same scenario with seed
                        // `seed + bed`, and the morphology itself is
                        // deterministic, so without this every bed's ECG
                        // would beat in lockstep - a central station that
                        // looks like one patient mirrored.  One phase for all
                        // of a sim's waves keeps pleth/ABP in step with ECG.
                        phase: sc.seed.wrapping_mul(0x9e37_79b9),
                        rng: sc
                            .seed
                            .wrapping_mul(2_654_435_761)
                            .wrapping_add(ci as u32 * 977)
                            | 1,
                        lp: 0,
                        lead: lead_amp(&s.id),
                        rate_src: rate_src.unwrap_or(NONE),
                        amp_src: amp_src.unwrap_or(NONE),
                    });
                }
            }
        }
        // Results tables publish on the first advance (phase 3).
        let tables_pending = cat
            .signals
            .iter()
            .enumerate()
            .filter(|(_, s)| s.kind == SignalKind::Table)
            .filter_map(|(ci, s)| {
                sc.tables
                    .iter()
                    .find(|(id, _)| id == &s.id)
                    .map(|(_, rows)| {
                        let rows = rows
                            .iter()
                            .map(|r| (r[0].clone(), r[1].clone(), r[2].clone()))
                            .collect();
                        (ci, rows)
                    })
            })
            .collect();
        let frame_gens = cat
            .signals
            .iter()
            .enumerate()
            .filter(|(_, s)| s.kind == SignalKind::Frame)
            .filter_map(|(ci, s)| {
                sc.frames
                    .iter()
                    .find(|(id, _)| id == &s.id)
                    .map(|(_, st)| FrameGen {
                        cat_idx: ci,
                        us: st == "us",
                        endo: match st.as_str() {
                            "endo_gi" => Some(super::endo_demo::Style::Gi),
                            "endo_uro" => Some(super::endo_demo::Style::Uro),
                            "endo_gastro" => Some(super::endo_demo::Style::Gastro),
                            "endo_colon" => Some(super::endo_demo::Style::Colon),
                            "endo_cysto" => Some(super::endo_demo::Style::Cysto),
                            "endo_turbt" => Some(super::endo_demo::Style::Turbt),
                            "endo_turp" => Some(super::endo_demo::Style::Turp),
                            _ => None,
                        },
                        buf: alloc::vec![
                            0u8;
                            if st.starts_with("endo_") {
                                super::endo_demo::W * super::endo_demo::H
                            } else {
                                160 * 120
                            }
                        ],
                        next_ms: 0,
                        frame: 0,
                    })
            })
            .collect();
        Ok(Sim {
            sc,
            prev_ms: start_ms,
            elapsed: 0,
            waves,
            sigs,
            next_num_ms: 0,
            nibp_cycle: None,
            nibp_now: false,
            nibp_cycle_ms: match cat.get("nibp").map_or(0, |s| s.cycle_s) {
                0 => NIBP_CYCLE_DEFAULT_MS,
                c => u64::from(c) * 1000,
            },
            ev_next: 0,
            ev_out: Vec::new(),
            tables_pending,
            frame_gens,
        })
    }

    /// Brings the bus up to `now_ms`.  Call at the GUI tick rate; any gap is
    /// handled (bounded by the ring capacity per wave).
    pub fn advance(&mut self, bus: &mut Bus, cat: &Catalog, now_ms: u32) {
        self.elapsed += u64::from(now_ms.wrapping_sub(self.prev_ms));
        self.prev_ms = now_ms;
        let el = self.elapsed;
        // Results tables publish once, at the start (phase 3): they are a
        // point-of-care snapshot, not a stream.
        for (ci, rows) in core::mem::take(&mut self.tables_pending) {
            bus.publish_table(ci, &rows, Quality::Ok, Origin::Sim, now_ms);
        }
        self.fire_events(now_ms, el);
        self.publish_numerics(bus, cat, now_ms, el);
        for wi in 0..self.waves.len() {
            self.advance_wave(wi, bus, now_ms, el);
        }
        // Frames at 5 fps (phase 4): at most one per advance per source, so a
        // long gap never floods the bus with stale frames.
        for gi in 0..self.frame_gens.len() {
            if el >= self.frame_gens[gi].next_ms {
                let (cat_idx, us, endo) = (
                    self.frame_gens[gi].cat_idx,
                    self.frame_gens[gi].us,
                    self.frame_gens[gi].endo,
                );
                self.frame_gens[gi].next_ms = el + if endo.is_some() { 100 } else { 200 };
                let frame_no = self.frame_gens[gi].frame;
                let g = &mut self.frame_gens[gi];
                if let Some(style) = endo {
                    super::endo_demo::render(&mut g.buf, style, frame_no, self.sc.seed);
                    g.frame += 1;
                    bus.publish_frame(
                        cat_idx,
                        super::endo_demo::W as u16,
                        super::endo_demo::H as u16,
                        &g.buf,
                        Quality::Ok,
                        Origin::Sim,
                        now_ms,
                    );
                    continue;
                }
                synth_frame(&mut g.buf, us, frame_no, self.sc.seed);
                g.frame += 1;
                bus.publish_frame(cat_idx, 160, 120, &g.buf, Quality::Ok, Origin::Sim, now_ms);
            }
        }
    }

    /// Ask for a cuff reading now: the next `advance` publishes NIBP stamped
    /// at that advance's `now_ms` (age 0), once.  The automatic 5-min cycle
    /// is untouched.  `now_ms` is the request time; it is accepted for the
    /// interface (the stamp is the publishing advance, never earlier).
    pub fn request_nibp(&mut self, _now_ms: u32) {
        self.nibp_now = true;
    }

    /// The demo video stream this scenario offers (2026-11-21): catalog index
    /// of its frame signal, the scripted style, the 10 fps frame number last
    /// published on the bus, the scenario's starting format, and the seed.
    /// `None` when the scenario has no `stream` key or the catalog has no
    /// such frame signal.
    pub fn stream_source(
        &self,
        cat: &Catalog,
    ) -> Option<(
        usize,
        super::endo_demo::Style,
        u32,
        super::demo_stream_fmt::Format,
        u32,
    )> {
        let (id, format) = self.sc.stream.as_ref()?;
        self.frame_gens.iter().find_map(|g| {
            let style = g.endo?;
            (cat.signals.get(g.cat_idx)?.id == *id).then(|| {
                (
                    g.cat_idx,
                    style,
                    g.frame.saturating_sub(1),
                    *format,
                    self.sc.seed,
                )
            })
        })
    }

    /// Scripted events since the last call (label, stamp ms), drained by the
    /// glue into the bed's `EventLog` (controller Rulings 1/3).  Empty (no
    /// allocation) for a scenario without events.
    pub fn take_events(&mut self) -> Vec<(String, u32)> {
        core::mem::take(&mut self.ev_out)
    }

    /// Queue every scripted event whose time lies in `[ev_next, el]` (elapsed
    /// ms), in time order, stamped like NIBP: `now_ms` minus how long ago it
    /// fired, so a late tick still orders and ages them correctly.  With
    /// `loop_s` an event recurs every loop; after a long gap only the last
    /// `MAX_CATCHUP_FIRES` occurrences of each are replayed.
    fn fire_events(&mut self, now_ms: u32, el: u64) {
        if self.sc.events.is_empty() || el < self.ev_next {
            return;
        }
        let a = self.ev_next;
        self.ev_next = el + 1;
        let period = self.sc.loop_s.map(|l| u64::from(l) * 1000);
        let mut fired: Vec<(u64, usize)> = Vec::new();
        for (i, (_, at_s)) in self.sc.events.iter().enumerate() {
            let e = u64::from(*at_s) * 1000;
            if el < e {
                continue;
            }
            match period {
                None => {
                    if a <= e {
                        fired.push((e, i));
                    }
                }
                Some(p) => {
                    let k_hi = (el - e) / p;
                    let k_lo = if a > e { (a - e).div_ceil(p) } else { 0 };
                    for k in k_lo.max((k_hi + 1).saturating_sub(MAX_CATCHUP_FIRES))..=k_hi {
                        fired.push((e + k * p, i));
                    }
                }
            }
        }
        fired.sort_unstable();
        for (t, i) in fired {
            let stamp = now_ms.wrapping_sub((el - t) as u32);
            self.ev_out.push((self.sc.events[i].0.clone(), stamp));
        }
    }

    fn jitter(seed: u32, ci: usize, part: usize, tick: u64) -> i32 {
        let mut x =
            seed ^ (ci as u32).wrapping_mul(0x9e37_79b1) ^ (part as u32).wrapping_mul(0x85eb_ca6b);
        x ^= (tick as u32).wrapping_mul(0xc2b2_ae35);
        x = xorshift(&mut (x | 1));
        (x % 3) as i32 - 1
    }

    fn publish_numerics(&mut self, bus: &mut Bus, cat: &Catalog, now_ms: u32, el: u64) {
        let tick_due = el >= self.next_num_ms;
        // Jitter is keyed on the looped tick so a looped scenario repeats
        // value-for-value (demo_scenario_loops).
        let tick = self.sc.loop_ms(el) / NUMERIC_PERIOD_MS;
        let cycle = el / self.nibp_cycle_ms;
        let nibp_cycle_due = self.nibp_cycle.is_none_or(|c| cycle > c);
        let nibp_now = core::mem::take(&mut self.nibp_now);
        let nibp_due = nibp_cycle_due || nibp_now;
        if !tick_due && !nibp_due {
            return;
        }
        for k in 0..self.sigs.len() {
            let (ci, bi) = self.sigs[k];
            let sig = &cat.signals[ci];
            let is_nibp = sig.id == "nibp";
            if is_nibp && !nibp_due {
                continue;
            }
            if !is_nibp && !tick_due {
                continue;
            }
            // NIBP is stamped with its cycle start, so a long first gap still
            // reads as old (age) rather than as a fresh cuff reading.
            // A requested reading ("NIBP now") is measured at el, stamped now.
            let (t_ms, stamp) = if is_nibp && nibp_now {
                (el, now_ms)
            } else if is_nibp {
                let t = cycle * self.nibp_cycle_ms;
                (t, now_ms.wrapping_sub((el - t) as u32))
            } else {
                (el, now_ms)
            };
            let q = self.sc.fault_at(&sig.id, el).unwrap_or(Quality::Ok);
            // Pump groups (a `total` part) are exact: a jittering volume
            // total would run backwards.
            // States carry integer codes: no x10 jitter (a jittered code
            // could map to the wrong label).
            let jit = !is_nibp
                && sig.kind != SignalKind::State
                && !sig.parts.iter().any(|p| p == "total");
            let mut parts = [0i32; MAX_PARTS];
            let n = self.sc.base[bi].1.len().min(MAX_PARTS);
            for (c, p) in parts[..n].iter_mut().enumerate() {
                let j = if jit {
                    Self::jitter(self.sc.seed, ci, c, tick)
                } else {
                    0
                };
                *p = self.sc.value_at(bi, c, t_ms) + j;
            }
            match sig.kind {
                SignalKind::Numeric => bus.publish_numeric(ci, parts[0], q, Origin::Sim, stamp),
                // The scenario value is a code; `fx10` scaled it, undo.
                SignalKind::State => bus.publish_numeric(ci, parts[0] / 10, q, Origin::Sim, stamp),
                SignalKind::Group => bus.publish_group(ci, &parts[..n], q, Origin::Sim, stamp),
                SignalKind::Wave | SignalKind::Table | SignalKind::Frame => {}
            }
        }
        if tick_due {
            self.next_num_ms = (el / NUMERIC_PERIOD_MS + 1) * NUMERIC_PERIOD_MS;
        }
        if nibp_cycle_due {
            self.nibp_cycle = Some(cycle);
        }
    }

    fn advance_wave(&mut self, wi: usize, bus: &mut Bus, now_ms: u32, el: u64) {
        let sc = &self.sc;
        let g = &mut self.waves[wi];
        let target = el * g.rate / 1000;
        if target <= g.next {
            return;
        }
        // Catch-up bound: the ring only keeps `cap` samples, so older ones are
        // never generated; only the phase moves across the gap.
        let cap = bus.wave_capacity(g.cat_idx).max(1) as u64;
        let behind = target - g.next;
        // Drivers sampled once per advance (x10 units).
        let rate10 = if g.rate_src == NONE {
            750
        } else {
            i64::from(sc.value_at(g.rate_src, 0, el))
        };
        let freq10 = match g.style {
            // beats/breaths per minute x10, kept in a physiologic band
            Style::Eeg | Style::Emg | Style::Fhr | Style::Toco | Style::Eog => 0,
            _ => rate10.clamp(100, 3000) as u64,
        };
        let dphase: u64 = match g.style {
            // 10 Hz alpha rhythm carrier
            Style::Eeg => (10u64 << 32) / g.rate,
            Style::Emg => 0,
            // Free-runners: one cycle per N seconds (FHR wander, a TOCO
            // contraction about every 3 min, an EOG blink every 10 s).
            Style::Fhr => (1u64 << 32) / (20 * g.rate),
            Style::Toco => (1u64 << 32) / (180 * g.rate),
            Style::Eog => (1u64 << 32) / (10 * g.rate),
            _ => (freq10 << 32) / (600 * g.rate),
        };
        if behind > cap {
            let skip = behind - cap;
            g.phase = g.phase.wrapping_add((dphase.wrapping_mul(skip)) as u32);
            g.next += skip;
        }
        let (sys, dia, level) = match g.style {
            // RR interval in ms (freq10 is beats per minute x10, >= 100).
            Style::Ecg => (600_000 / freq10.max(1) as i64, 0, 0),
            Style::Cvp => (i64::from(sc.value_at(g.amp_src, 0, el)), 0, 0),
            Style::Abp => (
                i64::from(sc.value_at(g.amp_src, 0, el)),
                i64::from(sc.value_at(g.amp_src, 1, el)),
                0,
            ),
            Style::Co2 => (
                0,
                0,
                if g.amp_src == NONE {
                    360
                } else {
                    i64::from(sc.value_at(g.amp_src, 0, el))
                },
            ),
            // Phase 3: Paw reads pip (x10), Flow/Vol read vte (x10), Icp the
            // icp mean (x10); absent drivers fall back to plausible constants.
            Style::VentPaw => (
                if g.amp_src == NONE {
                    160
                } else {
                    i64::from(sc.value_at(g.amp_src, 0, el))
                },
                0,
                0,
            ),
            Style::VentFlow | Style::VentVol => (
                0,
                0,
                if g.amp_src == NONE {
                    4500
                } else {
                    i64::from(sc.value_at(g.amp_src, 0, el))
                },
            ),
            Style::Icp => (
                if g.amp_src == NONE {
                    120
                } else {
                    i64::from(sc.value_at(g.amp_src, 0, el))
                },
                0,
                0,
            ),
            _ => (0, 0, 0),
        };
        let q = sc.fault_at(&g.id, el).unwrap_or(Quality::Ok);
        let mut buf = [0i16; CHUNK];
        while g.next < target {
            let n = ((target - g.next) as usize).min(CHUNK);
            for (k, slot) in buf[..n].iter_mut().enumerate() {
                let t_ms = (g.next + k as u64) * 1000 / g.rate;
                let v = Self::sample(g, sys, dia, level, t_ms);
                g.phase = g.phase.wrapping_add(dphase as u32);
                // A faulted lead is a flat line at 0 (no stale morphology), but
                // the phase keeps running so the trace resumes in step.
                *slot = if sc.fault_at(&g.id, t_ms).is_some() {
                    0
                } else {
                    to_i16(v, g.lo, g.hi)
                };
            }
            bus.publish_wave(g.cat_idx, &buf[..n], q, Origin::Sim, now_ms);
            g.next += n as u64;
        }
    }

    /// One sample, display units x1000, at the generator's current phase.
    fn sample(g: &mut WaveGen, sys: i64, dia: i64, level: i64, t_ms: u64) -> i64 {
        let p = permille(g.phase);
        match g.style {
            // `sys` carries the RR interval in ms for an ECG lead.
            Style::Ecg => {
                let rr = sys.max(200);
                // ms into the cycle, then ms from this cycle's R peak; the
                // 250 ms before the peak belong to this beat (its P wave).
                let u = ((u64::from(g.phase) * rr as u64) >> 32) as i64;
                let d = (u - (rr - PULSE_DELAY_MS) + 250).rem_euclid(rr) - 250;
                // What a real lead adds to the template: the QRS swings a few
                // percent with breathing and the baseline wanders with it
                // (one 4 s breath; taken from the sample time, so every lead
                // of a patient moves together), plus a little electrode
                // noise that is each lead's own.
                let breath = sin_q15((((t_ms % 4000) << 32) / 4000) as u32);
                let noise = i64::from(xorshift(&mut g.rng) >> 16) - 32768;
                ecg_uv(d, rr, &g.lead) * (32768 * 20 + breath) / (32768 * 20)
                    + breath * 30 / 32768
                    + noise * 12 / 32768
            }
            Style::Pleth => pulse(p),
            Style::Abp => dia * 100 + (sys - dia) * 100 * pulse(p) / 1000,
            // Venous trace (phase 2a fix round): mean pressure `sys` (cvp x10
            // -> x1000) with the a-wave and v-wave humps (~2-3 mmHg).
            Style::Cvp => sys * 100 + hump(p, 100, 60, 2000) + hump(p, 450, 80, 2500) - 1500,
            Style::Co2 => capno(p, level * 100),
            Style::Resp => sin_q15(g.phase) * 1000 / 32768,
            Style::Eeg => {
                // Band-shaped noise: one-pole low-pass of white noise (~theta/
                // alpha-ish at 128 Hz) + a 10 Hz alpha carrier.
                let n = i64::from(xorshift(&mut g.rng) >> 16) - 32768;
                g.lp += (n - g.lp) >> 2;
                g.lp * 40_000 / 32768 + sin_q15(g.phase) * 15_000 / 32768
            }
            Style::Emg => {
                let n = i64::from(xorshift(&mut g.rng) >> 16) - 32768;
                g.lp += (n - g.lp) >> 1;
                g.lp * 100_000 / 32768
            }
            // Ventilator (phase 3): `sys` = pip x10, `level` = vte x10.
            // Paw: rise 0..35 %, hold to 45 %, passive decay (peep 5 mmHg).
            Style::VentPaw => {
                let shape = match p {
                    0..=349 => p * 1000 / 35,
                    350..=449 => 1000,
                    _ => {
                        let q = 1000 - p;
                        q * q * 1000 / (550 * 550) * 550 / 1000
                    }
                };
                5_000 + (sys * 100 - 5_000).max(0) * shape / 1000
            }
            // Flow: constant inspiratory flow, exponential expiratory decay
            // (40 L/min peak at VTe 450 mL).
            Style::VentFlow => {
                if p < 400 {
                    40_000 * level / 4500
                } else {
                    let q = 1000 - p;
                    -25_000 * level / 4500 * q * q / (600 * 600)
                }
            }
            // Volume: ramp up with inspiration, back down with expiration.
            Style::VentVol => {
                if p < 400 {
                    level * 100 * p / 400
                } else {
                    level * 100 * (1000 - p) / 600
                }
            }
            // ICP: the mean plus a ~5 mmHg pulse.
            Style::Icp => sys * 100 + pulse(p) * 500,
            // FHR: 140 bpm baseline with a slow +-8 bpm wander and jitter.
            Style::Fhr => {
                let j = (i64::from(xorshift(&mut g.rng) >> 28) - 8) * 300;
                140_000 + 8_000 * sin_q15(g.phase) / 32768 + j
            }
            // TOCO: baseline 8 mmHg with a contraction hump per cycle.
            Style::Toco => 8_000 + hump(p, 500, 420, 40_000),
            // EOG: slow drift with a blink spike near the cycle end.
            Style::Eog => 30_000 * sin_q15(g.phase) / 32768 + tri(p, 900, 8, 90_000),
            Style::Flat => 0,
        }
    }
}

// ── Phase 4: synthetic frames ───────────────────────────────────────────────

/// One 160x120 grayscale frame.  `us`: a sector scan (fan of rays from top
/// center, depth-attenuated speckle, a pulsating "vessel" disk).  `photo`: a
/// test card (bars + a moving block).  Deterministic from (seed, `frame_no`).
fn synth_frame(buf: &mut [u8], us: bool, frame_no: u32, seed: u32) {
    let (w, h) = (160usize, 120usize);
    // Speckle hash: position + frame (speckle moves slowly).
    let spk = |x: usize, y: usize| {
        let mut v = (x as u32)
            .wrapping_mul(2_654_435_761)
            .wrapping_add(y as u32)
            .wrapping_mul(977)
            .wrapping_add(seed.wrapping_mul(31))
            .wrapping_add(frame_no / 3);
        v ^= v << 13;
        v ^= v >> 17;
        (v >> 8) & 0x3f
    };
    // Vessel pulse: ~72 bpm at 5 fps -> period ~4 frames.
    let pulse = (i64::from(frame_no % 5) * 1000 / 5) as i64;
    let vessel_r2 = (400 + hump(pulse, 200, 300, 200)) as usize;
    for y in 0..h {
        for x in 0..w {
            let v = if us {
                // Sector: rays from (80, -10), angle +-35 deg; depth fades.
                let dx = x as i64 - 80;
                let dy = y as i64 + 10;
                let ang_ok = dx.abs() * 100 <= dy * 70;
                if !ang_ok {
                    0u8
                } else {
                    let depth_att = 255 - (y as u32 * 160 / h as u32);
                    let ddx = x as i64 - 100;
                    let ddy = y as i64 - 60;
                    let in_vessel = (ddx * ddx + ddy * ddy) < vessel_r2 as i64;
                    let tissue = (depth_att / 2 + spk(x, y) * 2).min(255) as u8;
                    if in_vessel {
                        24
                    } else {
                        tissue
                    }
                }
            } else {
                // Test card: 4 gray bars + a white block moving left->right.
                let bar = (x * 4 / w) as u8 * 60;
                let bx = (frame_no * 8) as usize % (w - 20);
                if (bx..bx + 20).contains(&x) && (50..70).contains(&y) {
                    255
                } else {
                    bar + (spk(x, y) / 8) as u8
                }
            };
            buf[y * w + x] = v;
        }
    }
}
