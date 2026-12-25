//! BM25 preset routing (2026-11-05, medical GUI phase 2b, Task 4).
//!
//! Picks the medical preset a request names ("anesthesia monitor" →
//! `anesthesia_or`, "recovery room" → `pacu`) by BM25 over the preset
//! manifests' summary + keywords (spec §6.1: "retrieved by the router's BM25
//! over preset manifests, not a fixed list").  The model/gate never picks a
//! preset by name alone — a hallucinated name falls back to this router
//! (review focus 5).
//!
//! Pure alloc-only leaf; host-tested in `tests/medical_gui_tests.rs`.
//!
//! Tokenisation: `agent_router::tokenize` is NOT reachable from a pure leaf
//! (it sits next to `spin::Mutex` glue and the manifest machinery), so this
//! module carries the same classifier the way `plan_template::request_words`
//! already does for `is_word_char` — split on non-alphanumeric, lowercase,
//! drop tokens under 2 bytes, no stemming, and the stopword/generic list is
//! DATA (the lexicon's `generic`).  Keep in sync with
//! `agent_router::tokenize` for ASCII input.
#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// BM25 parameters (spec §6, same values as the agent router config).
const K1: f32 = 1.2;
const B: f32 = 0.75;

/// One preset's routing text: the id plus its manifest summary and keywords.
pub struct PresetDoc {
    pub id: String,
    /// Summary + keywords (+ the id words) as one bag of text.
    pub text: String,
}

