//! What feeds a monitor screen (2026-12-01, sensor sources): the inputs a
//! template names and where each one gets its readings today.
//!
//! Pure leaf: `ui_markup` only.  A template is a frontend - its widgets name
//! catalog inputs (`vital src=spo2`, `wave_stack src="ecg_i,ecg_ii"`) and
//! read them from the vitals bus; whatever publishes that input (the
//! simulator, the safety MCU, an operator-connected sensor) feeds it.  This
//! module extracts the names and formats the answer to "what do I still have
//! to connect for this screen?" (`monitor <template> sources`).
#![allow(dead_code)]

use super::ui_markup::Doc;
use alloc::string::String;
use alloc::vec::Vec;

/// Every input a document names, in order of first use, once each.  Quotes
/// and the comma lists of `src="a,b"` are handled; non-catalog names
/// (an image source, an event list) are filtered by the caller.
pub fn inputs(doc: &Doc) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in &doc.nodes {
        // `camera src=live|hdmi` names the open camera, not an input.
        if n.kind == super::ui_markup::Kind::Camera {
            continue;
        }
        if let Some(v) = n.attr("src") {
            for part in v.trim_matches('"').split(',') {
                let id = part.trim();
                if !id.is_empty() && !out.iter().any(|o| o == id) {
                    out.push(String::from(id));
                }
            }
        }
    }
    out
}

/// Where one input's readings come from right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    /// Nothing has published it (shows `---` / NO SIGNAL).
    Nothing,
    Simulator,
    SafetyMcu,
    Sensor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub feed: Feed,
    /// `ok`, `stale`, `lead_off`, `disconnected` as the bus names it.
    pub quality: &'static str,
}

pub fn feed_name(f: Feed) -> &'static str {
    match f {
        Feed::Nothing => "nothing connected",
        Feed::Simulator => "simulator",
        Feed::SafetyMcu => "safety MCU",
        Feed::Sensor => "sensor (UNVERIFIED)",
    }
}

/// The report for a template: one line per input and a closing hint.
/// `lookup` returns `None` for a name that is not a catalog input (skipped).
pub fn report(
    template: &str,
    ids: &[String],
    lookup: impl Fn(&str) -> Option<Status>,
) -> Vec<String> {
    let mut rows: Vec<(String, Status)> = Vec::new();
    for id in ids {
        if let Some(s) = lookup(id) {
            rows.push((id.clone(), s));
        }
    }
    let mut out = Vec::new();
    if rows.is_empty() {
        out.push(alloc::format!("monitor: {template} names no signal inputs"));
        return out;
    }
    out.push(alloc::format!(
        "monitor: {template} shows {} input(s):",
        rows.len()
    ));
    let width = rows.iter().map(|(i, _)| i.len()).max().unwrap_or(0);
    let mut missing: Vec<&str> = Vec::new();
    for (id, s) in &rows {
        let quality = if s.feed == Feed::Nothing {
            ""
        } else {
            s.quality
        };
        out.push(alloc::format!(
            "  {id:<width$}  {:<20} {quality}",
            feed_name(s.feed)
        ));
        if s.feed == Feed::Nothing {
            missing.push(id);
        }
    }
    if missing.is_empty() {
        out.push(String::from("monitor: every input has a source"));
    } else {
        out.push(alloc::format!(
            "monitor: {} input(s) have no source: {}",
            missing.len(),
            missing.join(" ")
        ));
        out.push(String::from(
            "monitor: connect a sensor that feeds them with 'vitals source wizard' (or run a simulator: 'vitals sim start <scenario>')",
        ));
    }
    out
}
