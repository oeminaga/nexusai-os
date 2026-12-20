//! Grammar-constrained decoding for the agent planner (2026-10-05).
//!
//! The planner decodes plan JSON over a tiny closed vocabulary — JSON
//! structure plus the ~40 catalog tool names plus short arg values — but
//! every decode step used to run the full `vocab×dim` `lm_head` classifier
//! matvec and argmax over ~152k logits (board: 4.7 tok/s plan decode vs
//! 7.0 tok/s chat), and nothing stopped the author from hallucinating
//! non-catalog tool names (`fw_status` → `web_earch`, bench verdicts
//! `missing-tools` / `parse-error`).  Constrained decoding fixes both:
//! the classifier runs against a gathered COMPACT row set (only the
//! allowed tokens' Q4 rows, ~150× less classifier work) and tokens outside
//! the plan grammar are unemittable in the positions where they would be
//! invalid.
//!
//! This module is the pure core of that machinery: the allowed-token set
//! builder and the per-step Restricted/Open state machine.  It is a leaf
//! module with NO kernel-internal imports (only `alloc`/`core`), so host
//! unit tests mount the real source via `#[path]` (see
//! `tests/kernel_unit_tests.rs`, `plan_grammar_tests`).  The engine
//! (`llm_engine.rs`) supplies the model's BPE encoder and owns the Q4 row
//! gather, the compact matvec, and the argmax map-back.
//!
//! Design rules (approved 2026-10-05):
//!   - Structural positions (outside JSON strings, key strings, and the
//!     tool-name head of a `"cmd"` value) → RESTRICTED mask: structural
//!     tokens + every token that encodes a catalog tool name.
//!   - Free-text positions (`"name"`/`"id"`/`"expect"`/`"needs"` values,
//!     `cmd` arguments once the tool name is complete — tracked as a
//!     strict prefix of the catalog, so a space-LEADING argument token
//!     stays emittable — or after the first space, `ANSWER` bodies,
//!     anything past the root `}`, and every fallback) → OPEN: the caller
//!     runs the
//!     ordinary full-vocab classifier.  Plans are short; the machine errs
//!     on the side of opening up rather than over-restricting and
//!     corrupting JSON.
//!   - The state machine is TOTAL: every byte stream lands in a defined
//!     state.  Anything unexpected (marker mismatch, nesting underflow,
//!     depth overflow) falls back to Open, never panics, never blocks a
//!     token class the parser would have accepted.
//!
//! Since 2026-11-02 [`PlanShape`] also pins the ORDER: the mask decides which
//! tokens exist, the schema automaton decides which may come next.  It narrows
//! the "never blocks" rule above to the documented schema, on purpose: the
//! parser's bare-object salvage stays for replies decoded with it off (`agent
//! plan-constrain shape off`, `agent plan-constrain off`, a remote author).

#![allow(dead_code)]

extern crate alloc;

use alloc::vec::Vec;

/// Whether the current decode step must sample from the restricted
/// allowed-token mask or may use the full vocabulary.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PlanMaskMode {
    /// Only mask members are emittable (structure / tool-name positions).
    Restricted,
    /// Full vocabulary (free-text arg values, ANSWER bodies, fallback).
    Open,
}

/// Static skeleton strings whose encodings seed the structural part of
/// the allowed-token mask.  Every fragment the plan grammar can require
/// OUTSIDE free-text values is here:
///   - the reply markers (`PLAN` / `ANSWER` lines) — an ANSWER turn must
///     stay emittable even though everything after its marker line is
///     Open,
///   - THREE full JSON skeletons with one-char dummy values.  BPE
///     pre-tokenisation groups each maximal run of consecutive
///     punctuation into ONE chunk and merges it greedily, so the token
///     for `"},{"` (between step objects) is neither the `","` token nor
///     the chars' own tokens — composite runs must be encoded in a
///     context that produces them.  EMPTY dummy values do NOT work: with
///     no letter between the quotes the fusing continues across the
///     value (`[""]},{"` becomes one chunk that no real plan contains) —
///     the `x` breaks runs exactly where real content would.  The three
///     variants differ in tail shape, which is where the run groupings
///     differ: `"needs"` mid-step (`"]},{"`), `"needs"` last in the LAST
///     step (`"]}]}`), and no `"needs"` at all (`"}]}`).  (Real-catalog
///     host test 2026-10-05: a single one-step skeleton missed `"},{"`
///     and starved step 2.)
///   - the atomic punctuation runs BETWEEN content pieces, so shorter
///     merges the model may pick instead are also covered,
///   - every single structural character, the digits (numeric `id`
///     forms), and whitespace (`\n` separates the marker from the JSON).
///
/// Encoding is done by the CALLER with the loaded model's own tokenizer;
/// ids land in the mask only if the tokenizer resolves them, so a piece
/// the model's vocab cannot represent simply contributes nothing.
pub const PLAN_SKELETON_PIECES: &[&str] = &[
    "PLAN\n",
    "ANSWER\n",
    "\n",
    " ",
    // Skeleton variant tails (see the module comment above): needs
    // mid-step, needs-last, and no-needs — the run groupings at step
    // boundaries and at the root close all differ.  `x` is the dummy
    // value char that keeps punctuation runs unfused.
    "{\"name\":\"x\",\"steps\":[{\"id\":\"x\",\"cmd\":\"x\",\"expect\":\"x\",\"needs\":[\"x\"]},{\"id\":\"x\",\"cmd\":\"x\"}]}",
    "{\"name\":\"x\",\"steps\":[{\"id\":\"x\",\"cmd\":\"x\",\"needs\":[\"x\"]}]}",
    "{\"name\":\"x\",\"steps\":[{\"id\":\"x\",\"cmd\":\"x\"}]}",
    // Atomic punctuation-run fragments as they occur around real content
    // (a fragment IS one pre-tokenizer chunk, so encoding it yields the
    // exact merged token the model emits for that run).
    "{\"",
    "\":\"",
    "\",\"",
    "\":[{\"",
    "\":[\"",
    "\"},{\"",
    "\"],\"",
    "\"}]",
    "\"}]}",
    "\"]}]}",
    "\"]},{",
    "\"}",
    "\"]",
    "},{",
    // Single structural characters.
    "{",
    "}",
    "[",
    "]",
    "\"",
    ",",
    ":",
    // Digits (numeric id forms; ids are strings in the current schema,
    // but the parser accepts bare numbers — keep them emittable).
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
];

