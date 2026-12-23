//! Okapi BM25 router over tool manifests and skill packages. Standard
//! retrieval-augmented tool selection: the planner sees only the top-k
//! candidates and the grammar mask is derived from the same `RouteSet`
//! (spec docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §5).
use super::agent_manifest::{Inject, RouterConfig, SkillPackage, ToolManifest};
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

pub const SENTINEL: &str = "need_tool";

/// The `RouteSet` the console planner last showed the LLM, paired with a
/// monotonic generation counter. The grammar mask fed to `PlanCursor` MUST
/// be derived from the exact same `RouteSet` as the prompt text: a tool name
/// the prompt never printed must be structurally un-emittable, or the model
/// could "guess" a plausible-looking tool it was never shown and the CLI
/// would dispatch it anyway. Keyed by generation (not the route itself) so
/// `llm_engine`'s mask cache can tell "still this route" from "route
/// changed" without comparing `RouteSet` contents on every decode step.
static CURRENT: Mutex<Option<(RouteSet, u64)>> = Mutex::new(None);
static CURRENT_GEN: Mutex<u64> = Mutex::new(0);

/// Publishes `rs` as the route behind the plan prompt currently being built
/// and returns its generation tag. Called right before
/// `build_current_plan_prompt` hands the prompt to the caller, so the mask
/// (sampled later, inside `generate()`) can never observe a route the
/// prompt text doesn't match.
pub fn set_current(rs: RouteSet) -> u64 {
    let mut gen = CURRENT_GEN.lock();
    *gen = gen.wrapping_add(1);
    let g = *gen;
    drop(gen);
    *CURRENT.lock() = Some((rs, g));
    g
}

/// Clears the published route. Called on every exit path of the local plan
/// decode (success, error, early return) and after KV prewarm, so a stale
/// route from one plan turn can never leak its tool set into the mask of an
/// unrelated later call (e.g. a remote-inference turn that never calls
/// `set_current` at all).
pub fn clear_current() {
    let mut gen = CURRENT_GEN.lock();
    *gen = gen.wrapping_add(1);
    drop(gen);
    *CURRENT.lock() = None;
    PLAN_MIN_STEPS.store(0, core::sync::atomic::Ordering::Release);
    PLAN_MAX_STEPS.store(0, core::sync::atomic::Ordering::Release);
    PLAN_STEP_PINS.lock().clear();
}

/// Tool-name pins for the plan being decoded (2026-12-18): entry `i` is the
/// tool step `i` must name, or `None` where the author chooses.  Published
/// beside the route and consumed by the decode loop's `"cmd"` head filter
/// (`plan_grammar::prefix_admits` against the one pinned name).  Cleared by
/// [`clear_current`], so pins never outlive their plan turn.
///
/// Why: board plan bench 2026-12-18, 0.5B author.  The prompt's numbered
/// action list named the right tool for every action of items 2, 3, 6 and
/// 10, and the model still wrote `agent_status` twice, one skill four
/// times, or another tool.  An instruction the small model does not follow
/// is made structural, the same step as the token mask and `PlanShape`.
static PLAN_STEP_PINS: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());

pub fn set_plan_step_pins(pins: Vec<Option<String>>) {
    *PLAN_STEP_PINS.lock() = pins;
}

/// The pinned tool name for step `index` (0-based), if any.
pub fn plan_step_pin(index: usize) -> Option<String> {
    PLAN_STEP_PINS.lock().get(index).cloned().flatten()
}

/// Fewest steps the plan being decoded may close with (2026-11-19): the
/// number of request clauses that name a tool, published beside the route
/// and consumed by the plan grammar (`plan_grammar::PlanShape`).  0 = no
/// floor.  Board plan bench that day: both local authors' unaided misses
/// were plans with fewer steps than the request had actions.  Cleared by
/// [`clear_current`], so it never outlives its plan turn.
static PLAN_MIN_STEPS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

pub fn set_plan_min_steps(n: usize) {
    PLAN_MIN_STEPS.store(
        n.min(usize::from(u8::MAX)) as u8,
        core::sync::atomic::Ordering::Release,
    );
}

pub fn plan_min_steps() -> usize {
    usize::from(PLAN_MIN_STEPS.load(core::sync::atomic::Ordering::Acquire))
}

