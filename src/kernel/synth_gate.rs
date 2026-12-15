//! First-gate requirement extraction for local script synthesis
//! (2026-10-19, operator request: "ask the first gate agent to determine
//! the requirement to execute the prompt").
//!
//! The weak local code emitter keeps failing SEMANTICALLY in ways the
//! mechanical review cannot see: dropping the requested count (echo-3x),
//! copying the few-shot exemplar's count (repeat-once), and emitting
//! loops with no exit path (endless echo).  Parsing the task text with
//! heuristics (`py_names::requested_repetition_count`) only covers the
//! phrasings someone thought to enumerate.
//!
//! The gate turns the task into data instead: one cheap local inference
//! (small prompt, ~40 output tokens, no sampling freedom that matters)
//! answers "what must the script DO" as a tiny JSON object, and
//! `check_script` enforces that contract against the generated body.
//! Requirement extraction is a much easier task than code generation for
//! a 1.5B model, and every field is optional — a gate that abstains
//! (null/missing/unparseable) leaves the heuristic fallback in charge,
//! so the gate can only ever ADD enforcement, never remove it.  A gate
//! infer failure is equally non-fatal: the caller proceeds with
//! `Requirements::default()`.
//!
//! 2026-10-20 incident: `reads_input`/`echoes_input` originally had NO
//! heuristic fallback, so with the gate unavailable a "take input and print
//! it" task accepted a script containing no `input()` at all — which passed
//! review, ran cleanly, and was pinned in the script-recall cache for
//! replay on every exact task match.  `check_script` now derives both from
//! the task text (`py_names::task_requests_console_input` /
//! `task_requests_input_echo`) when the gate abstains, so every field has a
//! fallback.
//!
//! 2026-10-24 incident (board transcript): the planner-0.5B gate answered
//! `{"count":3,"reads_input":true,"echoes_input":"Input now:",
//! "must_terminate":false}` on a "Repeat 3x and then exit" task — a wrong
//! TYPE for `echoes_input` (abstains; heuristic fallback covers it) and a
//! wrong VALUE for `must_terminate` that `check_script` trusted outright.
//! `must_terminate` is the one field whose `false` REMOVES enforcement (it
//! licenses a `while True` input loop), so it is now honored only when the
//! task text itself asks for an endless loop
//! (`py_names::task_requests_endless_loop`) — the same "gate can only ADD
//! enforcement" rule the reads/echo fallbacks keep.  Same transcript,
//! second gap: the task asked for the input prompt "Input now:" and the
//! synthesized `print(input())` dropped it, passed review, and was pinned
//! in the recall cache; the prompt-literal requirement
//! (`py_names::task_input_prompt_text` / `body_input_call_has_prompt`)
//! is derived from the task text and enforced below.
//!
//! 2026-10-25 board transcript follow-up: the gate answered
//! `"echoes_input":"true"` — a QUOTED boolean — and `value_token` collected
//! only `[0-9a-z]` after the colon, so the quoted span yielded zero token
//! bytes and every field silently abstained (`input=- echo=-`) into the
//! heuristic fallback.  `value_token` now collects a quoted span as the
//! token; `parse_bool` accepts quoted "true"/"false" while junk strings
//! still abstain.  Same transcript: the task asked to save the inputs in a
//! file and no gate field covered it — `writes_file` (gate value, else the
//! `py_names::task_requests_file_write` fallback) closes that.
//!
//! 2026-10-25 board incident (echo-3x task, planner-0.5B gate): the gate
//! answered `{"count":3,"reads_input":"Write here","echoes_input":
//! "write here","must_terminate":false,"writes_file":true}` — quoted junk in
//! the reads/echo slots (abstains; heuristics cover them), an
//! un-corroborated `must_terminate=false` (the 2026-10-24 rule already
//! overrides it), and a HALLUCINATED `writes_file: true` on a task that
//! never mentions a file.  A bare gate `true` was trusted outright, so every
//! local synthesis attempt — and the deterministic fallback, which never
//! writes a file — failed the requirements review and the whole request
//! closed on "deterministic synthesis failed".  Like `must_terminate`,
//! `writes_file: true` is now honored only when the task text corroborates
//! it (`py_names::task_requests_file_write`); the "gate can only ADD
//! enforcement" rule cannot survive a field whose spurious `true` demands
//! work the task never requested and the fallback never performs.
//!
//! 2026-10-25 board incident, same transcript, the count half: the gate
//! answered `"count":1` on a count-less task ("write a script where console
//! takes inputs and print text" — the 1 came from a truncated junk reply),
//! and `check_script` trusted it outright (`reqs.count.or_else(heuristic)`
//! — the gate even WON over a genuine task-stated count).  Every local
//! attempt whose body looped `range(3)` failed "the task asks for exactly 1
//! repetitions".  `count` is now display-only: the task text
//! (`py_names::requested_repetition_count`) is the sole ground truth, and
//! `describe` shows a dropped/overridden gate count as `1->-` / `1->3`.

