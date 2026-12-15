//! Mustache-subset renderer for planner prompt templates: `{{identifier}}`
//! only — no sections or logic, so templates stay data and the kernel owns
//! all control flow. Validation happens at `llm prompt set` time (never at
//! plan time) so a typo cannot break planning on a live board.
//!
//! Critical invariant: a template that passes `validate()` can never fail
//! `render()` with the documented vars. The shared `scan()` function enforces
//! consistent placeholder syntax across both paths — and [`assemble`], the
//! one planner-prompt builder (spec 2026-10-11 §6), renders only through
//! [`render`], so a validated template set can never fail at plan time.
//!
//! The planner TEXT lives in `.agents/nexusai/prompts/planner/*.md` (seeded
//! to the `prompts.rs` store as `planner.*`). Markdown cannot carry comments
//! that stay out of the prompt, so the board evidence behind that text is
//! kept here, next to the code that assembles it (it was inline in the
//! deleted `agent_plan::build_plan_prompt*` literals until 2026-10-11):
//!
//! - No angle-bracket specimens anywhere (2026-08-24: the 1.5B emitted
//!   `"expect":"<substring>"` verbatim). A prompt that demonstrates the
//!   syntax it forbids is a contradiction a small author resolves the wrong
//!   way; the host test `planslot_prompt_contains_no_angle_bracket_placeholders`
//!   guards the seeded text.
//! - Schema rules each trace to a board failure: `needs` naming the step
//!   itself (bench 2026-08-28), an invented `cmd_options` key left
//!   unterminated, `"id":"first_"` ordinals. Generic ids are described, never
//!   spelled out — naming a token to forbid it also primes it.
//! - One rule per fact: three overlapping "spell the tool name exactly" rules
//!   were merged into one; for a 1.5B author repetition dilutes rather than
//!   reinforces, and every duplicate costs prefill on every turn.
//! - "At most 6 steps ... fewer is better" (2026-08-27): the 1.5B over-plans
//!   when the cap reads as a mere bound; `truncate_plan_to_max_steps` is the
//!   deterministic backstop.
//! - `(+arg)` marks an arg-taking tool (2026-09-22, was ` [arg]`: a bracketed
//!   token read as a JSON KEY and the author emitted a forbidden `"args"`).
//!   The rules text defines the mark; the example shows the argument only on
//!   arg-taking tools (`{{tool_N_cmd}}`, see [`assemble`]) — an arg-taking
//!   tool shown BARE taught the exact tools-denied failure of 2026-08-28
//!   (`rag_query` with no terms), and an argument on a no-arg tool is
//!   rejected by the step renderer just the same.
//! - The worked example is fenced `EXAMPLE (FORMAT REFERENCE ONLY ...)` ...
//!   `END OF EXAMPLE` and followed by a MUST-NOT-copy instruction
//!   (2026-10-05): the greedy planner copied a fixed example verbatim for ANY
//!   request (bench verdict `missing-tools`). Deleting the example is worse:
//!   with no JSON specimen the board imitated the nearest structural thing
//!   left — the catalog lines — and emitted no JSON at all. The model will
//!   copy SOMETHING, so the example is built from THIS request's top-ranked
//!   tools, making copying the safe path rather than the trap.
//!   Clause-anchored slots (each slot = a request clause's own top tool and
//!   words) were built and measured 2026-11-24 and REVERTED: Mac bench 6/10
//!   vs the 7/10 baseline — the model still ignored or over-read the
//!   specimen (a 2-step example cannot cover a 3-clause request, and the
//!   clause-ordered copy drops the request's payload clause when the two
//!   slots go to the status checks). The example is an anchor, not the
//!   binding constraint; the measured author level stays with the model.
//! - The operator-rules overlay file `/etc/agentic/plan-prompt-extra.txt`
//!   (2026-08-28) is gone: `llm prompt set planner.rules` edits the rules
//!   themselves, validated at set time, with no kernel rebuild.
//! - Routed subset vs full catalog: 12 relevant tools beat 32 marginal ones
//!   for a 1.5B author (board 2026-08-23; a keyword filter at 8 crowded out
//!   the scan/triage workflows), but a per-request tool list put request
//!   bytes in the prompt head and defeated the KV prewarm, so 2026-09-27
//!   shipped the FULL catalog for byte-stability (`agent plan-catalog`,
//!   deleted 2026-10-11). Routing below a stable `Tools:` head gets both;
//!   `router.json`'s `k` is the knob, adjudicated by `agent plan bench`.
//! - The trailing "The ONLY valid cmd tool names are: ..." allowlist
//!   (repeat the bare names closest to generation; the 1.5B mashed
//!   half-remembered names — `rag_qlist`, `fw_terminate`) is not part of
//!   the spec §6 layout: the routed list itself is short, the request now
//!   follows the tools and example directly, and the plan grammar mask
//!   constrains tool-name positions to registered plan-step names at decode
//!   time (spec §7 narrows the mask to the routed set).
//!
//! KV-prefix placement (2026-09-22, re-anchored 2026-10-11): the engine's
//! prompt-prefix reuse (`kv_cached_tokens` longest-common-prefix) and the
//! snapshot cache (`kv_snapshot`) only pay off when the prompt HEAD is
//! byte-identical on every turn. Per-request content placed early
//! invalidates the cache for everything after it — the same anti-pattern as
//! prepending volatile AI-memory facts to a chat instruction. With routing
//! the tool list, the skills and the request-derived example all vary per
//! request, so the layout must put every one of them below the literal
//! `Tools:` line; [`validate`] enforces that ordering and
//! [`stable_prefix_bytes`] anchors the cacheable head on that line.
use alloc::string::String;
use alloc::vec::Vec;

