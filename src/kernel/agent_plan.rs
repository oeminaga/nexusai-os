//! Planning core: routed plan-prompt assembly (over `plan_template`),
//! `ANSWER`/`PLAN` reply extraction, per-step tool allow-listing,
//! run-report synthesis, and executable-skill `${param}` substitution.
//!
//! Pure module: only `alloc`/`core` plus sibling modules — `taskgraph`
//! (for `DagManifest`, `StepOutcome`, `MAX_MANIFEST_BYTES`),
//! `plan_template`, and the `agent_registry` / `agent_router` /
//! `agent_manifest` data types — no drivers, no statics, no `unsafe`, no
//! recursion, no panics reachable from any public function. The planner
//! prompt TEXT is data (`.agents/nexusai/prompts/planner/`, served by
//! `prompts.rs`); nothing here is prompt prose. `extract_plan` never parses JSON itself;
//! `taskgraph::parse_manifest` remains the only JSON parser in the
//! pipeline. See docs/superpowers/specs/2026-08-23-agent-v2-plan-dag-design.md.
//!
//! Host tests mount this file verbatim next to `graph.rs`/`taskgraph.rs`
//! (same nested-sibling `#[path]` trick as `kernel_dag_host`).

use alloc::string::{String, ToString};

use super::taskgraph;

