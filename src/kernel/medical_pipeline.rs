//! The customise pipeline (2026-11-05, medical GUI phase 2b, Task 5).
//!
//! One deterministic path from "preset + change words" to a document the
//! device may show: parse the preset → apply the edit ops → render →
//! re-parse (attribute validation) → medical policy check → layout fit.
//! Nothing reaches the screen that did not pass all five steps (spec §6
//! steps 3–5: "Ops never weaken safety").
//!
//! When the policy check fails, the ops whose removal fixes the document are
//! refused one at a time and reported with the failure's code — the rest of
//! the customisation still lands (e.g. `remove spo2` on `anesthesia_or` is
//! refused `required-missing` and the window opens with `SpO₂` intact, review
//! focus 2).  If no single-op refusal repairs the document, the whole
//! customisation fails and the caller falls back to the unedited preset.
//!
//! Pure alloc-only leaf; host-tested in `tests/medical_gui_tests.rs`.
#![allow(dead_code)]

use super::medical_catalog::Catalog;
use super::medical_edit::{self, Op};
use super::medical_policy;
use super::ui_layout::{self, Metrics};
use super::ui_markup::{self, Doc};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// What a successful customise produced.
#[derive(Debug)]
pub struct Outcome {
    /// The preset the document came from.
    pub preset: String,
    /// The final document source (canonical render).
    pub doc_src: String,
    /// Canonical text of the ops that landed.
    pub applied: Vec<String>,
    /// `op text (code)` for each op that did not land.
    pub refused: Vec<String>,
    /// Parser/intent notes worth showing (`pressure → nibp`, …).
    pub notes: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PipelineError {
    /// The preset source itself does not parse.
    Parse(String),
    /// The policy refused the document and no op refusal repaired it.
    Policy(String),
    /// The final document does not fit the screen.
    Overflow,
}

/// apply → render → re-parse → policy → layout fit.  `Err((code, detail))`
/// carries the policy code, the parse message, or `layout-overflow` — all
/// three are op-repairable by `customise`'s greedy refusal.
fn build_fit(
    preset_src: &str,
    ops: &[Op],
    cat: &Catalog,
    required: &[&str],
    screen: (i32, i32),
    metrics: Metrics,
) -> Result<(String, Doc), (&'static str, String)> {
    let mut doc = ui_markup::parse(preset_src).map_err(|e| ("bad-preset", e.message()))?;
    // Op-grammar failures (no-such-id, …) are collected by the caller; they
    // never abort the build — `apply` skips them.
    let _ = medical_edit::apply(&mut doc, ops);
    let src = ui_markup::render(&doc);
    let doc2 = ui_markup::parse(&src).map_err(|e| ("bad-doc", e.message()))?;
    medical_policy::check(&doc2, cat, required).map_err(|e| (e.code, e.message()))?;
    let lay = ui_layout::layout(&doc2, screen.0, screen.1, metrics);
    if lay.overflow {
        return Err((
            "layout-overflow",
            String::from("monitoring window does not fit above the footer"),
        ));
    }
    Ok((src, doc2))
}

/// Customise a preset: parse, apply ops, validate, policy-check, lay out at
/// `screen` with `metrics`.  Ops that fail the grammar are refused before
/// any tree work; ops that break validation, policy OR the screen fit are
/// refused singly until the document passes.
pub fn customise(
    preset_id: &str,
    preset_src: &str,
    required: &[&str],
    ops: &[Op],
    op_errors: &[medical_edit::OpError],
    cat: &Catalog,
    screen: (i32, i32),
    metrics: Metrics,
) -> Result<Outcome, PipelineError> {
    // The preset itself must parse before anything else makes sense.
    if let Err(e) = ui_markup::parse(preset_src) {
        return Err(PipelineError::Parse(e.message()));
    }
    let mut refused: Vec<String> = op_errors
        .iter()
        .map(|e| format!("{} ({})", e.detail, e.code))
        .collect();

    let mut kept: Vec<Op> = ops.to_vec();
    let result = loop {
        match build_fit(preset_src, &kept, cat, required, screen, metrics) {
            Ok(ok) => break ok,
            Err((code, msg)) => {
                if code == "bad-preset" {
                    return Err(PipelineError::Parse(msg));
                }
                // Prefer a single-op repair (e.g. dropping the one tall wave
                // that tipped the layout while the vital that replaces a
                // removed one still lands).
                let mut repaired = false;
                for i in 0..kept.len() {
                    let mut trial = kept.clone();
                    let dropped = trial.remove(i);
                    if build_fit(preset_src, &trial, cat, required, screen, metrics).is_ok() {
                        refused.push(format!("{} ({code})", medical_edit::op_text(&dropped)));
                        kept = trial;
                        repaired = true;
                        break;
                    }
                }
                if repaired {
                    continue;
                }
                if code == "layout-overflow" {
                    // Overflow can be cumulative (no single drop repairs it):
                    // refuse the newest growing op (add, then size) and retry.
                    // A preset that overflows by itself has none -> Overflow.
                    let pos = kept
                        .iter()
                        .rposition(|op| matches!(op, Op::Add { .. }))
                        .or_else(|| kept.iter().rposition(|op| matches!(op, Op::Size { .. })));
                    let Some(pos) = pos else {
                        return Err(PipelineError::Overflow);
                    };
                    let dropped = kept.remove(pos);
                    refused.push(format!(
                        "{} (layout-overflow)",
                        medical_edit::op_text(&dropped)
                    ));
                    continue;
                }
                return Err(PipelineError::Policy(msg));
            }
        }
    };
    let (src, _) = result;
    Ok(Outcome {
        preset: String::from(preset_id),
        doc_src: src,
        applied: kept.iter().map(medical_edit::op_text).collect(),
        refused,
        notes: Vec::new(),
    })
}

/// `monitor save` name rules (Task 6): the id grammar, and never shadowing a
/// builtin preset (a user preset that shadowed a builtin would silently
/// change what a clinician's words open).
pub fn save_name_ok(name: &str, builtin: &[&str]) -> Result<(), &'static str> {
    if !ui_markup::valid_ident_id(name) {
        return Err("bad-name");
    }
    if builtin.iter().any(|b| *b == name) {
        return Err("builtin-name");
    }
    Ok(())
}