pub const KEYS: &[&str] = &[
    "planner.system",
    "planner.schema",
    "planner.rules",
    "planner.example",
    "planner.layout",
];
pub const LAYOUT_PLACEHOLDERS: &[&str] = &[
    "system", "schema", "rules", "example", "tools", "skills", "world", "request", "actions",
];

/// `{{world}}` (2026-12-02, agent world model Task 10) is the whole World
/// section, header included (`world_state::prompt_block`), and renders
/// EMPTY when no listed tool declares a precondition: the section costs the
/// widened worst-case prompt nothing (the `planslot` headroom test).
/// `tool_N` = the N-th ranked tool's NAME (ids such as `run_{{tool_1}}`);
/// `tool_N_cmd` = that tool's example `cmd`: the name, plus
/// `{{request_words}}` only when the tool takes an argument.
pub const EXAMPLE_PLACEHOLDERS: &[&str] = &[
    "tool_1",
    "tool_2",
    "tool_1_cmd",
    "tool_2_cmd",
    "request_words",
];

/// The literal `Tools:` line every layout carries above `{{tools}}`. Its
/// line start is the stable-prefix boundary (see [`stable_prefix_bytes`]).
pub const TOOLS_MARKER: &str = "\nTools:\n";
/// The literal `Request:` line above `{{request}}`, with the blank line the
/// seeded layout puts before it — the pre-router boundary marker, kept as
/// the fallback anchor for a prompt with no `Tools:` line.
pub const REQUEST_MARKER: &str = "\n\nRequest:\n";
/// What [`validate`] requires of the layout for the `Request:` line (a line
/// of its own; the blank line above it is layout style, not a rule).
const REQUEST_LINE: &str = "\nRequest:\n";

/// Layout placeholders whose rendered text depends on the request: they
/// must all sit below the `Tools:` line or the "stable" head would carry
/// per-request bytes (see the module doc, KV-prefix placement).
const PER_REQUEST_PLACEHOLDERS: &[&str] = &["tools", "skills", "example", "request", "actions"];

/// `{{request_words}}`: at most this many request words, and at most this
/// many bytes in total — the example argument must pass the step
/// renderer's 128-byte argument cap with room to spare (the pre-template
/// derivation used the same 48-byte cap).
const REQUEST_WORDS_MAX: usize = 4;
const REQUEST_WORDS_MAX_BYTES: usize = 48;
/// `{{request_words}}` when the request has no usable word (empty, or
/// punctuation only): the pre-template derivation's generic default
/// (2026-08-28), so an arg-taking tool is never shown BARE in the example —
/// the specimen the board copied into tools-denied failures.
const REQUEST_WORDS_FALLBACK: &str = "status";
/// `{{skills}}` when no skill line is listed (none routed or pinned, or all
/// dropped for budget): an explicit empty list, never a bare `Skills:`
/// heading the model could read as an unfinished section to fill in.
const SKILLS_NONE: &str = "(none)";