/// Engagement predicate for grammar-constrained decoding (2026-10-07).
///
/// The compact mask applies exactly when the decode is a PLAN TURN — the
/// caller declared the plan envelope (`stop_at_plan_envelope`, which the
/// plan infer wrappers set on BOTH the planner and the primary slot) —
/// and the operator knob is on.  The predicate deliberately takes NO
/// model-slot input: board evidence 2026-10-06 showed the original
/// slot-based gate (`offload.planner_slot`) never engaging on boards
/// with no planner model configured, where `agent plan bench` runs
/// `author=primary` — the mask was never built and non-catalog tool-name
/// hallucinations came back.  Chat turns carry no plan boundary, so they
/// are never constrained, whichever model serves them.
pub const fn mask_engages(is_plan_turn: bool, knob_on: bool) -> bool {
    is_plan_turn && knob_on
}

/// Union two id lists into `acc`, keeping it sorted and duplicate-free.
/// Linear merge per source id via binary search; the lists involved are
/// tiny (skeleton ~50 ids, each tool name a handful).
fn absorb(acc: &mut Vec<u32>, ids: &[u32], vocab_size: u32) {
    for &id in ids {
        if id >= vocab_size {
            continue;
        }
        if let Err(pos) = acc.binary_search(&id) {
            acc.insert(pos, id);
        }
    }
}

/// Build the sorted, duplicate-free allowed-token id set for constrained
/// plan decoding.
///
/// `tool_names` are the catalog tool names a plan step may invoke (the
/// registry minus the plan-step-forbidden rows, plus any custom tools).
/// `encode` tokenises a string with the LOADED MODEL's tokenizer (no BOS,
/// no special-token pre-pass concerns — the pieces are plain ASCII), and
/// `vocab_size` bounds the accepted ids.  The result is the union of:
///   (a) every token id that encodes [`PLAN_SKELETON_PIECES`],
///   (b) every token id that encodes each catalog tool name (BPE
///       pre-tokenisation splits tool names at `_` boundaries into chunks
///       that tokenise identically standalone and inside a `"cmd"` string,
///       so standalone encoding captures the in-context ids).
///
/// An EMPTY result is the caller's signal to fall back to full-vocab
/// decoding (tokenizer data missing or not resolvable).
pub fn build_allowed_tokens(
    tool_names: &[&str],
    vocab_size: u32,
    encode: &mut dyn FnMut(&str) -> Vec<u32>,
) -> Vec<u32> {
    let mut acc: Vec<u32> = Vec::with_capacity(64 + tool_names.len() * 4);
    for piece in PLAN_SKELETON_PIECES {
        absorb(&mut acc, &encode(piece), vocab_size);
    }
    for name in tool_names {
        absorb(&mut acc, &encode(name), vocab_size);
    }
    acc
}

/// Map a compact-logits argmax index back to the real vocabulary token id.
/// `allowed` is the sorted mask produced by [`build_allowed_tokens`];
/// `None` (index out of range) is the caller's signal to treat the step
/// as a decode failure / eos — it cannot happen when the sampler returned
/// an in-range index.
pub fn resolve_allowed(allowed: &[u32], compact_index: usize) -> Option<u32> {
    allowed.get(compact_index).copied()
}

/// Map a repetition-penalty window of REAL token ids to compact-mask
/// indices, dropping ids that are not mask members (they need no penalty
/// — the mask already excludes them).  Returns the number of entries
/// written to `out`.  Compact indices are what
/// `llm_sample::apply_repetition_penalty` must see when the logits slice
/// is the compact (mask-ordered) one.
pub fn map_recent_to_allowed(recent: &[u32], allowed: &[u32], out: &mut [u32]) -> usize {
    let mut n = 0usize;
    for &id in recent {
        if n == out.len() {
            break;
        }
        if let Ok(idx) = allowed.binary_search(&id) {
            out[n] = idx as u32;
            n += 1;
        }
    }
    n
}

// ── Prefix (trie) constraint on the cmd tool-name head (2026-10-11) ─────
//
// WHY: the compact mask above is the UNION of every token of every routed
// name, admitted at EVERY restricted step.  Board evidence 2026-10-11
// (qwen2.5-1.5b, mask ON): the model wrote `"cmd":"agent_workflow_audit"`
// — no such tool.  The RouteSet held `agent_workflow_firewall` and
// `agent_audit`; once `agent_workflow` was on the page, `_audit` (a token
// of the OTHER name) was still a mask member, so the union mask happily
// stitched two real names into a fake one.  The fix is standard
// prefix/trie-constrained decoding (the technique Outlines / guidance use
// for enum and regex constraints): inside a `"cmd"` tool-name head, a
// token is admitted only if its rendered text, appended to the head
// written so far, is still a prefix of some routed name (or completes one
// exactly).  The name set is tiny (≤ ~25 RouteSet entries), so a linear
// `starts_with` scan per candidate beats building an explicit trie and
// needs no allocation in the decode hot loop.

/// True iff `piece` may follow the `"cmd"` head `prefix` under the
/// routed `names`: `prefix + piece` is a prefix of (or equal to) some
/// name, or `prefix` is ALREADY a complete name and `piece` starts with a
/// head terminator (`"` closes the value, a space starts the argument).
/// The terminator case matters when a complete name is also a strict
/// prefix of a longer one (`net_status` vs `net_status_x`): the cursor
/// then stays Restricted and both the continuation and the close must
/// remain emittable.
///
/// Byte-safe by construction: the concatenation is checked as
/// `name.starts_with(prefix) && name[prefix.len()..].starts_with(piece)`
/// (or the reverse for exact completion), and `prefix.len()` is a char
/// boundary of `name` whenever `name.starts_with(prefix)` holds, so no
/// slice ever lands mid-codepoint.  An EMPTY piece (a control token the
/// renderer suppresses, or an undecodable partial-UTF-8 byte token) makes
/// no progress and could be emitted forever; it is never admitted.
pub fn prefix_admits<N: AsRef<str>>(prefix: &str, names: &[N], piece: &str) -> bool {
    if piece.is_empty() {
        return false;
    }
    let terminator = piece.starts_with('"') || piece.starts_with(' ');
    names.iter().any(|name| {
        let name = name.as_ref();
        if !name.starts_with(prefix) {
            return false;
        }
        let rest = &name[prefix.len()..];
        // Continuation (or exact completion): `prefix + piece` is a prefix
        // of `name`.  A piece that straddles the name's end
        // (`_statusx` after `net`) fails here — `rest` is shorter.
        if rest.starts_with(piece) {
            return true;
        }
        // Head complete: allow the closing quote / argument space.
        rest.is_empty() && terminator
    })
}

