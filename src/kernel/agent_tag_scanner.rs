//! Streaming tag scanner for the agent-control protocol.
//!
//! Kept as a **leaf module** (no kernel imports, no driver imports)
//! so host tests can `#[path]`-mount it and exercise the tag-transition
//! state machine on synthetic byte streams.  The scanner emits bytes
//! via a caller-supplied closure; `cli.rs` plugs in a UART-backed
//! closure that does the ANSI normalisation, but tests pass a
//! `|bytes| out.extend_from_slice(bytes)` and inspect the captured
//! `Vec<u8>`.
//!
//! Tags recognised (see [`AGENT_TAGS`]):
//!
//! * `<task>` — declared goal at the start of a chain; magenta
//! * `<thinking>` / `<think>` — private chain-of-thought; dim gray
//! * `<plan>` — committed multi-step plan; cyan
//! * `<action>` — next executable step; yellow
//! * `<observation>` — tool-result echo; light gray
//! * `<reflection>` — post-action self-review; dim cyan
//! * `<answer>` — final visible reply; bright cyan (default body)
//! * `<summary>` — closing recap of what was attempted; magenta
//!
//! Recommended ordering for a full agent cycle:
//!   `<task>` → `<thinking>` → `<plan>` → `<action>` → `<observation>`
//!   → `<reflection>` → `<answer>` → `<summary>`
//! Tags are optional; missing ones are fine.  `<task>` and `<summary>`
//! bookend the work with matching magenta so the operator can see
//! the boundaries of one logical agent turn in a long stream.
//!
//! Each tag toggles a styled region.  When a tag's `capture` flag is
//! set, the bytes between its open and close are buffered into a
//! [`TagCapture`] record; `take_captures()` drains the list at end-of-
//! stream so the caller can audit the bodies (`<action>`) or persist
//! them (`<plan>` → AI memory).
//!
//! Nested tags are NOT supported: opening tag `B` while inside tag `A`
//! is treated as plain text inside `A`.  The model's system prompt
//! tells it not to nest; this rule keeps the state machine to a
//! single `Option<u8>` and the capture buffer to a single `Vec<u8>`.

#![allow(dead_code)]

use alloc::vec::Vec;

// ────────────────────────────────────────────────────────────────────────
// Tag registry
// ────────────────────────────────────────────────────────────────────────

/// Static descriptor for an agent-control tag the renderer recognises.
pub struct TagSpec {
    pub open: &'static [u8],
    pub close: &'static [u8],
    /// One-time status notice emitted on first entry (e.g.
    /// `"console: reasoning..."`).  Empty = silent.
    pub announce: &'static str,
    /// ANSI escape written at the start of the region.  The scanner
    /// always writes `\x1b[0m\r\n` before this so the style is fresh.
    pub ansi_open: &'static [u8],
    /// Optional bracketed label at the start of the region (e.g.
    /// `"[plan] "`).  Empty = none.
    pub label: &'static [u8],
    /// Short stable name (no angle brackets) used in `TagCapture` and
    /// downstream audit-log resource strings.
    pub name: &'static str,
    /// When `true`, bytes emitted inside this region are buffered into
    /// a `TagCapture` and made available via `take_captures()`.
    pub capture: bool,
}