/// Lowercase word tokens of `text` (see the module header for the sync rule
/// with `agent_router::tokenize`: same split/lowercase/2-byte floor, no
/// stemmer, no stopword list — generic words are a per-query filter below).
fn tokenize(text: &str, out: &mut Vec<String>) {
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            if cur.len() >= 2 {
                out.push(core::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
}

struct DocTerms {
    id: String,
    /// (term, tf) sorted by term.
    terms: Vec<(String, u32)>,
    len: u32,
}

/// BM25 over the preset manifests.
pub struct Router {
    docs: Vec<DocTerms>,
    df: BTreeMap<String, u32>,
    avg_len: f32,
    /// Tokens too generic to route on (`monitor`, `screen`, …) — the
    /// lexicon's `generic` list; a match on ONLY these is no match.
    generic: Vec<String>,
}

impl Router {
    pub fn new(presets: &[PresetDoc], generic: &[String]) -> Router {
        let mut docs = Vec::new();
        let mut df: BTreeMap<String, u32> = BTreeMap::new();
        let mut total = 0u32;
        for p in presets {
            let mut toks = Vec::new();
            // The id's own words route too ("anesthesia_or" → anesthesia).
            let mut with_id = p.id.replace('_', " ");
            with_id.push(' ');
            with_id.push_str(&p.text);
            tokenize(&with_id, &mut toks);
            toks.sort_unstable();
            let mut terms: Vec<(String, u32)> = Vec::new();
            for t in toks {
                match terms.last_mut() {
                    Some((lt, c)) if *lt == t => *c += 1,
                    _ => terms.push((t, 1)),
                }
            }
            for (t, _) in &terms {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
            total += terms.iter().map(|(_, c)| *c).sum::<u32>();
            docs.push(DocTerms {
                id: p.id.clone(),
                len: terms.iter().map(|(_, c)| *c).sum(),
                terms,
            });
        }
        let avg_len = if docs.is_empty() {
            1.0
        } else {
            total as f32 / docs.len() as f32
        };
        Router {
            docs,
            df,
            avg_len,
            generic: generic.to_vec(),
        }
    }

    fn idf(&self, term: &str) -> f32 {
        let n = self.docs.len() as f32;
        let df = *self.df.get(term).unwrap_or(&0) as f32;
        libm::logf((n - df + 0.5) / (df + 0.5) + 1.0)
    }

    fn score(&self, d: &DocTerms, q: &[String]) -> f32 {
        let mut s = 0.0f32;
        for term in q {
            let Some((_, tf)) = d.terms.iter().find(|(t, _)| t == term) else {
                continue;
            };
            let tf = *tf as f32;
            let norm = K1 * (1.0 - B + B * d.len as f32 / self.avg_len);
            s += self.idf(term) * (tf * (K1 + 1.0)) / (tf + norm);
        }
        s
    }

    /// Ranked (id, score) descending, best first.  Empty for no presets.
    pub fn top(&self, request: &str, k: usize) -> Vec<(String, f32)> {
        let mut q = Vec::new();
        tokenize(request, &mut q);
        q.sort_unstable();
        q.dedup();
        let mut out: Vec<(String, f32)> = self
            .docs
            .iter()
            .map(|d| (d.id.clone(), self.score(d, &q)))
            .collect();
        out.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        out.truncate(k);
        out
    }

    /// The best preset, or None when the match rests on generic tokens only
    /// ("monitor" alone must not open a random screen).
    pub fn best(&self, request: &str) -> Option<(String, f32)> {
        let mut q = Vec::new();
        tokenize(request, &mut q);
        let meaningful: Vec<&String> = q.iter().filter(|t| !self.generic.contains(*t)).collect();
        if meaningful.is_empty() {
            return None;
        }
        let (id, score) = self.top(request, 1).into_iter().next()?;
        // Require ≥1 non-generic token actually present in the doc.
        let doc = self.docs.iter().find(|d| d.id == id)?;
        let hit = meaningful
            .iter()
            .any(|t| doc.terms.iter().any(|(dt, _)| dt == *t));
        if hit && score > 0.0 {
            Some((id, score))
        } else {
            None
        }
    }
}

/// Whether a preset of this manifest `family` is a candidate when the operator
/// types words instead of a name.  Forms and the settings window are opened by
/// name only: with them in the pool, "recovery room" routed to
/// `room_status_board` (2026-11-05), and "settings" would pull `monitor
/// <words>` into the settings window.
pub fn routable_family(family: &str) -> bool {
    !matches!(family, "form" | "settings")
}

/// What a delegated (agent-origin) command may do with the medical verbs
/// (agent wiring 2026-11-06).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentAccess {
    /// Read-only.
    Advisory,
    /// Changes the display, the simulator or writes an audited record.
    Staged,
    /// Never for an agent, at any autonomy level: settings (units, display
    /// options, alarm limits) and the settings window are human-only, since a
    /// limit or unit changed by an AI is a clinical-safety action the
    /// sign-off does not cover.
    Never,
    /// Not a medical-verb form: the runtime's own table decides (fail closed).
    Unclassified,
}

/// Access table for `vitals`, `monitor` and `medical` (the console runs it
/// before any tier check; pure so it is host-tested).  `args` is everything
/// after the verb.
#[must_use]
pub fn agent_access(verb: &str, args: &str) -> AgentAccess {
    let verb = verb.to_ascii_lowercase();
    let args = args.trim().to_ascii_lowercase();
    let mut words = args.split_whitespace();
    let first = words.next().unwrap_or("");
    let second = words.next().unwrap_or("");
    match verb.as_str() {
        "vitals" => match first {
            "" | "status" | "show" => AgentAccess::Advisory,
            // Naming the connected sensor reads; connecting one is a person's act.
            "source" if second == "list" => AgentAccess::Advisory,
            "sim" | "event" | "export" => AgentAccess::Staged,
            _ => AgentAccess::Unclassified,
        },
        "monitor" => match first {
            "list" => AgentAccess::Advisory,
            "settings" | "medical_settings" => AgentAccess::Never,
            "" | "help" => AgentAccess::Advisory,
            // `monitor <preset|words> [demo] [changes]`, `last`, `save <name>`
            _ => AgentAccess::Staged,
        },
        "medical" => match (first, second) {
            ("" | "status", _) | ("config", "" | "show") => AgentAccess::Advisory,
            // `remote`: other people's records on a hospital's server.  The
            // agent reads them only in a clinician's session, whose turn has
            // no console command at all (`med_agent_svc`);
            // `send`: what goes into a patient's record is a clinician's
            // decision (2026-12-23);
            // `app`: an Admin approves apps, and the agent itself.
            // `ask`, `send prepare` (2026-12-24): the agent's own, with that
            // approval and with the values the operator typed (`med_ask_svc`).
            // The approval is the permission; the tier comes on top.
            ("ask", _) => AgentAccess::Staged,
            ("send", "prepare") => AgentAccess::Unclassified,
            ("config", "set" | "reset") | ("remote" | "send" | "app", _) => AgentAccess::Never,
            // Protocol status (2026-12-22): listener state and counts.  Every
            // other form (`hl7 census`, `ieee11073 measurements`, `fhir ping`)
            // shows received patient data or talks to a peer: not here.
            ("fhir" | "hl7" | "dicom" | "ieee11073" | "ieee", "" | "status") => {
                AgentAccess::Advisory
            }
            _ => AgentAccess::Unclassified,
        },
        // Switch states only; `enable|disable` stay with the runtime table and
        // the handler's own sign-in rule.
        "medstream" if matches!(first, "" | "status") => AgentAccess::Advisory,
        _ => AgentAccess::Unclassified,
    }
}