/// Filter `candidates` (`(token_id, rendered_piece)`) down to the ids
/// [`prefix_admits`] accepts for the current `"cmd"` head `prefix`,
/// appending them to `out` (cleared first) in candidate order.  An empty
/// `out` is the caller's signal that the tokenisation does not align with
/// any name boundary (e.g. every piece straddles the end of a name) — the
/// engine then falls back to the unfiltered compact mask for that step
/// rather than starving the decode.
pub fn allowed_continuations<N: AsRef<str>>(
    prefix: &str,
    names: &[N],
    candidates: &[(u32, &str)],
    out: &mut Vec<u32>,
) {
    out.clear();
    for &(id, piece) in candidates {
        if prefix_admits(prefix, names, piece) {
            out.push(id);
        }
    }
}

/// True when the reply so far already holds a step whose `"cmd"` is the
/// tool `pin` (2026-12-18).  Pins are positional -- pin `i` belongs to
/// action `i` -- and the author may spend a free step on a tool pinned for
/// a later one, or skip an action that has no pin; the later pin would then
/// force the same command a second time.  A pin whose tool is already in
/// the plan is dropped and that step is the author's again.  The step
/// being written never matches: its head has no terminator yet.
pub fn pin_already_used(rendered: &[u8], pin: &str) -> bool {
    const KEY: &[u8] = b"\"cmd\":\"";
    let pin = pin.as_bytes();
    let mut at = 0usize;
    while let Some(off) = rendered[at..].windows(KEY.len()).position(|w| w == KEY) {
        let start = at + off + KEY.len();
        let rest = &rendered[start..];
        if rest.starts_with(pin) && matches!(rest.get(pin.len()), Some(b'"' | b' ')) {
            return true;
        }
        at = start;
    }
    false
}

// ── Per-step Restricted/Open state machine ──────────────────────────────

/// Reply prefix candidates.  The trailing `\n` is part of the marker: a
/// bare `PLAN` prefix could still become `PLANK...` prose, and the
/// protocol demands the marker alone on its own line.
const PLAN_MARKER: &[u8] = b"PLAN\n";
const ANSWER_MARKER: &[u8] = b"ANSWER\n";

/// Cap on the container stack — plans nest at most
/// root/steps/step/needs = 4 deep; anything deeper is drift, so the
/// cursor opens up instead of tracking it.
const MAX_DEPTH: usize = 16;

/// Cap on the recorded key bytes.  The schema's longest key is 6
/// (`expect`/`steps`); 8 covers every schema key, and a longer key simply
/// never matches `"cmd"` (its value string then scans as a generic
/// free-text value → Open, the safe direction).
const KEY_CAP: usize = 8;

/// Cap on the marker-prefix buffer.  `ANSWER\n` is 7 bytes; 8 resolves
/// every marker outcome without unbounded growth.
const PREFIX_CAP: usize = 8;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Phase {
    /// Before the reply marker is resolved (`PLAN\n` / `ANSWER\n` /
    /// bare `{` / fallback).
    Prefix,
    /// Marker was `PLAN`; waiting for the root `{` (whitespace allowed).
    PreJson,
    /// Inside the JSON manifest.
    Json,
    /// Terminal Open phase: ANSWER body, past the root `}`, or fallback.
    Tail,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum PrefixMatch {
    /// `PLAN\n` seen.
    Plan,
    /// `ANSWER\n` seen.
    Answer,
    /// Still a prefix of a candidate (or empty/whitespace so far).
    Pending,
    /// Matches no candidate — fallback.
    NoMatch,
}

fn classify_prefix(buf: &[u8]) -> PrefixMatch {
    // CR bytes are ignored so a `\r\n` marker line still resolves.
    let mut filtered = [0u8; PREFIX_CAP];
    let mut n = 0usize;
    for &b in buf {
        if b == b'\r' {
            continue;
        }
        if n == PREFIX_CAP {
            return PrefixMatch::NoMatch;
        }
        filtered[n] = b;
        n += 1;
    }
    let f = &filtered[..n];
    if f == PLAN_MARKER {
        return PrefixMatch::Plan;
    }
    if f == ANSWER_MARKER {
        return PrefixMatch::Answer;
    }
    // A bare `{` opens a manifest without the marker line (the plan
    // extractor accepts that envelope) — but only when nothing but
    // whitespace preceded it; that case is handled by the caller before
    // this classifier runs, so here whitespace-only stays Pending.
    if f.iter().all(u8::is_ascii_whitespace) {
        return PrefixMatch::Pending;
    }
    if PLAN_MARKER.starts_with(f) || ANSWER_MARKER.starts_with(f) {
        return PrefixMatch::Pending;
    }
    PrefixMatch::NoMatch
}

/// Streaming cursor over the planner's rendered reply bytes.  The decode
/// loop feeds each newly rendered delta once ([`PlanCursor::feed`]) and
/// reads [`PlanCursor::mode`] before the next forward pass.  All state is
/// fixed-size (no allocation), and every byte stream produces a defined
/// mode — totality is by construction, not by audit.
///
/// `tools` is the catalog the plan may invoke: a `"cmd"` value string
/// stays RESTRICTED only while its content is EMPTY or a STRICT PREFIX of
/// a catalog name (the tool-name head).  Once the name is complete the
/// cursor opens — critically, this lets the model emit the argument as a
/// space-LEADING single token (` prostate`), the natural BPE form after a
/// bare word; restricting until a space BYTE arrived would starve that
/// transition (real-catalog host test 2026-10-05).
pub struct PlanCursor<'a> {
    tools: &'a [&'a str],
    /// Catalog names whose manifest declares a REQUIRED argument.  A
    /// complete name from this list cannot be followed by the closing
    /// quote (board 2026-10-13 bench task 8: `rag_graph_show` emitted
    /// bare, rendered as tools-denied).
    arg_required: &'a [&'a str],
    phase: Phase,
    prefix: [u8; PREFIX_CAP],
    prefix_len: usize,
    /// Container stack: true = object, false = array.
    stack: [bool; MAX_DEPTH],
    stack_len: usize,
    in_string: bool,
    escape: bool,
    /// Current string is a KEY (its closing quote updates `cur_key`).
    str_is_key: bool,
    /// Next string at this object level is a key (after `{` or `,`).
    expect_key: bool,
    /// Bytes of the current key string as it accumulates.
    str_buf: [u8; KEY_CAP],
    str_buf_len: usize,
    /// Last completed key string.
    cur_key: [u8; KEY_CAP],
    cur_key_len: usize,
    /// Current value string belongs to the `"cmd"` key.
    cmd_value: bool,
    /// Content bytes of the current `"cmd"` value so far.
    cmd_buf: [u8; CMD_CAP],
    cmd_len: usize,
    /// The cmd content overflowed `CMD_CAP` (cannot be a tool name —
    /// open up).
    cmd_overflow: bool,
    /// A space already occurred inside the current `"cmd"` value (the
    /// tool name has ended; the argument tail is free text).
    cmd_has_space: bool,
    /// Per-object bitmask of schema keys already emitted (`KEY_*` bits),
    /// indexed by stack level.  Board 2026-10-13 (`agent plan bench`
    /// task 6): the 1.5B author looped `,"cmd":"fw-audit"` until the
    /// 384-token budget ran out (62 s, `malformed`).  A repeated key in
    /// one object is never valid, so the decode loop stops there.
    seen_keys: [u8; MAX_DEPTH],
    /// Bytes fed so far (index of the next byte).
    fed: usize,
    /// Offset of the most recent object-level `,` outside a string.
    last_comma: usize,
    /// Offset where the reply must be cut: the `,` before the first
    /// duplicate schema key, or the first stray byte after the root
    /// `"steps"` array closed (see `steps_closed_root`).
    dup_cut: Option<usize>,
    /// The root `"steps"` array just closed; only whitespace, `}` or `,`
    /// may follow. Board 2026-10-13 bench task 5: the author dropped the
    /// root `}`, wrote ` 1`, and re-emitted whole PLAN blocks to the budget.
    steps_closed_root: bool,
    /// Schema automaton over the JSON bytes (see [`PlanShape`]).
    shape: PlanShape,
    shape_broken: bool,
}