/// Result of scanning a model reply for the `ANSWER`/`PLAN` protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanDecision<'a> {
    /// Direct answer text (trimmed, non-empty).
    Answer(&'a str),
    /// The `{...}` JSON span following a `PLAN` marker — NOT parsed or
    /// validated here; feed it to `taskgraph::parse_manifest`.
    Plan(&'a str),
    /// No recognizable marker, or a marker with no usable payload.
    Malformed,
}

enum Marker {
    Answer,
    Plan,
}

/// Scan `reply` line by line for the first line whose trimmed content
/// is exactly `"ANSWER"` or `"PLAN"` (case-sensitive). Returns the
/// marker kind and the byte offset of the text immediately following
/// that line (after its newline, or end-of-string if the marker line
/// is the last line).
fn find_marker(reply: &str) -> Option<(Marker, usize)> {
    let bytes = reply.as_bytes();
    let len = bytes.len();
    let mut line_start = 0usize;
    let mut i = 0usize;
    loop {
        if i == len || bytes[i] == b'\n' {
            let line = &reply[line_start..i];
            let trimmed = strip_marker_decoration(line);
            let after = if i < len { i + 1 } else { i };
            if trimmed.eq_ignore_ascii_case("ANSWER") {
                return Some((Marker::Answer, after));
            }
            if trimmed.eq_ignore_ascii_case("PLAN") {
                return Some((Marker::Plan, after));
            }
            if i == len {
                return None;
            }
            line_start = i + 1;
        }
        i += 1;
    }
}

/// Strip the Markdown/punctuation decoration small models wrap markers
/// in — `**PLAN**`, `## PLAN`, `` `PLAN` ``, `PLAN:` — so a reply whose
/// content is perfectly good is not thrown away over its envelope
/// (2026-08-24 board bench: `malformed` verdicts on decorated markers).
/// Deliberately narrow: the line must reduce to exactly the marker word,
/// so prose like "here is the plan" still does NOT match, and everything
/// after the marker is validated by the unchanged strict parser.
fn strip_marker_decoration(line: &str) -> &str {
    line.trim()
        .trim_matches(|c: char| matches!(c, '*' | '#' | '`' | '_' | ':' | '-' | ' ' | '\t'))
}

/// Find the first `{` in `s` and its balanced matching `}`, treating
/// quoted JSON strings (taskgraph grammar: printable ASCII, escapes
/// `\"` `\\` `\/`) as opaque so braces inside string values never
/// affect nesting. Returns byte offsets `(start, end)` such that
/// `s[start..end]` is the whole `{...}` span (`end` exclusive, i.e.
/// one past the matching `}`). Any Markdown code fence around the
/// JSON (``` ```json etc.) is skipped automatically since it contains
/// no `{`/`}`/`"` bytes — no separate fence-stripping pass is needed.
fn find_balanced_braces(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{')?;
    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if b == b'\\' {
                i += 2; // skip the escaped byte unconditionally
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((start, i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract the model's decision from a raw reply: an `ANSWER` line
/// followed by trimmed answer text, or a `PLAN` line followed by the
/// first balanced `{...}` span. Never parses JSON.
pub fn extract_plan(reply: &str) -> PlanDecision<'_> {
    match find_marker(reply) {
        // No marker at all: a model that emitted a bare manifest (no
        // `PLAN` line) still gave us something the STRICT parser can
        // judge, so recover the JSON span rather than discarding a
        // usable plan.  Requires a `"steps"` key so arbitrary prose
        // containing braces is not mistaken for a manifest; the span
        // then goes through the same parse -> step cap -> tools-allowed
        // gauntlet as any other plan, so this loosens the ENVELOPE only.
        None => match find_balanced_braces(reply) {
            Some((s, e)) if reply[s..e].contains("\"steps\"") => PlanDecision::Plan(&reply[s..e]),
            _ => PlanDecision::Malformed,
        },
        Some((Marker::Answer, after)) => {
            let rest = reply[after..].trim();
            if rest.is_empty() {
                PlanDecision::Malformed
            } else {
                PlanDecision::Answer(rest)
            }
        }
        Some((Marker::Plan, after)) => match find_balanced_braces(&reply[after..]) {
            Some((s, e)) => PlanDecision::Plan(&reply[after + s..after + e]),
            None => PlanDecision::Malformed,
        },
    }
}

/// `answer` without a copy of the prompt's own description of the ANSWER
/// form in front ("" when nothing else is left).  Board 2026-12-22: the 0.5B
/// planner answered "how much memory is free" with "followed by the answer
/// text.", the words that stand after `ANSWER` in the prompt, and they were
/// printed as the answer.  Read from the prompt, not repeated here: the
/// prompt text is data and may change.
#[must_use]
pub fn strip_answer_form<'a>(answer: &'a str, prompt: &str) -> &'a str {
    let bare = |s: &str| {
        s.trim()
            .trim_end_matches(['.', ':', '!'])
            .trim_end()
            .to_ascii_lowercase()
    };
    let (head, tail) = answer.trim().split_once('\n').unwrap_or((answer, ""));
    let head = bare(head);
    let mut after_marker = false;
    for line in prompt.lines() {
        let same_line = line.split("ANSWER ").skip(1).any(|rest| bare(rest) == head);
        if !head.is_empty() && (same_line || (after_marker && bare(line) == head)) {
            return tail.trim();
        }
        after_marker = line.trim() == "ANSWER";
    }
    answer
}

/// Repair a manifest the model left UNCLOSED and write it to `out`.
///
/// Board bench 2026-08-24 request 4: the model emitted a fully correct
/// two-step manifest — both tools valid — and simply omitted the final
/// `}`.  `find_balanced_braces` needs balance, so a plan that was right
/// in every way that matters scored `malformed`.  This closes any
/// still-open `{`/`[` at end of input, in the order they were opened.
///
/// Deliberately narrow: it only APPENDS closers.  It never edits, fills,
/// or guesses content, and the result still runs the full strict
/// parse -> step cap -> tools-allowed gauntlet, so a repair that guessed
/// wrong is rejected downstream exactly like any other bad manifest.
/// Requires a `"steps"` key so prose containing a stray brace is not
/// "repaired" into a fake manifest.
///
/// Returns false when the span is already balanced (nothing to do), has
/// no `{`, or lacks `"steps"`.
pub fn repair_truncated_manifest(reply: &str, out: &mut String) -> bool {
    let bytes = reply.as_bytes();
    let Some(start) = bytes.iter().position(|&b| b == b'{') else {
        return false;
    };
    // Stack of the opening delimiters still awaiting a closer.  6 steps
    // of nesting is the manifest's own ceiling; anything deeper is not a
    // manifest we would accept anyway.
    let mut stack = [0u8; 32];
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &b in &bytes[start..] {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                if depth >= stack.len() {
                    return false;
                }
                stack[depth] = b;
                depth += 1;
            }
            b'}' | b']' => {
                let want = if b == b'}' { b'{' } else { b'[' };
                if depth == 0 || stack[depth - 1] != want {
                    // Mismatched closer: this is not a truncation, it is
                    // a malformed document.  Leave it to the parser.
                    return false;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    // Unterminated string or nothing missing -> not a repair we make.
    if in_string || depth == 0 {
        return false;
    }
    let span = &reply[start..];
    if !span.contains("\"steps\"") {
        return false;
    }
    out.push_str(span.trim_end());
    for i in (0..depth).rev() {
        out.push(if stack[i] == b'{' { '}' } else { ']' });
    }
    true
}

/// Upper bound on balanced top-level spans scanned by the deep salvage —
/// a small model in a repetition loop can emit hundreds of objects, and
/// the manifest's own 64-step ceiling makes more than this pointless.
const MAX_REPAIR_SPANS: usize = 16;

/// Mirrors `taskgraph`'s private `MAX_CMD` (256): salvaged `cmd` values
/// longer than this would fail the strict parser anyway, so they are
/// skipped rather than truncated (a truncated command is a WRONG command).
const MAX_REPAIR_CMD: usize = 256;

/// All balanced top-level `{...}` spans in `s`, in byte order, capped at
/// [`MAX_REPAIR_SPANS`].  Reuses the string-aware brace matcher so braces
/// inside string values never affect nesting.
fn balanced_spans(s: &str) -> alloc::vec::Vec<(usize, usize)> {
    let mut spans = alloc::vec::Vec::new();
    let mut from = 0usize;
    while spans.len() < MAX_REPAIR_SPANS {
        let Some((a, b)) = find_balanced_braces(&s[from..]) else {
            break;
        };
        spans.push((from + a, from + b));
        from += b;
    }
    spans
}

/// Extract every `"<key>": "<value>"` string value in `span`, in byte
/// order.  Escape handling matches the taskgraph grammar (`\"` `\\` `\/`);
/// any other escape, a control byte, or a value over `max_val` bytes
/// aborts THAT value only — one poisoned string must not discard the
/// well-formed commands around it.  Keys are matched as exact quoted
/// names followed by `:` (whitespace tolerated), so `"needs"` entries can
/// never be mistaken for a `"cmd"`.
fn extract_string_values(span: &str, key: &str, max_val: usize, out: &mut alloc::vec::Vec<String>) {
    let mut at = alloc::vec::Vec::new();
    extract_string_values_at(span, key, max_val, &mut at);
    out.extend(at.into_iter().map(|(_, v)| v));
}

/// Position-recording variant of [`extract_string_values`]: each entry is
/// `(byte offset of the key match, value)`.  The repair pass needs
/// positions to fold an `"args"` payload into the `"cmd"` that precedes it.
fn extract_string_values_at(
    span: &str,
    key: &str,
    max_val: usize,
    out: &mut alloc::vec::Vec<(usize, String)>,
) {
    let bytes = span.as_bytes();
    let mut pat = alloc::vec::Vec::with_capacity(key.len() + 2);
    pat.push(b'"');
    pat.extend_from_slice(key.as_bytes());
    pat.push(b'"');
    let mut i = 0usize;
    while i + pat.len() < bytes.len() {
        if bytes[i..].starts_with(&pat) {
            let mut j = i + pat.len();
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b':' {
                j += 1;
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    j += 1;
                    let mut val = String::new();
                    // The value is assembled from slices of the ORIGINAL
                    // span (valid UTF-8) with only the three ASCII escapes
                    // substituted — pushing bytes one at a time would
                    // mis-encode multi-byte chars (`b as char` is Latin-1).
                    let mut seg_start = j;
                    let mut ok = true;
                    while j < bytes.len() {
                        let b = bytes[j];
                        if b == b'"' {
                            break;
                        }
                        if b == b'\\' {
                            // Only the three escapes the taskgraph grammar
                            // accepts; anything else poisons the value.
                            // All three substitutes are ASCII, and UTF-8
                            // continuation bytes are >= 0x80, so neither the
                            // quote nor the backslash can appear inside a
                            // multi-byte sequence — every slice boundary
                            // here is a char boundary.
                            match bytes.get(j + 1) {
                                Some(b'"') => {
                                    val.push_str(&span[seg_start..j]);
                                    val.push('"');
                                }
                                Some(b'\\') => {
                                    val.push_str(&span[seg_start..j]);
                                    val.push('\\');
                                }
                                Some(b'/') => {
                                    val.push_str(&span[seg_start..j]);
                                    val.push('/');
                                }
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                            j += 2;
                            seg_start = j;
                            continue;
                        }
                        if !(0x20..=0x7e).contains(&b) {
                            // Same alphabet as the strict grammar
                            // (`taskgraph` Cursor::string accepts
                            // 0x20..=0x7e only): a value with any other
                            // byte could never survive the downstream
                            // parse, so the value is poisoned here rather
                            // than carried into a doomed manifest.
                            ok = false;
                            break;
                        }
                        j += 1;
                    }
                    if j >= bytes.len() {
                        ok = false; // unterminated string
                    } else {
                        val.push_str(&span[seg_start..j]);
                    }
                    if ok && !val.is_empty() && val.len() <= max_val {
                        out.push((i, val));
                    }
                }
            }
        }
        i += 1;
    }
}

/// Extract `"args"` payloads (added 2026-08-28): both the string form
/// (`"args":"x"`) and the array form (`"args":["x","y"]`, folded into one
/// space-joined argument).  The array reader accepts only bare printable
/// strings — a backslash anywhere poisons the whole payload (dropped, the
/// cmd survives unfolded), matching the string extractor's alphabet.
fn extract_args_values_at(span: &str, out: &mut alloc::vec::Vec<(usize, String)>) {
    // String form.
    extract_string_values_at(span, "args", 256, out);
    // Any other non-schema string key is the argument by construction: the
    // manifest has no field for one, so a step carrying `"query":"x"` /
    // `"input":"x"` (board bench 2026-10-13 task 4: `rag_query` +
    // `"query":...` died tools-denied bare) put its argument there.
    let bytes = span.as_bytes();
    let mut seen: alloc::vec::Vec<&str> = alloc::vec::Vec::new();
    let mut i = 0usize;
    while i < bytes.len() && seen.len() < 8 {
        if bytes[i] == b'"' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_lowercase() || bytes[j] == b'_') {
                j += 1;
            }
            let key = &span[i + 1..j];
            if j < bytes.len() && bytes[j] == b'"' && !key.is_empty() && key.len() <= 16 {
                let mut k = j + 1;
                while k < bytes.len() && (bytes[k] == b' ' || bytes[k] == b'\t') {
                    k += 1;
                }
                if k < bytes.len()
                    && bytes[k] == b':'
                    && !matches!(
                        key,
                        "id" | "cmd" | "expect" | "name" | "needs" | "steps" | "retries" | "args"
                    )
                    && !seen.contains(&key)
                {
                    seen.push(key);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    for key in seen {
        extract_string_values_at(span, key, 256, out);
    }
    // Array form.
    let bytes = span.as_bytes();
    let pat = b"\"args\"";
    let mut i = 0usize;
    while i + pat.len() < bytes.len() {
        if !bytes[i..].starts_with(pat) {
            i += 1;
            continue;
        }
        i += 1;
        let mut j = i + pat.len() - 1;
        while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            continue;
        }
        j += 1;
        while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'[' {
            continue;
        }
        j += 1;
        let mut joined = String::new();
        let mut ok = true;
        loop {
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b',' | b'\n' | b'\r') {
                j += 1;
            }
            if j >= bytes.len() {
                ok = false;
                break;
            }
            if bytes[j] == b']' {
                break;
            }
            if bytes[j] != b'"' {
                ok = false;
                break;
            }
            j += 1;
            let start = j;
            while j < bytes.len() && bytes[j] != b'"' {
                if !(0x20..=0x7e).contains(&bytes[j]) || bytes[j] == b'\\' {
                    ok = false;
                    break;
                }
                j += 1;
            }
            if !ok || j >= bytes.len() {
                ok = false;
                break;
            }
            if !joined.is_empty() && start > 0 && !span[start..j].is_empty() {
                joined.push(' ');
            }
            joined.push_str(&span[start..j]);
            j += 1;
        }
        if ok && !joined.is_empty() && joined.len() <= 256 {
            out.push((i - 1, joined));
        }
    }
}

/// Escape `v` for embedding as a JSON string value.  Input is already
/// restricted to printable bytes + the three taskgraph escapes, so only
/// `"` and `\` need re-escaping.
fn push_json_escaped(out: &mut String, v: &str) {
    out.push('"');
    for ch in v.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
}

/// Harvest the `"cmd"` values of one reply region into `cmds` (first
/// `"name"` into `name` when not yet set), folding each cmd's following
/// `"args"` payload (before the next cmd) into the cmd text — see the
/// 2026-08-28 doc note at [`repair_plan_reply`].  A region is either a
/// balanced top-level span or the unbalanced tail; the string extractors
/// are position-based and need no balanced structure.  Regions without a
/// `"cmd"` key are skipped.
fn harvest_cmds_from_region(
    span: &str,
    cmds: &mut alloc::vec::Vec<String>,
    name: &mut Option<String>,
) {
    if !span.contains("\"cmd\"") {
        return;
    }
    if name.is_none() {
        let mut names = alloc::vec::Vec::new();
        extract_string_values(span, "name", 32, &mut names);
        *name = names.into_iter().next();
    }
    let mut cmd_at: alloc::vec::Vec<(usize, String)> = alloc::vec::Vec::new();
    extract_string_values_at(span, "cmd", MAX_REPAIR_CMD, &mut cmd_at);
    let mut args_at: alloc::vec::Vec<(usize, String)> = alloc::vec::Vec::new();
    extract_args_values_at(span, &mut args_at);
    for (ci, (cpos, cmd)) in cmd_at.iter().enumerate() {
        let next_cmd_pos = cmd_at.get(ci + 1).map_or(usize::MAX, |(p, _)| *p);
        let mut folded = cmd.clone();
        if let Some((_, arg)) = args_at
            .iter()
            .find(|(apos, _)| *apos > *cpos && *apos < next_cmd_pos)
        {
            if cmd.len() + 1 + arg.len() <= 256 {
                folded.push(' ');
                folded.push_str(arg);
            }
        }
        cmds.push(folded);
        // The manifest's own step ceiling; further cmds would be
        // rejected downstream as too-many-steps regardless.
        if cmds.len() > 64 {
            cmds.truncate(64);
            break;
        }
    }
}

/// Deep salvage for replies from small planner models (added 2026-08-26;
/// board: Qwen2.5-0.5B scored 0/10 on the plan bench while picking the
/// RIGHT tools — the failures were all envelope: one JSON object per
/// step, two concatenated manifests, `needs` arrays built from schema
/// vocabulary words, an `args` key the schema does not have, duplicate
/// step ids).  Scans the reply for EVERY balanced top-level `{...}` span,
/// pulls the `"cmd"` string values in byte order (and the first `"name"`
/// for the plan name), and re-emits them as ONE canonical manifest with
/// regenerated sequential ids and no `needs` / `args` / `expect` keys.
///
/// 2026-10-26: when NO balanced span yields a cmd (the root object never
/// closed — the 0.5B planner's one-token bracket slips), the raw tail from
/// the first `{` is harvested as one more region, gated on a `"steps"` key.
/// See the inline note at the fallback for the board evidence.
///
/// 2026-08-28: an `"args"` payload following a `"cmd"` (string or array
/// form) is now FOLDED into the cmd (`rag_query` + `"args":"x"` becomes
/// `rag_query x`) instead of dropped — the 1.5B's near-perfect bench plan
/// died as tools-denied because dropping the argument orphaned an
/// arg-taking tool.  Folding is capped so the folded cmd fits the
/// grammar's `MAX_CMD`.  `needs` ordering is still dropped.
///
/// Safety posture is unchanged: the emitted manifest still runs the full
/// strict gauntlet (parse -> step cap -> tools-allowed) exactly like a
/// natively well-formed reply, so salvage can never ADMIT a tool or a
/// shape the strict path would reject — it only re-frames content the
/// model already produced (the folded argument passes the same
/// `sanitize_arg` gate at render as any model-authored argument).  That is
/// why the CLI gates this behind `agent plan-repair` and logs every
/// salvage.
///
/// Returns false when no usable `cmd` value exists anywhere in the reply.
pub fn repair_plan_reply(reply: &str, out: &mut String) -> bool {
    let spans = balanced_spans(reply);
    let mut cmds: alloc::vec::Vec<String> = alloc::vec::Vec::new();
    let mut name: Option<String> = None;
    for (a, b) in spans {
        harvest_cmds_from_region(&reply[a..b], &mut cmds, &mut name);
        if cmds.len() >= 64 {
            // At the ceiling: more cmds would be rejected downstream as
            // too-many-steps regardless.
            break;
        }
    }
    if cmds.is_empty() {
        // Unbalanced/truncated root (board 2026-10-26, Orange Pi 5B,
        // planner-0.5B, request "check cpu": the reply's root object never
        // closed — `...["run_htop_snapshot"]]}]` — so `balanced_spans` found
        // nothing, and `repair_truncated_manifest`'s closer stack refuses any
        // shape whose closers do not stack-match, e.g. one stray `]` among
        // the missing `}`s).  Both cmds were complete and correct, yet the
        // turn fell to the clause fallback.  When no balanced span yielded a
        // cmd, harvest the raw region from the first `{` to end-of-reply,
        // gated on a `"steps"` key so prose containing a stray brace is
        // still not a manifest.  Poisoned or unterminated values are skipped
        // by the extractors exactly as in the balanced path, and the emitted
        // manifest runs the unchanged strict gauntlet — this rescue, like
        // every salvage here, only re-frames content the model already
        // produced.
        if let Some(start) = reply.as_bytes().iter().position(|&b| b == b'{') {
            let tail = &reply[start..];
            if tail.contains("\"steps\"") {
                harvest_cmds_from_region(tail, &mut cmds, &mut name);
            }
        }
    }
    if cmds.is_empty() {
        return false;
    }
    let name = match name {
        Some(n) if !n.is_empty() => n,
        _ => String::from("repaired"),
    };
    out.push_str("{\"name\":");
    push_json_escaped(out, &name);
    out.push_str(",\"steps\":[");
    for (i, cmd) in cmds.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // Regenerated ids: the duplicate-id and unknown-`needs` failure
        // classes cannot survive the rewrite.
        out.push_str("{\"id\":\"step_");
        out.push_str(&(i + 1).to_string());
        out.push_str("\",\"cmd\":");
        push_json_escaped(out, cmd);
        out.push('}');
    }
    out.push_str("]}");
    true
}

/// One step of a manifest being re-emitted (shared by truncation and
/// skill expansion): `needs` as borrowed id strings, everything else
/// borrowed from the parsed source manifests.
struct EmitStep<'a> {
    id: &'a str,
    cmd: &'a str,
    retries: u8,
    needs: alloc::vec::Vec<&'a str>,
    expect: Option<&'a str>,
}

/// Canonical manifest emitter — the single writer for every re-emitted
/// plan (repair, truncation, skill expansion), so the wire shape the
/// strict parser re-reads is defined exactly once.
fn emit_canonical_manifest(out: &mut String, name: &str, steps: &[EmitStep<'_>]) {
    out.push_str("{\"name\":");
    push_json_escaped(out, name);
    out.push_str(",\"steps\":[");
    for (i, step) in steps.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_escaped(out, step.id);
        out.push_str(",\"cmd\":");
        push_json_escaped(out, step.cmd);
        if step.retries > 0 {
            out.push_str(",\"retries\":");
            out.push_str(&step.retries.to_string());
        }
        if !step.needs.is_empty() {
            out.push_str(",\"needs\":[");
            for (j, id) in step.needs.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                push_json_escaped(out, id);
            }
            out.push(']');
        }
        if let Some(expect) = step.expect {
            out.push_str(",\"expect\":");
            push_json_escaped(out, expect);
        }
        out.push('}');
    }
    out.push_str("]}");
}

/// Over-plan truncation (added 2026-08-27): the Qwen2.5-1.5B planner
/// authors structured plans but over-plans past the console's 6-step cap,
/// and the strict path used to kill the whole turn with
/// `plan failed (too-many-steps)`.  When `manifest` parses cleanly but
/// exceeds `max_steps`, re-emit it with only the FIRST `max_steps` steps;
/// `needs` edges to dropped steps are stripped (edges between kept steps
/// survive as id references), and `retries`/`expect` are preserved.
///
/// Returns false when the manifest does not parse or already fits — the
/// caller then keeps its existing path (abort / use-as-is).  The emitted
/// manifest re-runs the SAME strict gauntlet downstream (parse -> step cap
/// -> tools-allowed), so truncation can never admit a shape the strict
/// path would reject; the cost is that the model's trailing steps never
/// execute, which the console surfaces with a `plan truncated` line.
///
/// Append-style like `repair_plan_reply`: the caller MUST `out.clear()`
/// first (pinned by host test).
pub fn truncate_plan_to_max_steps(manifest: &str, max_steps: usize, out: &mut String) -> bool {
    if max_steps == 0 {
        return false;
    }
    let Ok(parsed) = taskgraph::parse_manifest(manifest.as_bytes()) else {
        return false;
    };
    if parsed.steps.len() <= max_steps {
        return false;
    }
    // Repetition-loop collapse (board 2026-10-31, "check memory": the 1.5B
    // planner degenerated into 33 copies of `llm_open`; keeping the first 6
    // ran the staged `llm open selected` FIVE times, re-staging the NPU
    // weight caches each time).  A step whose cmd already appeared earlier
    // adds no information, so only the first occurrence survives; `needs`
    // edges are remapped onto the survivor.  Dedup happens BEFORE the cap so
    // a looped tail cannot crowd out distinct steps.
    let mut first_of: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
    let mut uniq: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
    for (i, step) in parsed.steps.iter().enumerate() {
        let canon = uniq
            .iter()
            .copied()
            .find(|&u| parsed.steps[u].cmd == step.cmd);
        match canon {
            Some(u) => first_of.push(u),
            None => {
                first_of.push(i);
                uniq.push(i);
            }
        }
    }
    uniq.truncate(max_steps);
    let kept: alloc::vec::Vec<&taskgraph::DagStep> =
        uniq.iter().map(|&i| &parsed.steps[i]).collect();
    let steps: alloc::vec::Vec<EmitStep<'_>> = kept
        .iter()
        .enumerate()
        .map(|(pos, step)| EmitStep {
            id: step.id.as_str(),
            cmd: step.cmd.as_str(),
            retries: step.retries,
            // Remap each dep onto its surviving twin, then keep only edges
            // to EARLIER kept steps: a self/forward edge (created by the
            // collapse) is a cycle `taskgraph::plan` would reject.
            needs: step
                .needs
                .iter()
                .filter_map(|&dep| {
                    let canon = *first_of.get(dep as usize)?;
                    let at = uniq.iter().position(|&u| u == canon)?;
                    (at < pos).then(|| kept[at].id.as_str())
                })
                .collect(),
            expect: step.expect.as_deref(),
        })
        .collect();
    emit_canonical_manifest(out, &parsed.name, &steps);
    true
}

/// Self-need normalization (2026-08-28): the 1.5B planner's recurring
/// fault is a step listing ITSELF in `needs` (it copies the worked
/// example's `needs` shape but points it at its own id).  `parse_manifest`
/// accepts that; `taskgraph::plan` rejects it as a cycle — a real turn
/// died as plan-error for a content-free edge.  A self-edge carries no
/// ordering information, so dropping it cannot reorder anything and cannot
/// admit a tool (the tools-allowed gate is downstream and unchanged).
/// Re-emits the manifest with only self-references removed; other needs,
/// retries, and expect survive.  Returns false (no rewrite) when no step
/// references itself or the manifest does not parse.  Append-style: the
/// caller MUST `out.clear()` first.
/// Merge the per-clause plans of an orchestrated turn into one manifest
/// (2026-11-19).  Parts are taken in clause order.  A step whose `cmd` an
/// earlier part already contributed is not repeated; a `needs` edge that
/// pointed at it is redirected to the kept step.  Ids are made unique by a
/// clause prefix (`c<clause>_<id>`, 1-based) because two clause plans may
/// both call a step `run_1`.  At most `max_steps` steps are kept, whole
/// steps only, and an edge to a step that did not fit is dropped rather
/// than left dangling.  Pure: no registry, no model.
pub fn merge_clause_plans(
    parts: &[taskgraph::DagManifest],
    max_steps: usize,
) -> taskgraph::DagManifest {
    use alloc::vec::Vec;
    use taskgraph::{DagManifest, DagStep};
    let mut steps: Vec<DagStep> = Vec::new();
    for (ci, part) in parts.iter().enumerate() {
        // Index of each of this part's steps in the merged list, if kept.
        let mut map: Vec<Option<u32>> = Vec::with_capacity(part.steps.len());
        for step in &part.steps {
            if let Some(at) = steps.iter().position(|s| s.cmd == step.cmd) {
                map.push(Some(at as u32));
                continue;
            }
            if steps.len() >= max_steps {
                map.push(None);
                continue;
            }
            let at = steps.len() as u32;
            let mut needs: Vec<u32> = Vec::new();
            for &n in &step.needs {
                if let Some(Some(to)) = map.get(n as usize) {
                    if *to != at && !needs.contains(to) {
                        needs.push(*to);
                    }
                }
            }
            steps.push(DagStep {
                id: alloc::format!("c{}_{}", ci + 1, step.id),
                cmd: step.cmd.clone(),
                retries: step.retries,
                needs,
                expect: step.expect.clone(),
            });
            map.push(Some(at));
        }
    }
    DagManifest {
        name: String::from("orchestrated"),
        steps,
    }
}

pub fn drop_self_needs(manifest: &str, out: &mut String) -> bool {
    let Ok(parsed) = taskgraph::parse_manifest(manifest.as_bytes()) else {
        return false;
    };
    let any_self = parsed
        .steps
        .iter()
        .enumerate()
        .any(|(i, s)| s.needs.contains(&(i as u32)));
    if !any_self {
        return false;
    }
    let steps: alloc::vec::Vec<EmitStep<'_>> = parsed
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| EmitStep {
            id: s.id.as_str(),
            cmd: s.cmd.as_str(),
            retries: s.retries,
            needs: s
                .needs
                .iter()
                .filter(|&&d| d != i as u32)
                .map(|&d| parsed.steps[d as usize].id.as_str())
                .collect(),
            expect: s.expect.as_deref(),
        })
        .collect();
    emit_canonical_manifest(out, &parsed.name, &steps);
    true
}

/// Skill expansion (added 2026-08-28 — "libraries for the planner"): a
/// plan step `"cmd":"skill <name>"` invokes a saved executable skill (a
/// stored taskgraph manifest, `agent skill save`).  Each skill step is
/// spliced INLINE into the plan with proper DAG semantics:
/// fresh collision-proof ids (`sk<N>s<M>` per invocation, so invoking one
/// skill twice cannot clash), the skill's internal `needs` remapped, the
/// replaced step's incoming needs inherited by the skill's ROOT steps
/// (no internal needs), and outside dependents rewired to the skill's
/// TERMINAL steps (ids no internal step needs).  `retries`/`expect`
/// survive the splice.
///
/// One level only, by construction: `agent skill save` validates skill
/// steps through the registry-tool render predicate, so no stored skill
/// can itself contain a `skill` step.  Parameterized skills (`${param}`
/// placeholders) take their values from the step itself,
/// `skill NAME key=value …` ([`parse_skill_invocation`], 2026-10-11): the
/// same `k=v` form the console's `agent skill run` accepts, so one syntax
/// covers both paths and `rag-lookup`/`kg-explore` can be routed instead of
/// shipping `inject: never`.  A missing placeholder value is
/// `skill-needs-params`; a param the skill's taskgraph never references, or
/// a value `substitute_params` refuses, is `skill-bad-invocation`.
///
/// Returns Ok(false) when no step invokes a skill (the caller keeps the
/// original span), Ok(true) with the expanded manifest appended to `out`
/// (MUST be cleared first — same contract as `repair_plan_reply`).
/// Errors are static reason labels for the abort path.  The emitted
/// manifest re-runs the SAME strict gauntlet downstream (parse -> cap ->
/// render/tools-allowed), and expanded steps are registry tools by
/// save-time validation — expansion can never admit a shape the strict
/// path would reject.
pub fn expand_skill_steps(
    manifest: &str,
    max_total_steps: usize,
    load_skill: &dyn Fn(&str) -> Option<String>,
    out: &mut String,
) -> Result<bool, &'static str> {
    let parsed = taskgraph::parse_manifest(manifest.as_bytes()).map_err(|_| "manifest-invalid")?;
    let is_skill_step = |cmd: &str| cmd.split(' ').next() == Some("skill");
    // Lenient heads (board 2026-10-11, see `canonical_step_cmd`): a bare
    // `rag_lookup topic=…` naming a registered skill expands as
    // `skill rag-lookup topic=…`.  The console canonicalizes before
    // coverage already (`normalize_step_heads`); this keeps a direct caller
    // from silently passing such a step through as an unknown tool.  No
    // tool predicate here: the registry namespace is unique under `_`/`-`
    // folding, so a head that folds onto a skill is never a tool.
    let effective: alloc::vec::Vec<String> = parsed
        .steps
        .iter()
        .map(|s| {
            canonical_step_cmd(&s.cmd, &|n| load_skill(n).is_some(), &|_| false)
                .filter(|c| is_skill_step(c))
                .unwrap_or_else(|| s.cmd.clone())
        })
        .collect();
    if !effective.iter().any(|c| is_skill_step(c)) {
        return Ok(false);
    }

    // Load and parse every referenced skill BEFORE emitting anything, so a
    // failure leaves `out` untouched and the abort path stays clean.
    let mut skills: alloc::vec::Vec<Option<taskgraph::DagManifest>> = alloc::vec::Vec::new();
    for cmd in &effective {
        if !is_skill_step(cmd) {
            skills.push(None);
            continue;
        }
        let (name, params) = parse_skill_invocation(cmd)?;
        let body = load_skill(name).ok_or("skill-not-found")?;
        // A param the taskgraph never references is a model invention (or a
        // misspelt key): refusing it beats `substitute_params`' silent
        // ignore, which would run the skill with the placeholder the model
        // meant to fill still missing — or worse, without the value at all.
        // The placeholder set IS the skill's effective parameter list: a
        // SKILL.md-declared param with no `${name}` in the body can never
        // reach a step, so accepting it would only hide the typo.
        let referenced = placeholder_names(&body);
        if params.iter().any(|(k, _)| !referenced.contains(k)) {
            return Err("skill-bad-invocation");
        }
        let refs: alloc::vec::Vec<(&str, &str)> =
            params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        // An unfilled placeholder is a refusal, never a silent empty
        // substitution (`rag_query ` with no topic would query nothing).
        let body = substitute_params(&body, &refs).map_err(|e| match e {
            SkillError::Unresolved(_) => "skill-needs-params",
            SkillError::TooLarge => "expansion-too-large",
            SkillError::BadParamName | SkillError::BadParamValue => "skill-bad-invocation",
        })?;
        let skill = taskgraph::parse_manifest(body.as_bytes()).map_err(|_| "skill-invalid")?;
        skills.push(Some(skill));
    }

    // Per original step index: the fresh spliced ids (empty for non-skill
    // steps) and the id(s) a dependent must wait on — the step's own id, or
    // the spliced skill's terminal ids.  All id strings are computed BEFORE
    // the emit loop so nothing reallocates while `EmitStep` borrows them.
    let mut fresh_ids: alloc::vec::Vec<alloc::vec::Vec<String>> = alloc::vec::Vec::new();
    let mut terminal_ids: alloc::vec::Vec<alloc::vec::Vec<String>> = alloc::vec::Vec::new();
    let mut total_steps = 0usize;
    let mut invocation = 0usize;
    for (i, step) in parsed.steps.iter().enumerate() {
        match &skills[i] {
            None => {
                fresh_ids.push(alloc::vec::Vec::new());
                terminal_ids.push(alloc::vec![step.id.clone()]);
                total_steps += 1;
            }
            Some(skill) => {
                invocation += 1;
                let ids: alloc::vec::Vec<String> = (0..skill.steps.len())
                    .map(|m| alloc::format!("sk{}s{}", invocation, m + 1))
                    .collect();
                // Terminals: internal indices no other internal step needs.
                let mut needed = alloc::vec![false; skill.steps.len()];
                for s in &skill.steps {
                    for &d in &s.needs {
                        if let Some(slot) = needed.get_mut(d as usize) {
                            *slot = true;
                        }
                    }
                }
                let terms = (0..skill.steps.len())
                    .filter(|&m| !needed[m])
                    .map(|m| ids[m].clone())
                    .collect();
                total_steps += skill.steps.len();
                fresh_ids.push(ids);
                terminal_ids.push(terms);
            }
        }
    }
    if total_steps > max_total_steps {
        return Err("expansion-too-large");
    }

    // Emit in original order, splicing each skill's steps at the replaced
    // step's position.  Roots inherit the replaced step's (remapped)
    // incoming edges; internal edges point at the fresh ids (indexed by
    // original step position — the ids were precomputed per invocation).
    let mut out_steps: alloc::vec::Vec<EmitStep<'_>> = alloc::vec::Vec::new();
    for (i, step) in parsed.steps.iter().enumerate() {
        let incoming: alloc::vec::Vec<&str> = step
            .needs
            .iter()
            .flat_map(|&d| terminal_ids[d as usize].iter().map(String::as_str))
            .collect();
        match &skills[i] {
            None => out_steps.push(EmitStep {
                id: step.id.as_str(),
                cmd: step.cmd.as_str(),
                retries: step.retries,
                needs: incoming,
                expect: step.expect.as_deref(),
            }),
            Some(skill) => {
                let ids = &fresh_ids[i];
                for (m, sstep) in skill.steps.iter().enumerate() {
                    let needs: alloc::vec::Vec<&str> = if sstep.needs.is_empty() {
                        // Root of the spliced block: inherits the replaced
                        // step's incoming edges.
                        incoming.clone()
                    } else {
                        sstep
                            .needs
                            .iter()
                            .map(|&d| ids[d as usize].as_str())
                            .collect()
                    };
                    out_steps.push(EmitStep {
                        id: ids[m].as_str(),
                        cmd: sstep.cmd.as_str(),
                        retries: sstep.retries,
                        needs,
                        expect: sstep.expect.as_deref(),
                    });
                }
            }
        }
    }
    emit_canonical_manifest(out, &parsed.name, &out_steps);
    Ok(true)
}

