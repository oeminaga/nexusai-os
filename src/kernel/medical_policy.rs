//! Medical document policy check (2026-11-04, medical GUI phase 1, Task 6).
//!
//! Pure leaf: checks a parsed NXUI document against the signal catalog so
//! neither a human nor the on-device AI can ship a monitor screen that binds
//! an unknown signal, uses the wrong widget for a data type, widens alarm
//! limits, or drops a reading the preset family requires (spec section 6
//! step 4; ISO 14971 risk control, IEC 62304 5.5).  The NXUI parser stays
//! catalog-agnostic - every signal-aware rule lives here.
//!
//! Rules run in document order, first error wins; the two document-wide
//! rules (`alarm-bar-missing`, `required-missing`) run after the node walk.
//!
//! Bed prefixes (`bed3.hr`, beds 1..=8) parse but phase 1 has one bed, so a
//! prefixed binding is a DIFFERENT signal from the unprefixed local one:
//! it never satisfies a `required` id (the bus reads non-local beds as
//! disconnected rather than aliasing them to the local bed - review focus 4).
#![allow(dead_code)]

use super::medical_catalog::{Catalog, Signal, SignalKind};
use super::ui_layout::has_monitoring;
use super::ui_markup::{list_items, Doc, Kind, Node};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// A parsed `src` attribute.
#[derive(Debug, PartialEq, Eq)]
pub struct SignalRef<'a> {
    /// `None` = the local bed.
    pub bed: Option<u8>,
    pub id: &'a str,
}

/// `hr` -> local; `bed3.hr` -> bed 3.  Beds are 1..=8; anything else with a
/// dot (or an empty id) is rejected.
pub fn parse_src(src: &str) -> Option<SignalRef<'_>> {
    let (bed, id) = match src.split_once('.') {
        None => (None, src),
        Some((prefix, id)) => {
            let n = prefix.strip_prefix("bed")?;
            if n.len() != 1 || !n.as_bytes()[0].is_ascii_digit() {
                return None;
            }
            let n: u8 = n.parse().ok()?;
            if !(1..=8).contains(&n) {
                return None;
            }
            (Some(n), id)
        }
    };
    if id.is_empty() || id.contains('.') {
        return None;
    }
    Some(SignalRef { bed, id })
}

/// Bed slot a parsed `src` reads (phase 2a Task 3, 2026-11-04): the local
/// bed is 0, `bedN.` is N (1..=8, `parse_src` already refused the rest).  A
/// bed is never folded onto the local one - `bed2.hr` with no bed-2 source
/// reads Disconnected, not the local `hr`.
pub fn bed_index(src: &SignalRef<'_>) -> usize {
    src.bed.map_or(0, usize::from)
}

#[derive(Debug)]
pub struct PolicyError {
    pub line: usize,
    pub code: &'static str,
    pub detail: String,
}

impl PolicyError {
    /// `line N: code: detail` - the same shape as `ui_markup::Error::message`,
    /// so `ui.load` raises one error format for parse and policy refusals.
    pub fn message(&self) -> String {
        let mut out = format!("line {}: {}", self.line, self.code);
        if !self.detail.is_empty() {
            out.push_str(": ");
            out.push_str(&self.detail);
        }
        out
    }
}

fn err(line: u32, code: &'static str, detail: String) -> PolicyError {
    PolicyError {
        line: line as usize,
        code,
        detail,
    }
}

/// Widgets that may bind a signal of this kind (for the error detail: the
/// AI's concrete repair hint, spec §4 modality rule).  `infusion` needs the
/// `rate,total` parts and `nibp_cycle` a `cycle_s`, so not every group fits
/// those two; `check` names the reason when that is the mismatch.
fn allowed_widgets(kind: SignalKind) -> &'static str {
    match kind {
        SignalKind::Wave => "wave, wave_stack, twelve_lead, strip, spectrogram, loop",
        SignalKind::Numeric => {
            "vital, trend, trend_table, fluid_balance, bar_range, delta, histogram, scatter"
        }
        SignalKind::Group => "vital_group, trend, trend_table, infusion, nibp_cycle",
        SignalKind::State => "state, state_timeline",
        SignalKind::Table => "results",
        SignalKind::Frame => "image, cine, mmode, video, thumbs",
    }
}