const KEY_ID: u8 = 1;
const KEY_CMD: u8 = 2;
const KEY_EXPECT: u8 = 4;
const KEY_NEEDS: u8 = 8;
const KEY_NAME: u8 = 16;
const KEY_STEPS: u8 = 32;

fn schema_key_bit(key: &[u8]) -> u8 {
    match key {
        b"id" => KEY_ID,
        b"cmd" => KEY_CMD,
        b"expect" => KEY_EXPECT,
        b"needs" => KEY_NEEDS,
        b"name" => KEY_NAME,
        b"steps" => KEY_STEPS,
        _ => 0,
    }
}

/// Cap on the tracked `"cmd"` value content.  Tool names are `snake_case`
/// and comfortably under 32; past the cap the content cannot be a catalog
/// name, so the cursor opens rather than tracking further.
const CMD_CAP: usize = 32;

impl<'a> PlanCursor<'a> {
    pub fn new(tools: &'a [&'a str]) -> Self {
        Self {
            tools,
            arg_required: &[],
            phase: Phase::Prefix,
            prefix: [0; PREFIX_CAP],
            prefix_len: 0,
            stack: [false; MAX_DEPTH],
            stack_len: 0,
            in_string: false,
            escape: false,
            str_is_key: false,
            expect_key: false,
            str_buf: [0; KEY_CAP],
            str_buf_len: 0,
            cur_key: [0; KEY_CAP],
            cur_key_len: 0,
            cmd_value: false,
            cmd_buf: [0; CMD_CAP],
            cmd_len: 0,
            cmd_overflow: false,
            cmd_has_space: false,
            seen_keys: [0; MAX_DEPTH],
            fed: 0,
            last_comma: 0,
            dup_cut: None,
            steps_closed_root: false,
            shape: PlanShape::new(),
            shape_broken: false,
        }
    }

    /// Builder: the fewest steps the plan may close with (see
    /// `PlanShape::min_steps`); clamped to `PLAN_MAX_STEPS` so a floor can
    /// never leave the automaton without a legal continuation.
    pub fn with_min_steps(mut self, n: usize) -> Self {
        self.shape.min_steps = n.min(PLAN_MAX_STEPS) as u8;
        self
    }

    /// Builder: the most steps the plan may hold (step mode, 2026-12-17;
    /// see `PlanShape::max_steps`); clamped to 1..=`PLAN_MAX_STEPS`.  A floor
    /// above the ceiling is lowered to it (`PlanShape::step_floor`), in
    /// either builder order, so the two can never leave no legal close.
    pub fn with_max_steps(mut self, n: usize) -> Self {
        self.shape.max_steps = n.clamp(1, PLAN_MAX_STEPS) as u8;
        self
    }

    /// Builder: the catalog names that need an argument (see `arg_required`).
    pub fn with_arg_required(mut self, names: &'a [&'a str]) -> Self {
        self.arg_required = names;
        self
    }

    /// True when the NEXT token sits right after a COMPLETE `"cmd"` tool
    /// name that requires an argument and no argument has started: the
    /// closing quote (any quote-leading token) would orphan the tool, so
    /// the decode loop bans those tokens for this one step.
    pub fn arg_required_now(&self) -> bool {
        self.phase == Phase::Json
            && self.in_string
            && !self.str_is_key
            && self.cmd_value
            && !self.cmd_has_space
            && !self.cmd_overflow
            && self.cmd_len > 0
            && self
                .arg_required
                .iter()
                .any(|n| n.as_bytes() == &self.cmd_buf[..self.cmd_len])
    }

    /// When the author repeated a schema key inside one object, the byte
    /// offset (into everything fed) of the `,` that precedes the repeat.
    /// Truncating the reply there leaves a prefix that is still a valid
    /// manifest once the open containers are closed — the decode loop
    /// stops at this point instead of burning its token budget in the
    /// repetition loop.
    pub fn duplicate_key_cut(&self) -> Option<usize> {
        self.dup_cut
    }

    /// The mask mode for the NEXT token, given everything fed so far.
    pub fn mode(&self) -> PlanMaskMode {
        match self.phase {
            Phase::Prefix | Phase::PreJson => PlanMaskMode::Restricted,
            Phase::Tail => PlanMaskMode::Open,
            Phase::Json => {
                if !self.in_string {
                    // Structural position: braces, colons, commas, digits.
                    PlanMaskMode::Restricted
                } else if self.str_is_key {
                    PlanMaskMode::Restricted
                } else if self.cmd_value && self.cmd_restricted() {
                    // Tool-name head of a cmd string.
                    PlanMaskMode::Restricted
                } else {
                    // name/id/expect/needs values, completed tool names,
                    // and cmd argument tails.
                    PlanMaskMode::Open
                }
            }
        }
    }

    /// The `"cmd"` tool-name head written so far, when the NEXT token is
    /// a restricted head position (the cursor is inside a `"cmd"` value
    /// string whose content is empty or a strict prefix of a catalog
    /// name).  `None` everywhere else — structural positions keep the
    /// plain compact mask, and Open positions are not constrained at all.
    /// Also `None` if the head bytes are not valid UTF-8 (a multi-byte
    /// char split across tokens); the caller then skips the prefix filter
    /// for that step, which is never stricter than before.
    pub fn cmd_prefix(&self) -> Option<&str> {
        if self.phase != Phase::Json
            || !self.in_string
            || self.str_is_key
            || !self.cmd_value
            || !self.cmd_restricted()
        {
            return None;
        }
        core::str::from_utf8(&self.cmd_buf[..self.cmd_len]).ok()
    }

    /// True while the current `"cmd"` value content can still grow into a
    /// catalog tool name: empty, or a strict prefix of at least one name.
    /// A COMPLETE name returns false — the cursor opens for the closing
    /// quote or the space-leading argument token; a name that is also a
    /// strict prefix of a longer catalog name stays restricted (both the
    /// closing quote and the continuation tokens are mask members).
    fn cmd_restricted(&self) -> bool {
        if self.cmd_has_space || self.cmd_overflow {
            return false;
        }
        let content = &self.cmd_buf[..self.cmd_len];
        if content.is_empty() {
            return true;
        }
        self.tools.iter().any(|name| {
            let nb = name.as_bytes();
            nb.len() > content.len() && nb.starts_with(content)
        })
    }

    /// Feed newly rendered reply bytes (the decode loop passes the delta
    /// appended since the last feed, exactly as streamed).
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.fed += 1;
            match self.phase {
                Phase::Prefix => self.feed_prefix_byte(b),
                Phase::PreJson => self.feed_prejson_byte(b),
                Phase::Json => self.feed_json_byte(b),
                Phase::Tail => {}
            }
        }
    }

    fn feed_prefix_byte(&mut self, b: u8) {
        // Bare-manifest envelope: whitespace followed directly by `{`.
        if b == b'{'
            && self.prefix[..self.prefix_len]
                .iter()
                .all(u8::is_ascii_whitespace)
        {
            self.phase = Phase::Json;
            self.feed_json_byte(b);
            return;
        }
        if self.prefix_len < PREFIX_CAP {
            self.prefix[self.prefix_len] = b;
            self.prefix_len += 1;
        }
        match classify_prefix(&self.prefix[..self.prefix_len]) {
            PrefixMatch::Plan => self.phase = Phase::PreJson,
            PrefixMatch::Answer | PrefixMatch::NoMatch => self.phase = Phase::Tail,
            PrefixMatch::Pending => {
                // Buffer exhausted without resolving → fallback.
                if self.prefix_len == PREFIX_CAP {
                    self.phase = Phase::Tail;
                }
            }
        }
    }

    fn feed_prejson_byte(&mut self, b: u8) {
        if b == b'{' {
            self.phase = Phase::Json;
            self.feed_json_byte(b);
        } else if !b.is_ascii_whitespace() {
            // Anything but whitespace between the marker and the manifest
            // is drift — open up and let the downstream parser judge.
            self.phase = Phase::Tail;
        }
    }

    fn feed_json_byte(&mut self, b: u8) {
        if !self.shape_broken && !self.shape.step(b) {
            self.shape_broken = true;
        }
        if self.in_string {
            if self.escape {
                self.escape = false;
                return;
            }
            match b {
                b'\\' => self.escape = true,
                b'"' => {
                    self.in_string = false;
                    if self.str_is_key {
                        self.cur_key = self.str_buf;
                        self.cur_key_len = self.str_buf_len;
                        self.expect_key = false;
                        let bit = schema_key_bit(&self.str_buf[..self.str_buf_len]);
                        if bit != 0 && self.stack_len > 0 {
                            let top = self.stack_len - 1;
                            if self.seen_keys[top] & bit != 0 {
                                if self.dup_cut.is_none() {
                                    self.dup_cut = Some(self.last_comma);
                                }
                            } else {
                                self.seen_keys[top] |= bit;
                            }
                        }
                    }
                }
                _ => {
                    if self.str_is_key {
                        if self.str_buf_len < KEY_CAP {
                            self.str_buf[self.str_buf_len] = b;
                            self.str_buf_len += 1;
                        }
                    } else if self.cmd_value {
                        if b == b' ' {
                            self.cmd_has_space = true;
                        }
                        if self.cmd_len < CMD_CAP {
                            self.cmd_buf[self.cmd_len] = b;
                            self.cmd_len += 1;
                        } else {
                            self.cmd_overflow = true;
                        }
                    }
                }
            }
            return;
        }
        if self.steps_closed_root
            && !b.is_ascii_whitespace()
            && b != b'}'
            && b != b','
            && self.dup_cut.is_none()
        {
            self.dup_cut = Some(self.fed - 1);
        }
        match b {
            b'"' => {
                self.in_string = true;
                self.escape = false;
                self.str_is_key = self.expect_key && self.top_is_object();
                self.str_buf_len = 0;
                self.cmd_value = !self.str_is_key && self.cur_key_is(b"cmd");
                self.cmd_len = 0;
                self.cmd_overflow = false;
                self.cmd_has_space = false;
            }
            b'{' => {
                self.push(true);
                self.expect_key = true;
            }
            b'[' => {
                self.push(false);
                self.expect_key = false;
            }
            b'}' | b']' => {
                if self.stack_len == 0 {
                    // Underflow: drift — open up.
                    self.phase = Phase::Tail;
                    return;
                }
                self.stack_len -= 1;
                self.expect_key = false;
                // The only array directly under the root is "steps".
                self.steps_closed_root = b == b']' && self.stack_len == 1;
                if self.stack_len == 0 {
                    // Root object closed: the manifest is complete; any
                    // tail (stop tokens bypass the mask anyway) is Open.
                    self.phase = Phase::Tail;
                }
            }
            b',' => {
                self.expect_key = self.top_is_object();
                self.steps_closed_root = false;
                // `fed` already counts this byte; its offset is fed - 1.
                self.last_comma = self.fed - 1;
            }
            b':' => self.expect_key = false,
            _ => {}
        }
    }

    fn push(&mut self, is_object: bool) {
        if self.stack_len == MAX_DEPTH {
            // Absurd nesting: drift — open up rather than mis-track.
            self.phase = Phase::Tail;
            return;
        }
        self.stack[self.stack_len] = is_object;
        self.seen_keys[self.stack_len] = 0;
        self.stack_len += 1;
    }

    fn top_is_object(&self) -> bool {
        self.stack_len > 0 && self.stack[self.stack_len - 1]
    }

    fn cur_key_is(&self, key: &[u8]) -> bool {
        self.cur_key_len == key.len() && &self.cur_key[..self.cur_key_len] == key
    }
}