/// True for a step id that [`expand_skill_steps`] gives a spliced skill step
/// (`sk<N>s<M>`).
pub fn is_skill_step_id(id: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    id.strip_prefix("sk")
        .and_then(|r| r.split_once('s'))
        .is_some_and(|(n, m)| number(n) && number(m))
}

/// What [`tidy_plan`] must know about one step.
#[derive(Clone, Debug)]
pub struct StepFacts {
    /// The command as it will run, so two names of one command compare equal.
    pub runs: String,
    /// Changes nothing: running it twice in a row shows the same thing.
    pub read_only: bool,
    /// Came with a saved skill the model chose; the request asks neither for
    /// the step nor for that skill.
    pub unasked: bool,
    /// The current autonomy level would refuse it.
    pub refused: bool,
}

/// Result of [`tidy_plan`]; the two lists hold step indices of the ORIGINAL
/// plan.
pub struct TidyPlan {
    pub manifest: taskgraph::DagManifest,
    pub repeated: alloc::vec::Vec<usize>,
    pub left_out: alloc::vec::Vec<usize>,
}

/// Removes steps a model-written plan does not need (2026-12-28, board
/// `agent loop bench plan`: "show storage status" ran it three times and
/// ended `refused-tier` on a skill's `dwmmc info` nobody asked for).
///
/// * An unasked skill step the autonomy level would refuse is left out, with
///   the unasked steps that need it (they could never run).  It stays when
///   any other step needs it, or when nothing else would be left: then the
///   refusal is what the operator has to see.  This only removes work; the
///   gate still judges every step that stays.
/// * A read-only step is dropped when the same command already ran and no
///   step that may change something runs between them ("status, act, status"
///   keeps both).  What needed the repeat now needs the first run and all
///   that the repeat itself waited for, so no order is lost.
///
/// `None` = nothing to remove, or the plan is not a valid DAG (the caller's
/// own check reports that).
pub fn tidy_plan(m: &taskgraph::DagManifest, facts: &[StepFacts]) -> Option<TidyPlan> {
    use alloc::vec::Vec;
    let n = m.steps.len();
    if facts.len() != n {
        return None;
    }
    let order = taskgraph::plan(m).ok()?.order;

    let mut left = alloc::vec![false; n];
    for (i, f) in facts.iter().enumerate() {
        if !(f.unasked && f.refused) {
            continue;
        }
        let mut group = alloc::vec![false; n];
        group[i] = true;
        for &k in &order {
            let k = k as usize;
            group[k] |= m.steps[k].needs.iter().any(|&d| group[d as usize]);
        }
        if (0..n).all(|k| !group[k] || facts[k].unasked) {
            for k in 0..n {
                left[k] |= group[k];
            }
        }
    }
    if left.iter().all(|&l| l) {
        left.fill(false);
    }

    // Per step, what a step that needs it has to wait for.
    let mut stands_for: Vec<Vec<u32>> = (0u32..).take(n).map(|i| alloc::vec![i]).collect();
    let mut needs: Vec<Vec<u32>> = alloc::vec![Vec::new(); n];
    let mut retries: Vec<u8> = m.steps.iter().map(|s| s.retries).collect();
    let mut repeat = alloc::vec![false; n];
    // Read-only steps that ran since the last step that may change something.
    let mut fresh: Vec<u32> = Vec::new();
    for &id in &order {
        let j = id as usize;
        if left[j] {
            continue;
        }
        for &d in &m.steps[j].needs {
            for &r in &stands_for[d as usize] {
                if !needs[j].contains(&r) {
                    needs[j].push(r);
                }
            }
        }
        if !facts[j].read_only {
            fresh.clear();
            continue;
        }
        let first = fresh.iter().copied().find(|&i| {
            let i = i as usize;
            facts[i].runs == facts[j].runs
                && (m.steps[j].expect.is_none() || m.steps[j].expect == m.steps[i].expect)
        });
        let Some(first) = first else {
            fresh.push(id);
            continue;
        };
        let i = first as usize;
        repeat[j] = true;
        retries[i] = retries[i].max(retries[j]);
        let mut stand = alloc::vec![first];
        stand.extend(needs[j].iter().copied().filter(|&r| r != first));
        stands_for[j] = stand;
    }

    let listed = |v: &[bool]| -> Vec<usize> { (0..n).filter(|&i| v[i]).collect() };
    let (repeated, left_out) = (listed(&repeat), listed(&left));
    if repeated.is_empty() && left_out.is_empty() {
        return None;
    }
    let kept: Vec<usize> = (0..n).filter(|&i| !left[i] && !repeat[i]).collect();
    let steps = kept
        .iter()
        .map(|&i| taskgraph::DagStep {
            retries: retries[i],
            needs: needs[i]
                .iter()
                .filter_map(|&d| (0u32..).zip(&kept).find(|&(_, &k)| k == d as usize))
                .map(|(p, _)| p)
                .collect(),
            ..m.steps[i].clone()
        })
        .collect();
    Some(TidyPlan {
        manifest: taskgraph::DagManifest {
            name: m.name.clone(),
            steps,
        },
        repeated,
        left_out,
    })
}