/// Synthetic catalog-line length for [`probe_fits`]: above the longest
/// seeded tool/skill line (~110 B), so the probe errs toward rejecting.
const PROBE_LINE_BYTES: usize = 120;
/// Skill lines the probe reserves room for — the seeded library's size.
const PROBE_SKILLS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    UnknownPlaceholder(String),
    MissingRequired(&'static str),
    /// `placeholder` appears above the `anchor` line it must follow.
    Misplaced {
        placeholder: &'static str,
        anchor: &'static str,
    },
    OverBudget {
        bytes: usize,
        max: usize,
    },
    BadKey,
}

impl TemplateError {
    /// Operator-facing reason (`llm prompt: rejected <name>: <reason>`);
    /// static so the store and the audit journal can carry it without
    /// allocating.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::UnknownPlaceholder(_) => "unknown placeholder",
            Self::MissingRequired("request") => "layout must contain {{request}}",
            Self::MissingRequired("tools") => "layout must contain {{tools}}",
            Self::MissingRequired("Tools:") => "layout must contain Tools:",
            Self::MissingRequired("Request:") => "layout must contain Request:",
            Self::MissingRequired(_) => "template is missing a required part",
            Self::Misplaced {
                anchor: "Request:", ..
            } => "layout must put {{request}} below Request:",
            Self::Misplaced {
                placeholder: "tools",
                ..
            } => "layout must put {{tools}} below Tools:",
            Self::Misplaced {
                placeholder: "skills",
                ..
            } => "layout must put {{skills}} below Tools:",
            Self::Misplaced {
                placeholder: "example",
                ..
            } => "layout must put {{example}} below Tools:",
            Self::Misplaced { .. } => "layout must put {{request}} below Tools:",
            Self::OverBudget { .. } => "template over budget",
            Self::BadKey => "unknown planner prompt",
        }
    }
}

pub fn est_tokens(bytes: usize) -> usize {
    bytes / 4
}

/// Scans template for well-formed placeholders: `{{identifier}}` where
/// identifier is [A-Za-z0-9_]+. Returns (`start_byte`, `end_byte_after_braces`,
/// `identifier_text`) for each occurrence, or an error for malformed syntax:
/// - Unterminated `{{` → UnknownPlaceholder(remainder, trimmed, capped to 32 chars)
/// - Empty/whitespace-only `{{ }}` → `UnknownPlaceholder`("")
/// - Invalid identifier (contains char outside [A-Za-z0-9_]) → `UnknownPlaceholder(inner_text)`
fn scan(template: &str) -> Result<Vec<(usize, usize, &str)>, TemplateError> {
    let mut out = Vec::new();
    let mut rest = template;
    let mut offset = 0;

    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let name = after[..end].trim();
            // Reject empty/whitespace-only placeholders
            if name.is_empty() {
                return Err(TemplateError::UnknownPlaceholder(String::new()));
            }
            // Reject identifiers with invalid characters
            if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(TemplateError::UnknownPlaceholder(String::from(name)));
            }
            out.push((offset + start, offset + start + 2 + end + 2, name));
            offset += start + 2 + end + 2;
            rest = &after[end + 2..];
        } else {
            // Unterminated {{ — cap remainder to 32 chars for error message.
            // Use char-boundary-safe collection to avoid panic on multi-byte UTF-8.
            let remainder = after.trim();
            let capped: String = remainder.chars().take(32).collect();
            return Err(TemplateError::UnknownPlaceholder(capped));
        }
    }
    Ok(out)
}

pub fn placeholders(template: &str) -> Vec<String> {
    scan(template)
        .map(|v| v.iter().map(|(_, _, name)| String::from(*name)).collect())
        .unwrap_or_default()
}

pub fn render(
    template: &str,
    vars: &[(&str, &str)],
    out: &mut String,
) -> Result<(), TemplateError> {
    let occurrences = scan(template)?;
    let mut last_end = 0;

    for (start, end, name) in occurrences {
        out.push_str(&template[last_end..start]);
        let (_, v) = vars
            .iter()
            .find(|(k, _)| *k == name)
            .ok_or_else(|| TemplateError::UnknownPlaceholder(String::from(name)))?;
        out.push_str(v);
        last_end = end;
    }
    out.push_str(&template[last_end..]);
    Ok(())
}