/// What a widget kind accepts as its signal (phase 2a Task 6, 2026-11-04).
#[derive(Clone, Copy)]
enum Want {
    Kind(SignalKind),
    /// `trend` / `trend_table`: numeric, or a group (trended by its last
    /// part, e.g. MAP).
    NumericOrGroup,
    /// `infusion`: a group with exactly the parts `rate,total`.
    Pump,
    /// `nibp_cycle`: a group with a `cycle_s` > 0.
    Cycled,
    /// `loop` (phase 3): exactly two waves (x then y).
    PairWaves,
}

fn accepts(want: Want, sig: &Signal) -> Result<(), String> {
    let ok = match want {
        Want::Kind(k) => sig.kind == k,
        Want::NumericOrGroup => matches!(sig.kind, SignalKind::Numeric | SignalKind::Group),
        Want::Pump => {
            if sig.kind == SignalKind::Group && sig.parts != ["rate", "total"] {
                return Err(format!("{} needs parts rate,total for infusion", sig.id));
            }
            sig.kind == SignalKind::Group
        }
        Want::Cycled => {
            if sig.kind == SignalKind::Group && sig.cycle_s == 0 {
                return Err(format!("{} has no cycle_s for nibp_cycle", sig.id));
            }
            sig.kind == SignalKind::Group
        }
        Want::PairWaves => sig.kind == SignalKind::Wave,
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{} needs widget {}",
            sig.id,
            allowed_widgets(sig.kind)
        ))
    }
}

/// The signal ids a node binds, and what each must be.  `trend_table` and
/// `fluid_balance` bind a comma list (the parser checked its shape);
/// `nibp_cycle` without `src` binds `nibp`.  Src-less kinds bind nothing.
fn bindings(node: &Node) -> Option<(Want, Vec<&str>)> {
    let src = node.attr("src");
    let one = |w: Want| Some((w, alloc::vec![src.unwrap_or("")]));
    let list = |w: Want| {
        let items = src
            .and_then(list_items)
            .unwrap_or_else(|| alloc::vec![src.unwrap_or("")]);
        Some((w, items))
    };
    // The parser already validated the ≤12 shape for the montage kinds
    // (SignalListWide); `list_items` caps at 8, so split directly here.
    let wide = |w: Want| {
        let items: alloc::vec::Vec<&str> = src
            .map(|s| s.split(',').map(|x| x.trim_matches(' ')).collect())
            .unwrap_or_default();
        Some((w, items))
    };
    match node.kind {
        Kind::Wave => one(Want::Kind(SignalKind::Wave)),
        Kind::Vital => one(Want::Kind(SignalKind::Numeric)),
        Kind::VitalGroup => one(Want::Kind(SignalKind::Group)),
        Kind::Trend => one(Want::NumericOrGroup),
        Kind::TrendTable => list(Want::NumericOrGroup),
        Kind::Infusion => one(Want::Pump),
        Kind::FluidBalance => list(Want::Kind(SignalKind::Numeric)),
        Kind::NibpCycle => Some((Want::Cycled, alloc::vec![src.unwrap_or("nibp")])),
        // Phase 3 (2026-11-05): montage kinds bind wave lists; the loop
        // binds exactly two waves (x,y); scatter binds two numerics; the
        // categorical kinds bind `state`, `results` binds a `table`.
        Kind::WaveStack | Kind::TwelveLead => wide(Want::Kind(SignalKind::Wave)),
        Kind::Strip | Kind::Spectrogram => one(Want::Kind(SignalKind::Wave)),
        Kind::LoopXY => wide(Want::PairWaves),
        Kind::Scatter => Some((
            Want::Kind(SignalKind::Numeric),
            alloc::vec![node.attr("x").unwrap_or(""), node.attr("y").unwrap_or("")],
        )),
        Kind::Histogram | Kind::BarRange | Kind::Delta => one(Want::Kind(SignalKind::Numeric)),
        Kind::StateChip | Kind::StateTimeline => one(Want::Kind(SignalKind::State)),
        Kind::Results => one(Want::Kind(SignalKind::Table)),
        // Phase 4: the imaging kinds bind frames; `annotate` targets a widget
        // id, not a signal (no binding).
        // `video src=detect` (2026-12-09, detection M1 Task 11 fix round 1)
        // shows the detection service's own frame, not a catalog signal.
        // `video src=live` (2026-12-10): the analysed colour frame from the
        // same service, likewise no catalog signal.
        Kind::VideoW if src == Some("detect") || src == Some("live") => None,
        Kind::ImageW | Kind::Cine | Kind::MMode | Kind::Caliper | Kind::Thumbs | Kind::VideoW => {
            one(Want::Kind(SignalKind::Frame))
        }
        _ => None,
    }
}