pub const AGENT_TAGS: &[TagSpec] = &[
    TagSpec {
        open: b"<task>",
        close: b"</task>",
        announce: "console: task...",
        ansi_open: b"\x1b[35m", // magenta — distinct from plan/action so the
        // operator can see at a glance which step the
        // agent thinks it is on
        label: b"[task] ",
        name: "task",
        capture: true, // the agent's declared goal is an audit-worthy commitment
    },
    TagSpec {
        open: b"<thinking>",
        close: b"</thinking>",
        announce: "console: reasoning...",
        ansi_open: b"\x1b[2;37m", // dim gray
        label: b"[thinking] ",
        name: "thinking",
        // Capture thinking content for the optional hash-only audit
        // entry in cli.rs — the bytes are large but bounded by
        // TAG_CAPTURE_MAX_BYTES, and only the CRC32 hash lands in the
        // audit chain (not the reasoning text itself).
        capture: true,
    },
    TagSpec {
        open: b"<think>",
        close: b"</think>",
        announce: "console: reasoning...",
        ansi_open: b"\x1b[2;37m",
        label: b"[thinking] ",
        name: "thinking", // alias renders as canonical name
        capture: true,
    },
    TagSpec {
        // <thought> — the model's read of what the operator actually
        // wants.  Distinct from <thinking>/<think>: those are step-by-step
        // reasoning; <thought> is intent-understanding before reasoning
        // begins.  Captured so the agent can introspect "what did I think
        // the user wanted?" on the next turn.
        open: b"<thought>",
        close: b"</thought>",
        announce: "console: understanding...",
        ansi_open: b"\x1b[2;94m", // dim blue — separates from gray <thinking>
        label: b"[intent] ",
        name: "thought",
        capture: true,
    },
    TagSpec {
        // <reasoning> — the explicit decomposition step the remote model
        // emits between <thought> (intent) and <answer> (output).  Same
        // visual category as thinking, but a separate capture lane so the
        // audit chain can store the chain-of-thought separately from the
        // model's broader stream-of-consciousness.
        open: b"<reasoning>",
        close: b"</reasoning>",
        announce: "console: reasoning...",
        ansi_open: b"\x1b[2;37m", // dim gray
        label: b"[reasoning] ",
        name: "reasoning",
        capture: true,
    },
    TagSpec {
        open: b"<plan>",
        close: b"</plan>",
        announce: "console: planning...",
        ansi_open: b"\x1b[36m", // cyan
        label: b"[plan] ",
        name: "plan",
        capture: true,
    },
    TagSpec {
        open: b"<action>",
        close: b"</action>",
        announce: "console: acting...",
        ansi_open: b"\x1b[33m", // yellow
        label: b"[action] ",
        name: "action",
        capture: true,
    },
    TagSpec {
        open: b"<observation>",
        close: b"</observation>",
        announce: "",
        ansi_open: b"\x1b[37m", // light gray
        label: b"[obs] ",
        name: "observation",
        capture: false,
    },
    TagSpec {
        open: b"<reflection>",
        close: b"</reflection>",
        announce: "console: reflecting...",
        ansi_open: b"\x1b[2;36m", // dim cyan
        label: b"[reflection] ",
        name: "reflection",
        capture: true,
    },
    TagSpec {
        open: b"<answer>",
        close: b"</answer>",
        announce: "console: answer...",
        ansi_open: b"\x1b[96m", // bright cyan (matches default body)
        label: b"",
        name: "answer",
        capture: false,
    },
    TagSpec {
        open: b"<summary>",
        close: b"</summary>",
        announce: "console: summary...",
        ansi_open: b"\x1b[35m", // magenta — bookends the task: same color as
        // the opening <task>, so the rendered stream
        // visually wraps the work between matching
        // styled regions
        label: b"[summary] ",
        name: "summary",
        // Capture so the audit chain records the agent's own recap
        // and AI memory persists it for the next cycle's recall.
        capture: true,
    },
];

/// Conservative upper bound on the longest tag the scanner has to
/// buffer to detect a tag split across two streamed token chunks.
/// `</observation>` is 14 bytes — 16 gives a margin for future tags.
pub const AGENT_TAG_MAX_LEN: usize = 16;

/// Per-tag cap on captured bytes.  Bounds worst-case heap allocation
/// against a runaway model that never closes a tag.
pub const TAG_CAPTURE_MAX_BYTES: usize = 4096;

/// ANSI sequence the scanner writes before entering or after exiting
/// a styled region.  The trailing `\r\n` starts the region on a fresh
/// line so the label doesn't fight whatever the model just printed.
pub const ANSI_RESET_NEWLINE: &[u8] = b"\x1b[0m\r\n";

/// Default styling for "outside any tag" — bright cyan, same as the
/// pre-refactor body color so plain (untagged) model output renders
/// unchanged.
pub const ANSI_DEFAULT_BODY: &[u8] = b"\x1b[96m";

// ────────────────────────────────────────────────────────────────────────
// Captures
// ────────────────────────────────────────────────────────────────────────

/// One captured tag region.
pub struct TagCapture {
    /// Canonical tag identifier from `TagSpec.name` (e.g. `"plan"`).
    pub name: &'static str,
    /// Bytes that appeared between the open and close tags, capped at
    /// `TAG_CAPTURE_MAX_BYTES`.
    pub content: Vec<u8>,
    /// `true` if the content was truncated at the cap.
    pub truncated: bool,
}

// ────────────────────────────────────────────────────────────────────────
// Scanner state machine
// ────────────────────────────────────────────────────────────────────────