/// Whether `monitor <words…>` stays on the verb (customise/route) or goes to
/// the chat path (Task 6).  `first_is_preset` = the first word names a
/// preset; `routed` = the router found a preset for the words.
#[derive(Debug, PartialEq, Eq)]
pub enum MonitorWords {
    /// `monitor <preset> <changes…>`.
    Customise,
    /// `monitor <words…>` the router resolved to a preset.
    Route,
    /// Not a monitoring request — hand the words to chat.
    Chat,
}

pub fn monitor_words_decision(words: &[&str], first_is_preset: bool, routed: bool) -> MonitorWords {
    if first_is_preset {
        return MonitorWords::Customise;
    }
    if !words.is_empty() && routed {
        return MonitorWords::Route;
    }
    MonitorWords::Chat
}

/// The gate's `preset` param decision (phase 2b Task 7): a named preset is
/// used only when it exists; an absent or hallucinated name routes by the
/// task text (BM25), never by trusting the model's guess (review focus 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatePreset {
    UseNamed,
    RouteByTask,
}

pub fn gate_preset_decision(preset: Option<&str>, preset_exists: bool) -> GatePreset {
    match preset {
        Some(name) if !name.is_empty() && preset_exists => GatePreset::UseNamed,
        _ => GatePreset::RouteByTask,
    }
}

/// Gate `preset:"new"` (phase 2b Task 8): the request names no preset and the
/// model composes a fresh monitoring document on the NXUI path.
pub fn gate_monitor_is_create(preset: Option<&str>) -> bool {
    preset == Some("new")
}

/// The `{{medical_signals}}` block for the GUI synthesis prompt: one
/// `id kind unit` line per catalog signal, capped at 1 KiB so the prefix
/// stays small (spec §6; the catalog is static per boot, so the assembled
/// prompt stays byte-identical request to request).
pub fn medical_signals_block(cat: &super::medical_catalog::Catalog) -> String {
    let mut out = String::new();
    for s in &cat.signals {
        let kind = match s.kind {
            super::medical_catalog::SignalKind::Numeric => "numeric",
            super::medical_catalog::SignalKind::Group => "group",
            super::medical_catalog::SignalKind::Wave => "wave",
            super::medical_catalog::SignalKind::State => "state",
            super::medical_catalog::SignalKind::Table => "table",
            super::medical_catalog::SignalKind::Frame => "frame",
        };
        let line = format!("{} {} {}\n", s.id, kind, s.unit);
        if out.len() + line.len() > 1024 {
            break;
        }
        out.push_str(&line);
    }
    out
}

/// The retry-loop reason a refused monitoring document feeds back (Task 8):
/// `monitoring screen refused: <code>: <detail>`.
pub fn refusal_feedback(code: &str, detail: &str) -> String {
    if detail.is_empty() {
        format!("monitoring screen refused: {code}")
    } else {
        format!("monitoring screen refused: {code}: {detail}")
    }
}