// ── Structural shape constraint (2026-11-02) ────────────────────────────
//
// WHY: the compact mask says which TOKENS exist, not in which ORDER.  Board
// 2026-11-01 (0.5B, `agent plan bench 2`) wrote
// `{"name":"check…","cmd":"agent_journal","needs":["…"]"}`: every token a
// mask member, the reply unusable (no `"steps"`, a stray quote).  The fix is
// standard schema-constrained decoding (Outlines / guidance / llama.cpp
// GBNF): an automaton over the exact shape `schema.md` documents, and a token
// is admitted only if all its bytes are legal transitions from here.  Fused
// BPE punctuation (`"},{"`) needs no special case, it is just several bytes.
// Key ORDER is pinned too (name, steps; id, cmd, then expect/needs), which is
// the order the worked example shows.  Whitespace outside strings is refused:
// compact JSON is what the example shows and `] 1` was a real drift.
//
// Same day, from the board bench on this filter: the shape also closes what
// the strict parser rejects anyway, so those replies stop depending on deep
// salvage.  At most `PLAN_MAX_STEPS` steps (item 2 looped 8); ids use
// `taskgraph`'s charset and length, unique (item 6 `"run fw- status"`);
// `needs` names only earlier ids, at most once each (item 7 `run_sshd_9`,
// item 2 needing itself).  The parser accepts forward references; the schema
// says "earlier", and that is also what keeps a plan's order readable.