/// Set-time gate for one planner template. Beyond the placeholder
/// vocabulary, a layout must carry `{{request}}` and `{{tools}}`, a
/// `Tools:` line and a `Request:` line (each on a line of its own, below
/// at least one other line), every per-request placeholder (`{{tools}}`,
/// `{{skills}}`, `{{example}}`, `{{request}}`) below the `Tools:` line, and
/// `{{request}}` below the `Request:` line (controller ruling 2026-10-11:
/// the stable-prefix anchor). Checked in that order.
pub fn validate(key: &str, text: &str, max_bytes: usize) -> Result<(), TemplateError> {
    if !KEYS.contains(&key) {
        return Err(TemplateError::BadKey);
    }
    if text.len() > max_bytes {
        return Err(TemplateError::OverBudget {
            bytes: text.len(),
            max: max_bytes,
        });
    }
    let allowed: &[&str] = match key {
        "planner.layout" => LAYOUT_PLACEHOLDERS,
        "planner.example" => EXAMPLE_PLACEHOLDERS,
        _ => &[],
    };
    let found = scan(text)?;
    for (_, _, p) in &found {
        if !allowed.contains(p) {
            return Err(TemplateError::UnknownPlaceholder(String::from(*p)));
        }
    }
    if key != "planner.layout" {
        return Ok(());
    }
    let has = |name: &str| found.iter().any(|(_, _, p)| *p == name);
    if !has("request") {
        return Err(TemplateError::MissingRequired("request"));
    }
    if !has("tools") {
        return Err(TemplateError::MissingRequired("tools"));
    }
    let tools_end = text
        .find(TOOLS_MARKER)
        .ok_or(TemplateError::MissingRequired("Tools:"))?
        + TOOLS_MARKER.len();
    let request_end = text
        .find(REQUEST_LINE)
        .ok_or(TemplateError::MissingRequired("Request:"))?
        + REQUEST_LINE.len();
    for (start, _, p) in &found {
        if let Some(per_request) = PER_REQUEST_PLACEHOLDERS.iter().find(|q| **q == *p) {
            if *start < tools_end {
                return Err(TemplateError::Misplaced {
                    placeholder: per_request,
                    anchor: "Tools:",
                });
            }
        }
        if *p == "request" && *start < request_end {
            return Err(TemplateError::Misplaced {
                placeholder: "request",
                anchor: "Request:",
            });
        }
    }
    Ok(())
}

/// Byte offset of the stable-prefix boundary of an assembled plan prompt:
/// the START of the first `Tools:` line (or, failing that, of the
/// `Request:` line after a blank line), so `prompt[..offset]` is the
/// request-independent head. `None` when neither marker is present
/// (chat prompts — they never touch the snapshot cache).
///
/// Line start, not marker start (2026-10-11): the engine only snapshots a
/// prefix whose standalone tokenization equals its in-context tokens
/// (`llm_engine::resolve_stable_prefix_tokens`). The Qwen/Llama-3
/// pre-tokenizer (`llm_tokenizer::pre_tokenize_chunks`) glues a newline run
/// onto the punctuation before it (`".\n\n"` is one chunk), so a boundary
/// between the rules' final `.` and the blank line — or between two
/// newlines — splits a chunk, the token check fails, and the snapshot
/// cache silently never engages. The start of the `Tools` word always
/// begins a fresh chunk.
pub fn stable_prefix_bytes(prompt: &str) -> Option<usize> {
    let line_start = |marker: &str| {
        let leading_newlines = marker.len() - marker.trim_start_matches('\n').len();
        prompt.find(marker).map(|at| at + leading_newlines)
    };
    match (line_start(TOOLS_MARKER), line_start(REQUEST_MARKER)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The five planner templates, as resolved by the prompt store.
pub struct PromptParts<'a> {
    pub system: &'a str,
    pub schema: &'a str,
    pub rules: &'a str,
    pub example: &'a str,
    pub layout: &'a str,
}

/// One routed tool or skill, in rank order. `line` is the rendered catalog
/// line (`name (+arg) — description` / `skill NAME — description`); `body`
/// is a skill's guidance paragraph (`""` for tools); `takes_arg` decides
/// whether the worked example shows an argument after this tool; `egress`
/// (the manifest's `"egress": true`) makes that argument the generic
/// [`REQUEST_WORDS_FALLBACK`] instead of the request's own words.
pub struct Candidate<'a> {
    pub name: &'a str,
    pub line: String,
    pub body: &'a str,
    pub takes_arg: bool,
    pub egress: bool,
}