/// Verify every step's `cmd` is permitted by `allowed` (typically a
/// registry/skill lookup keyed on the rendered command string).
/// Returns the index of the first offending step.
pub fn manifest_tools_allowed(
    m: &taskgraph::DagManifest,
    allowed: &dyn Fn(&str) -> bool,
) -> Result<(), u32> {
    for (i, step) in m.steps.iter().enumerate() {
        if !allowed(step.cmd.as_str()) {
            return Err(i as u32);
        }
    }
    Ok(())
}

/// Routing coverage of an AUTHORED plan (spec 2026-10-11 §7): did the model
/// stay inside the `RouteSet` its prompt showed it?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// Every step names a routed tool, or `skill <routed skill>`.
    Ok,
    /// A step is the `need_tool:<words>` sentinel — the model's way of
    /// saying "none of the offered tools fit".  Carries the words after the
    /// colon (trimmed; may be empty), which re-route the widened retry.
    NeedTool(String),
    /// A step names something the route never offered: the head token for
    /// a tool step, the skill name for a `skill` step (`skill` itself for a
    /// bare `skill`).  Reachable whenever the grammar mask is not in force
    /// (`agent plan-constrain off`, a remote author, a mask-build fallback).
    Unresolved(String),
}

/// The words of a `need_tool` sentinel cmd (`need_tool: disk usage` ->
/// `disk usage`; the colon is optional, the words may be empty), or `None`
/// when `cmd` is not the sentinel.  Word-bounded: `need_toolbox` is an
/// ordinary (unrouted) head, not the sentinel.
pub fn need_tool_words(cmd: &str) -> Option<&str> {
    let rest = cmd.trim().strip_prefix(super::agent_router::SENTINEL)?;
    match rest.as_bytes().first() {
        None => Some(""),
        Some(b':' | b' ' | b'\t') => {
            let rest = rest.trim_start();
            Some(rest.strip_prefix(':').unwrap_or(rest).trim())
        }
        Some(_) => None,
    }
}

/// Live routing coverage (spec 2026-10-11 §7): every step's first word
/// must satisfy `routed` (or its split-underscore join must — the same head
/// resolution `step_head_allowed` and the step renderer use), or the step
/// must be `skill <name> [key=value …]` with `routed(name)` (params are
/// expansion's business, not routing's).  Names match `_`/`-`-folded, so a
/// bare `rag_lookup …` for a routed `rag-lookup` skill is covered
/// ([`canonical_step_cmd`] rewrites it before expansion).  The first offending step
/// wins; a sentinel step is `NeedTool` wherever it sits.
///
/// Run on the AUTHORED manifest, before skill expansion: a routed skill's
/// spliced steps are operator-vetted (`agent skill save` validates them
/// through the render gate) and are not themselves routed, so checking the
/// expanded plan would fail every skill invocation.
///
/// Why the sentinel exists at all: the grammar mask always admits
/// `need_tool` (`agent_router::mask_names`), so a constrained model that
/// finds no fitting tool has an honest exit instead of being forced onto
/// the nearest wrong tool — and this check is what keeps that exit from
/// ever executing (it is not a registry tool, and the console's render gate
/// refuses the sentinel head as well).
pub fn coverage(manifest: &taskgraph::DagManifest, routed: &dyn Fn(&str) -> bool) -> Coverage {
    for step in &manifest.steps {
        let cmd = step.cmd.trim();
        if let Some(words) = need_tool_words(cmd) {
            return Coverage::NeedTool(String::from(words));
        }
        let mut tokens = cmd.split(' ').filter(|t| !t.is_empty());
        let head = tokens.next().unwrap_or("");
        // `_`/`-`-folded spellings (board 2026-10-11: `rag_lookup …` for the
        // routed skill `rag-lookup`, see `canonical_step_cmd`): a bare head
        // or skill name that folds onto a routed name is covered.  The
        // namespace is unique under folding, so this can never cover a
        // name the route did not offer.
        let routed_loose = |n: &str| {
            routed(n) || (n.contains('_') && routed(&n.replace('_', "-"))) || {
                n.contains('-') && routed(&n.replace('-', "_"))
            }
        };
        if head == "skill" {
            match tokens.next() {
                Some(name) if routed_loose(name) => continue,
                Some(name) => return Coverage::Unresolved(String::from(name)),
                None => return Coverage::Unresolved(String::from(head)),
            }
        }
        if routed_loose(head) {
            continue;
        }
        if let Some((joined, _)) = split_underscore_repair(cmd) {
            if routed_loose(&joined) {
                continue;
            }
        }
        return Coverage::Unresolved(String::from(head));
    }
    Coverage::Ok
}

/// Outcome of [`retry_policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryOutcome {
    /// Attempt `attempts` (1-based) came back without a routing gap.
    Ok { attempts: usize },
    /// Every attempt hit a routing gap (`NeedTool` / `Unresolved`).
    NoRoute,
}

/// The plan turn's retry loop, pure so it is host-testable: `run(attempt)`
/// (1-based) performs one routed attempt and reports its coverage; a gap
/// earns the next attempt, `Coverage::Ok` ends the loop.  An attempt that
/// ended for a reason other than routing (an answer, a malformed reply, an
/// infer error) has no gap to widen and reports `Ok` — the caller keeps
/// that attempt's real result.
///
/// The console drives this with `max_attempts = 2` — ONE widened retry
/// (spec 2026-10-11 §7): a second prefill of a ~1.5k-token plan prompt
/// costs minutes at board decode rates, and a router that missed twice
/// (the second time with the model's own `need_tool` words in the query
/// and `k * widen` candidates) needs an operator — `agent route` /
/// `agent tool add` — not a third guess.
pub fn retry_policy(max_attempts: usize, mut run: impl FnMut(usize) -> Coverage) -> RetryOutcome {
    for attempt in 1..=max_attempts {
        if run(attempt) == Coverage::Ok {
            return RetryOutcome::Ok { attempts: attempt };
        }
    }
    RetryOutcome::NoRoute
}

/// Build the fixed planning-prompt instruction block (role, the two
/// output forms with one worked `PLAN` example using real registry
/// names, the authoring rules) followed by the tool catalog and the
/// operator's request. Appended to `out`, not cleared first.
/// Validate-only benchmark for the on-device plan author (planner-slot
/// spec M3 quality gate).  `agent plan bench` authors a plan for each
/// corpus request and judges it with the SAME pipeline a real turn uses
/// (extract -> strict parse -> step cap -> tools-allowed) without
/// executing anything.  Threshold: 80% passes before a model may author
/// plans by default.
///
/// The corpus itself is data since 2026-12-06 (`plan_bench_corpus`,
/// `assets/plan_bench.conf`, operator copy editable on the device); each
/// request carries its semantic coverage expectation (2026-10-02).  The
/// structural gate alone cannot see a WRONG plan: board 2026-10-02, the
/// 0.5B planner answered request 1 (firewall + RAG) with `weather status`
/// + a malformed step and still scored `pass-repaired` — valid JSON,
/// registered tools, useless plan.  An expectation is a clause list:
/// every clause (AND) must be covered by at least one of its tools (OR).
/// Matching is on the step's first whitespace-separated cmd token (args
/// are folded into the cmd string, see the 2026-08-28 note at
/// `drop_args_into_cmd`), after skill expansion, so a `rag_query prostate
/// cancer` step satisfies the `rag_query` clause.  Bench-only: real turns
/// never reject a structurally valid plan.
///
/// Semantic coverage check for the plan bench: returns Ok when every
/// clause in `expect` is covered by at least one step cmd (first
/// token match), else `Err(clause_index)` of the first uncovered
/// clause.  Pure and host-testable; the bench renders the Err index
/// as the `missing-tools` verdict detail.
pub fn plan_cmds_cover_expectation(step_cmds: &[&str], expect: &[&[&str]]) -> Result<(), usize> {
    'clauses: for (clause_idx, clause) in expect.iter().enumerate() {
        for cmd in step_cmds {
            let first_token = cmd.split_whitespace().next().unwrap_or("");
            if clause.contains(&first_token) {
                continue 'clauses;
            }
        }
        return Err(clause_idx);
    }
    Ok(())
}

/// Router-miss check for the plan bench (spec 2026-10-11 §7): `Some(i)` for
/// the first clause of `expect` none of whose tools the FIRST `RouteSet`
/// offered — the planner never saw a tool that could satisfy it, so a
/// failure there is the router's, not the author's.  Kept apart from
/// `missing-tools` (the planner chose wrong among offered tools) so the two
/// failure classes are tuned separately (`router.json` vs the prompt).
pub fn bench_routed_out(expect: &[&[&str]], routed: &dyn Fn(&str) -> bool) -> Option<usize> {
    expect
        .iter()
        .position(|clause| !clause.iter().any(|tool| routed(tool)))
}

/// Per-verdict counters for `agent plan bench` (spec 2026-10-11 §7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BenchTally {
    pub pass: u32,
    pub routed_out: u32,
    pub missing_tools: u32,
    pub tools_denied: u32,
    pub malformed: u32,
    pub no_route: u32,
    /// Passes whose plan came (in part or whole) from the request-clause
    /// router, spelled `pass-clause` (2026-10-31: the headline 10/10 hid
    /// that the clause fallback, not the planner, carried 4 of 10 tasks).
    /// A subset of `pass`.
    pub clause_assisted: u32,
    /// Every other verdict (`answer-not-plan`, `parse-error`, `plan-error`,
    /// `skill-error`, `too-many-steps`, `infer-fail`, `non-utf8`).
    pub other: u32,
    /// Verdicts recorded — one per task the bench ran.
    pub ran: u32,
}