/// Key positions: which key(s) the automaton accepts next.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ShapeKey {
    Name,
    Steps,
    Id,
    Cmd,
    /// `"expect"` / `"needs"`, each at most once per step.
    Extra,
}

/// String values, by what follows their closing quote.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ShapeValue {
    Name,
    Id,
    Cmd,
    Expect,
    NeedsItem,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ShapeState {
    /// Before the root `{`.
    Start,
    KeyQuote(ShapeKey),
    Key(ShapeKey),
    /// After a key's closing quote; `open` is the byte its value opens with.
    Colon {
        open: u8,
        value: ShapeValue,
    },
    ValueOpen {
        open: u8,
        value: ShapeValue,
    },
    Value(ShapeValue),
    ValueEscape(ShapeValue),
    /// Exactly `,` then this key.
    Comma(ShapeKey),
    /// A step's cmd is written: `,` + an optional key, or `}`.
    StepTail,
    StepOpen,
    NeedsFirst,
    NeedsNext,
    NeedsQuote,
    StepsNext,
    RootClose,
    Done,
}

const SHAPE_SEEN_EXPECT: u8 = 1;
const SHAPE_SEEN_NEEDS: u8 = 2;
/// `taskgraph::MAX_ID`, which also bounds every schema key.
const SHAPE_ID_CAP: usize = 32;

/// The prompt's "Max 6 steps" (`rules.md`), and the console's step cap.
pub const PLAN_MAX_STEPS: usize = 6;

/// `taskgraph::valid_id`'s charset.
const fn shape_id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// The automaton's position.  `Copy` on purpose: the decode loop stages one
/// for `forward_token` (the cursor cannot cross that borrow), and a candidate
/// token is judged on a throwaway copy, with no allocation per step.
#[derive(Copy, Clone, Debug)]
pub struct PlanShape {
    state: ShapeState,
    /// The key, id or needs item being written.
    scratch: [u8; SHAPE_ID_CAP],
    scratch_len: u8,
    /// `SHAPE_SEEN_*` for the current step.
    seen: u8,
    /// Steps opened; the ids of all but the last are in `ids`.
    steps_open: u8,
    ids: [[u8; SHAPE_ID_CAP]; PLAN_MAX_STEPS],
    id_lens: [u8; PLAN_MAX_STEPS],
    /// Bit per earlier id: already named in this step's `needs`.
    needed: u8,
    /// The current string value already holds a byte (empty ones are refused).
    value_started: bool,
    /// The steps array may not close before this many steps were opened
    /// (2026-11-19; 0 = no floor, never above `PLAN_MAX_STEPS`).  The
    /// caller derives it from the request: one per clause that names a
    /// tool.  The grammar only refuses the early `]`; which tool each
    /// further step names is still the model's choice among the routed ones.
    min_steps: u8,
    /// The steps array may not hold more than this many steps (2026-12-17,
    /// step mode: one step per turn; 0 = `PLAN_MAX_STEPS`).  After the
    /// last allowed step's `}` only `]` is legal, so the model cannot emit
    /// a second step.  A floor above it is lowered to it.
    max_steps: u8,
}