use alloc::format;
use alloc::string::String;

/// What the generated script must do, per the first gate.  `None` = the
/// gate abstained; the corresponding heuristic (or no check) applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Requirements {
    /// Exact repetition count the task states, if any.
    pub count: Option<usize>,
    /// The script must read console input (`input(`).
    pub reads_input: Option<bool>,
    /// The script must print each input back (`print(`).
    pub echoes_input: Option<bool>,
    /// The script must exit on its own.  `Some(false)` only when the task
    /// explicitly asks for an endless loop — that is the ONE case where a
    /// `while True` input loop is legal.
    pub must_terminate: Option<bool>,
    /// The script must store the inputs in a file (`_os.write_text`, or
    /// `open(path, "<mode>")` with a write letter — the port ships a
    /// whole-file `open()` builtin since 2026-10-26; 2026-10-25).
    pub writes_file: Option<bool>,
}

/// Find `key` (quote-delimited, e.g. b"\"count\"") in `text` and return
/// the value token after its colon: the digit run, `null`, `true`, or
/// `false` — or, when the value opens with `"`, the whole quoted span
/// (2026-10-25: quoted booleans used to yield zero token bytes and a
/// silent abstain).  Lenient by design — the gate model may wrap the
/// object in prose or fences; keys are searched anywhere in the reply.
fn value_token<'a>(text: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let mut at = 0usize;
    while at + key.len() <= text.len() {
        let off = text[at..]
            .windows(key.len())
            .position(|w| w == key)
            .map(|p| at + p)?;
        let mut i = off + key.len();
        while i < text.len() && (text[i] == b' ' || text[i] == b':') {
            i += 1;
        }
        // Quoted value (2026-10-25 transcript follow-up): collect the whole
        // quoted span as the token so `"writes_file":"true"` parses instead
        // of abstaining; quoted junk still abstains via the per-field
        // parsers (`parse_bool` accepts only quoted true/false).
        if i < text.len() && text[i] == b'"' {
            let start = i;
            i += 1;
            while i < text.len() && text[i] != b'"' {
                i += 1;
            }
            if i < text.len() {
                return Some(&text[start..=i]);
            }
            // Unterminated quote: no token here; keep scanning for a later
            // occurrence of the key.
            at = off + key.len();
            continue;
        }
        let start = i;
        while i < text.len() {
            match text[i] {
                b'0'..=b'9' | b'a'..=b'z' => i += 1,
                _ => break,
            }
        }
        if i > start {
            return Some(&text[start..i]);
        }
        at = off + key.len();
    }
    None
}

fn parse_count(tok: &[u8]) -> Option<usize> {
    if tok.is_empty() || tok.len() > 2 || !tok.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut n = 0usize;
    for &c in tok {
        n = n * 10 + usize::from(c - b'0');
    }
    Some(n)
}

