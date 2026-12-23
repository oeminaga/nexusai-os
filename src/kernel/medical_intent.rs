//! Words → edit ops (2026-11-05, medical GUI phase 2b, Task 3).
//!
//! Turns a clinician's change request ("add cvp, drop bis, ECG lead V5,
//! bigger `SpO2`") into the deterministic op list `medical_edit` applies.
//! Every synonym, verb and ambiguity ruling is DATA in
//! `.agents/nexusai/medical/edit_lexicon.json` — this module parses and
//! applies it but authors none of it (AGENTS.md data-not-code rule).
//!
//! Works with no model: the console `monitor <preset> <changes…>` path and
//! the gate's `monitor` template both land here.  A clause that matches
//! nothing becomes an `ignored:` note, never a guess (review focus 3).
//!
//! Pure alloc-only leaf; host-tested in `tests/medical_gui_tests.rs`.
#![allow(dead_code)]

use super::json_lite::{self, Value};
use super::medical_catalog::{Catalog, CatalogError, SignalKind};
use super::medical_edit::Op;
use super::ui_markup::{Doc, Kind};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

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
    /// Words that carry no meaning in a command argument ("the icu patient
    /// simulator"), on top of `generic` (2026-12-22).
    arg_words: Vec<String>,
    /// First words that start / stop the patient simulator.
    start_words: Vec<String>,
    stop_words: Vec<String>,
    /// Words that name the simulator, that ask for the present value, and
    /// that ask for a screen.
    sim_words: Vec<String>,
    live_words: Vec<String>,
    screen_words: Vec<String>,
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
            arg_words: str_list(v.get("arg_words")),
            start_words: str_list(v.get("start_words")),
            stop_words: str_list(v.get("stop_words")),
            sim_words: str_list(v.get("sim_words")),
            live_words: str_list(v.get("live_words")),
            screen_words: str_list(v.get("screen_words")),
        })
    }
}

// ── Command arguments in everyday words (2026-12-22) ───────────────────────
// Models and operators say "heart rate" and "the icu patient" where the
// `vitals` verbs know `hr` and `icu`.  These resolve a WHOLE argument or
// nothing: a word that is neither the name nor a known filler refuses it, so
// "heart rate variability" is never answered with the heart rate and "icu
// without spo2" never starts `icu`.

/// Lowercase words of an argument with the filler words removed.
fn arg_tokens(text: &str, lex: &Lexicon) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .filter(|w| !lex.generic.iter().chain(&lex.arg_words).any(|g| g == w))
        .map(String::from)
        .collect()
}

/// The signal id a whole argument names: its id, a lexicon synonym or a
/// catalog label only one signal has.  `None` = unknown or ambiguous.
#[must_use]
pub fn resolve_signal(text: &str, lex: &Lexicon, cat: &Catalog) -> Option<String> {
    let t = text.trim();
    if cat.get(t).is_some() {
        return Some(String::from(t));
    }
    let want = arg_tokens(t, lex);
    if want.is_empty() {
        return None;
    }
    let id = want.join("_");
    if cat.get(&id).is_some() {
        return Some(id);
    }
    if let Some((_, id)) = lex
        .synonyms
        .iter()
        .chain(&lex.ambiguous)
        .find(|(w, _)| arg_tokens(w, lex) == want)
    {
        return Some(id.clone());
    }
    let mut hits = cat
        .signals
        .iter()
        .filter(|s| s.kind != SignalKind::Wave && arg_tokens(&s.label, lex) == want);
    match (hits.next(), hits.next()) {
        (Some(s), None) => Some(s.id.clone()),
        _ => None,
    }
}

/// The scenario a whole argument names, out of the installed `names`.
#[must_use]
pub fn resolve_scenario(text: &str, names: &[String], lex: &Lexicon) -> Option<String> {
    let t = text.trim();
    if let Some(n) = names.iter().find(|n| n.as_str() == t) {
        return Some(n.clone());
    }
    let id = arg_tokens(t, lex).join("_");
    names.iter().find(|n| **n == id).cloned()
}

/// True when the argument says nothing beyond "the patient simulator".
#[must_use]
pub fn only_filler(text: &str, lex: &Lexicon) -> bool {
    arg_tokens(text, lex).is_empty()
}