/// The first [`REQUEST_WORDS_MAX`] words of the request (runs of word
/// chars; everything else separates), at most
/// [`REQUEST_WORDS_MAX_BYTES`] in total, else [`REQUEST_WORDS_FALLBACK`].
/// Plain words, not the router's stemmed/stopword-filtered tokens: the
/// example argument should read like the request. Word chars only, so
/// the example JSON stays well-formed and angle-bracket free whatever the
/// operator typed.
///
/// 2026-10-27 multilingual agent layer: the classifier is
/// `char::is_alphanumeric`, the same Unicode word-char rule as
/// `agent_router::is_word_char` (textually duplicated — this module is
/// mounted STANDALONE at the host test crate root, so it cannot import a
/// kernel sibling without breaking that mount; keep the two in sync).
/// Was `is_ascii_alphanumeric` until then: a non-ASCII task ("重启防火墙")
/// yielded zero words and the example degenerated to
/// [`REQUEST_WORDS_FALLBACK`] even though the request carried perfectly
/// usable words. Words keep their ORIGINAL case (they are example prose,
/// not indexed terms), and the byte cap is unchanged.
fn request_words(request: &str) -> String {
    let mut out = String::new();
    let words = request
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(REQUEST_WORDS_MAX);
    for w in words {
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + w.len() > REQUEST_WORDS_MAX_BYTES {
            break;
        }
        if sep == 1 {
            out.push(' ');
        }
        out.push_str(w);
    }
    if out.is_empty() {
        out.push_str(REQUEST_WORDS_FALLBACK);
    }
    out
}

/// One skill's guidance as a single paragraph line (whitespace runs,
/// including newlines, collapsed to one space).
fn one_paragraph(body: &str) -> String {
    let mut out = String::new();
    for w in body.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// How many ranked tools the example template references (`tool_2*` → 2,
/// `tool_1*` → 1, else 0). The example renders EMPTY unless that many tools
/// are listed: a specimen citing a tool the model was not shown teaches the
/// exact invention the rules forbid, and a half-filled one (`"cmd":""`)
/// teaches a broken manifest.
fn example_tools_needed(example: &[(usize, usize, &str)]) -> usize {
    let uses = |n: &str| example.iter().any(|(_, _, p)| p.starts_with(n));
    ["tool_2", "tool_1"]
        .iter()
        .position(|n| uses(n))
        .map_or(0, |i| 2 - i)
}

/// Everything one plan prompt's sections are rendered from, except the
/// `{{tools}}` / `{{skills}}` texts the budget pass decides.
struct Frame<'p, 'c> {
    parts: &'p PromptParts<'p>,
    tools: &'p [Candidate<'c>],
    request: &'p str,
    /// Live device facts for the listed tools' preconditions (below the
    /// `Tools:` line, so the cached stable prefix never changes with them).
    world: &'p str,
    /// `{{actions}}`: the request's action clauses as a numbered list, one
    /// per line (2026-12-05).  Board + Mac plan bench: every remaining miss
    /// of the 1.5B author was one NAMED action left out of a multi-action
    /// request; the list states the count and order it must cover.
    actions: &'p str,
    words: String,
    example_needs: usize,
}