fn parse_bool(tok: &[u8]) -> Option<bool> {
    // `value_token` may hand over a quoted span ("true"); strip one layer
    // of quotes, then require the bare word.  Quoted junk ("Write") still
    // abstains — the heuristic fallback then applies.
    let tok = if tok.len() >= 2 && tok[0] == b'"' && tok[tok.len() - 1] == b'"' {
        &tok[1..tok.len() - 1]
    } else {
        tok
    };
    if tok == b"true" {
        Some(true)
    } else if tok == b"false" {
        Some(false)
    } else {
        None
    }
}

/// Parse the gate's reply.  Anything unparseable is an abstention, not an
/// error — a malformed gate answer must never block synthesis.
pub fn parse_gate_reply(reply: &[u8]) -> Requirements {
    Requirements {
        count: value_token(reply, b"\"count\"").and_then(parse_count),
        reads_input: value_token(reply, b"\"reads_input\"").and_then(parse_bool),
        echoes_input: value_token(reply, b"\"echoes_input\"").and_then(parse_bool),
        must_terminate: value_token(reply, b"\"must_terminate\"").and_then(parse_bool),
        writes_file: value_token(reply, b"\"writes_file\"").and_then(parse_bool),
    }
}

/// The gate's `gui_template` value with one layer of quotes stripped
/// (2026-11-02, operator directive: the gate, not keyword matching, routes
/// GUI requests).  Deliberately not a `Requirements` field: it is a routing
/// decision consumed once, never a contract `check_script` enforces or the
/// recall cache stores.  `gui_templates::gate_route` interprets it.
pub fn gui_template_token(reply: &[u8]) -> Option<&[u8]> {
    let tok = value_token(reply, b"\"gui_template\"")?;
    Some(
        if tok.len() >= 2 && tok[0] == b'"' && tok[tok.len() - 1] == b'"' {
            &tok[1..tok.len() - 1]
        } else {
            tok
        },
    )
}

/// The gate's `params` object, verbatim braces included (2026-11-02: the gate
/// also fills the chosen template's slots).  None when the key is missing, its
/// value is not an object, or the object is unterminated - a reply truncated
/// by the decode budget then still routes, with the slots at their defaults.
/// `gui_templates::parse_gate_params` reads it against the slot table.
pub fn gui_params_object(reply: &[u8]) -> Option<&[u8]> {
    const KEY: &[u8] = b"\"params\"";
    let key_at = reply.windows(KEY.len()).position(|w| w == KEY)?;
    let after = &reply[key_at + KEY.len()..];
    let open = after.iter().position(|&b| b != b' ' && b != b':')?;
    let object = &after[open..];
    if object.first() != Some(&b'{') {
        return None;
    }
    json_object_end(object).map(|end| &object[..end])
}

/// Compact operator-facing rendering for the `console: gate ->` line.
/// `task` is the operator's raw prompt: a raw `must_terminate: false` that
/// the task text does not corroborate is shown as `no->yes` — the value
/// `check_script` actually enforces (2026-10-24 corroboration rule; the
/// marker added 2026-10-25 so the summary line matches enforcement).  Same
/// for a gate count the task text does not state (`1->-`) or disagrees
/// with (`1->3`, task text wins — 2026-10-25 count corroboration).
pub fn describe(reqs: &Requirements, task: &[u8]) -> String {
    let b = |v: Option<bool>| match v {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    };
    // Count corroboration markers (2026-10-25 incident: the gate's count is
    // display-only in check_script — the task text is the sole ground
    // truth).  A gate count the task text does not state is shown as
    // `1->-` (dropped); a gate count disagreeing with the task text as
    // `1->3` (task wins); agreement renders plain.
    let count = match (
        reqs.count,
        crate::kernel::py_names::requested_repetition_count(task),
    ) {
        (Some(g), Some(t)) if g != t => format!("{g}->{t}"),
        (Some(g), None) => format!("{g}->-"),
        (g, _) => g.map_or_else(|| String::from("-"), |n| format!("{n}")),
    };
    let terminate = if reqs.must_terminate == Some(false)
        && !crate::kernel::py_names::task_requests_endless_loop(task)
    {
        String::from("no->yes")
    } else {
        String::from(b(reqs.must_terminate))
    };
    // Same corroboration marker for writes_file (2026-10-25 incident: a
    // hallucinated gate `true` on a no-file task is shown as `yes->no` —
    // the value check_script actually enforces).
    let file = if reqs.writes_file == Some(true)
        && !crate::kernel::py_names::task_requests_file_write(task)
    {
        String::from("yes->no")
    } else {
        String::from(b(reqs.writes_file))
    };
    let echo = if reqs.echoes_input == Some(true) && !echo_corroborated(reqs, task) {
        String::from("yes->no")
    } else {
        String::from(b(reqs.echoes_input))
    };
    format!(
        "count={} input={} echo={} terminate={} file={}",
        count,
        b(reqs.reads_input),
        echo,
        terminate,
        file
    )
}