const _: () = assert!(
    AGENT_TAGS.len() <= 32,
    "AgentTagScanner.announced is a u32 bitset — widen the type before exceeding 32 tags",
);

/// Streaming state machine that recognises agent-control tags and
/// emits the surrounding bytes (plus ANSI styling, labels, and
/// one-time announcements) through a caller-supplied sink closure.
pub struct AgentTagScanner {
    /// Index into `AGENT_TAGS` when inside a tag region, else `None`.
    inside: Option<u8>,
    /// Buffered bytes the scanner is still inspecting for tag boundaries.
    pending: Vec<u8>,
    /// Bit `i` = announcement for `AGENT_TAGS[i]` already fired this stream.
    announced: u32,
    /// Captures collected when traversing `capture=true` tags.
    captures: Vec<TagCapture>,
    /// In-progress capture body for the currently-open tag.
    active_capture: Vec<u8>,
}

impl Default for AgentTagScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentTagScanner {
    pub fn new() -> Self {
        Self {
            inside: None,
            pending: Vec::with_capacity(64),
            announced: 0,
            captures: Vec::new(),
            active_capture: Vec::new(),
        }
    }

    /// Drain captured tag regions.  Caller invokes after `flush()` to
    /// audit-log / persist the bodies.  Leaves the scanner empty so
    /// it can be reused for the next chat turn.
    pub fn take_captures(&mut self) -> Vec<TagCapture> {
        core::mem::take(&mut self.captures)
    }

    /// Process one streamed chunk.  Looks for the next tag transition
    /// in the buffered + new bytes, emits the surrounding bytes via
    /// `sink`, updates state on each open/close, and holds back only
    /// the trailing bytes that could form an incomplete tag prefix.
    ///
    /// **Real-time streaming**: the previous behaviour held back up to
    /// `AGENT_TAG_MAX_LEN` (16) bytes unconditionally so that a tag
    /// split across two chunks could be detected on the next call.
    /// On a token stream where each token is 1–5 bytes, that was a
    /// constant ~3–5 token latency between generation and display —
    /// the operator saw output "burst" in chunks instead of streaming
    /// smoothly.  The fix: only hold back from the LAST `<` that has
    /// no `>` after it (that's the only position where an incomplete
    /// tag could plausibly start).  If pending has no such `<`, emit
    /// everything immediately — plain prose now flows token-by-token.
    pub fn feed<F: FnMut(&[u8])>(&mut self, new_bytes: &[u8], sink: &mut F) {
        self.pending.extend_from_slice(new_bytes);
        while let Some((idx, tag_i, is_close)) = self.next_transition() {
            if idx > 0 {
                let prefix: Vec<u8> = self.pending[..idx].to_vec();
                self.emit(&prefix, sink);
            }
            let tag_len = if is_close {
                AGENT_TAGS[tag_i].close.len()
            } else {
                AGENT_TAGS[tag_i].open.len()
            };
            self.pending.drain(..idx + tag_len);
            self.apply_transition(tag_i, is_close, sink);
        }
        // Compute the safe-to-emit prefix: everything up to the last
        // candidate-tag start.  See `flushable_prefix_len` for the
        // exact rule.
        let safe = flushable_prefix_len(&self.pending);
        if safe > 0 {
            let emit: Vec<u8> = self.pending[..safe].to_vec();
            self.pending.drain(..safe);
            self.emit(&emit, sink);
        }
    }

    /// End-of-stream: drain any remaining buffered bytes and reset
    /// styling so an unterminated tag region doesn't leak its color.
    pub fn flush<F: FnMut(&[u8])>(&mut self, sink: &mut F) {
        if !self.pending.is_empty() {
            let tail: Vec<u8> = core::mem::take(&mut self.pending);
            self.emit(&tail, sink);
        }
        if self.inside.is_some() {
            sink(b"\x1b[0m");
        }
    }

    // ── Internals ─────────────────────────────────────────────────────

    fn emit<F: FnMut(&[u8])>(&mut self, bytes: &[u8], sink: &mut F) {
        if bytes.is_empty() {
            return;
        }
        if let Some(i) = self.inside {
            if AGENT_TAGS[i as usize].capture && self.active_capture.len() < TAG_CAPTURE_MAX_BYTES {
                let room = TAG_CAPTURE_MAX_BYTES - self.active_capture.len();
                let take = bytes.len().min(room);
                self.active_capture.extend_from_slice(&bytes[..take]);
            }
        }
        sink(bytes);
    }