impl BenchTally {
    /// Count one task's verdict: every `pass*` spelling (`pass`,
    /// `pass-repaired`, `pass-truncated`) is a pass — a salvaged pass ran
    /// the same gauntlet; the per-task line keeps the spelling visible.
    pub fn record(&mut self, verdict: &str) {
        let slot = match verdict {
            v if v.starts_with("pass") => {
                if v == "pass-clause" {
                    self.clause_assisted += 1;
                }
                &mut self.pass
            }
            "routed-out" => &mut self.routed_out,
            "missing-tools" => &mut self.missing_tools,
            "tools-denied" => &mut self.tools_denied,
            "malformed" => &mut self.malformed,
            "no-route" => &mut self.no_route,
            _ => &mut self.other,
        };
        *slot += 1;
        self.ran += 1;
    }

    /// Passes the planner earned alone — the quality gate scores these, so
    /// the clause router's safety net cannot mask a weak author.
    pub fn model_pass(&self) -> u32 {
        self.pass.saturating_sub(self.clause_assisted)
    }

    /// Count a router miss on a task whose PLANNER verdict is recorded
    /// separately (the bench still runs the turn so author quality stays
    /// measured): bumps `routed_out` only, so `ran` keeps counting tasks.
    pub fn note_routed_out(&mut self) {
        self.routed_out += 1;
    }

    /// `agent: plan bench pass P/R routed-out X missing-tools Y
    /// tools-denied Z malformed M no-route Q` (appended to `out`).  A task
    /// can appear twice: once in `routed-out` (the first route lacked an
    /// expected tool) and once under its planner verdict — the counters are
    /// failure CLASSES, not a partition of `R`.
    pub fn summary(&self, out: &mut String) {
        use core::fmt::Write as _;
        let _ = write!(
            out,
            "agent: plan bench pass {}/{} routed-out {} missing-tools {} tools-denied {} malformed {} no-route {} clause-assisted {}",
            self.model_pass(),
            self.ran,
            self.routed_out,
            self.missing_tools,
            self.tools_denied,
            self.malformed,
            self.no_route,
            self.clause_assisted
        );
    }
}

/// What became of the model-written summary of a plan run (2026-11-21).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunSummary {
    /// The caller asked for no summary (single-tool direct route).
    NotRequested,
    /// `agent plan-synthesis off`: the checklist is the report.
    Off,
    /// The request only asked to show output, so the checklist is the answer
    /// (`plan_summary::wants_answer`, 2026-12-22).
    NotNeeded,
    /// A non-empty summary that ended on a sentence.
    Ok,
    /// A summary that stopped mid-sentence (`console_view::reply_looks_cut`).
    Cut,
    /// No model reachable, the infer failed or was cancelled, or the reply
    /// was empty.
    Missing,
    /// A reply came back and was not printed (`plan_summary::check`).
    Rejected,
}

/// One plan taken through the whole turn: validated, executed in
/// dependency order, summarized (2026-11-21).  `agent plan bench` scored
/// only the plan; a 10/10 there said nothing about whether the steps ran
/// or whether the operator got an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanRun {
    /// `Some(reason)` when the plan was rejected before any step ran
    /// (`plan-error`, `tools-denied`, `reentry`).
    pub aborted: Option<&'static str>,
    pub ok: u32,
    pub failed: u32,
    /// Steps the executor never invoked because a step they need failed.
    pub skipped: u32,
    pub summary: RunSummary,
    /// The summary reports a failure the step outputs do not show
    /// ([`summary_claims_unseen_failure`]) although every step passed.
    pub summary_suspect: bool,
}

impl PlanRun {
    pub const fn aborted(reason: &'static str) -> Self {
        Self {
            aborted: Some(reason),
            ok: 0,
            failed: 0,
            skipped: 0,
            summary: RunSummary::NotRequested,
            summary_suspect: false,
        }
    }

    /// Step counts from an executor report; the summary fields are filled
    /// in by the caller once the synthesis leg has run.
    pub fn from_outcomes(outcomes: &[taskgraph::StepOutcome]) -> Self {
        use taskgraph::StepOutcome;
        let (mut ok, mut failed, mut skipped) = (0u32, 0u32, 0u32);
        for outcome in outcomes {
            match outcome {
                StepOutcome::Ok => ok += 1,
                StepOutcome::Failed => failed += 1,
                StepOutcome::Skipped => skipped += 1,
            }
        }
        Self {
            aborted: None,
            ok,
            failed,
            skipped,
            summary: RunSummary::NotRequested,
            summary_suspect: false,
        }
    }

    /// The run's verdict, worst fault first.  `ran` = every step passed and
    /// the summary (when one was asked for) is whole.  A suspect summary
    /// does not change the verdict: the check is a word match, so it is
    /// reported next to the verdict for a person to judge.
    pub fn verdict(&self) -> &'static str {
        if let Some(reason) = self.aborted {
            return reason;
        }
        if self.failed > 0 || self.skipped > 0 || self.ok == 0 {
            return "step-failed";
        }
        match self.summary {
            RunSummary::Missing | RunSummary::Rejected => "summary-missing",
            RunSummary::Cut => "summary-cut",
            RunSummary::NotRequested | RunSummary::Off | RunSummary::NotNeeded | RunSummary::Ok => {
                "ran"
            }
        }
    }
}

/// Whether `summary` reports a failure that none of the step outputs
/// mention.  Meant for a run whose steps ALL passed (board 2026-11-02: the
/// summary called a step that had passed "skipped"; 2026-10-27: it invented
/// "No output from htop was produced").  A word that also occurs in a step
/// output is not flagged -- "0 failed logins" is the device's text, and the
/// summary may repeat it.
pub fn summary_claims_unseen_failure(summary: &str, step_outputs: &[&str]) -> bool {
    const CLAIMS: [&str; 5] = [
        "failed",
        "skipped",
        "did not run",
        "not executed",
        "no output",
    ];
    let summary = summary.to_ascii_lowercase();
    CLAIMS.iter().any(|claim| {
        summary.contains(claim)
            && !step_outputs
                .iter()
                .any(|o| o.to_ascii_lowercase().contains(claim))
    })
}

/// Per-verdict counters for `agent plan bench run` (2026-11-21).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunTally {
    /// Tasks benched.
    pub tasks: u32,
    /// Verdict `ran`.
    pub complete: u32,
    /// The plan verdict was not a pass, so nothing was executed.
    pub not_planned: u32,
    /// Rejected between the plan verdict and the first step.
    pub aborted: u32,
    pub step_failed: u32,
    pub summary_missing: u32,
    pub summary_cut: u32,
    /// Runs with a suspect summary, whatever their verdict.
    pub summary_suspect: u32,
    pub steps_ok: u32,
    pub steps_failed: u32,
    pub steps_skipped: u32,
}

impl RunTally {
    /// A task whose plan did not pass: there was nothing to run.
    pub fn record_not_planned(&mut self) {
        self.tasks += 1;
        self.not_planned += 1;
    }

    pub fn record(&mut self, run: &PlanRun) {
        self.tasks += 1;
        self.steps_ok += run.ok;
        self.steps_failed += run.failed;
        self.steps_skipped += run.skipped;
        if run.summary_suspect {
            self.summary_suspect += 1;
        }
        let slot = match run.verdict() {
            "ran" => &mut self.complete,
            "step-failed" => &mut self.step_failed,
            "summary-missing" => &mut self.summary_missing,
            "summary-cut" => &mut self.summary_cut,
            _ => &mut self.aborted,
        };
        *slot += 1;
    }

    /// `agent: plan bench run complete C/T ...` (appended to `out`).
    pub fn summary(&self, out: &mut String) {
        use core::fmt::Write as _;
        let _ = write!(
            out,
            "agent: plan bench run complete {}/{} not-planned {} aborted {} step-failed {} summary-missing {} summary-cut {} summary-suspect {} — steps ok {} failed {} skipped {}",
            self.complete,
            self.tasks,
            self.not_planned,
            self.aborted,
            self.step_failed,
            self.summary_missing,
            self.summary_cut,
            self.summary_suspect,
            self.steps_ok,
            self.steps_failed,
            self.steps_skipped
        );
    }
}

// The starter executable-skill library (a Rust literal table, 2026-08-28)
// is data now: `.agents/nexusai/skills/<name>/SKILL.md`, seeded to
// `/etc/agentic/skills/` by `agentic_seed` and loaded by `agent_registry`
// (spec 2026-10-11 §4.3, no-hardcoding rule).

/// Split-underscore repair candidate (2026-09-22, board `agent plan bench`).
///
/// The 1.5B author emitted `"cmd":"wifi_ status"` and `"cmd":"rag_ query"` —
/// a space after the underscore — in a reply whose other tool names were
/// spelled correctly. A naive split on the first space yields the tool name
/// `wifi_`, nothing matches the registry, and the WHOLE plan is rejected as
/// tools-denied, including its correct steps.
///
/// Returns `Some((joined_name, remaining_arg))` for exactly that shape: a
/// first token ending in `_` followed by at least one more token. The caller
/// must still look `joined_name` up in the registry — this function only
/// proposes a spelling, it never authorises a tool.
pub fn split_underscore_repair(cmd: &str) -> Option<(String, Option<&str>)> {
    let trimmed = cmd.trim();
    let (name, rest) = trimmed.split_once(' ')?;
    if !name.ends_with('_') || name.len() < 2 {
        return None;
    }
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    let (second, tail) = match rest.split_once(' ') {
        Some((a, b)) => (a, b.trim()),
        None => (rest, ""),
    };
    if second.is_empty() {
        return None;
    }
    let mut joined = String::with_capacity(name.len() + second.len());
    joined.push_str(name);
    joined.push_str(second);
    Some((joined, if tail.is_empty() { None } else { Some(tail) }))
}

/// A plan step with its head replaced by the registered tool's own name
/// (2026-12-24, security review): the renderer accepts `-` for `_`, an alias
/// and the split-underscore spelling, so a check that looks up the head as
/// written would find no tool for a step that still runs.  `resolve` maps a
/// name or alias to the canonical name.  `None` when nothing is registered
/// under any accepted spelling; the renderer refuses such a step.
pub fn canonical_step(cmd: &str, resolve: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let trimmed = cmd.trim();
    let (head, arg) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    let join = |mut name: String, arg: &str| {
        if !arg.is_empty() {
            name.push(' ');
            name.push_str(arg);
        }
        name
    };
    if let Some(name) = resolve(&head.replace('-', "_")) {
        return Some(join(name, arg.trim()));
    }
    let (joined, tail) = split_underscore_repair(trimmed)?;
    let name = resolve(&joined.replace('-', "_"))?;
    Some(join(name, tail.unwrap_or("")))
}

/// The registered skill a step head loosely names: `head` itself, else with
/// `_` -> `-` (the board case below), else `-` -> `_` (skill names may hold
/// underscores too).  `None` for `skill` itself or an empty head.
fn loose_skill_name(head: &str, is_skill: &dyn Fn(&str) -> bool) -> Option<String> {
    if head.is_empty() || head == "skill" {
        return None;
    }
    if is_skill(head) {
        return Some(String::from(head));
    }
    [head.replace('_', "-"), head.replace('-', "_")]
        .into_iter()
        .find(|n| n != head && is_skill(n))
}

/// `head` + (one space + `rest` when `rest` is non-empty).
fn join_head(head: &str, rest: &str) -> String {
    let mut s = String::with_capacity(head.len() + 1 + rest.len());
    s.push_str(head);
    if !rest.is_empty() {
        s.push(' ');
        s.push_str(rest);
    }
    s
}