/// A gate `echoes_input: true` is honored when it is self-consistent (the
/// gate also says the script reads input) or the task text asks for console
/// input (2026-11-03: echo WITHOUT input on a barcode task).
fn echo_corroborated(reqs: &Requirements, task: &[u8]) -> bool {
    reqs.reads_input == Some(true)
        || crate::kernel::py_names::task_requests_input_echo(task)
        || crate::kernel::py_names::task_requests_console_input(task)
}

/// Enforce the contract on a generated non-GUI body.  Returns the repair
/// feedback on the FIRST violation, None when the body complies.
///
/// `task` backs the heuristic fallback and the corroboration rules.  The
/// repetition count comes from the task text ONLY
/// (`py_names::requested_repetition_count`) — the gate's `count` is
/// display-only (2026-10-25 incident: a hallucinated `"count":1` on a
/// count-less task failed every local attempt).  When the gate abstained
/// on `must_terminate` the default is TRUE — a script
/// with no exit path is wrong unless the task asks for an endless loop;
/// a gate `false` is honored only when the task text corroborates it
/// (`py_names::task_requests_endless_loop`, 2026-10-24).  `writes_file`
/// (2026-10-25) falls back to `py_names::task_requests_file_write`, is
/// satisfied only by an `_os.write_text(` call, and a gate `true` is
/// honored only when the task text corroborates it (2026-10-25 incident:
/// a hallucinated `writes_file: true` on a no-file task failed every
/// synthesis attempt plus the deterministic fallback).
pub fn check_script(reqs: &Requirements, task: &[u8], body: &[u8]) -> Option<String> {
    // Count corroboration (2026-10-25 board incident, same discipline as
    // must_terminate/writes_file): the gate's `count` is display-only, the
    // task text is the sole ground truth.  planner-0.5B answered
    // `"count":1` on a count-less echo task and the un-corroborated number
    // failed every local attempt whose body looped `range(3)`; a
    // disagreeing gate count could even override a genuine task-stated
    // count.  `requested_repetition_count` already extracts digits,
    // "3x"/"x3", once/twice and number words from the task text; a count
    // the task text does not state is not enforced (a heuristic-invisible
    // count like "a dozen times" loses enforcement — accepted: the
    // default-true must_terminate check still forces termination).
    let count = crate::kernel::py_names::requested_repetition_count(task);
    let unbounded = crate::kernel::py_names::has_unbounded_input_loop(body);
    if let Some(n) = count {
        if unbounded {
            return Some(format!(
                "the task asks for exactly {n} repetitions — use `for _ in range({n}):` with input/print inside the loop; do not use `while True` and do not wait for EOF"
            ));
        }
        // EVERY literal loop must agree with the task's count (2026-10-20
        // gap fill: only the first `range()` was inspected, and `range(0, N)`
        // parsed as "no opinion" — both let a wrong count slip).
        let counts = crate::kernel::py_names::bounded_loop_counts(body);
        if let Some(&m) = counts.iter().find(|&&m| m != n) {
            return Some(format!(
                "the task asks for exactly {n} repetitions but the script loops {m} times — change the loop to `for _ in range({n}):`; do not copy the example's count"
            ));
        }
        // No counted loop at all and an unbounded NON-input loop
        // (`while True: print(...)`) — the input-specific unbounded check
        // above never saw it.
        if counts.is_empty() && crate::kernel::py_names::has_unbounded_loop(body) {
            return Some(format!(
                "the task asks for exactly {n} repetitions — use a counted `for _ in range({n}):` loop; do not use `while True`"
            ));
        }
    }
    // A gate `must_terminate: false` is honored ONLY when the task text
    // itself asks for an endless loop (2026-10-24 incident: planner-0.5B
    // answered false on a "Repeat 3x and then exit" task — trusting the
    // bare false would have licensed a `while True` input loop that hangs
    // the console).  This is the one field whose `false` removes
    // enforcement, so it is corroborated; abstain still defaults to TRUE.
    let allow_endless = reqs.must_terminate == Some(false)
        && crate::kernel::py_names::task_requests_endless_loop(task);
    if unbounded && !allow_endless {
        return Some(String::from(
            "the script's input loop never exits — add a break condition (e.g. `if line == 'quit': break`) or use a counted `for _ in range(N):` loop; a script with no exit path hangs the console",
        ));
    }
    // Call-shape checks on the strings/comments-blanked body
    // (`py_names::body_calls` / `body_echoes_input`): a script that prints
    // the literal text "input(" must not satisfy reads-input, and
    // `text = input()` + `print("done")` must not satisfy echoes-input
    // (2026-10-20 gap fill — both were raw-substring false-passes).
    //
    // Heuristic fallback (2026-10-20 incident): `reads_input`/`echoes_input`
    // used to have NO fallback — with the gate probe unavailable or
    // abstaining, a task asking for console input accepted a script with no
    // `input()` at all (`for _ in range(3): print("Input field")`), which
    // then passed review, ran cleanly, and was pinned in the script-recall
    // cache for replay on every exact task match.  `py_names` now derives
    // both requirements from the task text when the gate has no opinion; a
    // gate that explicitly answers `false` still overrides the heuristic
    // (`.or_else` — the gate can only ever ADD enforcement vs. abstention).
    let reads_input = reqs
        .reads_input
        .or_else(|| crate::kernel::py_names::task_requests_console_input(task).then_some(true));
    // Echo corroboration (2026-11-03 board transcript): planner-0.5B
    // answered `echoes_input: true` with `reads_input: false` on "write a
    // script that generate barcode" — a task that never mentions typing.
    // Same discipline as writes_file below: a gate `true` stands only when
    // the gate also says the script reads input, or the task text asks for
    // input (echo or console input at all).
    let echoes_input = match reqs.echoes_input {
        Some(true) => echo_corroborated(reqs, task).then_some(true),
        other => other
            .or_else(|| crate::kernel::py_names::task_requests_input_echo(task).then_some(true)),
    };
    if reads_input == Some(true) && !crate::kernel::py_names::body_calls(body, b"input") {
        return Some(String::from(
            "the task requires reading console input — the script must call input(); add it and regenerate",
        ));
    }
    if echoes_input == Some(true) && !crate::kernel::py_names::body_echoes_input(body) {
        return Some(String::from(
            "the task requires printing the input back — the script must call print() with what input() returned (e.g. `text = input()` then `print(text)`); add it and regenerate",
        ));
    }
    // File-write requirement (2026-10-25 board transcript follow-up: the
    // task asked to save the inputs in a file; the synthesized script used
    // `with open(...)` — which did not exist on-device at the time,
    // MICROPY_PY_IO=0 — died on the terse NameError, and the repair loop
    // shed the file write entirely).  `_os.write_text(` and, since the port
    // gained a whole-file open() builtin (2026-10-26, nexusai_mp.c), an
    // `open(path, "<w|a|x|+…>")` call both satisfy the check
    // (`py_names::body_writes_file`).
    //
    // Corroboration (2026-10-25 board incident, same discipline as
    // must_terminate above): a bare gate `true` is honored ONLY when the
    // task text itself asks for a file write — planner-0.5B answered
    // `writes_file: true` on a plain echo-3x task, and the un-corroborated
    // requirement failed all three local attempts AND the deterministic
    // fallback (which never writes a file), closing the request on
    // "deterministic synthesis failed".  An explicit gate `false` still
    // vetoes the heuristic (same `.or_else` discipline as reads/echo).
    let task_wants_file = crate::kernel::py_names::task_requests_file_write(task);
    let writes_file = match reqs.writes_file {
        Some(true) => task_wants_file.then_some(true),
        other => other.or_else(|| task_wants_file.then_some(true)),
    };
    if writes_file == Some(true) && !crate::kernel::py_names::body_writes_file(body) {
        return Some(String::from(
            "the task asks to save the inputs in a file — the script must write the file with `_os.write_text(\"/var/input.txt\", data)` (`import _os`) or with `open(\"/var/input.txt\", \"w\")` + write/close (both work on-device; writes outside /var, /rec, /sandbox, /opt/nxskills, /videos are read-only by policy); add it and regenerate",
        ));
    }
    // In-place echo (2026-11-16 board transcript: "the console takes text
    // inputs and print in-place" got a plain `print(line)` that printed a
    // second copy below the typed line).  Task-text heuristic only; there
    // is no gate field for it.
    if crate::kernel::py_names::task_requests_in_place_output(task)
        && !crate::kernel::py_names::body_prints_in_place(body)
    {
        return Some(String::from(
            "the task asks to print in place — rewrite the typed line instead of printing below it: `print(\"\\x1b[1A\\r\\x1b[2K\" + line)` (cursor up, erase line, then the text)",
        ));
    }
    // Input-prompt literal (2026-10-24 incident: the task ended `Add
    // "Input now:" so the user know where to type` and the synthesized
    // `for _ in range(3): print(input())` silently dropped it — the gate
    // schema has no field for the prompt text, so the requirement comes
    // from the task text instead).  Heuristic-only: there is no gate field
    // to veto it, but a gate that explicitly answered reads_input=false
    // stands (same discipline as the reads/echo overrides above).
    if reqs.reads_input != Some(false) {
        if let Some(prompt) = crate::kernel::py_names::task_input_prompt_text(task) {
            if !crate::kernel::py_names::body_input_call_has_prompt(body, &prompt) {
                let mut shown = String::new();
                for &b in prompt.iter().take(48) {
                    if (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\' {
                        shown.push(char::from(b));
                    }
                }
                return Some(format!(
                    "the task asks for the input prompt \"{shown}\" — pass it to input() as a string literal (e.g. `text = input(\"{shown} \")` then `print(text)`); a bare input() gives the user no hint where to type"
                ));
            }
        }
    }
    None
}

/// True when `buf` contains a COMPLETE balanced top-level `{...}` object —
/// the gate decode early-stop condition (2026-10-20 gate-reliability
/// incident: the weak gate model often fails to emit EOS after its one JSON
/// object, so the probe burned the whole 96-token budget and died on the
/// 30 s wall-clock cap — "gate -> unavailable" on every board run, at
/// ~335 ms/token the budget alone is ~32 s.  Stopping at the closing brace
/// is what makes the gate fit its timeout at RK3588 decode speeds).
/// Braces inside string literals don't count; junk before the first `{` is
/// ignored (the parser searches for the keys anywhere anyway).
pub fn json_object_complete(buf: &[u8]) -> bool {
    json_object_end(buf).is_some()
}

/// Byte offset just past the first balanced top-level `{...}` in `buf`.
fn json_object_end(buf: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    let mut started = false;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in buf.iter().enumerate() {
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
            b'{' => {
                depth += 1;
                started = true;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                if started && depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}