    fn next_transition(&self) -> Option<(usize, usize, bool)> {
        if let Some(i) = self.inside {
            let spec = &AGENT_TAGS[i as usize];
            find_subsequence(&self.pending, spec.close).map(|off| (off, i as usize, true))
        } else {
            let mut best: Option<(usize, usize)> = None;
            for (i, spec) in AGENT_TAGS.iter().enumerate() {
                if let Some(off) = find_subsequence(&self.pending, spec.open) {
                    match best {
                        Some((b_off, _)) if b_off <= off => {}
                        _ => best = Some((off, i)),
                    }
                }
            }
            best.map(|(off, i)| (off, i, false))
        }
    }

    fn apply_transition<F: FnMut(&[u8])>(&mut self, tag_i: usize, is_close: bool, sink: &mut F) {
        if is_close {
            if AGENT_TAGS[tag_i].capture {
                let truncated = self.active_capture.len() >= TAG_CAPTURE_MAX_BYTES;
                let content = core::mem::take(&mut self.active_capture);
                self.captures.push(TagCapture {
                    name: AGENT_TAGS[tag_i].name,
                    content,
                    truncated,
                });
            }
            self.inside = None;
            sink(ANSI_RESET_NEWLINE);
            sink(ANSI_DEFAULT_BODY);
        } else {
            // Fresh open: defensive clear of `active_capture` even
            // though `apply_transition(is_close=false)` is only ever
            // called when we're OUTSIDE any tag (the scanner's
            // `next_transition` only looks for opens in the None-state
            // branch).  This zeroes any residue from an earlier
            // truncated chat in case the scanner instance is reused.
            //
            // Note: V1 does NOT support nested tags.  Once we're
            // inside `<plan>`, an inner `<plan>` is plain text in the
            // active region — pinned by the
            // `nested_open_tag_is_treated_as_plain_text` host test.
            self.active_capture.clear();
            self.inside = Some(tag_i as u8);
            sink(ANSI_RESET_NEWLINE);
            let bit = 1u32 << tag_i;
            if (self.announced & bit) == 0 {
                let msg = AGENT_TAGS[tag_i].announce;
                if !msg.is_empty() {
                    sink(msg.as_bytes());
                    sink(b"\r\n");
                }
                self.announced |= bit;
            }
            sink(AGENT_TAGS[tag_i].ansi_open);
            if !AGENT_TAGS[tag_i].label.is_empty() {
                sink(AGENT_TAGS[tag_i].label);
            }
        }
    }
}

/// Return the number of bytes from the start of `pending` that are
/// safe to emit immediately without risking truncating an incomplete
/// tag.  Rule: scan backwards for the last `<` that has no `>` after
/// it; that position is the only place where a partial tag could
/// plausibly start.  Hold back from there.  If no such `<` exists
/// (the common case for plain prose), the entire buffer is safe.
///
/// The cap at `AGENT_TAG_MAX_LEN` distance prevents an isolated `<`
/// from stalling the stream forever — if a `<` has been waiting in
/// the buffer for more than 16 bytes without a tag completing, we
/// give up on it and emit everything.  That handles models that emit
/// `<` in prose (e.g. `<= 3 sentences`).
fn flushable_prefix_len(pending: &[u8]) -> usize {
    // Iterate backwards so we find the LAST `<`.
    for i in (0..pending.len()).rev() {
        if pending[i] == b'<' {
            // A `>` after this `<` means the tag-like sequence is
            // complete in the buffer.  Either it matched (caught by
            // next_transition above) or it's an unknown tag — either
            // way safe to emit.
            if pending[i + 1..].contains(&b'>') {
                return pending.len();
            }
            // No `>` follows.  If the `<` is older than
            // AGENT_TAG_MAX_LEN bytes from the end, it's stale — no
            // known tag is that long.  Give up and emit everything.
            if pending.len() - i > AGENT_TAG_MAX_LEN {
                return pending.len();
            }
            return i;
        }
    }
    // No `<` at all in pending.
    pending.len()
}

/// Linear substring search.  O(n·m) but `pending` is bounded by tag
/// chunks (typically < 1 KiB) and `needle` is ≤ `AGENT_TAG_MAX_LEN`,
/// so this is fast enough that pulling in `memchr` isn't worth it.
fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    for i in 0..=last {
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
    }
    None
}
