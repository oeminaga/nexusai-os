//! Words → edit ops (2026-11-05, medical GUI phase 2b, Task 3).
//!
//! Turns a clinician's change request ("add cvp, drop bis, ECG lead V5,
//! bigger SpO2") into the deterministic op list `medical_edit` applies.
//! Every synonym, verb and ambiguity ruling is DATA in
//! `.agents/nexusai/medical/edit_lexicon.json` — this module parses and
//! applies it but authors none of it (AGENTS.md data-not-code rule).
//!
//! Works with no model: the console `monitor <preset> <changes…>` path and
//! the gate's `monitor` template both land here.  A clause that matches
//! nothing becomes an `ignored:` note, never a guess (review focus 3).
//!
//! Pure alloc-only leaf; host-tested in tests/medical_gui_tests.rs.
#![allow(dead_code)]

use super::json_lite::{self, Value};
use super::medical_catalog::{Catalog, CatalogError, SignalKind};
use super::medical_edit::Op;
use super::ui_markup::{Doc, Kind};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The parsed lexicon.
pub struct Lexicon {
    /// (synonym, signal id), sorted longest-synonym-first for greedy match.
    synonyms: Vec<(String, String)>,
    /// Ambiguous word → the catalog signal it means (`pressure` → `nibp`).
    ambiguous: Vec<(String, String)>,
    add_verbs: Vec<String>,
    remove_verbs: Vec<String>,
    bigger_verbs: Vec<String>,
    smaller_verbs: Vec<String>,
    top_verbs: Vec<String>,
    /// Signal id → its companion wave signal (`cvp` → `cvp_wave`).
    wave_for: Vec<(String, String)>,
    /// Tokens too generic to route on (`monitor`, `screen`, …).
    pub generic: Vec<String>,
    /// Words that mark a request as a monitoring-screen request.
    pub route_words: Vec<String>,
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v.and_then(Value::as_arr) {
        Some(items) => items
            .iter()
            .filter_map(|i| i.as_str().map(String::from))
            .collect(),
        None => Vec::new(),
    }
}

fn str_map(v: Option<&Value>) -> Vec<(String, Vec<String>)> {
    match v.and_then(Value::as_obj) {
        Some(m) => m
            .iter()
            .map(|(k, val)| (k.clone(), str_list(Some(val))))
            .collect(),
        None => Vec::new(),
    }
}

impl Lexicon {
    /// Parse and validate against the catalog: every signal id the lexicon
    /// names must exist (a stale synonym is a pack-time bug, caught here and
    /// by `tools/build_agentic_bundle.py`).
    pub fn parse(json: &[u8], cat: &Catalog) -> Result<Lexicon, CatalogError> {
        let text = core::str::from_utf8(json).map_err(|_| CatalogError {
            code: "bad-json",
            detail: String::from("edit_lexicon utf-8"),
        })?;
        let v = json_lite::parse(text).map_err(|_| CatalogError {
            code: "bad-json",
            detail: String::from("edit_lexicon"),
        })?;
        let known = |id: &str| -> Result<(), CatalogError> {
            if cat.get(id).is_some() {
                Ok(())
            } else {
                Err(CatalogError {
                    code: "bad-lexicon",
                    detail: format!("unknown signal {id}"),
                })
            }
        };
        let mut synonyms = Vec::new();
        for (id, words) in str_map(v.get("signals")) {
            known(&id)?;
            for w in words {
                synonyms.push((w.to_lowercase(), id.clone()));
            }
        }
        // Longest synonym first so "central venous pressure" beats "pressure".
        synonyms.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        let mut ambiguous = Vec::new();
        for (word, id) in v.get("ambiguous").and_then(Value::as_obj).unwrap_or(&[]) {
            let id = id.as_str().unwrap_or("");
            known(id)?;
            ambiguous.push((word.clone(), String::from(id)));
        }
        let mut wave_for = Vec::new();
        for (id, w) in v.get("wave_for").and_then(Value::as_obj).unwrap_or(&[]) {
            let w = w.as_str().unwrap_or("");
            known(id)?;
            known(w)?;
            wave_for.push((id.clone(), String::from(w)));
        }
        let verbs = str_map(v.get("verbs"));
        let verb = |name: &str| {
            verbs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, ws)| ws.clone())
                .unwrap_or_default()
        };
        Ok(Lexicon {
            synonyms,
            ambiguous,
            add_verbs: verb("add"),
            remove_verbs: verb("remove"),
            bigger_verbs: verb("bigger"),
            smaller_verbs: verb("smaller"),
            top_verbs: verb("top"),
            wave_for,
            generic: str_list(v.get("generic")),
            route_words: str_list(v.get("route_words")),
        })
    }
}