impl PlanShape {
    /// Effective ceiling on steps (`max_steps`, 0 = `PLAN_MAX_STEPS`).
    fn step_cap(&self) -> usize {
        match self.max_steps {
            0 => PLAN_MAX_STEPS,
            n => usize::from(n),
        }
    }

    /// Effective floor: `min_steps` never above the ceiling.
    fn step_floor(&self) -> u8 {
        self.min_steps.min(self.step_cap() as u8)
    }

    const fn new() -> Self {
        Self {
            state: ShapeState::Start,
            scratch: [0; SHAPE_ID_CAP],
            scratch_len: 0,
            seen: 0,
            steps_open: 0,
            ids: [[0; SHAPE_ID_CAP]; PLAN_MAX_STEPS],
            id_lens: [0; PLAN_MAX_STEPS],
            needed: 0,
            value_started: false,
            min_steps: 0,
            max_steps: 0,
        }
    }

    /// True iff `piece` is a non-empty run of legal bytes from here.  An
    /// empty piece (a suppressed control token) makes no progress and could
    /// be emitted forever, the same rule as [`prefix_admits`].
    pub fn admits(&self, piece: &[u8]) -> bool {
        if piece.is_empty() {
            return false;
        }
        let mut probe = *self;
        piece.iter().all(|&b| probe.step(b))
    }

    /// True inside the string values with a closed alphabet (ids, needs
    /// items).  Their tokens are mostly quote-free, so the decode loop's
    /// quote-token check cannot judge them: it scans the vocab instead.
    pub fn vocab_scan_now(&self) -> bool {
        matches!(
            self.state,
            ShapeState::Value(ShapeValue::Id | ShapeValue::NeedsItem)
        )
    }

    fn scratch(&self) -> &[u8] {
        &self.scratch[..usize::from(self.scratch_len)]
    }

    fn push_scratch(&mut self, b: u8) {
        self.scratch[usize::from(self.scratch_len)] = b;
        self.scratch_len += 1;
    }

    /// Ids of the steps before the current one, with their `ids` index.
    fn earlier_ids(&self) -> impl Iterator<Item = (usize, &[u8])> {
        let n = usize::from(self.steps_open.saturating_sub(1));
        self.ids[..n]
            .iter()
            .zip(self.id_lens[..n].iter())
            .map(|(id, &len)| &id[..usize::from(len)])
            .enumerate()
    }

    /// The closing quote of the current id: not a repeat, then recorded.
    fn id_closed(&mut self) -> bool {
        if !self.value_started || self.earlier_ids().any(|(_, id)| id == self.scratch()) {
            return false;
        }
        let at = usize::from(self.steps_open) - 1;
        self.ids[at] = self.scratch;
        self.id_lens[at] = self.scratch_len;
        true
    }

    /// The closing quote of a needs item: names an earlier id not yet named.
    fn needs_item_closed(&mut self) -> bool {
        let found = self
            .earlier_ids()
            .find(|(_, id)| *id == self.scratch())
            .map(|(i, _)| i);
        match found {
            Some(i) if self.needed & (1 << i) == 0 => {
                self.needed |= 1 << i;
                true
            }
            _ => false,
        }
    }

    /// Does `self.scratch + b` still start the key at this position?  Keys of
    /// one position never prefix each other, so a match is unambiguous.
    fn key_extends(&self, which: ShapeKey, b: u8) -> bool {
        let so_far = self.scratch();
        let len = so_far.len();
        let extends = |name: &[u8]| name.len() > len && name[..len] == *so_far && name[len] == b;
        match which {
            ShapeKey::Name => extends(b"name"),
            ShapeKey::Steps => extends(b"steps"),
            ShapeKey::Id => extends(b"id"),
            ShapeKey::Cmd => extends(b"cmd"),
            ShapeKey::Extra => {
                (self.seen & SHAPE_SEEN_EXPECT == 0 && extends(b"expect"))
                    // A first step has no earlier id to need.
                    || (self.seen & SHAPE_SEEN_NEEDS == 0
                        && self.steps_open > 1
                        && extends(b"needs"))
            }
        }
    }

    /// The key's closing quote: the next state, or `None` if incomplete.
    fn key_closed(&mut self, which: ShapeKey) -> Option<ShapeState> {
        let scratch = self.scratch;
        let key = &scratch[..usize::from(self.scratch_len)];
        let (open, value) = match (which, key) {
            (ShapeKey::Name, b"name") => (b'"', ShapeValue::Name),
            // The two array keys: `value` is unused, `[` routes on `open`.
            (ShapeKey::Steps, b"steps") => (b'[', ShapeValue::Name),
            (ShapeKey::Id, b"id") => (b'"', ShapeValue::Id),
            (ShapeKey::Cmd, b"cmd") => (b'"', ShapeValue::Cmd),
            (ShapeKey::Extra, b"expect") => {
                self.seen |= SHAPE_SEEN_EXPECT;
                (b'"', ShapeValue::Expect)
            }
            (ShapeKey::Extra, b"needs") => {
                self.seen |= SHAPE_SEEN_NEEDS;
                (b'[', ShapeValue::NeedsItem)
            }
            _ => return None,
        };
        Some(ShapeState::Colon { open, value })
    }

    fn key_quote(&mut self, which: ShapeKey) -> ShapeState {
        self.scratch_len = 0;
        ShapeState::Key(which)
    }

    fn value_quote(&mut self, value: ShapeValue) -> ShapeState {
        self.value_started = false;
        self.scratch_len = 0;
        ShapeState::Value(value)
    }