/// Lenient head repair for one step cmd — the standard fuzzy-accept of a
/// KNOWN name (2026-10-11).  Board evidence (Orange Pi 5B,
/// qwen2.5-1.5b, bench item 1, 2026-10-11): with `rag-lookup` routed and
/// shown as `skill rag-lookup …`, the model wrote
/// `"cmd":"rag_lookup topic=prostate cancer guidelines"` — it dropped the
/// `skill ` prefix and spelled the hyphen as an underscore, so coverage
/// called the step unrouted and the whole turn ended `no-route` although
/// the intent named exactly one registered skill.  Refusing a spelling that
/// resolves to one identifier helps nobody; executing a guess would be
/// worse, so this only ever maps onto a name the registry already holds
/// (`is_skill` / `is_tool`) and every downstream gate (coverage against the
/// route, expansion, render) still judges the result.
///
/// Returns the canonical cmd when a repair applies, `None` when `cmd` is
/// already canonical or names nothing known:
/// - `rag_lookup x=y` / `rag-lookup x=y` -> `skill rag-lookup x=y`
///   (a bare head that, `_`/`-`-folded, is a registered skill);
/// - `skill rag_lookup x=y` -> `skill rag-lookup x=y`;
/// - `fw-status` -> `fw_status` (a dashed spelling of a registered tool;
///   the render gate already folds dashes, this makes it visible);
/// - `wifi_ status` -> `wifi_status` and `rag_ lookup x=y` ->
///   `skill rag-lookup x=y` (the [`split_underscore_repair`] shape).
///
/// An exact tool name or alias wins and is left alone; the `need_tool`
/// sentinel is never rewritten.  Splits only at ASCII spaces, so no slice
/// can cut a UTF-8 sequence.
pub fn canonical_step_cmd(
    cmd: &str,
    is_skill: &dyn Fn(&str) -> bool,
    is_tool: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || need_tool_words(trimmed).is_some() {
        return None;
    }
    let (head, rest) = match trimmed.split_once(' ') {
        Some((h, r)) => (h, r.trim_start()),
        None => (trimmed, ""),
    };
    let as_skill = |name: &str, tail: &str| {
        let mut s = String::from("skill ");
        s.push_str(&join_head(name, tail));
        s
    };
    if head == "skill" {
        let (name, tail) = match rest.split_once(' ') {
            Some((n, t)) => (n, t.trim_start()),
            None => (rest, ""),
        };
        if is_skill(name) {
            return None;
        }
        if let Some(canon) = loose_skill_name(name, is_skill) {
            return Some(as_skill(&canon, tail));
        }
        // `skill logs- review` -> `skill logs-review` (board 2026-12-05, 1.5B
        // bench item 2: the tokenizer offers "review" and " review" after the
        // hyphen, the same slip as `wifi_ status`).  Only when the join IS a
        // registered skill.
        if name.len() > 1 && name.ends_with('-') && !tail.is_empty() {
            let (second, after) = match tail.split_once(' ') {
                Some((a, b)) => (a, b.trim_start()),
                None => (tail, ""),
            };
            let mut joined = String::from(name);
            joined.push_str(second);
            return loose_skill_name(&joined, is_skill).map(|canon| as_skill(&canon, after));
        }
        return None;
    }
    if is_tool(head) {
        return None;
    }
    if let Some(canon) = loose_skill_name(head, is_skill) {
        return Some(as_skill(&canon, rest));
    }
    if head.contains('-') {
        let underscored = head.replace('-', "_");
        if is_tool(&underscored) {
            return Some(join_head(&underscored, rest));
        }
    }
    let (joined, tail) = split_underscore_repair(trimmed)?;
    let tail = tail.unwrap_or("");
    if is_tool(&joined) {
        return Some(join_head(&joined, tail));
    }
    loose_skill_name(&joined, is_skill).map(|canon| as_skill(&canon, tail))
}

/// Manifest-level [`canonical_step_cmd`]: re-emit `manifest` with every
/// repairable step head rewritten to its canonical form, so coverage,
/// expansion, the render gate and the operator's plan display all see
/// `skill rag-lookup topic=…`, never the model's `rag_lookup topic=…`.
/// Returns the `repaired` flag: true (and the manifest appended to `out`)
/// when any step changed, false when none did or the manifest does not
/// parse — the bench then scores the turn `pass-repaired`, not `pass`.
/// Append-style: the caller MUST `out.clear()` first.
pub fn normalize_step_heads(
    manifest: &str,
    is_skill: &dyn Fn(&str) -> bool,
    is_tool: &dyn Fn(&str) -> bool,
    out: &mut String,
) -> bool {
    let mut ignored = alloc::vec::Vec::new();
    normalize_step_heads_report(manifest, is_skill, is_tool, out, &mut ignored)
}

/// [`normalize_step_heads`], plus every applied rewrite in `changes` as
/// `(model cmd, canonical cmd)` pairs (2026-10-23 operator feedback: the
/// `pass-repaired` bench verdict and the "plan repaired" console line said
/// THAT a repair fired, never WHAT was rewritten — the plan-turn trace
/// carries these pairs onto the console and into the per-task bench line).
/// `changes` is only appended to; clear it first when a fresh list is
/// wanted.  Append-style: the caller MUST `out.clear()` first.
pub fn normalize_step_heads_report(
    manifest: &str,
    is_skill: &dyn Fn(&str) -> bool,
    is_tool: &dyn Fn(&str) -> bool,
    out: &mut String,
    changes: &mut alloc::vec::Vec<(String, String)>,
) -> bool {
    let Ok(parsed) = taskgraph::parse_manifest(manifest.as_bytes()) else {
        return false;
    };
    let rewritten: alloc::vec::Vec<Option<String>> = parsed
        .steps
        .iter()
        .map(|s| canonical_step_cmd(&s.cmd, is_skill, is_tool))
        .collect();
    if rewritten.iter().all(Option::is_none) {
        return false;
    }
    for (s, new_cmd) in parsed.steps.iter().zip(&rewritten) {
        if let Some(n) = new_cmd {
            changes.push((s.cmd.clone(), n.clone()));
        }
    }
    let steps: alloc::vec::Vec<EmitStep<'_>> = parsed
        .steps
        .iter()
        .zip(&rewritten)
        .map(|(s, new_cmd)| EmitStep {
            id: s.id.as_str(),
            cmd: new_cmd.as_deref().unwrap_or(s.cmd.as_str()),
            retries: s.retries,
            needs: s
                .needs
                .iter()
                .filter_map(|&d| parsed.steps.get(d as usize).map(|n| n.id.as_str()))
                .collect(),
            expect: s.expect.as_deref(),
        })
        .collect();
    emit_canonical_manifest(out, &parsed.name, &steps);
    true
}

/// Drop an argument the model attached to a registered NO-ARG tool
/// (2026-10-21, Qwen2.5-0.5B bench item 3: `agent_workflow_scan
/// key=run_a_threat_scan` was rejected even after clause completion added
/// the requested `agent_status`).  `takes_arg_of` is the registry's
/// `ToolManifest::takes_arg` lookup: `Some(false)` authorises this exact
/// rewrite, `Some(true)` preserves the argument byte-for-byte, and `None`
/// leaves unknown tools, sentinel steps and unexpanded skills untouched.
///
/// This runs only in the plan-author repair pipeline, not in saved-skill
/// validation or the shared renderer.  The rewritten manifest still goes
/// through coverage, DAG validation and the strict render gate, so missing
/// required arguments and unknown tools remain failures.  Step order, ids,
/// resolved dependencies, retries and expectations are preserved.
/// Append-style: the caller MUST `out.clear()` first.
pub fn drop_noarg_step_args(
    manifest: &str,
    takes_arg_of: &dyn Fn(&str) -> Option<bool>,
    out: &mut String,
) -> bool {
    let mut ignored = alloc::vec::Vec::new();
    drop_noarg_step_args_report(manifest, takes_arg_of, out, &mut ignored)
}

/// [`drop_noarg_step_args`], plus every dropped argument in `changes` as
/// `(model cmd, canonical cmd)` pairs, where the canonical cmd is the bare
/// no-arg head (2026-10-23: see [`normalize_step_heads_report`] — the
/// console/bench repair notes print these pairs).  `changes` is only
/// appended to.  Append-style: the caller MUST `out.clear()` first.
pub fn drop_noarg_step_args_report(
    manifest: &str,
    takes_arg_of: &dyn Fn(&str) -> Option<bool>,
    out: &mut String,
    changes: &mut alloc::vec::Vec<(String, String)>,
) -> bool {
    let Ok(parsed) = taskgraph::parse_manifest(manifest.as_bytes()) else {
        return false;
    };
    let rewritten: alloc::vec::Vec<Option<String>> = parsed
        .steps
        .iter()
        .map(|s| {
            let cmd = s.cmd.trim();
            let (head, rest) = cmd.split_once(' ')?;
            if rest.trim().is_empty() || takes_arg_of(head) != Some(false) {
                return None;
            }
            Some(String::from(head))
        })
        .collect();
    if rewritten.iter().all(Option::is_none) {
        return false;
    }
    for (s, new_cmd) in parsed.steps.iter().zip(&rewritten) {
        if let Some(n) = new_cmd {
            changes.push((s.cmd.clone(), n.clone()));
        }
    }
    let steps: alloc::vec::Vec<EmitStep<'_>> = parsed
        .steps
        .iter()
        .zip(&rewritten)
        .map(|(s, new_cmd)| EmitStep {
            id: s.id.as_str(),
            cmd: new_cmd.as_deref().unwrap_or(s.cmd.as_str()),
            retries: s.retries,
            needs: s
                .needs
                .iter()
                .filter_map(|&d| parsed.steps.get(d as usize).map(|n| n.id.as_str()))
                .collect(),
            expect: s.expect.as_deref(),
        })
        .collect();
    emit_canonical_manifest(out, &parsed.name, &steps);
    true
}

/// Key a bare skill argument (board 2026-10-31, Qwen2.5-0.5B bench: 2 of 6
/// failures were `skill-error` from `rag-lookup check the firewall and` /
/// `rag-lookup summary` — the right skill, its one parameter written as
/// bare words with no `topic=`, which [`parse_skill_invocation`] rejects
/// and the whole plan dies).  `sole_param_of` returns the skill's single
/// REQUIRED parameter name (`None` for unknown skills or any other arity,
/// which are left untouched), so `skill NAME words` becomes
/// `skill NAME param=words`.  A rest with no `=` is keyed; a rest that is
/// one `otherkey=words` is re-keyed (2026-12-18); a correct key, two `=`
/// or an odd key are never second-guessed — and
/// the keyed value still passes `substitute_params` validation.  `changes`
/// receives `(model cmd, keyed cmd)` pairs.  Append-style: the caller MUST
/// `out.clear()` first.
pub fn key_bare_skill_args_report(
    manifest: &str,
    sole_param_of: &dyn Fn(&str) -> Option<String>,
    out: &mut String,
    changes: &mut alloc::vec::Vec<(String, String)>,
) -> bool {
    let Ok(parsed) = taskgraph::parse_manifest(manifest.as_bytes()) else {
        return false;
    };
    let rewritten: alloc::vec::Vec<Option<String>> = parsed
        .steps
        .iter()
        .map(|s| {
            let rest = s.cmd.trim().strip_prefix("skill ")?.trim_start();
            let (name, tail) = rest.split_once(' ')?;
            let tail = tail.trim();
            if tail.is_empty() {
                return None;
            }
            let param = sole_param_of(name)?;
            // Wrong key name (board 2026-12-18, 0.5B bench item 4: `rag-lookup
            // query=Hypertension treatment guidelines` died as `skill-error`).
            // The skill's ONE required parameter is missing and the model
            // wrote exactly one `word=` in front, so that word can only be a
            // misnamed spelling of it; without the rename the plan cannot run
            // at all.  Two `=` or a key with a space are left alone.
            let tail = match tail.split_once('=') {
                None => tail,
                Some((key, value)) => {
                    let key_ok = !key.is_empty()
                        && key
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                    if key == param || !key_ok || value.contains('=') || value.trim().is_empty() {
                        return None;
                    }
                    value.trim()
                }
            };
            let mut n = String::from("skill ");
            n.push_str(name);
            n.push(' ');
            n.push_str(&param);
            n.push('=');
            n.push_str(tail);
            Some(n)
        })
        .collect();
    if rewritten.iter().all(Option::is_none) {
        return false;
    }
    for (s, new_cmd) in parsed.steps.iter().zip(&rewritten) {
        if let Some(n) = new_cmd {
            changes.push((s.cmd.clone(), n.clone()));
        }
    }
    let steps: alloc::vec::Vec<EmitStep<'_>> = parsed
        .steps
        .iter()
        .zip(&rewritten)
        .map(|(s, new_cmd)| EmitStep {
            id: s.id.as_str(),
            cmd: new_cmd.as_deref().unwrap_or(s.cmd.as_str()),
            retries: s.retries,
            needs: s
                .needs
                .iter()
                .filter_map(|&d| parsed.steps.get(d as usize).map(|n| n.id.as_str()))
                .collect(),
            expect: s.expect.as_deref(),
        })
        .collect();
    emit_canonical_manifest(out, &parsed.name, &steps);
    true
}

/// Mark a tool line carries when the tool takes an argument
/// ([`push_tool_line`]); the seeded `planner.rules` defines it ("A name
/// marked (+arg) MUST be followed by one space and the argument text, all
/// inside cmd").  A plain ASCII token so the catalog stays greppable and
/// the prompt stays angle-bracket free.
pub const ARG_MARKER: &str = "(+arg)";

/// Append one planner tool line, `name (+arg) — description` (no newline;
/// the spec §6 `{{tools}}` format, kept from the pre-router catalog so
/// prior evals stay comparable).
///
/// "(+arg)" (2026-09-22, was " [arg]"): a bracketed token in the tools list
/// reads to a 1.5B author as a KEY, and it emitted
/// `"cmd":"rag_ query","args":["prostate cancer guidelines"]` — an "args"
/// key the prompt explicitly forbids.  The rules text defines "(+arg)", so
/// the tools list and the rules teach one mark with one meaning.
pub fn push_tool_line(t: &super::agent_manifest::ToolManifest, out: &mut String) {
    out.push_str(&t.name);
    if t.takes_arg() {
        out.push(' ');
        out.push_str(ARG_MARKER);
    }
    out.push_str(" — ");
    out.push_str(&t.description);
}