/// Most steps the plan being decoded may hold (2026-12-17, step mode: the
/// loop asks for one step per turn), consumed by the plan grammar's
/// `PlanShape::max_steps`.  0 = no cap.  Cleared by [`clear_current`] like
/// [`PLAN_MIN_STEPS`], so it never outlives its plan turn.
static PLAN_MAX_STEPS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

pub fn set_plan_max_steps(n: usize) {
    PLAN_MAX_STEPS.store(
        n.min(usize::from(u8::MAX)) as u8,
        core::sync::atomic::Ordering::Release,
    );
}

pub fn plan_max_steps() -> usize {
    usize::from(PLAN_MAX_STEPS.load(core::sync::atomic::Ordering::Acquire))
}

/// Monotonic tag that changes on every `set_current`/`clear_current` call;
/// used alongside `agent_registry::generation()` as the mask-cache key.
pub fn current_generation() -> u64 {
    *CURRENT_GEN.lock()
}

/// Exactly: routed tool names, routed skill names, the literal `"skill"`
/// token (only when `rs.skills` is non-empty — otherwise the grammar would
/// offer a `skill` command with nothing valid to route to), and the
/// `SENTINEL` escape hatch. Order is not contractual; callers sort/dedup as
/// needed (the `PlanCursor` prefix-match doesn't care about order).
pub fn mask_names(rs: &RouteSet, tools: &[ToolManifest], skills: &[SkillPackage]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for &i in &rs.tools {
        if let Some(t) = tools.get(i as usize) {
            out.push(t.name.clone());
        }
    }
    for &i in &rs.skills {
        if let Some(s) = skills.get(i as usize) {
            out.push(s.name.clone());
        }
    }
    if !rs.skills.is_empty() {
        out.push(String::from("skill"));
    }
    out.push(String::from(SENTINEL));
    out
}

/// `mask_names` for whatever route is currently published, read against the
/// live registry. Empty when no route is set (e.g. remote-inference paths
/// that never call `set_current`) or the registry isn't loaded — callers
/// fall back to the full plan-step tool set in that case.
pub fn current_mask_names() -> Vec<String> {
    // Clone the route out of the lock immediately: never hold a spin lock
    // across the `agent_registry::with` call below (a lock-ordering rule
    // that also protects against ever calling back into this module from
    // inside a critical section).
    let current = CURRENT.lock().clone();
    let Some((rs, _)) = current else {
        return Vec::new();
    };
    super::agent_registry::with(|reg| mask_names(&rs, &reg.tools, &reg.skills)).unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CandidateId {
    Tool(u16),
    Skill(u16),
}

#[derive(Clone, Debug, Default)]
pub struct RouteSet {
    pub tools: Vec<u16>,
    pub skills: Vec<u16>,
    pub widened: bool,
    pub scores: Vec<(CandidateId, u16)>,
}

impl RouteSet {
    /// True when this route was widened off an all-ZERO tool score board:
    /// no tool matched the request at all, so `tools[0]`/`tools[1]` are
    /// merely the registry's first entries in stable (alphabetical) order.
    /// The worked example cites exactly those two (`plan_template`
    /// `{{tool_1}}`/`{{tool_2}}`) and the greedy planner copies the example
    /// wholesale — board 2026-10-25: "check cpu" planned `agent_journal` +
    /// `agent_status` while `htop_snapshot` sat listed further down, every
    /// score 0. Callers suppress the example on this signal. A weak hit
    /// below `score_floor` (score > 0) does NOT count: it still ranks
    /// first, and the example citing it reinforces the right tool.
    pub fn zero_hit_widen(&self) -> bool {
        self.widened
            && !self
                .scores
                .iter()
                .any(|(id, s)| matches!(id, CandidateId::Tool(_)) && *s > 0)
    }
}

struct Doc {
    id: CandidateId,
    terms: Vec<(String, u16)>,
    len: u16,
}

pub struct Index {
    docs: Vec<Doc>,
    avg_len: f32,
    cfg: RouterConfig,
    always: Vec<u16>,
}

/// Trailing-suffix stemmer: `ing` stripped only past len 5 (so "king"
/// stays whole), else trailing `s` past len 3 (so "gas"/"status" don't
/// lose their final letter via a plural guess).
fn stem(t: &str) -> &str {
    if t.len() > 5 && t.ends_with("ing") {
        &t[..t.len() - 3]
    } else if t.len() > 3 && t.ends_with('s') && !t.ends_with("ss") {
        &t[..t.len() - 1]
    } else {
        t
    }
}

/// Word-character classifier for the agent layer (2026-10-27 multilingual
/// agent layer): `char::is_alphanumeric` — core's built-in Unicode tables,
/// no_std-safe, no dependency. Identical to `is_ascii_alphanumeric` on ASCII
/// input (ASCII alphabetic = A-Za-z, ASCII numeric = 0-9), so every
/// pure-ASCII route/index built before this change is reproduced exactly.
/// `plan_template::request_words` carries the same classifier (it cannot
/// import this one: the host test crate mounts `plan_template.rs` standalone
/// at crate root, where any sibling/`crate::kernel::*` import would not
/// resolve — keep the two copies textually in sync).
pub fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric()
}