    /// Advance over one byte; `false` (state unchanged) if it is illegal.
    fn step(&mut self, b: u8) -> bool {
        let next = match (self.state, b) {
            (ShapeState::Start, b'{') => ShapeState::KeyQuote(ShapeKey::Name),
            // Only the marker's newline can precede the root object.
            (ShapeState::Start, b) if b.is_ascii_whitespace() => ShapeState::Start,
            (ShapeState::KeyQuote(k), b'"') => self.key_quote(k),
            (ShapeState::Key(k), b'"') => match self.key_closed(k) {
                Some(s) => s,
                None => return false,
            },
            (ShapeState::Key(k), b) => {
                if !self.key_extends(k, b) {
                    return false;
                }
                self.push_scratch(b);
                ShapeState::Key(k)
            }
            (ShapeState::Colon { open, value }, b':') => ShapeState::ValueOpen { open, value },
            (ShapeState::ValueOpen { open, value }, b) if b == open => match (open, value) {
                (b'[', ShapeValue::NeedsItem) => ShapeState::NeedsFirst,
                (b'[', _) => ShapeState::StepOpen,
                _ => self.value_quote(value),
            },
            (ShapeState::Value(ShapeValue::Id), b'"') => {
                if !self.id_closed() {
                    return false;
                }
                ShapeState::Comma(ShapeKey::Cmd)
            }
            (ShapeState::Value(ShapeValue::Id), b) => {
                if !shape_id_byte(b) || usize::from(self.scratch_len) == SHAPE_ID_CAP {
                    return false;
                }
                self.value_started = true;
                self.push_scratch(b);
                ShapeState::Value(ShapeValue::Id)
            }
            (ShapeState::Value(ShapeValue::NeedsItem), b'"') => {
                if !self.needs_item_closed() {
                    return false;
                }
                ShapeState::NeedsNext
            }
            (ShapeState::Value(ShapeValue::NeedsItem), b) => {
                let so_far = self.scratch();
                let len = so_far.len();
                let extends = self
                    .earlier_ids()
                    .any(|(_, id)| id.len() > len && id[..len] == *so_far && id[len] == b);
                if !extends {
                    return false;
                }
                self.push_scratch(b);
                ShapeState::Value(ShapeValue::NeedsItem)
            }
            (ShapeState::Value(v), b'\\') => {
                self.value_started = true;
                ShapeState::ValueEscape(v)
            }
            (ShapeState::ValueEscape(v), _) => ShapeState::Value(v),
            (ShapeState::Value(v), b'"') => {
                if !self.value_started {
                    return false;
                }
                match v {
                    ShapeValue::Name => ShapeState::Comma(ShapeKey::Steps),
                    ShapeValue::Cmd | ShapeValue::Expect => ShapeState::StepTail,
                    // Taken by the arms above; never reached.
                    ShapeValue::Id | ShapeValue::NeedsItem => return false,
                }
            }
            (ShapeState::Value(v), _) => {
                self.value_started = true;
                ShapeState::Value(v)
            }
            (ShapeState::Comma(k), b',') => ShapeState::KeyQuote(k),
            (ShapeState::StepTail, b',') if self.seen != SHAPE_SEEN_EXPECT | SHAPE_SEEN_NEEDS => {
                ShapeState::KeyQuote(ShapeKey::Extra)
            }
            (ShapeState::StepTail, b'}') => ShapeState::StepsNext,
            (ShapeState::StepOpen, b'{') => {
                self.seen = 0;
                self.needed = 0;
                self.steps_open += 1;
                ShapeState::KeyQuote(ShapeKey::Id)
            }
            (ShapeState::NeedsFirst | ShapeState::NeedsQuote, b'"') => {
                self.value_quote(ShapeValue::NeedsItem)
            }
            (ShapeState::NeedsFirst | ShapeState::NeedsNext, b']') => ShapeState::StepTail,
            // Only while an earlier id is left to name, or the item starves.
            (ShapeState::NeedsNext, b',')
                if self.earlier_ids().any(|(i, _)| self.needed & (1 << i) == 0) =>
            {
                ShapeState::NeedsQuote
            }
            (ShapeState::StepsNext, b',') if usize::from(self.steps_open) < self.step_cap() => {
                ShapeState::StepOpen
            }
            (ShapeState::StepsNext, b']') if self.steps_open >= self.step_floor() => {
                ShapeState::RootClose
            }
            (ShapeState::RootClose, b'}') => ShapeState::Done,
            (ShapeState::Done, b) if b.is_ascii_whitespace() => ShapeState::Done,
            _ => return false,
        };
        self.state = next;
        true
    }
}

impl PlanCursor<'_> {
    /// The automaton position to judge the NEXT token against, or `None`
    /// when there is nothing to enforce: before the reply marker resolves
    /// (a `PLAN`/`ANSWER` split), on an `ANSWER`/tail, or once an illegal
    /// byte was fed.  That last case is the old flat mask, never a wedge.
    pub fn shape_snapshot(&self) -> Option<PlanShape> {
        match self.phase {
            Phase::PreJson | Phase::Json if !self.shape_broken => Some(self.shape),
            _ => None,
        }
    }

    /// 0-based ordinal of the step the cursor is inside, for the per-step
    /// tool pin (2026-12-18).  `None` before the first step opens, outside
    /// the manifest, or once the automaton lost track (`shape_broken`): a
    /// pin applied to the wrong step would be worse than none.
    pub fn step_index(&self) -> Option<usize> {
        if self.phase != Phase::Json || self.shape_broken {
            return None;
        }
        usize::from(self.shape.steps_open).checked_sub(1)
    }

    /// An illegal byte reached the cursor (shape filter off, or a step that
    /// fell back to the unfiltered mask).
    pub fn shape_broken(&self) -> bool {
        self.shape_broken
    }

    /// True when the NEXT token sits right after a COMPLETE `"cmd"` tool
    /// name with no argument started.  Such a step is Open so a space-leading
    /// argument token stays emittable, which also let the rest of the vocab
    /// glue onto the name (board 2026-11-01: `history` + `-log-review`, an
    /// unresolved head that cost a full retry).  Only a token leading with a
    /// space or the closing quote can follow; the decode loop bans the rest.
    /// A name that also prefixes a longer one stays restricted instead, where
    /// [`prefix_admits`] already applies this rule.
    pub fn cmd_head_complete_now(&self) -> bool {
        self.phase == Phase::Json
            && self.in_string
            && !self.str_is_key
            && self.cmd_value
            && !self.cmd_has_space
            && !self.cmd_overflow
            && self.cmd_len > 0
            && !self.cmd_restricted()
            && self
                .tools
                .iter()
                .any(|n| n.as_bytes() == &self.cmd_buf[..self.cmd_len])
    }
}

impl Default for PlanCursor<'_> {
    fn default() -> Self {
        Self::new(&[])
    }
}