/// Whether the tool a plan / skill step names may run AS A STEP (2026-10-11
/// review): `plan_step: false` (`dag_*` — a plan is itself a task-DAG, so a
/// step re-entering `dag` is refused) used to be enforced only by hiding
/// those tools from the catalog and by a first-token `dag` check on the
/// rendered command; a manifest flag that the executor never consults is a
/// prompt hint, not a rule. `plan_step_of(name)` returns the named tool's
/// `plan_step` flag, or `None` when no tool (name or alias) has that name.
///
/// The head is resolved the way the step renderer resolves it: the first
/// space-separated token, else — for the split-underscore shape
/// (`"wifi_ status"`, see [`split_underscore_repair`]) — the repaired join.
/// Unregistered fails closed.
pub fn step_head_allowed(cmd: &str, plan_step_of: &dyn Fn(&str) -> Option<bool>) -> bool {
    let head = cmd.trim().split(' ').next().unwrap_or("");
    if let Some(allowed) = plan_step_of(head) {
        return allowed;
    }
    match split_underscore_repair(cmd) {
        Some((joined, _)) => plan_step_of(&joined).unwrap_or(false),
        None => false,
    }
}

/// The `Tools:` line of every plan prompt (`.agents/nexusai/prompts/
/// planner/layout.md`, required by `plan_template::validate`): the
/// stable-prefix boundary since routing (2026-10-11).  Everything above it
/// — system, schema, rules — is identical on every plan turn; the routed
/// tools, skills, the request-derived example and the request all sit
/// below it, so the KV rows for the head are snapshot-cacheable
/// (`kernel::kv_snapshot`) and the prewarm (`cli::prewarm_plan_kv`) warms
/// exactly that head.
pub const PLAN_PROMPT_TOOLS_MARKER: &str = super::plan_template::TOOLS_MARKER;

/// The `Request:` line above the request (2026-10-06 boundary marker).
/// Kept as the fallback anchor for a prompt without a `Tools:` line.
pub const PLAN_PROMPT_REQUEST_MARKER: &str = super::plan_template::REQUEST_MARKER;

/// Byte offset of the stable-prefix boundary inside a fully-built plan
/// prompt — `prompt[..offset]` is the byte-stable head: the start of the
/// first `Tools:` line, else of the `Request:` line
/// (`plan_template::stable_prefix_bytes`, which explains why the LINE
/// start, not the marker's leading newline).  The engine's plan-turn
/// infer paths call this on the templated prompt to declare the
/// snapshot-cache boundary; chat turns carry neither marker (`None`) and
/// never touch the snapshot cache.
pub fn plan_prompt_stable_prefix_bytes(prompt: &str) -> Option<usize> {
    super::plan_template::stable_prefix_bytes(prompt)
}

/// What the KV prewarm (`cli::prewarm_plan_kv`) forwards of a plan prompt
/// built for the empty request: the stable head PLUS the marker line it
/// ends at (`Tools:\n`), then nothing — everything below is per-request.
/// The marker line rides along because it is byte-stable layout text and
/// lets the engine find the boundary ([`plan_prompt_stable_prefix_bytes`])
/// in the warm prompt itself and SNAPSHOT the head's KV rows
/// (`kernel::kv_snapshot`); a warm without it only warms the live cache.
/// `""` when the prompt has no boundary (nothing is cacheable).
pub fn plan_prompt_warm_prefix(prompt: &str) -> &str {
    let Some(stable) = plan_prompt_stable_prefix_bytes(prompt) else {
        return "";
    };
    let end = prompt[stable..]
        .find('\n')
        .map_or(prompt.len(), |i| stable + i + 1);
    &prompt[..end]
}