/// Lowercasing Unicode-aware tokenizer (was ASCII-only until 2026-10-27:
/// `is_ascii_alphanumeric` + `to_ascii_lowercase` produced ZERO tokens for a
/// Chinese request, so BM25 scored an all-zero board and every CJK request
/// fell into the widened route with `zero_hit_widen` dropping the worked
/// example — routing was English-only while the LLM/tokenizer side has been
/// UTF-8-capable all along): splits on any non-word char ([`is_word_char`]),
/// lowercases via `char::to_lowercase` (an ITERATOR — multi-char expansions
/// such as 'İ' → "i\u{307}" are appended in full, not truncated to the
/// first char), drops tokens under 2 BYTES (the pre-existing floor, now also
/// the reason a single CJK ideograph — 3 UTF-8 bytes — survives: CJK text
/// has no spaces, so one unspaced clause arrives as one token and must not
/// be swallowed by the floor), then drops a token if EITHER its raw lowercase
/// form OR its stem is a configured stopword (ruling: the brief's own
/// test drops "Checking" via the stem "check" while only "check" is
/// listed, so the stopword check must run on both forms, not just the
/// pre-stem token). The 2-byte floor is kept rather than raised: this
/// codebase routes on many 2-letter terms (`fw`, `kg`, `ip`, `gl`, `os`,
/// `ai`, `tf`), so function words that would otherwise create spurious
/// BM25 hits (`is`, `up`, `my`, `to`, `of`, `in`, `it`, `on`, …) belong in
/// the caller's `RouterConfig::stopwords`, not in a tokenizer-wide length
/// cutoff that would also silently swallow real 2-letter tool names.
/// Pure-ASCII input is byte-identical to the ASCII-only implementation
/// (`char::to_lowercase` yields exactly the `to_ascii_lowercase` char for
/// ASCII; the stemmer's `ing`/trailing-`s` suffixes only match ASCII tails).
pub fn tokenize(text: &str, stopwords: &[String], out: &mut Vec<String>) {
    let mut cur = String::new();
    let mut flush = |cur: &mut String, out: &mut Vec<String>| {
        if cur.len() >= 2 {
            let stemmed = stem(cur);
            if !stopwords.iter().any(|s| s == cur) && !stopwords.iter().any(|s| s == stemmed) {
                out.push(String::from(stemmed));
            }
        }
        cur.clear();
    };
    for c in text.chars() {
        if is_word_char(c) {
            cur.extend(c.to_lowercase());
        } else {
            flush(&mut cur, out);
        }
    }
    flush(&mut cur, out);
}

fn doc_terms(parts: &[&str], stop: &[String]) -> (Vec<(String, u16)>, u16) {
    let mut toks = Vec::new();
    for p in parts {
        tokenize(p, stop, &mut toks);
    }
    let len = toks.len() as u16;
    let mut terms: Vec<(String, u16)> = Vec::new();
    for t in toks {
        match terms.iter_mut().find(|(k, _)| *k == t) {
            Some((_, c)) => *c += 1,
            None => terms.push((t, 1)),
        }
    }
    (terms, len)
}