/// Least-severe bound among the part-less limits: the HIGHEST `lo` and the
/// LOWEST `hi` (spo2 lo 90 med + 85 high -> 90).  A document may only narrow
/// to or inside these.  `vital` has no part and `vital_group` carries no
/// lo/hi attributes, so the part-less set is theirs.
fn least_severe(sig: &Signal) -> (Option<i32>, Option<i32>) {
    least_severe_part(sig, None)
}

/// `least_severe` over the limits of `part` (`None` = part-less).  A `trend`
/// of a group trends its last part (MAP), so its lo/hi are checked against
/// that part's limits (fix round 1, 2026-11-05: comparing a group trend with
/// the part-less set let `trend src=nibp lo=40 hi=200` through and drew a
/// 40..200 band).  The engine draws the same band when the document gives
/// none, so what was checked is what is shown.
pub fn least_severe_part(sig: &Signal, part: Option<&str>) -> (Option<i32>, Option<i32>) {
    let mut lo: Option<i32> = None;
    let mut hi: Option<i32> = None;
    for l in sig.limits.iter().filter(|l| l.part.as_deref() == part) {
        if let Some(v) = l.lo {
            lo = Some(lo.map_or(v, |c| c.max(v)));
        }
        if let Some(v) = l.hi {
            hi = Some(hi.map_or(v, |c| c.min(v)));
        }
    }
    (lo, hi)
}

/// A document `lo`/`hi` in x10 catalog units (2026-11-04 final review I1,
/// ruling 6: fail closed).  Absent -> `Ok(None)`; present but not an integer,
/// or too large to scale, -> `bad-limit`.  The old `.parse().ok()` silently
/// dropped such a limit, i.e. the alarm the author asked for never fired,
/// and an unchecked `d * 10` could wrap a huge `lo` into a tiny one.  The
/// policy check and the engine's bind both read limits through this, so
/// what was checked is what alarms.
pub fn doc_limit_x10(node: &Node, key: &str) -> Result<Option<i32>, PolicyError> {
    let Some(v) = node.attr(key) else {
        return Ok(None);
    };
    v.parse::<i32>()
        .ok()
        .and_then(|d| d.checked_mul(10))
        .map(Some)
        .ok_or_else(|| err(node.line, "bad-limit", format!("{key}={v}")))
}

/// Admission gate every monitoring document passes at `ui_engine::load`
/// (2026-11-04 final review I2 + I6).  Not a monitoring document -> `Ok`.
/// Otherwise: a layout that overflows is refused (a widget pushed under the
/// footer or off screen hides a reading - never clip a vital silently), a
/// missing catalog is refused (nothing to check the bindings against: fail
/// closed), then the full `check` runs with no `required` ids (those come
/// from a preset manifest; `monitor` checks them before it loads).  A script
/// calling `ui.load` directly therefore cannot skip the policy `monitor`
/// applies.
pub fn monitoring_gate(
    doc: &Doc,
    overflow: bool,
    cat: Option<&Catalog>,
) -> Result<(), PolicyError> {
    if !has_monitoring(doc) {
        return Ok(());
    }
    if overflow {
        return Err(err(
            1,
            "layout-overflow",
            String::from("monitoring window does not fit above the footer"),
        ));
    }
    let Some(cat) = cat else {
        return Err(err(
            1,
            "no-catalog",
            String::from("signal catalog unavailable"),
        ));
    };
    check(doc, cat, &[])
}