/// The ops and the human-readable notes for one change request.
pub struct Intent {
    pub ops: Vec<Op>,
    /// e.g. `pressure → nibp`, `ignored: "flux capacitor"`.
    pub notes: Vec<String>,
}

/// Split a request into clauses on `,` / `;` / ` and `.
fn clauses(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text.replace(';', ",");
    while let Some((head, tail)) = split_once_case(&rest, " and ") {
        rest = tail;
        for part in head.split(',') {
            let p = part.trim();
            if !p.is_empty() {
                out.push(String::from(p));
            }
        }
    }
    for part in rest.split(',') {
        let p = part.trim();
        if !p.is_empty() {
            out.push(String::from(p));
        }
    }
    out
}

fn split_once_case(hay: &str, needle: &str) -> Option<(String, String)> {
    let at = hay.to_lowercase().find(needle)?;
    Some((
        String::from(&hay[..at]),
        String::from(&hay[at + needle.len()..]),
    ))
}

/// The signal a clause names: the longest synonym that appears as a whole
/// word, else an ambiguous-word ruling.
fn match_signal<'a>(clause: &str, lex: &'a Lexicon, notes: &mut Vec<String>) -> Option<&'a str> {
    let lower = clause.to_lowercase();
    for (syn, id) in &lex.synonyms {
        if contains_word(&lower, syn) {
            // An ambiguous word that also has a longer match was already
            // caught above; report the ruling when the SHORT ambiguous form
            // was the match.
            if let Some((_, ruled)) = lex.ambiguous.iter().find(|(w, _)| w == syn) {
                notes.push(format!("{syn} → {ruled}"));
            }
            return Some(id);
        }
    }
    for (word, id) in &lex.ambiguous {
        if contains_word(&lower, word) {
            notes.push(format!("{word} → {id}"));
            return Some(id);
        }
    }
    None
}

/// Whole-word containment: `syn` appears in `hay` bounded by non-word bytes.
fn contains_word(hay: &str, syn: &str) -> bool {
    let word = |c: u8| c.is_ascii_alphanumeric();
    let mut at = 0;
    while let Some(p) = hay[at..].find(syn) {
        let start = at + p;
        let end = start + syn.len();
        let before_ok = start == 0 || !word(hay.as_bytes()[start - 1]);
        let after_ok = end == hay.len() || !word(hay.as_bytes()[end]);
        if before_ok && after_ok {
            return true;
        }
        at = start + 1;
        if at >= hay.len() {
            break;
        }
    }
    false
}

/// The leading verb of a clause, if any.  Whole-word matching: `without`
/// and `no` may sit mid-clause ("anesthesia monitor with no bis").
fn verb_of(clause: &str, lex: &Lexicon) -> Option<&'static str> {
    let lower = clause.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let any = |set: &[String]| words.iter().any(|w| set.iter().any(|v| v == w));
    if any(&lex.remove_verbs) {
        Some("remove")
    } else if any(&lex.add_verbs) {
        Some("add")
    } else if any(&lex.bigger_verbs) {
        Some("bigger")
    } else if any(&lex.smaller_verbs) {
        Some("smaller")
    } else if any(&lex.top_verbs) {
        Some("top")
    } else {
        None
    }
}

/// Ids of widgets in `doc` bound to signal `id` (exact `src` match).
fn bound_ids(doc: &Doc, id: &str) -> Vec<String> {
    doc.nodes
        .iter()
        .filter(|n| n.attr("src") == Some(id))
        .map(|n| n.id.clone())
        .collect()
}