impl Frame<'_, '_> {
    /// Renders the whole prompt with the first `shown` tools available to
    /// the example. Fixed sections are `trim_end`-ed: the template files end
    /// with a newline (end-of-file-fixer), and the layout's own blank lines
    /// are the only section separators.
    fn render(
        &self,
        shown: usize,
        tools_text: &str,
        skills_text: &str,
        out: &mut String,
    ) -> Result<(), TemplateError> {
        let mut example = String::new();
        if shown >= self.example_needs {
            let listed = |i: usize| self.tools.get(i).filter(|_| i < shown);
            let cmd = |i: usize| -> String {
                let Some(c) = listed(i) else {
                    return String::new();
                };
                let mut s = String::from(c.name);
                if c.takes_arg {
                    s.push(' ');
                    // An egress tool (`web_search`, `weather`, `net_reach`,
                    // `vision` — anything that sends its argument off the
                    // device) never gets the request words: the example
                    // would otherwise DEMONSTRATE `web_search <patient
                    // words>`, the exact PHI egress `planner.rules` forbids,
                    // and the greedy 1.5B copies the example (2026-10-05).
                    // Data-driven: the flag lives in the tool manifest.
                    s.push_str(if c.egress {
                        REQUEST_WORDS_FALLBACK
                    } else {
                        &self.words
                    });
                }
                s
            };
            let (cmd_1, cmd_2) = (cmd(0), cmd(1));
            render(
                self.parts.example,
                &[
                    ("tool_1", listed(0).map_or("", |c| c.name)),
                    ("tool_2", listed(1).map_or("", |c| c.name)),
                    ("tool_1_cmd", &cmd_1),
                    ("tool_2_cmd", &cmd_2),
                    ("request_words", &self.words),
                ],
                &mut example,
            )?;
        }
        render(
            self.parts.layout,
            &[
                ("system", self.parts.system.trim_end()),
                ("schema", self.parts.schema.trim_end()),
                ("rules", self.parts.rules.trim_end()),
                ("example", example.trim_end()),
                ("tools", tools_text),
                ("skills", skills_text),
                ("world", self.world),
                ("request", self.request),
                ("actions", self.actions),
            ],
            out,
        )
    }
}