pub fn build_index(tools: &[ToolManifest], skills: &[SkillPackage], cfg: &RouterConfig) -> Index {
    let mut docs = Vec::new();
    let mut always = Vec::new();
    for (i, t) in tools.iter().enumerate() {
        if !t.plan_step {
            continue;
        }
        // `tokenize` already splits on any non-word char (`is_word_char`,
        // 2026-10-27 Unicode-aware), so
        // passing `t.name` (e.g. "net_status") contributes its `_`/`-`
        // separated pieces — "net" and "status" — as independent terms;
        // there is no separate unsplit-name token to index.
        let mut parts: Vec<&str> = alloc::vec![t.name.as_str(), t.description.as_str()];
        parts.extend(t.examples.iter().map(String::as_str));
        parts.extend(t.tags.iter().map(String::as_str));
        parts.extend(t.aliases.iter().map(String::as_str));
        let (terms, len) = doc_terms(&parts, &cfg.stopwords);
        docs.push(Doc {
            id: CandidateId::Tool(i as u16),
            terms,
            len,
        });
    }
    for (i, s) in skills.iter().enumerate() {
        match s.inject {
            Inject::Never => {}
            Inject::Always => {
                if always.len() < cfg.max_always_skills {
                    always.push(i as u16);
                }
            }
            Inject::OnMatch => {
                let mut parts: Vec<&str> = alloc::vec![s.name.as_str(), s.description.as_str()];
                parts.extend(s.examples.iter().map(String::as_str));
                parts.extend(s.tags.iter().map(String::as_str));
                let (terms, len) = doc_terms(&parts, &cfg.stopwords);
                docs.push(Doc {
                    id: CandidateId::Skill(i as u16),
                    terms,
                    len,
                });
            }
        }
    }
    let total: u32 = docs.iter().map(|d| u32::from(d.len)).sum();
    let avg_len = if docs.is_empty() {
        1.0
    } else {
        total as f32 / docs.len() as f32
    };
    Index {
        docs,
        avg_len,
        cfg: cfg.clone(),
        always,
    }
}

impl Index {
    fn df(&self, term: &str) -> usize {
        self.docs
            .iter()
            .filter(|d| d.terms.iter().any(|(t, _)| t == term))
            .count()
    }