/// Turn a change request into ops.  `doc` is the preset being customised
/// (for bound-widget lookup and wave-presence); `cat` resolves kinds.
/// `required` (the preset manifest's list, phase 2b review): a `remove` of a
/// required reading generates NO op and a note instead — refusing at intent
/// level keeps its companion wave (e.g. the pleth with spo2) on screen too.
pub fn intent_ops(
    text: &str,
    lex: &Lexicon,
    doc: &Doc,
    cat: &Catalog,
    required: &[&str],
) -> Intent {
    let mut ops = Vec::new();
    let mut notes = Vec::new();
    for clause in clauses(text) {
        let lower = clause.to_lowercase();
        // ECG lead change: "ecg lead v5" / "lead II" → retarget the first
        // ECG wave in the document.
        if lex_route_lead(&lower) {
            if let Some(lead) = lower.split_whitespace().last() {
                let target = format!("ecg_{lead}");
                if cat.get(&target).is_some() {
                    if let Some(first) = doc.nodes.iter().find(|n| {
                        n.kind == Kind::Wave && n.attr("src").is_some_and(|s| s.starts_with("ecg_"))
                    }) {
                        notes.push(format!("lead {} → {}", lead.to_uppercase(), first.id));
                        ops.push(Op::Set {
                            id: first.id.clone(),
                            key: String::from("src"),
                            value: target,
                        });
                    } else {
                        notes.push(String::from("no ECG wave to retarget"));
                    }
                } else {
                    notes.push(format!("unknown lead {lead}"));
                }
            }
            continue;
        }
        let verb = verb_of(&clause, lex);
        let Some(sig) = match_signal(&clause, lex, &mut notes) else {
            notes.push(format!("ignored: \"{clause}\""));
            continue;
        };
        let sig = String::from(sig);
        match verb.unwrap_or("add") {
            "remove" => {
                if required.contains(&sig.as_str()) {
                    notes.push(format!("{sig}: required on this preset, kept"));
                    continue;
                }
                let mut ids = bound_ids(&doc, &sig);
                // The companion wave goes with its numeric (`drop spo2`
                // drops the pleth too), and says so.
                if let Some((_, wave)) = lex.wave_for.iter().find(|(s, _)| *s == sig) {
                    let wids = bound_ids(&doc, wave);
                    if !wids.is_empty() {
                        notes.push(format!("{sig}: also removing {wave}"));
                        ids.extend(wids);
                    }
                }
                if ids.is_empty() {
                    notes.push(format!("{sig}: nothing bound"));
                }
                for id in ids {
                    ops.push(Op::Remove { id });
                }
            }
            "bigger" => {
                for id in bound_ids(&doc, &sig) {
                    ops.push(Op::Size {
                        id,
                        size: String::from("l"),
                    });
                }
            }
            "smaller" => {
                for id in bound_ids(&doc, &sig) {
                    ops.push(Op::Size {
                        id,
                        size: String::from("s"),
                    });
                }
            }
            "top" => {
                for id in bound_ids(&doc, &sig) {
                    ops.push(Op::Move {
                        id,
                        place: super::medical_edit::Place::Top,
                    });
                }
            }
            _ => {
                // add: the companion wave when the document has waves, plus
                // the numeric/group widget by catalog kind.
                let has_waves = doc.nodes.iter().any(|n| n.kind == Kind::Wave);
                if has_waves {
                    if let Some((_, wave)) = lex.wave_for.iter().find(|(s, _)| *s == sig) {
                        if cat.get(wave).is_some() {
                            ops.push(Op::Add {
                                widget: Kind::Wave,
                                src: wave.clone(),
                                place: super::medical_edit::Place::Default,
                                attrs: alloc::vec![(String::from("src"), wave.clone())],
                            });
                        }
                    }
                }
                let widget = match cat.get(&sig).map(|s| s.kind) {
                    Some(SignalKind::Group) => Kind::VitalGroup,
                    Some(SignalKind::Numeric) => Kind::Vital,
                    Some(SignalKind::Wave) => Kind::Wave,
                    Some(SignalKind::State) => Kind::StateChip,
                    Some(SignalKind::Table) => Kind::Results,
                    Some(SignalKind::Frame) => Kind::ImageW,
                    None => continue,
                };
                ops.push(Op::Add {
                    widget,
                    src: sig.clone(),
                    place: super::medical_edit::Place::Default,
                    attrs: alloc::vec![(String::from("src"), sig.clone())],
                });
            }
        }
    }
    Intent { ops, notes }
}

/// True when the clause talks about an ECG lead ("ecg lead v5", "lead II").
fn lex_route_lead(lower: &str) -> bool {
    contains_word(lower, "lead") && lower.split_whitespace().count() >= 2
}