/// Assemble the planner prompt (spec 2026-10-11 §6) into `out` (appended)
/// and return the stable-prefix boundary ([`stable_prefix_bytes`]) as an
/// offset into `out`.
///
/// `tools` / `skills` arrive in router rank order. Budget, in priority
/// order — a lower-priority item is never kept while a higher one is
/// dropped, and within each tier the lowest-ranked go first:
///   1. the fixed sections (system, schema, rules, example frame, request)
///      — never dropped;
///   2. tool lines (the example appears once the tools it cites are in);
///   3. skill lines (`skill NAME — description`; [`SKILLS_NONE`] when none
///      is listed);
///   4. skill guidance bodies, one paragraph under their skill line, while
///      their total stays within `skill_body_budget_tokens`.
///
/// The whole prompt stays within `prompt_budget_tokens` (est. bytes/4) —
/// the cap guards the 1.5B's prefill window — unless the fixed sections
/// alone exceed it ([`probe_fits`], run by `prompts::set`, rejects such a
/// template set). `{{tool_1}}`/`{{tool_2}}` are the two top-ranked LISTED
/// tools; `{{request_words}}` the first four request words.
///
/// Errors only for templates `validate` would have rejected (unknown
/// placeholder, no `Tools:` line); `out` is then left as it was.
///
/// Returns the stable-prefix offset AND how many of `tools` / `skills` the
/// budget actually rendered ([`Assembled`]). Why the counts: the grammar
/// mask and the routing-coverage check must admit exactly what the prompt
/// SHOWED (final review 2026-10-11) — a candidate dropped for budget is a
/// name the model never read, and leaving it decodable re-opens the
/// "plausible tool it was never shown" hole the mask exists to close.
pub fn assemble(
    parts: &PromptParts<'_>,
    tools: &[Candidate<'_>],
    skills: &[Candidate<'_>],
    request: &str,
    prompt_budget_tokens: usize,
    skill_body_budget_tokens: usize,
    out: &mut String,
) -> Result<Assembled, TemplateError> {
    assemble_with_world(
        parts,
        tools,
        skills,
        request,
        "",
        prompt_budget_tokens,
        skill_body_budget_tokens,
        out,
    )
}

/// [`assemble`] with the `{{world}}` facts block (agent world model Task
/// 10): `world` is rendered where the layout places `{{world}}` (may be
/// empty) and counts toward the fixed sections of the budget.
#[allow(clippy::too_many_arguments)]
pub fn assemble_with_world(
    parts: &PromptParts<'_>,
    tools: &[Candidate<'_>],
    skills: &[Candidate<'_>],
    request: &str,
    world: &str,
    prompt_budget_tokens: usize,
    skill_body_budget_tokens: usize,
    out: &mut String,
) -> Result<Assembled, TemplateError> {
    assemble_with_actions(
        parts,
        tools,
        skills,
        request,
        world,
        "",
        prompt_budget_tokens,
        skill_body_budget_tokens,
        out,
    )
}

/// [`assemble_with_world`] with the `{{actions}}` list (the request's action
/// clauses, numbered, one per line; may be empty).
#[allow(clippy::too_many_arguments)]
pub fn assemble_with_actions(
    parts: &PromptParts<'_>,
    tools: &[Candidate<'_>],
    skills: &[Candidate<'_>],
    request: &str,
    world: &str,
    actions: &str,
    prompt_budget_tokens: usize,
    skill_body_budget_tokens: usize,
    out: &mut String,
) -> Result<Assembled, TemplateError> {
    let start = out.len();
    let budget = Budget {
        prompt_tokens: prompt_budget_tokens,
        skill_body_tokens: skill_body_budget_tokens,
    };
    let result = Layout::new(parts, tools, skills, request, world, actions)
        .and_then(|layout| {
            let pick = layout.select(&budget);
            layout.render(&pick, out).map(|()| pick)
        })
        .and_then(|pick| {
            stable_prefix_bytes(&out[start..])
                .map(|s| Assembled {
                    stable: start + s,
                    tools: pick.tools,
                    skills: pick.skills,
                })
                .ok_or(TemplateError::MissingRequired("Tools:"))
        });
    if result.is_err() {
        out.truncate(start);
    }
    result
}

/// What [`assemble`] rendered: the stable-prefix offset into `out`, and the
/// shown prefix of each ranked list — `tools[..tools]` and
/// `skills[..skills]` are exactly the catalog lines in the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Assembled {
    pub stable: usize,
    pub tools: usize,
    pub skills: usize,
}

/// The router's prompt budgets (`router.json`) as [`assemble`] and
/// [`probe_fits`] apply them.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub prompt_tokens: usize,
    pub skill_body_tokens: usize,
}

/// What [`probe_fits`] checks a template set against: the router's
/// budgets and `min_hits` (`router.json`) and the longest request the
/// console can submit (`cli::CLI_MAX_LINE`).
#[derive(Clone, Copy, Debug)]
pub struct ProbeConfig {
    pub budget: Budget,
    pub min_hits: usize,
    pub max_request_bytes: usize,
}

/// Set-time budget probe (`prompts::set`, spec §6 "a template over budget
/// is rejected there, never at plan time"): assembles `parts` against
/// `max(2, min_hits)` synthetic tool lines (two, so the example renders),
/// [`PROBE_SKILLS`] synthetic skill lines and a `max_request_bytes`
/// request, and fails with `OverBudget` unless at least `min_hits` tool
/// lines fit. Below that the router's own fallback threshold could never be
/// met by the prompt: every plan turn would silently show the model fewer
/// tools than the router considers a usable route.
pub fn probe_fits(parts: &PromptParts<'_>, cfg: &ProbeConfig) -> Result<(), TemplateError> {
    let (budget, min_hits) = (&cfg.budget, cfg.min_hits);
    let line = "x".repeat(PROBE_LINE_BYTES);
    let candidate = |name: &'static str| Candidate {
        name,
        line: line.clone(),
        body: "",
        takes_arg: true,
        egress: false,
    };
    let tools: Vec<Candidate<'_>> = (0..min_hits.max(2))
        .map(|_| candidate("probe_tool"))
        .collect();
    let skills: Vec<Candidate<'_>> = (0..PROBE_SKILLS)
        .map(|_| candidate("probe_skill"))
        .collect();
    let mut request = String::new();
    while request.len() + 6 <= cfg.max_request_bytes {
        request.push_str("probe ");
    }
    let layout = Layout::new(parts, &tools, &skills, &request, "", "")?;
    let pick = layout.select(budget);
    if pick.tools < min_hits {
        return Err(TemplateError::OverBudget {
            bytes: layout.size(&Pick {
                tools: min_hits,
                skills: 0,
                bodies: 0,
            }),
            max: budget.prompt_tokens.saturating_mul(4),
        });
    }
    Ok(())
}

/// How many tool lines, skill lines and skill bodies the budget admits
/// (each a prefix of its ranked list).
#[derive(Clone, Copy)]
struct Pick {
    tools: usize,
    skills: usize,
    bodies: usize,
}

/// One assembly's inputs plus the byte sizes the budget pass needs.
struct Layout<'p, 'c> {
    frame: Frame<'p, 'c>,
    skills: &'p [Candidate<'c>],
    tools_uses: usize,
    skills_uses: usize,
    /// Frame bytes with 0, 1 and 2 tools shown (only the example differs).
    fixed: [usize; 3],
    bodies: Vec<String>,
}

impl<'p, 'c> Layout<'p, 'c> {
    fn new(
        parts: &'p PromptParts<'p>,
        tools: &'p [Candidate<'c>],
        skills: &'p [Candidate<'c>],
        request: &'p str,
        world: &'p str,
        actions: &'p str,
    ) -> Result<Self, TemplateError> {
        let layout = scan(parts.layout)?;
        let count = |name: &str| layout.iter().filter(|(_, _, p)| *p == name).count();
        let frame = Frame {
            parts,
            tools,
            request,
            world,
            actions,
            words: request_words(request),
            example_needs: example_tools_needed(&scan(parts.example)?),
        };
        let mut fixed = [0usize; 3];
        for (shown, size) in fixed.iter_mut().enumerate().take(tools.len().min(2) + 1) {
            let mut probe = String::new();
            frame.render(shown, "", "", &mut probe)?;
            *size = probe.len();
        }
        Ok(Self {
            frame,
            skills,
            tools_uses: count("tools"),
            skills_uses: count("skills"),
            fixed,
            bodies: skills.iter().map(|s| one_paragraph(s.body)).collect(),
        })
    }

    fn body_extra(&self, i: usize) -> usize {
        self.bodies[i].len() + usize::from(!self.bodies[i].is_empty())
    }

    /// Exact byte length [`Layout::render`] produces for `pick`.
    fn size(&self, pick: &Pick) -> usize {
        let joined = |c: &[Candidate<'_>]| {
            c.iter().map(|x| x.line.len()).sum::<usize>() + c.len().saturating_sub(1)
        };
        let skills_bytes = if pick.skills == 0 {
            SKILLS_NONE.len()
        } else {
            joined(&self.skills[..pick.skills])
                + (0..pick.bodies).map(|i| self.body_extra(i)).sum::<usize>()
        };
        self.fixed[pick.tools.min(2)]
            + self.tools_uses * joined(&self.frame.tools[..pick.tools])
            + self.skills_uses * skills_bytes
    }

    fn select(&self, budget: &Budget) -> Pick {
        let fits = |pick: &Pick| est_tokens(self.size(pick)) <= budget.prompt_tokens;
        let (n_tools, n_skills) = (self.frame.tools.len(), self.skills.len());
        let mut pick = Pick {
            tools: 0,
            skills: 0,
            bodies: 0,
        };
        while pick.tools < n_tools
            && fits(&Pick {
                tools: pick.tools + 1,
                ..pick
            })
        {
            pick.tools += 1;
        }
        if pick.tools < n_tools {
            return pick;
        }
        while pick.skills < n_skills
            && fits(&Pick {
                skills: pick.skills + 1,
                ..pick
            })
        {
            pick.skills += 1;
        }
        if pick.skills < n_skills {
            return pick;
        }
        let mut body_bytes = 0;
        while pick.bodies < pick.skills {
            let extra = self.body_extra(pick.bodies);
            if extra > 0
                && (est_tokens(body_bytes + extra) > budget.skill_body_tokens
                    || !fits(&Pick {
                        bodies: pick.bodies + 1,
                        ..pick
                    }))
            {
                break;
            }
            body_bytes += extra;
            pick.bodies += 1;
        }
        pick
    }

    fn render(&self, pick: &Pick, out: &mut String) -> Result<(), TemplateError> {
        let mut tools_text = String::new();
        for (i, t) in self.frame.tools[..pick.tools].iter().enumerate() {
            if i > 0 {
                tools_text.push('\n');
            }
            tools_text.push_str(&t.line);
        }
        let mut skills_text = String::new();
        for (i, s) in self.skills[..pick.skills].iter().enumerate() {
            if i > 0 {
                skills_text.push('\n');
            }
            skills_text.push_str(&s.line);
            if i < pick.bodies && !self.bodies[i].is_empty() {
                skills_text.push('\n');
                skills_text.push_str(&self.bodies[i]);
            }
        }
        if pick.skills == 0 {
            skills_text.push_str(SKILLS_NONE);
        }
        self.frame
            .render(pick.tools, &tools_text, &skills_text, out)
    }
}