/// Check `doc` against `cat`; `required` are unprefixed signal ids that must
/// be bound by some widget.
pub fn check(doc: &Doc, cat: &Catalog, required: &[&str]) -> Result<(), PolicyError> {
    let mut has_alarm_bar = false;
    // Line of the first vital/vital_group whose signal has catalog limits.
    let mut limited_line: Option<u32> = None;

    for node in &doc.nodes {
        if node.kind == Kind::AlarmBar {
            has_alarm_bar = true;
            continue;
        }
        let Some((want, srcs)) = bindings(node) else {
            continue;
        };
        let mut sig: Option<&Signal> = None;
        for src in srcs {
            let s = parse_src(src)
                .and_then(|r| cat.get(r.id))
                .ok_or_else(|| err(node.line, "unknown-signal", format!("src={src}")))?;
            accepts(want, s).map_err(|d| err(node.line, "kind-mismatch", d))?;
            sig = Some(s);
        }
        let Some(sig) = sig else {
            continue;
        };
        // `trend` lo/hi narrow-or-keep exactly as on a `vital` (phase 2a
        // Task 6): a trend's limit band must not suggest a wider safe range
        // than the catalog's.  bar_range's lo/hi are the bar's DISPLAY span
        // (the target zone is the meaningful part), so they are not limits.
        if matches!(node.kind, Kind::Vital | Kind::Trend) {
            let (clo, chi) = if node.kind == Kind::Trend && sig.kind == SignalKind::Group {
                least_severe_part(sig, sig.parts.last().map(String::as_str))
            } else {
                least_severe(sig)
            };
            // Document values are display units; the catalog is x10.
            let doc_lo = doc_limit_x10(node, "lo")?;
            let doc_hi = doc_limit_x10(node, "hi")?;
            if let (Some(d), Some(c)) = (doc_lo, clo) {
                if d < c {
                    return Err(err(
                        node.line,
                        "limit-widened",
                        format!("{} lo={} below catalog {}", sig.id, d / 10, c as f32 / 10.0),
                    ));
                }
            }
            if let (Some(d), Some(c)) = (doc_hi, chi) {
                if d > c {
                    return Err(err(
                        node.line,
                        "limit-widened",
                        format!("{} hi={} above catalog {}", sig.id, d / 10, c as f32 / 10.0),
                    ));
                }
            }
        }
        // Only readings that alarm need the bar; trends, tables, pumps and
        // fluid totals show limits without alarming (`alarm-bar-missing`
        // unchanged in phase 2a).
        if matches!(node.kind, Kind::Vital | Kind::VitalGroup)
            && !sig.limits.is_empty()
            && limited_line.is_none()
        {
            limited_line = Some(node.line);
        }
    }

    if let Some(line) = limited_line {
        if !has_alarm_bar {
            return Err(err(
                line,
                "alarm-bar-missing",
                String::from("a vital with alarm limits needs an alarm_bar"),
            ));
        }
    }

    for req in required {
        let bound = doc.nodes.iter().any(|n| {
            matches!(n.kind, Kind::Wave | Kind::Vital | Kind::VitalGroup)
                && n.attr("src")
                    .and_then(parse_src)
                    .is_some_and(|r| r.bed.is_none() && r.id == *req)
        });
        if !bound {
            return Err(err(
                doc.nodes.first().map_or(1, |n| n.line),
                "required-missing",
                String::from(*req),
            ));
        }
    }
    Ok(())
}