    /// Okapi BM25 score for every indexed candidate against `request`,
    /// descending by score. `idf` uses the standard "+1" smoothed natural
    /// log form (`ln((N - df + 0.5)/(df + 0.5) + 1)`), which stays
    /// non-negative for every df in `[0, N]` — so no negative-idf terms
    /// can drag a doc's score below zero for having an overly common word.
    pub fn score(&self, request: &str) -> Vec<(CandidateId, f32)> {
        let mut q = Vec::new();
        tokenize(request, &self.cfg.stopwords, &mut q);
        // `Vec::dedup` only removes ADJACENT duplicates; query term order
        // is irrelevant to BM25 (each term's contribution is independent
        // and order-free), so sort first to bring every duplicate
        // together before deduping — otherwise "firewall please check
        // firewall" would double-count "firewall" relative to a
        // single-term "firewall" query.
        q.sort_unstable();
        q.dedup();
        let n = self.docs.len() as f32;
        // `df(term)` (and therefore `idf`) does not depend on the
        // candidate doc, so compute it once per query term up front
        // rather than inside the per-doc loop — O(terms·docs) instead of
        // O(terms·docs²).
        let q_idf: Vec<(&String, f32)> = q
            .iter()
            .map(|t| {
                let df = self.df(t) as f32;
                (t, libm::logf((n - df + 0.5) / (df + 0.5) + 1.0))
            })
            .collect();
        let mut out: Vec<(CandidateId, f32)> = Vec::with_capacity(self.docs.len());
        for d in &self.docs {
            let mut s = 0.0f32;
            for (term, idf) in &q_idf {
                let Some((_, tf)) = d.terms.iter().find(|(t, _)| t == *term) else {
                    continue;
                };
                let tf = f32::from(*tf);
                let norm = self.cfg.bm25_k1
                    * (1.0 - self.cfg.bm25_b + self.cfg.bm25_b * f32::from(d.len) / self.avg_len);
                s += idf * (tf * (self.cfg.bm25_k1 + 1.0)) / (tf + norm);
            }
            out.push((d.id, s));
        }
        // Every score here is a finite sum of finite libm::logf results
        // (its argument is always > 1, so it never returns NaN/-inf) times
        // finite tf/norm terms, so partial_cmp on f32 scores never hits
        // the None (NaN) arm; the fallback is defensive, not reachable.
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(core::cmp::Ordering::Equal));
        out
    }

    /// Best TOOL per request clause (2026-10-16). A multi-action request
    /// ("X then Y", "A and B") is ranked clause by clause; each clause
    /// contributes its top-scoring tool when it clears `score_floor`.
    /// Standard query decomposition: it lets the caller see which asked
    /// actions a small planner's plan never covered. Registry tool indices,
    /// in clause order, deduplicated.
    pub fn clause_tools(&self, request: &str) -> Vec<u16> {
        let mut out: Vec<u16> = Vec::new();
        for (i, _) in self.clause_tools_text(request) {
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out
    }

    /// [`Self::clause_tools`] with the clause each tool was chosen for --
    /// 2026-11-19, so a tool whose manifest sets `clause_arg` can be
    /// completed with the operator's own words as its argument.  A tool two
    /// clauses pick is listed twice (2026-12-22): "show the heart rate and
    /// show the blood pressure" are two readings, not one.
    pub fn clause_tools_text<'a>(&self, request: &'a str) -> Vec<(u16, &'a str)> {
        let mut out: Vec<(u16, &'a str)> = Vec::new();
        for clause in split_clauses(request) {
            // Only a clause whose overall top candidate IS a tool counts: a
            // skill on top ("summarize ...") means no plain tool fits, and
            // a lower-ranked tool would be noise.
            let best = match self.score(clause).first() {
                Some(&(CandidateId::Tool(i), s)) if s >= self.cfg.score_floor => Some(i),
                _ => None,
            };
            if let Some(i) = best {
                if !out.contains(&(i, clause)) {
                    out.push((i, clause));
                }
            }
        }
        out
    }

    /// Router-first plan (2026-11-19): the tools to run for `request`, in
    /// the order asked, when EVERY clause is settled without a model --
    /// either its top candidate is a tool that clears `score_floor`, or it
    /// opens with one of `report_terms` and so asks for a report of what
    /// the other steps found (a summary is generated after a plan runs).
    /// `None` as soon as one clause is neither (a skill ranks first, or
    /// nothing clears the floor), or when no clause names a tool: those
    /// requests go to the planner model as before.
    ///
    /// Why this is not a new trust decision: clause completion already
    /// appends exactly these per-clause tools to every model-written plan.
    /// Board and Mac plan bench that day: the local models' unaided misses
    /// were dropped or reordered actions the clause ranking had right.
    /// Each clause keeps the tool it chose; the caller drops repeats.
    /// How well the top candidate for `clause` is supported: `(candidate,
    /// score, clause terms found in its indexed text, clause terms)`.
    /// `None` for a clause with no terms or no candidates.
    pub fn clause_support(&self, clause: &str) -> Option<(CandidateId, f32, usize, usize)> {
        let mut q = Vec::new();
        tokenize(clause, &self.cfg.stopwords, &mut q);
        q.sort_unstable();
        q.dedup();
        let &(id, score) = self.score(clause).first()?;
        let doc = self.docs.iter().find(|d| d.id == id)?;
        let found = q
            .iter()
            .filter(|t| doc.terms.iter().any(|(d, _)| d == *t))
            .count();
        (!q.is_empty()).then_some((id, score, found, q.len()))
    }

    ///
    /// `direct_plan` returns each tool with that support, so the caller can
    /// demand a full match: a top score alone is not evidence ("why is the
    /// sky blue" ranks a tool first on one shared word out of three).
    ///
    /// Skills (2026-11-20, operator: complex plans are what skills are
    /// for): a skill is a candidate here like a tool.  When the WHOLE
    /// request ranks a skill first and every request term is in that
    /// skill's text, the skill is the plan; otherwise a clause whose top
    /// candidate is a skill contributes that skill.  The caller applies
    /// the full-match rule and decides whether the skill can run unasked.
    pub fn direct_plan<'a>(
        &self,
        request: &'a str,
    ) -> Option<Vec<(CandidateId, &'a str, usize, usize)>> {
        // Whole-request skill: only for a request with several clauses.  A
        // single clause is judged below like any other, so a one-word
        // check keeps its plain tool and a report clause stays a report.
        if split_clauses(request).len() >= 2 {
            if let Some((id @ CandidateId::Skill(_), s, found, total)) =
                self.clause_support(request)
            {
                if s >= self.cfg.score_floor && found == total {
                    return Some(alloc::vec![(id, request, found, total)]);
                }
            }
        }
        let mut out: Vec<(CandidateId, &'a str, usize, usize)> = Vec::new();
        for clause in split_clauses(request) {
            let first = clause
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if self.cfg.report_terms.iter().any(|t| *t == first) {
                continue;
            }
            match self.clause_support(clause) {
                Some((id, s, found, total)) if s >= self.cfg.score_floor => {
                    // The caller drops repeated COMMANDS; a tool with an
                    // argument may answer two clauses (2026-12-22).
                    if !out.iter().any(|&(t, c, ..)| t == id && c == clause) {
                        out.push((id, clause, found, total));
                    }
                }
                _ => return None,
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// The one tool a single-clause request names completely, if there is
    /// one (2026-11-02): every query term occurs in that tool's manifest,
    /// and no other candidate, tool or skill, shares even one term. Board
    /// 2026-11-02, "check cpu": `check` is a stopword, `cpu` matched only
    /// `htop_snapshot`, one hit fell short of `min_hits`, and the route
    /// widened to the whole catalog; the planner then added the journal,
    /// the llm-health skill and storage to a CPU check. When the request
    /// leaves nothing to choose, the caller runs the tool without asking a
    /// model. Anything else (an unmatched word such as "temperature", a
    /// second clause, a term shared by two tools) returns `None` and goes
    /// to the planner as before.
    pub fn sole_full_match(&self, request: &str) -> Option<u16> {
        if split_clauses(request).len() != 1 {
            return None;
        }
        let mut q = Vec::new();
        tokenize(request, &self.cfg.stopwords, &mut q);
        q.sort_unstable();
        q.dedup();
        if q.is_empty() {
            return None;
        }
        let has = |d: &Doc, term: &String| d.terms.iter().any(|(t, _)| t == term);
        let mut touching = self.docs.iter().filter(|d| q.iter().any(|t| has(d, t)));
        let doc = touching.next()?;
        if touching.next().is_some() || !q.iter().all(|t| has(doc, t)) {
            return None;
        }
        let CandidateId::Tool(i) = doc.id else {
            return None;
        };
        let score = self
            .score(request)
            .into_iter()
            .find(|(id, _)| *id == doc.id)
            .map_or(0.0, |(_, s)| s);
        (score >= self.cfg.score_floor).then_some(i)
    }

    /// Top-`k` candidates at or above `score_floor`; if that falls short
    /// of `min_hits`, widen to the full indexed catalog (`widened = true`)
    /// rather than returning a too-small candidate set the planner could
    /// starve on. Always-inject skills are appended to every result,
    /// deduplicated, regardless of widening.
    pub fn route(&self, request: &str, k: usize) -> RouteSet {
        let scored = self.score(request);
        let hits: Vec<&(CandidateId, f32)> = scored
            .iter()
            .filter(|(_, s)| *s >= self.cfg.score_floor)
            .take(k)
            .collect();
        let mut rs = RouteSet {
            scores: scored
                .iter()
                .map(|(id, s)| (*id, (s * 100.0) as u16))
                .collect(),
            ..RouteSet::default()
        };
        let chosen: Vec<CandidateId> = if hits.len() < self.cfg.min_hits {
            rs.widened = true;
            // Widened = the whole catalog, but in SCORE order (best first,
            // zero-score last; `score` sorts stably, so ties keep registry
            // order), never raw registry order: the worked example cites
            // `{{tool_1}}`/`{{tool_2}}`, and in alphabetical order those were
            // always `agent_journal`/`agent_status` whatever the request —
            // the copied-fixed-example failure of 2026-10-05 again. A request
            // with one weak hit still puts that hit first. On a fully
            // zero-score board even that ordering is meaningless, so
            // `RouteSet::zero_hit_widen` tells the assembler to drop the
            // worked example entirely (2026-10-25).
            scored.iter().map(|(id, _)| *id).collect()
        } else {
            hits.iter().map(|(id, _)| *id).collect()
        };
        for id in chosen {
            match id {
                CandidateId::Tool(i) => rs.tools.push(i),
                CandidateId::Skill(i) => rs.skills.push(i),
            }
        }
        for &a in &self.always {
            if !rs.skills.contains(&a) {
                rs.skills.push(a);
            }
        }
        rs
    }
}

impl Index {
    /// The request's clauses that name an action: [`split_clauses`] minus
    /// the ones that open with a `report_terms` word ("summarize what you
    /// find").  The whole request when nothing is left.
    ///
    /// Each clause carries the tool [`Self::clause_tools_text`] would pick
    /// for it (top candidate is a tool and clears `score_floor`), or `None`.
    /// Clause completion appends exactly those tools to a plan that omits
    /// them, so naming them to the author is the same trust decision made
    /// one step earlier.
    /// Which steps of a model-written plan are decided before the model
    /// runs (2026-12-18): entry `i` belongs to action clause `i` of
    /// [`Self::action_clauses`] and is `Some(tool)` when that clause is
    /// SETTLED by the router-first rule of `agent_registry::
    /// direct_plan_parts` -- the top candidate is a tool, and an
    /// argument-free tool holds every clause term, an argument tool at
    /// least `min_hits` of them.  `takes_required_arg(tool)` tells the two
    /// apart.  A top score alone is not confidence ("delete all logs"
    /// ranks `agent_workflow_log` first with 1 of 3 terms), so such a
    /// clause stays `None` and the author chooses.  A tool already pinned
    /// by an earlier clause is not pinned twice.
    pub fn settled_actions(
        &self,
        request: &str,
        takes_required_arg: &dyn Fn(u16) -> bool,
    ) -> Vec<Option<u16>> {
        let mut out: Vec<Option<u16>> = Vec::new();
        for (clause, tool) in self.action_clauses(request) {
            let pin = tool.filter(|&t| {
                if out.contains(&Some(t)) {
                    return false;
                }
                match self.clause_support(clause) {
                    Some((CandidateId::Tool(top), _, found, total)) if top == t => {
                        if takes_required_arg(t) {
                            found >= self.cfg.min_hits
                        } else {
                            found == total
                        }
                    }
                    _ => false,
                }
            });
            out.push(pin);
        }
        out
    }

    pub fn action_clauses<'a>(&self, request: &'a str) -> Vec<(&'a str, Option<u16>)> {
        let out: Vec<(&str, Option<u16>)> = split_clauses(request)
            .into_iter()
            .filter(|clause| {
                let first = clause
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                !self.cfg.report_terms.iter().any(|t| *t == first)
            })
            .map(|clause| {
                let tool = match self.score(clause).first() {
                    Some(&(CandidateId::Tool(i), s)) if s >= self.cfg.score_floor => Some(i),
                    _ => None,
                };
                (clause, tool)
            })
            .collect();
        if out.is_empty() {
            alloc::vec![(request.trim(), None)]
        } else {
            out
        }
    }
}

/// `clause` without the words that only say "on this device, right now".
pub fn without_here_and_now(clause: &str) -> alloc::string::String {
    const TAILS: &[&str] = &[
        "on this device",
        "on the device",
        "of this device",
        "on this board",
        "on this system",
        "right now",
        "at the moment",
        "currently",
        "now",
    ];
    let mut text = clause.trim().trim_end_matches(['?', '.', '!']).trim_end();
    while let Some(cut) = TAILS.iter().find_map(|t| {
        let at = text.len().checked_sub(t.len())?;
        (text.get(at..)?.eq_ignore_ascii_case(t) && text.get(..at)?.ends_with(' '))
            .then(|| text[..at].trim_end())
    }) {
        text = cut;
    }
    alloc::string::String::from(text)
}

/// Split a request into action clauses at ` then `, ` and `, commas and
/// semicolons. Empty pieces are dropped.
pub fn split_clauses(request: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let b = request.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        let cut = if b[i] == b',' || b[i] == b';' {
            Some(1)
        } else if b[i] == b' ' {
            let rest = &request[i..];
            if rest.starts_with(" then ") {
                Some(6)
            } else if rest.starts_with(" and ") {
                Some(5)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(n) = cut {
            let piece = request[start..i].trim();
            if !piece.is_empty() {
                out.push(piece);
            }
            i += n;
            start = i;
        } else {
            i += 1;
        }
    }
    let piece = request[start..].trim();
    if !piece.is_empty() {
        out.push(piece);
    }
    out
}