/// Assemble the planner prompt for `request` from the five templates and
/// the router's `rs` (spec 2026-10-11 §6) — the ONE builder behind the
/// plan turn, the bench, `agent plan prompt` and the prewarm
/// (`cli::build_current_plan_prompt` resolves the templates and the route,
/// then calls this under the registry lock; pure string building, no I/O).
///
/// `{{tools}}`: one [`push_tool_line`] line per routed tool in rank order;
/// `{{skills}}`: [`skill_catalog_line`] per routed (on-match, pinned
/// `always`) skill, its `SKILL.md` guidance paragraph under it while the
/// `router.json` body budget allows.  Budgets: `prompt_budget_tokens` /
/// `skill_body_budget_tokens` from `router.json`
/// (`plan_template::assemble` documents the drop order).  A stale id (the
/// registry changed between `route` and this call) is skipped, never
/// indexed.
///
/// Returns the stable-prefix offset into `out` and the SHOWN route: `rs`
/// trimmed to the tools and skills whose catalog lines the budget actually
/// rendered (stale ids dropped too; `widened`/`scores` carried over).  The
/// caller publishes THAT set for the grammar mask and checks coverage
/// against it (final review 2026-10-11): a candidate cut for budget — or a
/// pinned `inject: always` skill that no longer fits — was never shown to
/// the model, so it must not be decodable or count as routed either.
///
/// On a zero-hit widened route (`RouteSet::zero_hit_widen`) the worked
/// example is BLANKED for this render: its `{{tool_1}}`/`{{tool_2}}` would
/// be the registry's alphabetical head, and the greedy planner copies the
/// example instead of reading the catalog (board 2026-10-25: "check cpu" →
/// `agent_journal` + `agent_status` with `htop_snapshot` listed below).
/// `planner.schema` still states the manifest shape explicitly, and the
/// grammar mask enforces it at decode time.
pub fn assemble_plan_prompt(
    reg: &super::agent_registry::Registry,
    rs: &super::agent_router::RouteSet,
    parts: &super::plan_template::PromptParts<'_>,
    request: &str,
    out: &mut String,
) -> Result<(usize, super::agent_router::RouteSet), super::plan_template::TemplateError> {
    use super::plan_template::Candidate;
    let blanked;
    let parts = if rs.zero_hit_widen() {
        blanked = super::plan_template::PromptParts {
            example: "",
            ..*parts
        };
        &blanked
    } else {
        parts
    };
    // Clause-first order (2026-12-01, board bench 1.5B 7/10): the tools
    // the per-clause ranking picked for this request are listed first, in
    // the order the request names them.  The worked example cites the top
    // two LISTED tools and the greedy planner copies it, so a plain BM25
    // order taught it the wrong pair (bench item 1: `rag_query <first
    // words>` first, `fw_status` dropped; item 2: `audit_tail` instead of
    // the journal).  Only tools already in the route move; nothing is
    // added, and a zero-hit widened route keeps its order (no clause
    // clears the floor there anyway, and its example is blanked).
    let clause_ids = if rs.zero_hit_widen() {
        alloc::vec::Vec::new()
    } else {
        reg.index
            .as_ref()
            .map(|idx| idx.clause_tools(request))
            .unwrap_or_default()
    };
    let ordered = clause_first(&rs.tools, &clause_ids);
    let (tool_ids, tools): (alloc::vec::Vec<u16>, alloc::vec::Vec<Candidate<'_>>) = ordered
        .iter()
        .filter_map(|&i| reg.tools.get(usize::from(i)).map(|t| (i, t)))
        .map(|(i, t)| {
            let mut line = String::new();
            push_tool_line(t, &mut line);
            let c = Candidate {
                name: &t.name,
                line,
                body: "",
                takes_arg: t.takes_arg(),
                egress: t.egress,
            };
            (i, c)
        })
        .unzip();
    let (skill_ids, skills): (alloc::vec::Vec<u16>, alloc::vec::Vec<Candidate<'_>>) = rs
        .skills
        .iter()
        .filter_map(|&i| reg.skills.get(usize::from(i)).map(|s| (i, s)))
        .map(|(i, s)| {
            let c = Candidate {
                name: &s.name,
                line: skill_catalog_line(s),
                body: &s.guidance,
                takes_arg: false,
                egress: false,
            };
            (i, c)
        })
        .unzip();
    // Agent world model Task 10 (2026-12-02): live facts the listed tools'
    // preconditions read, below the `Tools:` line (stable prefix unchanged).
    let world = super::world_state::prompt_block(reg, tools.iter().map(|c| c.name));
    // `{{actions}}`: the action clauses, numbered in the order asked.
    let mut actions = String::new();
    if let Some(idx) = reg.index.as_ref() {
        use core::fmt::Write as _;
        for (i, (clause, tool)) in idx.action_clauses(request).iter().enumerate() {
            if i != 0 {
                actions.push('\n');
            }
            // The clause is already in `Request:` in full; here it is a
            // label, cut at 160 bytes (64 until the context window went
            // to 4096 on 2026-12-05) so a maximum-length request does not
            // cost the prompt budget twice.
            let mut cut = clause.len().min(160);
            while !clause.is_char_boundary(cut) {
                cut -= 1;
            }
            let _ = write!(actions, "{}. {}", i + 1, &clause[..cut]);
            // Only a tool the prompt actually lists.
            if let Some(t) = tool
                .and_then(|t| reg.tools.get(usize::from(t)))
                .filter(|t| tools.iter().any(|c| c.name == t.name))
            {
                let _ = write!(actions, " -> {}", t.name);
            }
        }
    }
    let shown = super::plan_template::assemble_with_actions(
        parts,
        &tools,
        &skills,
        request,
        &world,
        &actions,
        reg.config.prompt_budget_tokens,
        reg.config.skill_body_budget_tokens,
        out,
    )?;
    let trimmed = super::agent_router::RouteSet {
        tools: tool_ids[..shown.tools].to_vec(),
        skills: skill_ids[..shown.skills].to_vec(),
        widened: rs.widened,
        scores: rs.scores.clone(),
    };
    Ok((shown.stable, trimmed))
}

/// `tools` (router rank order) with the members of `clause` (per-clause
/// picks, request order) moved to the front in `clause` order; the rest
/// keep their rank order.  A clause id not in `tools` is ignored: the
/// prompt never shows a tool the route did not offer.  See
/// [`assemble_plan_prompt`] for why.
pub fn clause_first(tools: &[u16], clause: &[u16]) -> alloc::vec::Vec<u16> {
    let mut out: alloc::vec::Vec<u16> = clause
        .iter()
        .copied()
        .filter(|c| tools.contains(c))
        .collect();
    out.dedup();
    for &t in tools {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// Depth of a plan DAG: the number of steps on its longest `needs` chain
/// (1 for independent steps, 0 for an empty plan).  A `needs` index past
/// the last step, or a cycle, contributes nothing further (the bench reports the
/// plan as authored; `taskgraph::plan` judges validity separately).
pub fn dag_depth(steps: &[super::taskgraph::DagStep]) -> usize {
    fn depth_of(
        steps: &[super::taskgraph::DagStep],
        i: usize,
        memo: &mut [usize],
        on_path: &mut [bool],
    ) -> usize {
        if memo[i] != 0 {
            return memo[i];
        }
        if on_path[i] {
            return 0;
        }
        on_path[i] = true;
        let mut best = 0;
        for &need in &steps[i].needs {
            let j = need as usize;
            if j < steps.len() {
                best = best.max(depth_of(steps, j, memo, on_path));
            }
        }
        on_path[i] = false;
        memo[i] = best + 1;
        memo[i]
    }
    let mut memo = alloc::vec![0usize; steps.len()];
    let mut on_path = alloc::vec![false; steps.len()];
    (0..steps.len())
        .map(|i| depth_of(steps, i, &mut memo, &mut on_path))
        .max()
        .unwrap_or(0)
}

/// Bench breakdown (2026-12-01 operator request): planner-earned passes
/// bucketed by how many actions the task asks for (its expectation's
/// clause count) and by the depth of the plan the turn produced
/// ([`dag_depth`]; 0 = no plan).  Buckets above [`BREAKDOWN_MAX`] fold into
/// the last one.
pub const BREAKDOWN_MAX: usize = 6;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BenchBreakdown {
    /// `(model passes, tasks)` by requested action count.
    pub by_actions: [(u32, u32); BREAKDOWN_MAX + 1],
    /// `(model passes, tasks)` by authored plan depth.
    pub by_depth: [(u32, u32); BREAKDOWN_MAX + 1],
}

impl BenchBreakdown {
    /// `model_pass` = a `pass*` verdict other than `pass-clause`, the same
    /// rule [`BenchTally::model_pass`] scores.
    pub fn record(&mut self, actions: usize, depth: usize, verdict: &str) {
        let won = u32::from(verdict.starts_with("pass") && verdict != "pass-clause");
        for (slot, n) in [(&mut self.by_actions, actions), (&mut self.by_depth, depth)] {
            let b = &mut slot[n.min(BREAKDOWN_MAX)];
            b.0 += won;
            b.1 += 1;
        }
    }

    /// Two lines: `agent: plan bench by actions 1:P/N 2:P/N ...` and
    /// `agent: plan bench by depth 0:P/N 1:P/N ...`; empty buckets omitted.
    pub fn summary(&self, out: &mut String) {
        use core::fmt::Write as _;
        for (label, slot) in [("actions", &self.by_actions), ("depth", &self.by_depth)] {
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = write!(out, "agent: plan bench by {label}");
            for (n, (p, t)) in slot.iter().enumerate() {
                if *t > 0 {
                    let plus = if n == BREAKDOWN_MAX { "+" } else { "" };
                    let _ = write!(out, " {n}{plus}:{p}/{t}");
                }
            }
        }
    }
}

/// One `{{skills}}` catalog line in literal invocation form:
/// `skill NAME p1=<p1> p2=<p2> — description`, required params first, then
/// optional ones (declaration order within each group).  Why the names are
/// shown at all: since 2026-10-11 a plan step may pass
/// `skill NAME key=value`, and a model that never sees the key names
/// either omits them (`skill-needs-params`) or invents one
/// (`skill-bad-invocation`).
///
/// Why the invocation form (was `skill NAME — desc (params: topic*)`):
/// board 2026-10-11 (qwen2.5-1.5b, bench item 1) the model wrote the routed
/// `rag-lookup` as a bare `rag_lookup topic=…` — it copied the NAME but not
/// the `skill ` verb, and pasted the params from a suffix it had to
/// reassemble.  A line the model can copy verbatim, replacing only the
/// `<…>` value slot, leaves nothing to reassemble; the seeded
/// `planner.rules` says exactly that, and `planner.schema` already forbids
/// leaving an angle-bracket placeholder in a value.
pub fn skill_catalog_line(s: &super::agent_manifest::SkillPackage) -> String {
    let mut line = alloc::format!("skill {}", s.name);
    let ordered = s
        .params
        .iter()
        .filter(|p| p.required)
        .chain(s.params.iter().filter(|p| !p.required));
    for p in ordered {
        line.push(' ');
        line.push_str(&p.name);
        line.push_str("=<");
        line.push_str(&p.name);
        line.push('>');
    }
    line.push_str(" — ");
    line.push_str(&s.description);
    line
}

/// Per-step cap (bytes) on the captured console-output excerpt fed to the
/// report-synthesis prompt (2026-10-27).  Plan steps are capped at 6
/// (`CONSOLE_PLAN_MAX_STEPS` in cli.rs), so one plan's excerpts cost at most
/// ~1.5 KiB of the answer prompt (`plan_summary::build_prompt`).
pub const STEP_OUTPUT_EXCERPT_MAX: usize = 256;

/// Sanitize a DAG step's captured console output into a short excerpt for
/// the report-synthesis prompt (2026-10-27, "check cpu" incident: the
/// synthesis model saw only step id/cmd/outcome and invented "No output
/// from htop was produced" while htop's output had printed fine).  The
/// capture stream carries ANSI escape sequences (full-screen tools repaint
/// with them) and CRLF endings — raw token noise for a 0.5B-class model —
/// so this keeps printable ASCII, collapses blank-line runs, normalizes to
/// LF, and keeps the TAIL when over [`STEP_OUTPUT_EXCERPT_MAX`] (the last
/// chunk holds the final state; a leading "..." marks the cut).  Pure:
/// no I/O, no allocation beyond `out`.
pub fn step_output_excerpt(captured: &[u8], out: &mut String) {
    sanitize_step_output(captured, out);
    if out.len() > STEP_OUTPUT_EXCERPT_MAX {
        // ASCII-only at this point, so any byte offset is a char boundary.
        // "..." replaces the cut head, so the excerpt lands exactly on the
        // cap.
        let cut = out.len() + 3 - STEP_OUTPUT_EXCERPT_MAX;
        out.replace_range(..cut, "...");
    }
}

/// Excerpt of a step that SUCCEEDED: keeps the HEAD. Status verbs print the
/// human summary first and a machine key=value tail last, so the tail rule
/// handed the model only `htop mem used=…` and never the CPU figure it was
/// asked about (board 2026-11-02, "check cpu"). A failed step keeps
/// [`step_output_excerpt`]'s tail, where the error is.
pub fn step_output_head_excerpt(captured: &[u8], out: &mut String) {
    sanitize_step_output(captured, out);
    if out.len() > STEP_OUTPUT_EXCERPT_MAX {
        // ASCII-only, same as above; "..." lands the excerpt on the cap.
        out.truncate(STEP_OUTPUT_EXCERPT_MAX - 3);
        out.push_str("...");
    }
}

/// Bytes of a document the answer may rest on (2026-12-29): 256 held little
/// more than its title.  About 400 tokens, half of `plan_summary`'s room.
pub const DOCUMENT_EXCERPT_MAX: usize = 1536;

/// Excerpt of a step that passed: more of a document than of a status verb.
pub fn passed_step_excerpt(cmd: &str, captured: &[u8], out: &mut String) {
    if super::doc_line::prints_content(cmd) {
        document_excerpt(captured, out);
    } else {
        step_output_head_excerpt(captured, out);
    }
}

/// The beginning of what a document says.  Its letters are kept: dropping all
/// but ASCII, as for a status line, turned "Größe" into "Gre".
fn document_excerpt(captured: &[u8], out: &mut String) {
    out.clear();
    for line in String::from_utf8_lossy(captured).lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.extend(line.chars().filter(|c| !c.is_control()));
        if out.len() > DOCUMENT_EXCERPT_MAX {
            break;
        }
    }
    *out = shortened(out, DOCUMENT_EXCERPT_MAX);
}

/// At most `max` bytes of `text`; `...` at the end says that some is missing.
#[must_use]
pub fn shortened(text: &str, max: usize) -> String {
    if text.len() <= max {
        return String::from(text);
    }
    let mut n = max.saturating_sub(3);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    let mut out = String::from(&text[..n]);
    out.push_str("...");
    out
}

fn sanitize_step_output(captured: &[u8], out: &mut String) {
    out.clear();
    let mut i = 0usize;
    while i < captured.len() {
        let b = captured[i];
        if b == 0x1b {
            // Skip CSI (`ESC [ params final`) and two-byte (`ESC x`)
            // escape sequences; a truncated trailing sequence just ends
            // the scan.
            i += 1;
            if i < captured.len() && captured[i] == b'[' {
                i += 1;
                while i < captured.len() && !(0x40..=0x7e).contains(&captured[i]) {
                    i += 1;
                }
                if i < captured.len() {
                    i += 1;
                }
            } else if i < captured.len() {
                i += 1;
            }
            continue;
        }
        match b {
            // Collapse blank-line runs and drop leading newlines:
            // dense excerpts spend the byte budget on content.
            b'\n' if !out.is_empty() && !out.ends_with('\n') => out.push('\n'),
            0x20..=0x7e => out.push(b as char),
            _ => {}
        }
        i += 1;
    }
    let trimmed = out.trim_end_matches('\n').len();
    out.truncate(trimmed);
}

/// Max `key=value` params one `skill NAME …` plan step may pass — the
/// console `agent skill run` cap, so a plan can never express an
/// invocation the operator could not type.
pub const SKILL_STEP_MAX_PARAMS: usize = 8;

/// Parse a plan step's `skill NAME [key=value …]` cmd into the skill name
/// and its params (2026-10-11).  Tokens split on spaces (runs collapse); a
/// token containing `=` starts a new `key=value` (split at its FIRST `=`),
/// and a token without one appends to the current value with a single
/// space — so `skill rag-lookup topic=prostate cancer guidelines` yields
/// `topic = "prostate cancer guidelines"`.  Why multi-word: a RAG topic is
/// a phrase, and the model reliably writes it unquoted (the console's
/// single-token `k=v` would force one-word topics).  The price: a later
/// word of a value cannot itself contain `=`.
///
/// `skill-bad-invocation` for: a head other than `skill`, no NAME, a bare
/// word right after NAME (no param to append to), a duplicate key, an
/// empty value, or more than [`SKILL_STEP_MAX_PARAMS`] params.  Names and
/// values are validated later by [`substitute_params`], the function the
/// console path uses too, so both accept exactly the same values.  `=` is
/// ASCII, so `split_once` never cuts a UTF-8 sequence.
/// Parsed `skill NAME k=v ...` command line: (skill name, (key, value) params).
pub type SkillInvocation<'a> = (&'a str, alloc::vec::Vec<(&'a str, alloc::string::String)>);

pub fn parse_skill_invocation(cmd: &str) -> Result<SkillInvocation<'_>, &'static str> {
    let mut tokens = cmd.split(' ').filter(|t| !t.is_empty());
    if tokens.next() != Some("skill") {
        return Err("skill-bad-invocation");
    }
    let name = tokens.next().ok_or("skill-bad-invocation")?;
    let mut params: alloc::vec::Vec<(&str, String)> = alloc::vec::Vec::new();
    for tok in tokens {
        if let Some((key, value)) = tok.split_once('=') {
            if params.len() >= SKILL_STEP_MAX_PARAMS || params.iter().any(|(k, _)| *k == key) {
                return Err("skill-bad-invocation");
            }
            params.push((key, String::from(value)));
        } else {
            let Some((_, value)) = params.last_mut() else {
                return Err("skill-bad-invocation");
            };
            if !value.is_empty() {
                value.push(' ');
            }
            value.push_str(tok);
        }
    }
    if params.iter().any(|(_, v)| v.is_empty()) {
        return Err("skill-bad-invocation");
    }
    Ok((name, params))
}

/// The `${name}` placeholder names in a skill manifest, in order (repeats
/// kept), scanned exactly like [`substitute_params`] does (`$${` is the
/// literal escape and names nothing; an unclosed `${` names nothing).
/// Slicing is at `$`/`{`/`}` offsets — all ASCII, so always on a char
/// boundary.
fn placeholder_names(manifest: &str) -> alloc::vec::Vec<&str> {
    let bytes = manifest.as_bytes();
    let mut names = alloc::vec::Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') && bytes.get(i + 2) == Some(&b'{') {
                i += 3;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'{') {
                if let Some(rel) = manifest[i + 2..].find('}') {
                    names.push(&manifest[i + 2..i + 2 + rel]);
                    i += 2 + rel + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    names
}

/// Errors from [`substitute_params`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillError {
    /// A supplied param name isn't `[A-Za-z0-9_-]{1,32}`.
    BadParamName,
    /// A supplied param value isn't printable ASCII `<= 128` bytes, or
    /// holds a byte [`valid_param_value`] refuses.
    BadParamValue,
    /// A `${name}` placeholder in the manifest has no matching param.
    /// The payload is the placeholder's own name.
    Unresolved(String),
    /// The substituted output exceeds `taskgraph::MAX_MANIFEST_BYTES`.
    TooLarge,
}

fn valid_param_name(name: &str) -> bool {
    let len = name.len();
    (1..=32).contains(&len)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Printable ASCII (space included — plan steps pass multi-word values,
/// 2026-10-11), `<= 128` bytes, minus every byte that could escape its
/// slot: the value is pasted verbatim into the skill's JSON manifest text
/// (`"` / `\` would end or escape the cmd string, `{` / `}` would forge a
/// `${…}` placeholder or JSON structure) and then into a console command
/// line (`;` `|` `&` `$` backtick are separator/expansion metacharacters
/// there).  Before 2026-10-11 these bytes passed and a console
/// `agent skill run x k=a"b` produced a manifest that failed to parse; the
/// console and plan paths share this check, so both refuse them now.
/// `<` `>` (2026-10-11): skill catalog lines show `topic=<topic>` value
/// slots, and a small model may copy the slot verbatim; refusing it fails
/// expansion (so the plan never runs `rag_query <topic>`) instead of
/// querying the placeholder text.
fn valid_param_value(value: &str) -> bool {
    value.len() <= 128
        && value.bytes().all(|b| {
            (0x20..=0x7e).contains(&b)
                && !matches!(
                    b,
                    b'"' | b'\\' | b'{' | b'}' | b';' | b'|' | b'&' | b'$' | b'`' | b'<' | b'>'
                )
        })
}

/// Substitute `${name}` placeholders in `manifest` with the matching
/// `params` entry (single pass). `$${` is a literal escape that
/// produces `${` in the output without triggering substitution. Every
/// supplied param is validated up front (name `[A-Za-z0-9_-]{1,32}`,
/// value per [`valid_param_value`]) regardless of whether the
/// manifest text actually uses it. A placeholder with no matching
/// param is `Unresolved`. The final output is capped at
/// `taskgraph::MAX_MANIFEST_BYTES`.
pub fn substitute_params(manifest: &str, params: &[(&str, &str)]) -> Result<String, SkillError> {
    for (name, value) in params {
        if !valid_param_name(name) {
            return Err(SkillError::BadParamName);
        }
        if !valid_param_value(value) {
            return Err(SkillError::BadParamValue);
        }
    }

    let bytes = manifest.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(manifest.len());
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'$' {
            if bytes.get(i + 1) == Some(&b'$') && bytes.get(i + 2) == Some(&b'{') {
                out.push_str("${");
                i += 3;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'{') {
                if let Some(rel) = manifest[i + 2..].find('}') {
                    let name_end = i + 2 + rel;
                    let name = &manifest[i + 2..name_end];
                    match params.iter().find(|(n, _)| *n == name) {
                        Some((_, value)) => out.push_str(value),
                        None => return Err(SkillError::Unresolved(String::from(name))),
                    }
                    i = name_end + 1;
                    continue;
                }
            }
        }
        // Regular byte (or an unresolvable `$`/`${` with no closing
        // brace): copy exactly one char, respecting UTF-8 boundaries.
        let ch_len = utf8_char_len(bytes[i]);
        let end = (i + ch_len).min(len);
        out.push_str(&manifest[i..end]);
        i = end;
    }

    if out.len() > taskgraph::MAX_MANIFEST_BYTES {
        return Err(SkillError::TooLarge);
    }
    Ok(out)
}

/// Byte length of the UTF-8 character starting with lead byte `b`.
/// Falls back to `1` for a stray continuation/invalid byte so the
/// caller always makes forward progress (input is a valid `&str`, so
/// this fallback is unreachable in practice).
fn utf8_char_len(b: u8) -> usize {
    if b & 0x80 == 0 {
        1
    } else if b & 0xe0 == 0xc0 {
        2
    } else if b & 0xf0 == 0xe0 {
        3
    } else if b & 0xf8 == 0xf0 {
        4
    } else {
        1
    }
}