/// Split a simulator argument into its text and the bed it names: `bed=2`,
/// `bed 2` or `bed2` at the end.  A model that copies the usage text's own
/// `[bed=N]` named no bed.  `None` = a bed was named but it is not a number.
#[must_use]
pub fn split_bed(args: &str) -> Option<(String, Option<usize>)> {
    let mut words: Vec<&str> = args.split_whitespace().collect();
    let Some(last) = words.pop() else {
        return Some((String::new(), None));
    };
    let low = last.to_ascii_lowercase();
    if low == "[bed=n]" {
        return Some((words.join(" "), None));
    }
    if let Some(n) = low.strip_prefix("bed=") {
        return Some((words.join(" "), Some(n.parse().ok()?)));
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let bed = if let Some(n) = low.strip_prefix("bed").filter(|n| digits(n)) {
        Some(n.parse().ok()?)
    } else if digits(&low) && words.last().is_some_and(|w| w.eq_ignore_ascii_case("bed")) {
        words.pop();
        Some(low.parse().ok()?)
    } else {
        words.push(last);
        None
    };
    if bed.is_some() && words.last().is_some_and(|w| w.eq_ignore_ascii_case("on")) {
        words.pop();
    }
    Some((words.join(" "), bed))
}

/// `Some(true)` for a word that starts the simulator, `Some(false)` for one
/// that stops it.  The two literal verbs work without a lexicon.
#[must_use]
pub fn sim_action(word: &str, lex: Option<&Lexicon>) -> Option<bool> {
    let w = word.to_ascii_lowercase();
    let listed = |of: fn(&Lexicon) -> &Vec<String>| lex.is_some_and(|l| of(l).contains(&w));
    if w == "start" || listed(|l| &l.start_words) {
        Some(true)
    } else if w == "stop" || listed(|l| &l.stop_words) {
        Some(false)
    } else {
        None
    }
}

/// A whole request clause as the short `vitals sim` argument ("switch the
/// patient simulator to icu" -> `start icu`), or `None` when any part of it
/// is not understood -- a question about the simulator is not a command.
/// The clause must name the simulator: "start the patient monitor" does not.
#[must_use]
pub fn sim_request(clause: &str, names: &[String], lex: &Lexicon) -> Option<String> {
    let clause = clause.trim();
    let (first, rest) = clause.split_once(' ').unwrap_or((clause, ""));
    let start = sim_action(first, Some(lex))?;
    if !has_word(rest, &lex.sim_words) {
        return None;
    }
    let (text, bed) = split_bed(rest)?;
    let mut out = String::from(if start { "start" } else { "stop" });
    if !only_filler(&text, lex) {
        if !start {
            return None;
        }
        out.push(' ');
        out.push_str(&resolve_scenario(&text, names, lex)?);
    }
    if let Some(b) = bed {
        let _ = write!(out, " bed={b}");
    }
    Some(out)
}

fn has_word(text: &str, words: &[String]) -> bool {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| words.iter().any(|x| x == w))
}

/// Steps of a model's plan whose words were not understood, paired with what
/// the operator asked for (2026-12-22: a 1.5B wrote `vitals_show start the
/// hypotension patient, signal:nibp` for "... then show the nibp signal").
/// `plan` = each step's tool and its understood command, `None` if garbled;
/// `asked` = tool and command of each clause of the request.  Returns
/// `(step index, command)`.  Only when a tool has exactly as many garbled
/// steps as requested clauses the plan lacks; otherwise nothing is guessed.
pub fn repair_from_request(
    plan: &[(String, Option<String>)],
    asked: &[(String, String)],
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for (tool, _) in plan.iter().filter(|(_, cmd)| cmd.is_none()) {
        if seen.contains(&tool.as_str()) {
            continue;
        }
        seen.push(tool);
        let garbled: Vec<usize> = (0..plan.len())
            .filter(|&i| plan[i].0 == *tool && plan[i].1.is_none())
            .collect();
        let missing: Vec<&String> = asked
            .iter()
            .filter(|(t, cmd)| {
                t == tool && !plan.iter().any(|(_, have)| have.as_ref() == Some(cmd))
            })
            .map(|(_, cmd)| cmd)
            .collect();
        if garbled.len() == missing.len() {
            out.extend(garbled.into_iter().zip(missing.into_iter().cloned()));
        }
    }
    out
}

/// The one plan step a typed clause asks for (`vitals_show hr`, `vitals_sim
/// stop`), or `None` when it is not wholly a vitals request.  A request for a
/// screen belongs to the monitor route, and "what is heart rate" without a
/// word for the present patient is a question about the term.
#[must_use]
pub fn vitals_clause(
    clause: &str,
    names: &[String],
    lex: &Lexicon,
    cat: &Catalog,
) -> Option<String> {
    if let Some(sim) = sim_request(clause, names, lex) {
        return Some(format!("vitals_sim {sim}"));
    }
    if has_word(clause, &lex.screen_words) {
        return None;
    }
    let first = clause.split_whitespace().next()?.to_ascii_lowercase();
    if first.starts_with("what") && !has_word(clause, &lex.live_words) {
        return None;
    }
    let id = resolve_signal(clause, lex, cat)?;
    (cat.get(&id)?.kind != SignalKind::Wave).then(|| format!("vitals_show {id}"))
}

/// Every plain word the lexicon and the catalog use for a signal: known to
/// the console's did-you-mean, which offered "nib" for "nibp" (2026-12-22).
#[must_use]
pub fn known_words(lex: &Lexicon, cat: &Catalog) -> Vec<String> {
    let ids = cat.signals.iter().map(|s| s.id.as_str());
    let phrases = lex.synonyms.iter().chain(&lex.ambiguous);
    ids.chain(phrases.map(|(w, _)| w.as_str()))
        .flat_map(|t| t.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|w| w.len() >= 2 && w.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The ids the lexicon has words for, waves left out: a short list a refusal
/// can print whole (the catalog has over a hundred signals).
#[must_use]
pub fn common_signals(lex: &Lexicon, cat: &Catalog) -> Vec<String> {
    cat.signals
        .iter()
        .filter(|s| s.kind != SignalKind::Wave && lex.synonyms.iter().any(|(_, id)| *id == s.id))
        .map(|s| s.id.clone())
        .collect()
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
                let mut ids = bound_ids(doc, &sig);
                // The companion wave goes with its numeric (`drop spo2`
                // drops the pleth too), and says so.
                if let Some((_, wave)) = lex.wave_for.iter().find(|(s, _)| *s == sig) {
                    let wids = bound_ids(doc, wave);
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
                for id in bound_ids(doc, &sig) {
                    ops.push(Op::Size {
                        id,
                        size: String::from("l"),
                    });
                }
            }
            "smaller" => {
                for id in bound_ids(doc, &sig) {
                    ops.push(Op::Size {
                        id,
                        size: String::from("s"),
                    });
                }
            }
            "top" => {
                for id in bound_ids(doc, &sig) {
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
