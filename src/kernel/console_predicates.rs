//! Pure prompt-classification predicates for the console-chat agent.
//!
//! Kept as a **near-leaf module** (no driver imports, no FS; the one
//! kernel reference is the `synth_gate::Requirements` value type carried
//! by the recall payload header, 2026-10-25) so host tests can
//! `#[path]`-mount it and exercise the predicates on synthetic operator
//! transcripts.  Mirrors the design of `kernel::agent_audit_format`,
//! `kernel::llm_codec`, and `kernel::agent_tag_scanner`.
//!
//! Why these belong in their own module:
//!
//! Until this commit, the entire prompt → task-type decision tree
//! lived inside `kernel::cli`, a 30k-line monolith that can't be
//! `#[path]`-mounted from host tests (it transitively pulls in every
//! driver + every other kernel subsystem).  The chat handler's
//! "which template applies?" logic was therefore exercised only by
//! typing into QEMU.  Lifting the pure predicates into a leaf lets
//! us write regression tests against the operator-facing surface
//! without forking the whole CLI.
//!
//! Scope of this module:
//!
//!   * ASCII-case helpers — `lower_ascii`, `equals_ascii_case`,
//!     `contains_ascii_case`, `find_ascii_case`, `prompt_has_any`.
//!   * GUI-intent classifiers — `task_requests_gui`,
//!     `task_requests_gui_label`, `task_requests_gui_button`,
//!     `task_requests_gui_input_field`, `task_requests_gui_message_box`.
//!   * Deterministic-template matchers —
//!     `is_deterministic_name_form_request`,
//!     `is_deterministic_gui_label_update_request`,
//!     `is_deterministic_gui_input_print_request`.
//!   * Console-script helpers — `task_explicitly_console`,
//!     `extract_repeat_count`, the deterministic echo/save body renderer
//!     `console_echo_python_body`; script-recall framing —
//!     `recall_task_normalize`, `recall_payload_parse`.
//!
//! What's NOT here: anything that touches `kernel::llm_runtime`,
//! `kernel::llm_remote`, the prompt store, or the FS.  Those wrap
//! the predicates here in `kernel::cli` and are tested separately.
//!
//! Call-site compatibility: `kernel::cli` `pub use`s the names from
//! this module so existing call sites (~50 across cli.rs) keep
//! compiling unchanged.

#![allow(dead_code)]

/// Lowercase one ASCII byte; pass-through for non-uppercase.
#[inline]
pub fn lower_ascii(byte: u8) -> u8 {
    if byte.is_ascii_uppercase() {
        byte + 32
    } else {
        byte
    }
}

/// ASCII-case-insensitive equality.  Returns false on length mismatch
/// without scanning, so a 1KB prompt vs. a 5-byte needle costs nothing.
#[inline]
pub fn equals_ascii_case(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(lhs, rhs)| lower_ascii(*lhs) == lower_ascii(*rhs))
}

/// First-match position of `needle` inside `haystack`, ASCII-case-insensitive.
/// Returns `None` for an empty needle or when the needle wouldn't fit.
pub fn find_ascii_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| equals_ascii_case(window, needle))
}

/// True when `haystack` contains `needle` (ASCII-case-insensitive).
#[inline]
pub fn contains_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    find_ascii_case(haystack, needle).is_some()
}

/// ASCII-case-insensitive substring match that additionally requires the
/// match to sit on word boundaries (non-alphanumeric neighbour or string
/// edge on both sides).  For short needles like "ip" that otherwise fire
/// inside "script"/"skip" — board 2026-10-18: the reviewer's IP-task
/// heuristic rejected a console echo script because "script" contains "ip".
pub fn contains_word_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = find_ascii_case(&haystack[start..], needle) {
        let pos = start + rel;
        let left_ok = pos == 0 || !haystack[pos - 1].is_ascii_alphanumeric();
        let right_end = pos + needle.len();
        let right_ok = right_end >= haystack.len() || !haystack[right_end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// True when `prompt` contains ANY of the listed needles.  The hot
/// shortcut form for "this prompt mentions one of {label, button,
/// input, …}" — saves writing five `contains_ascii_case` calls per
/// predicate.
pub fn prompt_has_any(prompt: &[u8], needles: &[&[u8]]) -> bool {
    needles
        .iter()
        .any(|needle| contains_ascii_case(prompt, needle))
}

// ── GUI-intent classifiers ────────────────────────────────────────────────

/// True when the operator's task description asks for a GUI.  Either
/// the literal word "gui" appears OR the prompt simultaneously names
/// a UI widget AND something to do with it.  The dual-condition form
/// catches phrasings like "build a window with a text field that
/// updates on click" without false-firing on "click here" or "the
/// next text" in non-GUI contexts.
pub fn task_requests_gui(task_desc: &[u8]) -> bool {
    if contains_ascii_case(task_desc, b"gui") {
        return true;
    }
    let has_ui_controls = prompt_has_any(
        task_desc,
        &[
            b"label",
            b"button",
            b"input",
            b"field",
            b"window",
            b"textbox",
            b"text box",
        ],
    );
    let has_ui_intent = prompt_has_any(
        task_desc,
        &[b"app", b"ui", b"update", b"click", b"text", b"form"],
    );
    has_ui_controls && has_ui_intent
}

pub fn task_requests_gui_label(task_desc: &[u8]) -> bool {
    contains_ascii_case(task_desc, b"label")
}

pub fn task_requests_gui_button(task_desc: &[u8]) -> bool {
    contains_ascii_case(task_desc, b"button")
}

pub fn task_requests_gui_input_field(task_desc: &[u8]) -> bool {
    contains_ascii_case(task_desc, b"input field")
        || contains_ascii_case(task_desc, b"text field")
        || (contains_ascii_case(task_desc, b"input") && contains_ascii_case(task_desc, b"field"))
}

pub fn task_requests_gui_message_box(task_desc: &[u8]) -> bool {
    contains_ascii_case(task_desc, b"message box")
        || contains_ascii_case(task_desc, b"messagebox")
        || contains_ascii_case(task_desc, b"dialog")
        || contains_ascii_case(task_desc, b"popup")
}

// ── Deterministic-template matchers ───────────────────────────────────────

/// "Name form" template: a GUI that collects first + last name and
/// writes them to a file.  Requires (a) GUI intent, (b) first-name
/// keyword, (c) last-name keyword, (d) a store verb, (e) a file noun.
/// All five must hit, otherwise fall through to LLM synthesis.
pub fn is_deterministic_name_form_request(task_desc: &[u8]) -> bool {
    task_requests_gui(task_desc)
        && prompt_has_any(
            task_desc,
            &[b"first name", b"name and last name", b"full name"],
        )
        && prompt_has_any(
            task_desc,
            &[b"last name", b"surname", b"family name", b"full name"],
        )
        && prompt_has_any(task_desc, &[b"store", b"save", b"write"])
        && prompt_has_any(task_desc, &[b"file", b"text file", b"txt"])
}

/// "Label updater" template: GUI with a label, input field, and a
/// button to update the label from the field.  All three widget
/// keywords must appear alongside GUI intent.
pub fn is_deterministic_gui_label_update_request(task_desc: &[u8]) -> bool {
    task_requests_gui(task_desc)
        && prompt_has_any(task_desc, &[b"label"])
        && prompt_has_any(task_desc, &[b"input", b"input field", b"textfield"])
        && prompt_has_any(task_desc, &[b"button"])
}

/// "Input Console" template: GUI takes input and prints/shows it.
/// Looser than the label-updater (no explicit label/button required)
/// but still gates on (a) GUI intent, (b) an input verb, (c) an
/// output verb.
pub fn is_deterministic_gui_input_print_request(task: &[u8]) -> bool {
    task_requests_gui(task)
        && prompt_has_any(task, &[b"input", b"take", b"takes", b"enter", b"type"])
        && prompt_has_any(
            task,
            &[
                b"print", b"console", b"message", b"show", b"output", b"display",
            ],
        )
}

/// True when the task explicitly names the console/terminal as the medium
/// AND names no GUI affordance.  Guards the deterministic GUI templates and
/// the GUI-clarification/session gates against claiming terminal-script
/// requests — board 2026-10-18: "write a script where the console takes
/// text inputs and prints them back … exit after 3" launched the `text_save`
/// GUI app because "input"+"text" tripped the GUI keyword heuristic in
/// `task_requests_gui`.
pub fn task_explicitly_console(task: &[u8]) -> bool {
    prompt_has_any(task, &[b"console", b"terminal"])
        && !prompt_has_any(
            task,
            &[b"gui", b"window", b"button", b"label", b"form", b"app"],
        )
}

/// Extract a repeat count from phrasings like "3x inputs", "3 times",
/// "accept 3 inputs": the first ASCII digit run.  Only 1..=25 is accepted —
/// anything larger (or a stray number like a year) returns None so the
/// caller falls through instead of emitting an absurd fixed loop.
pub fn extract_repeat_count(task: &[u8]) -> Option<usize> {
    let mut value: Option<usize> = None;
    for &byte in task {
        if byte.is_ascii_digit() {
            let digit = (byte - b'0') as usize;
            value = Some(
                value
                    .unwrap_or(0)
                    .saturating_mul(10)
                    .saturating_add(digit)
                    .min(1000),
            );
        } else if value.is_some() {
            break;
        }
    }
    let count = value?;
    if count == 0 || count > 25 {
        None
    } else {
        Some(count)
    }
}

/// Append `prompt` to `out` as Python string-literal content (\", \\, and
/// the control bytes escaped), followed by one trailing space when the
/// prompt does not already end in whitespace — the customary
/// `input("Write here please ")` shape.  When `prompt` is None or empty the
/// historical default `Enter text: ` is emitted instead.
fn append_input_prompt_literal(out: &mut alloc::vec::Vec<u8>, prompt: Option<&[u8]>) {
    let prompt = match prompt {
        Some(p) if !p.is_empty() => p,
        _ => {
            out.extend_from_slice(b"Enter text: ");
            return;
        }
    };
    for &byte in prompt {
        match byte {
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            _ => out.push(byte),
        }
    }
    if !prompt.last().is_some_and(u8::is_ascii_whitespace) {
        out.push(b' ');
    }
}

/// Render the deterministic console echo/save script body (`kernel::cli`'s
/// terminal-echo and stdin-echo template dispatches both route here).  With
/// `Some(n)` the body is the counted `for _ in range(n)` loop; with `None`
/// the single-shot read/echo.  When `save_file` is set the body persists
/// the lines with `_os.write_text("/var/input.txt", ...)` — the atomic
/// whole-file spelling stays the template default even though the port's
/// `open()` builtin (whole-file file object, 2026-10-26) would also pass the
/// review (`py_names::body_writes_file` accepts both).  `/var/` because the
/// operator FS ACL gates script writes to the rw roots (2026-10-26).  `prompt`, when the task
/// names one (`py_names::task_input_prompt_text`), becomes the `input()`
/// literal so `py_names::body_input_call_has_prompt` passes too.
///
/// 2026-10-26 board transcript: "write a script where the script takes
/// inputs and print them in the console. Also save them to a file." burned
/// all three local synthesis attempts on the weak emitter, fell through to
/// this deterministic fallback — which never wrote a file — and the gate's
/// corroborated `writes_file` requirement then failed the fallback itself,
/// closing the request on "deterministic synthesis failed".  The fallback
/// now honors the same task-derived requirements the review enforces.
pub fn console_echo_python_body(
    count: Option<usize>,
    save_file: bool,
    prompt: Option<&[u8]>,
    in_place: bool,
) -> alloc::vec::Vec<u8> {
    // In-place echo (2026-11-16, `py_names::task_requests_in_place_output`):
    // input() leaves the cursor on the line below the typed text, so move
    // up one line (ESC[1A), return to column 0 and erase it (ESC[2K), then
    // print the text there.  The typed line is replaced by its echo instead
    // of being followed by a second copy.
    let echo_prefix: &[u8] = if in_place {
        b"\"\\x1b[1A\\r\\x1b[2K\" + "
    } else {
        b""
    };
    let mut body = alloc::vec::Vec::new();
    if save_file {
        body.extend_from_slice(b"import _os\n");
    }
    if let Some(n) = count {
        body.extend_from_slice(alloc::format!("n = {n}\n").as_bytes());
        if save_file {
            body.extend_from_slice(b"data = \"\"\n");
        }
        body.extend_from_slice(b"for _ in range(n):\n    line = input(\"");
        append_input_prompt_literal(&mut body, prompt);
        body.extend_from_slice(b"\")\n    print(");
        body.extend_from_slice(echo_prefix);
        body.extend_from_slice(b"line)\n");
        if save_file {
            body.extend_from_slice(
                b"    data = data + line + chr(10)\n_os.write_text(\"/var/input.txt\", data)\n",
            );
        }
        body.extend_from_slice(b"print(\"done\")\n");
    } else {
        body.extend_from_slice(b"text = input(\"");
        append_input_prompt_literal(&mut body, prompt);
        body.extend_from_slice(b"\")\nprint(");
        body.extend_from_slice(echo_prefix);
        body.extend_from_slice(b"text)\n");
        if save_file {
            body.extend_from_slice(b"_os.write_text(\"/var/input.txt\", text + chr(10))\n");
        }
    }
    body
}

// ── Script-recall helpers ─────────────────────────────────────────────────
// Exact-match replay of previously generated scripts ("console: recall ->"
// in `kernel::cli`).  Normalization and payload framing live here so host
// tests can pin the byte-exact contract both the store and the load side of
// cli.rs depend on.

/// Normalize a task description for exact-match recall: ASCII-lowercase,
/// collapse every whitespace run to a single space, drop leading/trailing
/// whitespace.  Writes into `out` and returns the normalized length, or 0
/// when the result would be empty or would not fit.  Returning 0 on overflow
/// (instead of a truncated key) keeps an over-long task from colliding with
/// its own prefix in the recall store.
pub fn recall_task_normalize(task: &[u8], out: &mut [u8]) -> usize {
    let mut len = 0usize;
    let mut pending_space = false;
    for &byte in task {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            if len > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if len >= out.len() {
                return 0;
            }
            out[len] = b' ';
            len += 1;
            pending_space = false;
        }
        if len >= out.len() {
            return 0;
        }
        out[len] = lower_ascii(byte);
        len += 1;
    }
    len
}

/// Split a recall payload (`task=<normalized>\n[reqs=<c>:<r>:<e>:<t>:<f>\n]---\n<body>`)
/// into (normalized task, requirement contract, script body).  Returns None
/// on any framing deviation — a malformed entry must never reach the
/// interpreter.
///
/// The optional `reqs=` header (2026-10-25 transcript follow-up) pins the
/// first-gate contract the body was accepted under: count as digits or `-`,
/// then `reads_input`/`echoes_input`/`must_terminate`/`writes_file` as
/// `1`/`0`/`-` (abstained).  Legacy payloads without the line parse as
/// today, with an all-abstained contract — the replay side's heuristic
/// fallbacks still apply.  A `reqs=` line that deviates from the exact
/// shape rejects the entry: a contract that cannot be read must not
/// silently weaken review.
pub fn recall_payload_parse(
    payload: &[u8],
) -> Option<(&[u8], crate::kernel::synth_gate::Requirements, &[u8])> {
    let rest = payload.strip_prefix(b"task=")?;
    let newline = rest.iter().position(|&byte| byte == b'\n')?;
    let task = &rest[..newline];
    let mut tail = &rest[newline + 1..];
    let mut reqs = crate::kernel::synth_gate::Requirements::default();
    if let Some(reqs_line) = tail.strip_prefix(b"reqs=") {
        let line_end = reqs_line.iter().position(|&byte| byte == b'\n')?;
        reqs = parse_reqs_line(&reqs_line[..line_end])?;
        tail = &reqs_line[line_end + 1..];
    }
    let body = tail.strip_prefix(b"---\n")?;
    if task.is_empty() || body.is_empty() {
        return None;
    }
    Some((task, reqs, body))
}

/// Parse the value half of a recall `reqs=` header line:
/// `<count|->:<reads>:<echo>:<terminate>:<file>` with each bool field one
/// of `1` (yes), `0` (no), `-` (abstained).  Strict by shape — any
/// deviation is a malformed entry (None), never a partial contract.
fn parse_reqs_line(line: &[u8]) -> Option<crate::kernel::synth_gate::Requirements> {
    let mut fields = line.split(|&b| b == b':');
    let count_field = fields.next()?;
    let count = if count_field == b"-" {
        None
    } else if !count_field.is_empty()
        && count_field.len() <= 2
        && count_field.iter().all(u8::is_ascii_digit)
    {
        let mut n = 0usize;
        for &c in count_field {
            n = n * 10 + usize::from(c - b'0');
        }
        Some(n)
    } else {
        return None;
    };
    let bit = |field: Option<&[u8]>| -> Option<Option<bool>> {
        match field {
            Some(f) if f == b"1" => Some(Some(true)),
            Some(f) if f == b"0" => Some(Some(false)),
            Some(f) if f == b"-" => Some(None),
            _ => None,
        }
    };
    let reqs = crate::kernel::synth_gate::Requirements {
        count,
        reads_input: bit(fields.next())?,
        echoes_input: bit(fields.next())?,
        must_terminate: bit(fields.next())?,
        writes_file: bit(fields.next())?,
    };
    // Exactly five fields: a trailing `:…` is a framing deviation too.
    if fields.next().is_some() {
        return None;
    }
    Some(reqs)
}

// ── String helpers (lifted so the chat-branch classifiers below work) ─────

/// Strip leading/trailing ASCII space (0x20).  Used by every
/// prompt-parsing predicate as the first normalisation pass.
pub fn trim_spaces(input: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut end = input.len();
    while start < end && input[start] == b' ' {
        start += 1;
    }
    while end > start && input[end - 1] == b' ' {
        end -= 1;
    }
    &input[start..end]
}

/// Split on the first ASCII space.  Returns `(head, trim_spaces(tail))`
/// so chained `split_once_space` calls behave intuitively on
/// multi-space inputs.  No-space input → `(input, &[])`.
pub fn split_once_space(input: &[u8]) -> (&[u8], &[u8]) {
    for (index, b) in input.iter().enumerate() {
        if *b == b' ' {
            return (&input[..index], trim_spaces(&input[index + 1..]));
        }
    }
    (input, &[])
}

/// Strip leading/trailing ASCII punctuation per `is_ascii_punctuation`.
/// Used to normalise tokens before fuzzy matching (`"you?"` → `"you"`).
pub fn trim_ascii_punctuation(input: &[u8]) -> &[u8] {
    let mut start = 0usize;
    let mut end = input.len();
    while start < end && input[start].is_ascii_punctuation() {
        start += 1;
    }
    while end > start && input[end - 1].is_ascii_punctuation() {
        end -= 1;
    }
    &input[start..end]
}

/// Count whitespace-separated tokens.  Treats every run of non-space
/// bytes as one token; empty input → 0.  Used by the
/// chat-branch classifiers to bail out on long prompts before fuzzy
/// matching.
pub fn token_count(input: &[u8]) -> usize {
    let mut count = 0usize;
    let mut in_token = false;
    for byte in input {
        if *byte == b' ' {
            in_token = false;
        } else if !in_token {
            count += 1;
            in_token = true;
        }
    }
    count
}

/// True when `input` begins with `prefix`, ASCII-case-insensitive.
pub fn starts_with_ascii_case(input: &[u8], prefix: &[u8]) -> bool {
    input.len() >= prefix.len()
        && input[..prefix.len()]
            .iter()
            .zip(prefix.iter())
            .all(|(left, right)| lower_ascii(*left) == lower_ascii(*right))
}

/// True when `input` ends with `suffix`, ASCII-case-insensitive.
pub fn ends_with_ascii_case(input: &[u8], suffix: &[u8]) -> bool {
    input.len() >= suffix.len()
        && input[input.len() - suffix.len()..]
            .iter()
            .zip(suffix.iter())
            .all(|(left, right)| lower_ascii(*left) == lower_ascii(*right))
}

/// True when a command-line first token is a direct script-invocation
/// shorthand: `./name` (Unix-style current-directory exec) or a bare
/// `name.sh`.  The console rewrites these to
/// `script run <name>` rather than adding a parallel execution path, so the
/// existing `script` delegation tier and the per-line re-authorization in
/// `handle_script_command` keep applying unchanged.  `./` alone and a bare
/// extension (`.sh`) are rejected — there must be a name after the marker.
pub fn console_script_shorthand(token: &[u8]) -> bool {
    if token.len() > 2 && token.starts_with(b"./") {
        return true;
    }
    token.len() > 3 && ends_with_ascii_case(token, b".sh")
}

// ── Fuzzy matching (lifted so identity / wellbeing predicates compile) ────

/// Bound on token length the fuzzy matcher considers — short enough
/// to be cheap and to dodge false-positive matches on long prose
/// fragments.
pub const CLI_FUZZY_TOKEN_MAX: usize = 16;

/// Bounded Levenshtein distance over ASCII.  Returns `None` when:
///   * either input exceeds `CLI_FUZZY_TOKEN_MAX`,
///   * the length difference alone exceeds `limit`,
///   * the row-min during DP exceeds `limit` (early exit),
///   * the final distance exceeds `limit`.
///     Otherwise returns the exact distance `<= limit`.  Case-insensitive
///     (uses `lower_ascii` per byte).
pub fn bounded_edit_distance_ascii(left: &[u8], right: &[u8], limit: u8) -> Option<u8> {
    if left.len() > CLI_FUZZY_TOKEN_MAX || right.len() > CLI_FUZZY_TOKEN_MAX {
        return None;
    }
    let len_diff = if left.len() > right.len() {
        left.len() - right.len()
    } else {
        right.len() - left.len()
    };
    if len_diff > limit as usize {
        return None;
    }
    let mut prev = [0u8; CLI_FUZZY_TOKEN_MAX + 1];
    let mut curr = [0u8; CLI_FUZZY_TOKEN_MAX + 1];
    for (index, item) in prev.iter_mut().enumerate().take(right.len() + 1) {
        (*item) = index as u8;
    }
    for left_index in 1..=left.len() {
        curr[0] = left_index as u8;
        let mut row_min = curr[0];
        for right_index in 1..=right.len() {
            let cost =
                u8::from(lower_ascii(left[left_index - 1]) != lower_ascii(right[right_index - 1]));
            let delete_cost = prev[right_index].saturating_add(1);
            let insert_cost = curr[right_index - 1].saturating_add(1);
            let replace_cost = prev[right_index - 1].saturating_add(cost);
            let value = core::cmp::min(delete_cost, core::cmp::min(insert_cost, replace_cost));
            curr[right_index] = value;
            if value < row_min {
                row_min = value;
            }
        }
        if row_min > limit {
            return None;
        }
        prev[..=right.len()].copy_from_slice(&curr[..=right.len()]);
    }
    let distance = prev[right.len()];
    if distance <= limit {
        Some(distance)
    } else {
        None
    }
}

/// Best fuzzy match in `candidates` within edit distance 2.  Returns
/// `None` on tie (no clear best) or on inputs ≤2 chars (too short to
/// fuzzy-correct safely — a single substitution flips 50 % of the
/// word).  Falls through to exact match before invoking the matcher.
pub fn fuzzy_match_token<'a>(input: &[u8], candidates: &'a [&'a [u8]]) -> Option<&'a [u8]> {
    if input.len() < 2 || input.len() > CLI_FUZZY_TOKEN_MAX {
        return None;
    }
    let mut best: Option<(&[u8], u8)> = None;
    let mut tied = false;
    for candidate in candidates {
        if equals_ascii_case(input, candidate) {
            return Some(*candidate);
        }
        if input.len() <= 2 {
            continue;
        }
        let Some(distance) = bounded_edit_distance_ascii(input, candidate, 2) else {
            continue;
        };
        match best {
            None => {
                best = Some((*candidate, distance));
                tied = false;
            }
            Some((_, best_distance)) if distance < best_distance => {
                best = Some((*candidate, distance));
                tied = false;
            }
            Some((_, best_distance)) if distance == best_distance => {
                tied = true;
            }
            _ => {}
        }
    }
    if tied {
        None
    } else {
        best.map(|(candidate, _)| candidate)
    }
}

/// Exact-or-fuzzy token match.  Tries exact case-insensitive equality
/// first; falls through to `fuzzy_match_token` for ≤2-edit-distance.
pub fn exact_or_fuzzy_token<'a>(input: &[u8], candidates: &'a [&'a [u8]]) -> Option<&'a [u8]> {
    candidates
        .iter()
        .copied()
        .find(|candidate| equals_ascii_case(input, candidate))
        .or_else(|| fuzzy_match_token(input, candidates))
}

/// `gui` verbs eligible for typo correction.  Only names of 6+ chars: one edit
/// from `demo`/`run`/`echo`/`clear` is usually a different word (`memo`, `fun`,
/// `clean`) and a real free-form request.  No two entries are within 2 edits of
/// each other, so a token can match at most one.
const GUI_CORRECTABLE_SUBCOMMANDS: &[&[u8]] = &[
    b"widgets",
    b"text-echo",
    b"firewall",
    b"run-capture",
    b"interactive",
    b"illustration",
    b"python",
    b"desktop",
    b"autostop",
    b"poll-background",
];

/// The `gui` verb a one-word near-miss was meant to be, or `None` to keep the
/// input's meaning (exact verb, or a free-form request).
///
/// Board 2026-11-02: `gui widget` missed the exact-match dispatch, became
/// "build a gui for widget" and started local LLM synthesis, a minutes-long
/// wait for a one-letter typo.  Limit 1, not `fuzzy_match_token`'s 2: anything
/// that falls through here is a legitimate synthesis request, and 2 edits would
/// hijack `gui budgets` and `gui gadgets` into the widget demo.
pub fn gui_subcommand_correction(subcmd: &[u8]) -> Option<&'static [u8]> {
    if subcmd.contains(&b' ') {
        return None;
    }
    GUI_CORRECTABLE_SUBCOMMANDS
        .iter()
        .copied()
        .find(|verb| bounded_edit_distance_ascii(subcmd, verb, 1).is_some())
        .filter(|verb| *verb != subcmd)
}

// ── Chat-branch classifiers ───────────────────────────────────────────────

/// "Who/what are you?" identity probe.  Two paths:
///   1. Exact-phrase match against `who are you`, `what are you`,
///      `introduce yourself`, etc. — short-circuit return true.
///   2. 2-5 token "who|what + are|re|r + you|u" with fuzzy edits.
///      Explicitly excludes "how are you" since the leading
///      interrogative determines branch routing.
///
/// Returns false on empty input or token counts outside `2..=5`
/// (longer prompts are routed by the question-or-request classifier).
pub fn console_identity_request(input: &[u8]) -> bool {
    let trimmed = trim_spaces(input);
    if trimmed.is_empty() {
        return false;
    }
    if prompt_has_any(
        trimmed,
        &[
            b"who are you",
            b"what are you",
            b"introduce yourself",
            b"what is your name",
            b"who is the os agent",
        ],
    ) {
        return true;
    }
    let tokens = token_count(trimmed);
    if !(2..=5).contains(&tokens) {
        return false;
    }
    let (first, rest) = split_once_space(trimmed);
    let (second, rest2) = split_once_space(rest);
    let (third, _) = split_once_space(rest2);
    let first = trim_ascii_punctuation(first);
    let second = trim_ascii_punctuation(second);
    let third = trim_ascii_punctuation(third);

    // Explicitly exclude "how are you" — that routes to wellbeing.
    if exact_or_fuzzy_token(first, &[b"how"]).is_some()
        && exact_or_fuzzy_token(second, &[b"are", b"re", b"r"]).is_some()
        && exact_or_fuzzy_token(third, &[b"you", b"u"]).is_some()
    {
        return false;
    }

    exact_or_fuzzy_token(first, &[b"who", b"what"]).is_some()
        && exact_or_fuzzy_token(second, &[b"are", b"re", b"r"]).is_some()
        && exact_or_fuzzy_token(third, &[b"you", b"u"]).is_some()
}

/// Plain knowledge question ("what is prostate cancer?", "explain TLS",
/// "define mitosis") — a factual ask with no OS action behind it.
///
/// 2026-09-21, time-to-first-token: these prompts take the general branch
/// of `build_console_lean_system_instruction`, which pays for two things a
/// factual answer never uses — the ~70-token agent tag protocol
/// (`<task>`/`<plan>`/`<action>`…) and the AI-memory facts block (up to 512
/// bytes ≈ 130 tokens). On a local 1.5B at ~146 ms/token that is ~30 s of
/// prefill before the first character appears, against ~1 s for the same
/// question through `llm infer`, which templates the bare question. The
/// tags exist to render an agentic trace; there is no trace to render when
/// the answer is prose. So classify these and hand them the same short
/// instruction the tiny-model branch uses.
///
/// Deliberately conservative: an interrogative/imperative opener AND no
/// imperative OS verb anywhere (those route to action planning and DO want
/// the tag protocol). Returns false on empty input.
pub fn console_knowledge_request(input: &[u8]) -> bool {
    // An OS-action word anywhere means this is a request to DO something,
    // however it is phrased ("what is the firewall status" still wants the
    // agent path and its tag protocol). Compared token-by-token, NOT as
    // substrings: `prompt_has_any` is a substring test, and against words
    // this short it fires on "offset"/"listen"/"profile"/"opening".
    const ACTION_WORDS: &[&[u8]] = &[
        b"run",
        b"open",
        b"close",
        b"start",
        b"stop",
        b"restart",
        b"install",
        b"delete",
        b"remove",
        b"write",
        b"create",
        b"build",
        b"flash",
        b"set",
        b"enable",
        b"disable",
        b"configure",
        b"connect",
        b"scan",
        b"check",
        b"status",
        b"list",
        b"show",
        b"search",
        b"find",
        b"query",
        b"send",
        b"camera",
        b"firewall",
        b"network",
        b"wifi",
        b"disk",
        b"file",
    ];

    const OPENERS: &[&[u8]] = &[
        b"what",
        b"who",
        b"why",
        b"when",
        b"where",
        b"how",
        b"explain",
        b"define",
        b"describe",
        b"tell",
    ];

    let trimmed = trim_spaces(input);
    if trimmed.is_empty() {
        return false;
    }
    // Identity / wellbeing already have their own shorter branches.
    if console_identity_request(trimmed) || console_wellbeing_request(trimmed) {
        return false;
    }
    let mut cursor = trimmed;
    while !cursor.is_empty() {
        let (tok, rest) = split_once_space(cursor);
        let tok = trim_ascii_punctuation(tok);
        if ACTION_WORDS.iter().any(|w| equals_ascii_case(tok, w)) {
            return false;
        }
        cursor = trim_spaces(rest);
    }
    let (first, _) = split_once_space(trimmed);
    let first = trim_ascii_punctuation(first);
    OPENERS.iter().any(|o| equals_ascii_case(first, o))
}

/// "How are you?" wellbeing probe.  Two paths:
///   1. Exact-phrase match against `how are you`, `how r you`,
///      `how do you feel`, etc.
///   2. 2-5 token "how + are|re|r + you|u" with fuzzy edits.
///
/// Returns false on empty input or token counts outside `2..=5`.
pub fn console_wellbeing_request(input: &[u8]) -> bool {
    let trimmed = trim_spaces(input);
    if trimmed.is_empty() {
        return false;
    }
    if prompt_has_any(
        trimmed,
        &[
            b"how are you",
            b"how r you",
            b"how are u",
            b"how r u",
            b"how do you feel",
        ],
    ) {
        return true;
    }
    let tokens = token_count(trimmed);
    if !(2..=5).contains(&tokens) {
        return false;
    }
    let (first, rest) = split_once_space(trimmed);
    let (second, rest2) = split_once_space(rest);
    let (third, _) = split_once_space(rest2);
    let first = trim_ascii_punctuation(first);
    let second = trim_ascii_punctuation(second);
    let third = trim_ascii_punctuation(third);
    exact_or_fuzzy_token(first, &[b"how"]).is_some()
        && exact_or_fuzzy_token(second, &[b"are", b"re", b"r"]).is_some()
        && exact_or_fuzzy_token(third, &[b"you", b"u"]).is_some()
}

// ── Cascade gates: question/help/social/direct-answer ─────────────────────

/// True when the prompt looks like a sentence-shaped question or
/// imperative — used by the chat cascade to decide between "answer this
/// directly" vs "treat as command".  A trailing `?` always counts;
/// otherwise a small phrase whitelist (please / can you / how /
/// search for / …) does.
pub fn likely_sentence_request(input: &[u8]) -> bool {
    input.contains(&b'?')
        || prompt_has_any(
            input,
            &[
                b"please",
                b"show me",
                b"tell me",
                b"help me",
                b"can you",
                b"could you",
                b"would you",
                b"what ",
                b"how ",
                b"why ",
                b"search for",
                b"find ",
                b"status of",
                b"scan for",
                b"check ",
                b"review ",
                b"summarize",
            ],
        )
}

/// True for greetings, thanks, and short pleasantries.  Returns false
/// on empty input and on prompts > 4 tokens (keeps the predicate from
/// firing on long sentences that incidentally contain "hi" etc.).
pub fn console_social_request(input: &[u8]) -> bool {
    let trimmed = trim_spaces(input);
    if trimmed.is_empty() {
        return false;
    }
    if prompt_has_any(
        trimmed,
        &[
            b"good morning",
            b"good afternoon",
            b"good evening",
            b"thank you",
        ],
    ) {
        return true;
    }
    if token_count(trimmed) > 4 {
        return false;
    }
    let (first, _) = split_once_space(trimmed);
    // Board 2026-12-07: `hdmi` got "Hello. The OS agent is ready." - it is two
    // deletions from `hi`, and `fuzzy_match_token` allows 2 edits whatever the
    // word length (`yes`/`you` -> `yo`, `they` -> `hey`, `help` -> `hello`
    // the same way).  A greeting is matched exactly; only a word of 5+
    // letters also takes ONE edit (`helo`, `bonjur`).
    const GREETINGS: &[&[u8]] = &[
        b"hello",
        b"hi",
        b"hey",
        b"thanks",
        // Common non-English greetings
        b"salam",
        b"hola",
        b"bonjour",
        b"ciao",
        b"namaste",
        b"ahoy",
        b"yo",
        b"howdy",
        b"greetings",
        b"salut",
        b"aloha",
        b"hallo",
        b"merhaba",
        b"shalom",
        b"konnichiwa",
    ];
    GREETINGS.iter().any(|g| {
        equals_ascii_case(first, g)
            || (g.len() >= 5 && bounded_edit_distance_ascii(first, g, 1).is_some())
    })
}

/// True when the prompt mentions code, scripting languages, automation,
/// or CLI — used to suppress the prose-writing-guidance template path.
pub fn console_code_script_request(prompt: &[u8]) -> bool {
    prompt_has_any(
        prompt,
        &[
            b"python script",
            b"pyhon script",
            b"pyhton script",
            b"pytohn script",
            b"phyton script",
            b"pyton script",
            b"pyrhon script",
            b"bash script",
            b"shell script",
            b"javascript script",
            b"typescript script",
            b"powershell script",
            b"script.py",
            b"programming",
            b"code",
            b"cli",
            b"command line",
            b"automation",
            b"automate",
        ],
    )
}

/// True for "how to write a screenplay / movie script / play / …"
/// requests.  Since 2026-11-30 the model answers these (the fixed
/// blueprint templates were removed); the predicate only keeps them out of
/// the automation gate and the canned direct answers.  Suppressed when
/// the prompt is clearly about code/automation.  The fallback path
/// requires an *action* word (write/build/make/create) AND a *target*
/// (script/screenplay) AND a *guidance frame* (how/good/tips) — all
/// three so casual mentions don't trip it.
pub fn console_writing_guidance_request(prompt: &[u8]) -> bool {
    if console_code_script_request(prompt) {
        return false;
    }
    if prompt_has_any(
        prompt,
        &[
            b"how to write a screenplay",
            b"write a screenplay",
            b"screenplay tips",
            b"movie script",
            b"film script",
            b"stage play",
            b"play script",
            b"dialogue scene",
            b"write dialogue",
            b"script writing tips",
        ],
    ) {
        return true;
    }
    let mut remaining = trim_spaces(prompt);
    let mut has_action = false;
    let mut has_target = false;
    let mut has_guidance_frame = false;
    while !remaining.is_empty() {
        let (token, rest) = split_once_space(remaining);
        let token = trim_ascii_punctuation(token);
        if !token.is_empty() {
            has_action |=
                exact_or_fuzzy_token(token, &[b"write", b"build", b"make", b"create"]).is_some();
            has_target |= exact_or_fuzzy_token(token, &[b"script", b"screenplay"]).is_some();
            has_guidance_frame |=
                exact_or_fuzzy_token(token, &[b"how", b"good", b"tips"]).is_some();
        }
        remaining = rest;
    }
    // Research/academic writing requests ("help me write a research
    // paper") need only an action verb plus the research frame — no
    // how/good/tips word.  `write_console_writing_guidance` has a
    // dedicated research-paper template that was unreachable until this
    // predicate recognized the phrasing (2026-09-11: the request fell
    // through to the open-help quick reference instead).
    let has_research_frame = prompt_has_any(
        prompt,
        &[
            b"research paper",
            b"academic paper",
            b"term paper",
            b"literature review",
            b"research essay",
        ],
    );
    (has_action && has_target && has_guidance_frame) || (has_action && has_research_frame)
}

/// True for memory-usage phrasings ("get mem", "show memory",
/// "how much RAM is free").  Feeds the plan-DAG routing gate ONLY
/// (`ConsoleChatIntents::memory` in cli.rs): operator ruling 2026-10-24
/// is that memory phrasings are ALWAYS LLM-planned — the planner picks
/// the tool (`mem`, `status`, …) — never mapped to a keyword command.
/// (The incident behind the ruling: "get mem" matched no intent and no
/// imperative verb, fell through the whole cascade and was answered by
/// generic LLM chat instead of producing a plan.)
///
/// Word-boundary needles only: a bare substring "mem" fires inside
/// "remember"/"membrane", and "ram" inside "frame"/"program" (the
/// `contains_word_ascii_case` helper exists for exactly this
/// short-needle class — see its "ip" in "script" note).  "memory" needs
/// its own needle because the 'o' after "mem" is alphanumeric, so the
/// boundary check rejects the shorter needle.
pub fn console_memory_request(prompt: &[u8]) -> bool {
    contains_word_ascii_case(prompt, b"mem")
        || contains_word_ascii_case(prompt, b"memory")
        || contains_word_ascii_case(prompt, b"ram")
}

/// Aggregate gate: true when the cascade should answer the prompt
/// inline (deterministic template) rather than hand it to the LLM or
/// the command parser.  Combines thanks/social/wellbeing/identity/
/// writing-guidance — every "wants an answer, not automation" branch.
/// Writing-guidance is in the set for the automation gate only: the chat
/// handler sends those questions to the model (2026-11-30).
pub fn console_direct_answer_request(prompt: &[u8]) -> bool {
    prompt_has_any(prompt, &[b"thanks", b"thank you"])
        || console_social_request(prompt)
        || console_wellbeing_request(prompt)
        || console_identity_request(prompt)
        || console_writing_guidance_request(prompt)
}

/// True for sentence-shaped questions OR imperative verb leads
/// (write/create/make/build/run/open/launch/show/tell/give me).  The
/// cascade uses this AFTER the direct-answer gate to decide between
/// LLM synthesis vs raw command dispatch.
pub fn console_question_or_request(prompt: &[u8]) -> bool {
    likely_sentence_request(prompt)
        || prompt_has_any(
            prompt,
            &[
                b"write ", b"create ", b"make ", b"build ", b"run ", b"open ", b"launch ",
                b"show ", b"tell ", b"give me",
            ],
        )
}

/// True when the operator is asking "what can you do" / "how do I talk
/// to you" / "what commands do I need" — routes to the capabilities
/// summary instead of the LLM.
pub fn console_capabilities_request(prompt: &[u8]) -> bool {
    prompt_has_any(
        prompt,
        &[
            b"what can you do",
            b"what do you do",
            b"capabilities",
            b"plain english",
            b"chat directly",
            b"how do i talk",
            b"how can i talk",
            b"what commands do i need",
        ],
    )
}

/// True for open-ended "help me" / "I need help" / "where do I start"
/// requests — render the quick-reference panel instead of invoking the
/// LLM.  Bare `help` and `help me` short-circuit on exact match so the
/// substring-containment of the phrase list can't mis-fire on inputs
/// like "tell me how to help me" (which is a coding-task description,
/// not a help request).
pub fn console_open_help_request(prompt: &[u8]) -> bool {
    let trimmed = trim_spaces(prompt);
    if equals_ascii_case(trimmed, b"help") || equals_ascii_case(trimmed, b"help me") {
        return true;
    }
    // If the prompt contains GUI / form / script synthesis signals alongside
    // "help me", it is a synthesis request ("I want to collect visitor names
    // from GUI please help me with a form"), not a generic help request.
    // Returning false here lets it fall through to the synthesis path.
    if prompt_has_any(
        trimmed,
        &[
            b"gui", b"window", b"form", b"widget", b"script", b"program", b"app",
        ],
    ) {
        return false;
    }
    // "help me write a research paper" is a writing-guidance request, not
    // a generic help request — yield so it reaches the deterministic
    // writing template instead of the quick reference (2026-09-11: the
    // open-help branch shadowed it and printed the quick reference).
    if console_writing_guidance_request(trimmed) {
        return false;
    }
    prompt_has_any(
        trimmed,
        &[
            b"help me",
            b"i need help",
            b"i need some help",
            b"how do i use this",
            b"how does this work",
            b"where do i start",
            b"what should i do",
            b"show me what i can do",
            b"guide me",
            b"get me started",
            b"getting started",
        ],
    )
}

/// Device/OS vocabulary: tokens that only appear in a question *about
/// operating this machine*.  Exact whole-token matches (lowercased), so
/// `rag` can't fire on "storage" and `net` can't fire on "network" by
/// accident — "network" is listed in its own right.
///
/// Curation rule (keep it when editing): a token belongs here only if a
/// layperson asking a question in an unrelated domain would be unlikely
/// to type it.  That is why the medical *protocol* names are present
/// (`fhir`, `hl7`, `dicom`, `mllp`, `omop`) but clinical vocabulary
/// (`patient`, `medical`, `symptoms`) is not: `medical.md` is a handbook
/// topic about wire protocols, not about medicine.  Generic words that
/// happen to name a feature (`key`, `search`, `web`, `scan`) are
/// deliberately omitted — the cost of a miss is one un-grounded model
/// answer, the cost of a false hit is a chunk dump instead of an answer.
const OS_DOMAIN_TOKENS: &[&[u8]] = &[
    b"agent",
    b"agents",
    b"audio",
    b"audit",
    b"benchmark",
    b"board",
    b"boot",
    b"camera",
    b"cellular",
    b"cli",
    b"command",
    b"commands",
    b"config",
    b"console",
    b"cpu",
    b"dicom",
    b"disk",
    b"dns",
    b"driver",
    b"drivers",
    b"ethernet",
    b"fhir",
    b"filesystem",
    b"firewall",
    b"firmware",
    b"flash",
    b"gmac",
    b"gpu",
    b"gui",
    b"handbook",
    b"heap",
    b"hipaa",
    b"hl7",
    b"ieee",
    b"inference",
    b"int4",
    b"int8",
    b"kernel",
    b"llm",
    b"logs",
    b"mali",
    b"micropython",
    b"mllp",
    b"model",
    b"models",
    // `monitor` / `sensor` (2026-11-30): "how to connect sensors to monitor"
    // had no device witness, so the monitoring-screen passages in the
    // handbook could never answer it.
    b"monitor",
    b"monitors",
    b"net",
    b"network",
    b"npu",
    b"omop",
    b"ota",
    b"pip",
    b"prompt",
    b"python",
    b"quantization",
    b"rag",
    b"reboot",
    b"sensor",
    b"sensors",
    b"serial",
    b"server",
    b"servers",
    b"sftp",
    b"shell",
    b"shutdown",
    b"ssh",
    b"sshd",
    b"status",
    b"storage",
    b"tls",
    b"tokenizer",
    b"tts",
    b"uart",
    b"usb",
    b"wifi",
];

/// True when `question` names at least one thing that belongs to *this
/// device* — the witness the handbook short-circuits require before they
/// may answer a chat turn with raw documentation passages instead of
/// reaching a model.
///
/// Why this exists (2026-09-13 board evidence): the handbook route used
/// to fire on lexical overlap with the retrieved chunk alone.  The
/// operator `HANDBOOK.md` documents the Azure bring-up by *quoting a
/// sample console transcript*, and that sample question was
/// "what is prostate cancer?" — so a real clinical question retrieved
/// that passage as an exact string match, shared the content words
/// `prostate` and `cancer` with it, and got two chunks of Azure setup
/// instructions back instead of an answer.  Overlap with the corpus is
/// not evidence that a question is *about* the corpus; any question
/// whose words appear anywhere in the handbook was diverted away from
/// the model, which on a medical-grade device is the least affordable
/// failure mode.
///
/// Tokenizes on non-alphanumerics, so `web-search` yields `web`/`search`
/// and `ieee-11073` yields `ieee`/`11073`.
pub fn console_os_usage_question(question: &[u8]) -> bool {
    let mut i = 0usize;
    while i < question.len() {
        while i < question.len() && !question[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let start = i;
        while i < question.len() && question[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let token = &question[start..i];
        if token.is_empty() || token.len() > 16 {
            continue;
        }
        if OS_DOMAIN_TOKENS
            .iter()
            .any(|candidate| equals_ascii_case(token, candidate))
        {
            return true;
        }
    }
    false
}

/// True when `question` and `chunk_text` share at least one content word
/// of 4+ characters (stopwords excluded).  The weaker of the two
/// witnesses the handbook route requires: it proves the retrieval hit
/// was not pure hash noise, but NOT that the question is on-topic — see
/// `console_os_usage_question` for that half.
pub fn question_shares_keyword(question: &[u8], chunk_text: &[u8]) -> bool {
    const STOPWORDS: &[&[u8]] = &[
        b"what", b"when", b"where", b"which", b"who", b"whom", b"whose", b"why", b"how", b"does",
        b"is", b"are", b"was", b"were", b"the", b"and", b"can", b"could", b"would", b"should",
        b"please", b"tell", b"about", b"with", b"from", b"this", b"that", b"there", b"their",
        b"your", b"you", b"for", b"not", b"all", b"any",
    ];
    let mut i = 0usize;
    while i < question.len() {
        while i < question.len() && !question[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let start = i;
        while i < question.len() && question[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let term = &question[start..i];
        if term.len() < 4 {
            continue;
        }
        let mut lower = [0u8; 32];
        let tlen = term.len().min(32);
        for (j, &b) in term[..tlen].iter().enumerate() {
            lower[j] = b.to_ascii_lowercase();
        }
        if STOPWORDS.contains(&&lower[..tlen]) {
            continue;
        }
        if contains_ascii_case(chunk_text, &term[..tlen]) {
            return true;
        }
    }
    false
}

/// Returns true when the prompt expresses code/app synthesis intent even if it
/// does not start with a recognized prefix pattern.  Catches phrasings like:
///   "show me a gui app that …"
///   "can you make a gui window?"
///   "i want a python app with a button"
///   "give me a script that counts down"
///   "i need an app to track my tasks"
pub fn console_synthesis_intent(prompt: &[u8]) -> bool {
    const SYNTHESIS_DESCRIPTORS: &[&[u8]] = &[
        b"basic",
        b"complete",
        b"custom",
        b"full",
        b"interactive",
        b"minimal",
        b"quick",
        b"simple",
        b"small",
        b"working",
    ];

    // Intent-signal prefixes (anywhere-in-prompt would over-match; these must
    // appear at the START so we can safely strip and inspect the object noun).
    const INTENT_PREFIXES: &[&[u8]] = &[
        b"show me a ",
        b"show me an ",
        b"give me a ",
        b"give me an ",
        b"i want a ",
        b"i want an ",
        b"i need a ",
        b"i need an ",
        b"can you make a ",
        b"can you make an ",
        b"can you write a ",
        b"can you write an ",
        b"can you create a ",
        b"can you create an ",
        b"can you build a ",
        b"can you build an ",
        b"could you make a ",
        b"could you make an ",
        b"could you write a ",
        b"could you write an ",
        b"could you create a ",
        b"could you create an ",
        b"could you build a ",
        b"could you build an ",
        b"please make a ",
        b"please make an ",
        b"please write a ",
        b"please write an ",
        b"please create a ",
        b"please create an ",
        b"please build a ",
        b"please build an ",
    ];
    // Code/app object nouns that, when they follow an intent prefix, signal synthesis.
    const CODE_OBJECTS: &[&[u8]] = &[
        b"gui",
        b"app ",
        b"app\0", // end-of-input guard (replaced below)
        b"script",
        b"program",
        b"python",
        b"tool",
        b"window",
        b"dashboard",
        b"calculator",
        b"timer",
        b"clock",
        b"counter",
        b"game",
        b"widget",
        // Board 2026-11-04: "write a console where console takes inputs text
        // and print on the screen" matched no noun and ran the `write` file
        // command.  A console/terminal/cli app is a plain script.
        b"console",
        b"terminal",
        b"cli",
    ];
    const FUZZY_CODE_OBJECTS: &[&[u8]] = &[
        b"script",
        b"program",
        b"python",
        b"window",
        b"dashboard",
        b"calculator",
        b"counter",
        b"widget",
    ];

    let mut lower = [0u8; 256];
    let n = prompt.len().min(lower.len());
    for (i, &b) in prompt[..n].iter().enumerate() {
        lower[i] = b.to_ascii_lowercase();
    }
    let lower = &lower[..n];

    for prefix in INTENT_PREFIXES {
        if lower.starts_with(prefix) {
            let after = &lower[prefix.len()..];
            for obj in CODE_OBJECTS {
                // strip the sentinel placeholder used above
                let obj = if obj.ends_with(b"\0") {
                    &obj[..obj.len() - 1]
                } else {
                    *obj
                };
                if after.starts_with(obj) {
                    return true;
                }
            }
        }
    }

    let (raw_action, rest) = split_once_space(lower);
    let Some(_action) = exact_or_fuzzy_token(
        raw_action,
        &[b"write", b"create", b"make", b"build", b"generate", b"save"],
    ) else {
        return false;
    };

    let rest = trim_spaces(rest);
    let (maybe_article, article_rest) = split_once_space(rest);
    let mut object = if exact_or_fuzzy_token(maybe_article, &[b"a", b"an"]).is_some() {
        trim_spaces(article_rest)
    } else {
        rest
    };

    for _ in 0..2 {
        let (descriptor, remainder) = split_once_space(object);
        if remainder.is_empty() {
            break;
        }
        if exact_or_fuzzy_token(descriptor, SYNTHESIS_DESCRIPTORS).is_some() {
            object = remainder;
        } else {
            break;
        }
    }

    // The code-object noun may follow one or more adjectives, or sit a few
    // words into the object (e.g. "a good script ...", "a simple little game",
    // "a script that manages an input gui").  Scan the first few tokens of the
    // object — not just the first, and not requiring the object to *start* with
    // the noun — so an arbitrary adjective like "good" (which is NOT in
    // SYNTHESIS_DESCRIPTORS) cannot defeat detection.  The scan is bounded so a
    // code-object noun buried deep in an unrelated long sentence cannot
    // over-match.
    let mut scan = object;
    let mut looked = 0usize;
    while !scan.is_empty() && looked < 4 {
        let (tok, rest) = split_once_space(scan);
        let tok = trim_ascii_punctuation(tok);
        if exact_or_fuzzy_token(tok, FUZZY_CODE_OBJECTS).is_some() {
            return true;
        }
        for obj in CODE_OBJECTS {
            let obj = if obj.ends_with(b"\0") {
                &obj[..obj.len() - 1]
            } else {
                *obj
            };
            let obj = trim_spaces(obj);
            if !obj.is_empty() && tok == obj {
                return true;
            }
        }
        if rest.is_empty() {
            break;
        }
        scan = trim_spaces(rest);
        looked += 1;
    }

    false
}

/// True when `write <path_arg> <body>` is English rather than the file
/// command: the "path" is an article or pronoun and the body is not quoted
/// (board 2026-11-04: "write a console where ..." wrote to `/a` and hit the
/// FS ACL).  A real file of that name is still reachable as `write ./a text`.
pub fn write_args_are_sentence(path_arg: &[u8], body: &[u8]) -> bool {
    const LEADS: &[&[u8]] = &[b"a", b"an", b"the", b"me", b"some", b"my"];
    !body.is_empty()
        && !matches!(body.first(), Some(b'"' | b'\''))
        && LEADS.iter().any(|w| equals_ascii_case(path_arg, w))
}

/// True when an opening prompt asks for the agent monitoring dashboard (the
/// guided Monitoring workflow).
///
/// Board report 2026-11-30: "how to connect sensors to monitor" started the
/// dashboard question-and-answer flow, because the bare substring `monitor`
/// was enough.  `monitor` is also the patient-monitor screen and a display,
/// so the word alone proves nothing: a how/what/why question, or a prompt
/// about sensors, patients, vitals or a screen, goes on to the handbook and
/// the model.  `dashboard` names the workflow itself and always starts it.
pub fn guided_monitoring_request(prompt: &[u8]) -> bool {
    if contains_ascii_case(prompt, b"dashboard") {
        return true;
    }
    if !prompt_has_any(
        prompt,
        &[b"monitor", b"monitonring", b"observe", b"watch health"],
    ) {
        return false;
    }
    const OTHER_MONITOR: &[&[u8]] = &[
        b"sensor", b"probe", b"patient", b"vitals", b"screen", b"display", b"hdmi", b"bedside",
    ];
    if prompt_has_any(prompt, OTHER_MONITOR) {
        return false;
    }
    const QUESTION_LEADS: &[&[u8]] = &[
        b"how ",
        b"what ",
        b"why ",
        b"where ",
        b"which ",
        b"when ",
        b"who ",
        b"explain ",
        b"is ",
        b"are ",
        b"does ",
        b"do ",
        b"can i ",
    ];
    let trimmed = trim_spaces(prompt);
    !(trimmed.contains(&b'?')
        || QUESTION_LEADS
            .iter()
            .any(|lead| starts_with_ascii_case(trimmed, lead)))
}

/// True when an opening prompt asks to connect / plug in a sensor
/// (2026-11-30): "how to connect sensors to monitor", "plug in a sensor",
/// "add a sensor".  Starts the sensor wizard.  Needs the word `sensor` AND a
/// connecting verb, so "what is a sensor" and "sensor status" do not match.
pub fn sensor_connect_request(prompt: &[u8]) -> bool {
    (contains_word_ascii_case(prompt, b"sensor") || contains_word_ascii_case(prompt, b"sensors"))
        && prompt_has_any(
            prompt,
            &[
                b"connect",
                b"plug",
                b"attach",
                b"hook up",
                b"wire ",
                b"install",
                b"add a ",
                b"add the ",
                b"pair",
                b"set up",
                b"setup",
            ],
        )
        && !state_question(prompt)
}

/// A question about how things ARE, not a request to change them
/// (2026-12-22): "are any medical devices connected" started the
/// connect-a-device questionnaire and "is a sensor connected" the sensor
/// wizard, both on the letters "connect".  Needs a question or show word
/// first AND a word for a state; "can" asks what is possible, so
/// "which sensors can be connected" is not one.
pub fn state_question(prompt: &[u8]) -> bool {
    const OPENERS: &[&[u8]] = &[
        b"is", b"are", b"was", b"were", b"did", b"does", b"has", b"have", b"which", b"what",
        b"how", b"show", b"list", b"check",
    ];
    const STATES: &[&[u8]] = &[
        b"connected",
        b"running",
        b"listening",
        b"online",
        b"active",
        b"working",
        b"open",
        b"switched",
        b"arrive",
        b"arrived",
        b"came",
        b"come",
        b"received",
        b"send",
        b"sent",
        b"stored",
        b"status",
        b"state",
    ];
    let mut words = prompt
        .split(|b| !b.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty());
    let Some(first) = words.next() else {
        return false;
    };
    let is = |w: &[u8], set: &[&[u8]]| set.iter().any(|s| w.eq_ignore_ascii_case(s));
    if !is(first, OPENERS) {
        return false;
    }
    let rest: alloc::vec::Vec<&[u8]> = words.collect();
    if is(first, &[b"how"]) && !rest.first().is_some_and(|w| is(w, &[b"many", b"much"])) {
        return false;
    }
    !rest.iter().any(|w| is(w, &[b"can", b"could", b"should"]))
        && (rest.iter().any(|w| is(w, STATES))
            || rest
                .last()
                .is_some_and(|w| is(w, &[b"on", b"off", b"up", b"down"])))
}

/// A question about this device as it is now (2026-12-22): the first word
/// asks for a fact ("is", "did", "how many") and nothing asks how to do
/// something, what is possible or what is good.  "what" and "which" need a
/// state word (`state_question`) or "what did", else "what is wifi" would run
/// a command.
/// Only half of the evidence: the router must also know every clause
/// (`agent_registry::question_tools`).
pub fn device_question(prompt: &[u8]) -> bool {
    const OPENERS: &[&[u8]] = &[
        b"is", b"are", b"was", b"were", b"did", b"does", b"has", b"have", b"how",
    ];
    // Advice, possibility, or a question to the assistant itself.
    const NOT_STATE: &[&[u8]] = &[
        b"can",
        b"could",
        b"should",
        b"would",
        b"you",
        b"your",
        b"why",
        b"mean",
        b"better",
        b"safe",
        b"good",
        b"bad",
        b"normal",
        b"important",
        b"necessary",
        b"possible",
    ];
    let words: alloc::vec::Vec<&[u8]> = prompt
        .split(|b| !b.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let is = |w: &[u8], set: &[&[u8]]| set.iter().any(|s| w.eq_ignore_ascii_case(s));
    let Some(first) = words.first() else {
        return false;
    };
    if words.len() < 3 || words.iter().any(|w| is(w, NOT_STATE)) {
        return false;
    }
    // Only the planner slot's tool says "model loaded": "is a model loaded"
    // would be answered from the wrong slot.
    let names = |set: &[&[u8]]| words.iter().any(|w| is(w, set));
    if names(&[b"model", b"models"]) && !names(&[b"planner"]) {
        return false;
    }
    if is(first, &[b"how"]) {
        return is(words[1], &[b"many", b"much"]);
    }
    is(first, OPENERS)
        || (is(first, &[b"what"]) && is(words[1], &[b"did"]))
        || (is(first, &[b"what", b"which"]) && state_question(prompt))
}

/// Leading flags of `ls` (2026-12-22): `Ok((details, path))`, or the flag word
/// `ls` does not know.  `-l` and `-a` both give the detailed view: this file
/// system has no hidden files, so `-a` alone would change nothing.  `--` ends
/// the flags.
pub fn ls_flags(args: &[u8]) -> Result<(bool, &[u8]), &[u8]> {
    let mut rest = args.trim_ascii();
    let mut details = false;
    while rest.first() == Some(&b'-') {
        let end = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());
        let (flag, tail) = rest.split_at(end);
        rest = tail.trim_ascii();
        if flag == b"--" {
            break;
        }
        if flag.len() < 2 || !flag[1..].iter().all(|b| matches!(b, b'l' | b'a')) {
            return Err(flag);
        }
        details = true;
    }
    Ok((details, rest))
}

/// The prompt names a medical interface (FHIR, HL7, DICOM, IEEE 11073, ...).
pub fn mentions_medical_link(prompt: &[u8]) -> bool {
    prompt_has_any(
        prompt,
        &[
            b"fhir",
            b"hl7",
            b"mllp",
            b"dicom",
            b"ieee11073",
            b"ieee 11073",
            b"medical device",
            b"smart on fhir",
            b"clinical",
            b"pacs",
            b"adt",
            b"oru",
        ],
    )
}

/// "create a playbook for ward rounds", "write me a playbook that ..."
/// (2026-12-17): the word playbook and a verb that asks for one to be
/// made.  A question about playbooks ("what is a playbook") is not one.
pub fn playbook_create_request(prompt: &[u8]) -> bool {
    (contains_word_ascii_case(prompt, b"playbook")
        || contains_word_ascii_case(prompt, b"playbooks"))
        && [
            &b"create"[..],
            b"make",
            b"write",
            b"build",
            b"draft",
            b"generate",
            b"set up",
            b"add",
        ]
        .iter()
        .any(|v| contains_word_ascii_case(prompt, v))
}

/// True when a console line must run as a command even while a guided agent
/// flow is waiting for an answer.  The medical verbs are never a valid answer
/// to a guided question, and without this a stray `monitor …` typo left the
/// console answering every line (valid commands included) with the same agent
/// question (board report 2026-11-06).
pub fn guided_flow_yields_to(line: &[u8]) -> bool {
    let trimmed = trim_spaces(line);
    let end = trimmed
        .iter()
        .position(|b| *b == b' ')
        .unwrap_or(trimmed.len());
    let name = &trimmed[..end];
    [&b"medical"[..], b"vitals", b"monitor"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
}

/// True when a script request names no task at all: "write a good script",
/// "make me a python program", "give me some code".  Every word is filler and
/// at least one names the artifact.  The caller asks what the script should
/// do instead of handing an empty task to the model (2026-12-08, board: the
/// gate invented requirements and the coder copied its few-shot exemplar).
pub fn script_request_names_no_task(prompt: &[u8]) -> bool {
    const ARTIFACT: &[&[u8]] = &[b"script", b"scripts", b"program", b"code", b"snippet"];
    const FILLER: &[&[u8]] = &[
        b"a",
        b"an",
        b"the",
        b"some",
        b"any",
        b"me",
        b"us",
        b"i",
        b"you",
        b"can",
        b"could",
        b"would",
        b"like",
        b"want",
        b"need",
        b"to",
        b"for",
        b"please",
        b"just",
        b"now",
        b"write",
        b"create",
        b"make",
        b"generate",
        b"build",
        b"give",
        b"show",
        b"code",
        b"good",
        b"nice",
        b"great",
        b"cool",
        b"better",
        b"best",
        b"simple",
        b"small",
        b"short",
        b"quick",
        b"basic",
        b"useful",
        b"awesome",
        b"working",
        b"proper",
        b"decent",
        b"fine",
        b"new",
        b"one",
        b"something",
        b"anything",
        b"python",
        b"micropython",
        b"py",
    ];
    let mut named = false;
    let mut words = 0usize;
    for word in prompt.split(|b| !b.is_ascii_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        words += 1;
        let is = |list: &[&[u8]]| list.iter().any(|w| equals_ascii_case(word, w));
        if is(ARTIFACT) {
            named = true;
        } else if !is(FILLER) {
            return false;
        }
    }
    named && words > 0
}

/// The request the agent goes on with after it asked what a script should do
/// (`question` is the text the model wrote, `reply` the operator's line): the
/// original request with the answer attached, so the model reads both.  A
/// single digit picks the idea the model numbered that way (`2.` / `2)`);
/// `None` = no such idea, or an empty reply.
pub fn script_clarify_request(
    original: &[u8],
    question: &[u8],
    reply: &[u8],
) -> Option<alloc::vec::Vec<u8>> {
    let reply = trim_spaces(reply);
    let answer = if let [digit @ b'1'..=b'9'] = reply {
        question.split(|&b| b == b'\n').find_map(|line| {
            let line = trim_spaces(line);
            match line {
                [d, b'.' | b')', rest @ ..] if d == digit => Some(trim_spaces(rest)),
                _ => None,
            }
        })?
    } else {
        reply
    };
    if answer.is_empty() {
        return None;
    }
    let mut out = trim_spaces(original).to_vec();
    out.extend_from_slice(b": ");
    out.extend_from_slice(answer);
    Some(out)
}

/// A question the console holds for the operator's next line (2026-12-08:
/// ask instead of guessing or dead-ending, for every request kind).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeldAsk {
    /// The request lacked something (a script task, a route, a tool
    /// argument); the answer is attached to it and the request runs again.
    Request {
        original: alloc::vec::Vec<u8>,
        question: alloc::string::String,
    },
    /// A policy wants a person's approval for one call of `tool`; `rerun`
    /// is what to run after a yes (`chat` = a chat request, else a command).
    Approve {
        tool: alloc::string::String,
        rerun: alloc::vec::Vec<u8>,
        chat: bool,
    },
    /// A skill or workflow run lacks the value of `param`; `command` is the
    /// run command as typed.
    SkillParam {
        command: alloc::vec::Vec<u8>,
        param: alloc::string::String,
    },
    /// The agent asked for `command` (a `medstream enable|disable <name>`
    /// line with no sign-in) and the device lets it ask (2026-12-13).  The
    /// operator's NEXT line is the Admin sign-in, `<user> <password>
    /// <code>`, and is secret whatever it holds: `cli.rs` takes it at the
    /// top of `execute_command`, before history, the audit hash, the text
    /// capture and every chat route, and never hands it to
    /// [`held_ask_answer`].
    SignIn { command: alloc::string::String },
    /// `medical send` asked which device, which readings, `yes`, or whether
    /// the EHR was checked (2026-12-23).  The question itself is in
    /// `med_send_cli`; the answer says something about a patient and is as
    /// private as a sign-in, whatever it holds.
    SendResults,
}

impl HeldAsk {
    /// The next typed line is the answer and nothing else: kept out of the
    /// history, the audit hash, the text capture and every chat route, never
    /// given by voice, never run as a command.
    #[must_use]
    pub fn is_private(&self) -> bool {
        matches!(self, Self::SignIn { .. } | Self::SendResults)
    }
}

/// What the operator's reply to a [`HeldAsk`] means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeldAnswer {
    /// Run this as a chat request.
    Chat(alloc::vec::Vec<u8>),
    /// Run this console command.
    Command(alloc::vec::Vec<u8>),
    /// Approve `tool` for one use, then run the held request.
    Approve,
    /// The operator said no: drop the question, run nothing.
    Declined,
    /// Not an answer: the line is handled as usual.
    NotAnAnswer,
}

/// Read `reply` against the held question.  Pure: the caller rules out
/// agent-origin lines and, for the free-text kinds, known commands.
pub fn held_ask_answer(ask: &HeldAsk, reply: &[u8]) -> HeldAnswer {
    let reply = trim_spaces(reply);
    match ask {
        HeldAsk::Request { original, question } => {
            script_clarify_request(original, question.as_bytes(), reply)
                .map_or(HeldAnswer::NotAnAnswer, HeldAnswer::Chat)
        }
        HeldAsk::Approve { .. } => {
            if reply.eq_ignore_ascii_case(b"y") || reply.eq_ignore_ascii_case(b"yes") {
                HeldAnswer::Approve
            } else if reply.eq_ignore_ascii_case(b"n") || reply.eq_ignore_ascii_case(b"no") {
                HeldAnswer::Declined
            } else {
                HeldAnswer::NotAnAnswer
            }
        }
        // Never asked here: a sign-in line must not come back as a chat
        // request or a printed command (see the variant).
        HeldAsk::SignIn { .. } | HeldAsk::SendResults => HeldAnswer::Declined,
        HeldAsk::SkillParam { command, param } => {
            // `k=v` tokens are split on spaces, so a value is one word.
            if reply.is_empty() || reply.contains(&b' ') || reply.contains(&b'=') {
                return HeldAnswer::NotAnAnswer;
            }
            let mut out = command.clone();
            out.push(b' ');
            out.extend_from_slice(param.as_bytes());
            out.push(b'=');
            out.extend_from_slice(reply);
            HeldAnswer::Command(out)
        }
    }
}

/// The first word as `verb`: equal in any case, one edit away (`wif`,
/// `wiffi`), or the same letters swapped (`wfii`).  Not two arbitrary
/// edits: `will connect to the network` is a sentence, not `wifi`.
pub fn near_secret_verb(word: &[u8], verb: &[u8]) -> bool {
    if equals_ascii_case(word, verb) || bounded_edit_distance_ascii(word, verb, 1).is_some() {
        return true;
    }
    if word.len() != verb.len() || bounded_edit_distance_ascii(word, verb, 2).is_none() {
        return false;
    }
    let mut a: alloc::vec::Vec<u8> = word.iter().map(u8::to_ascii_lowercase).collect();
    let mut b: alloc::vec::Vec<u8> = verb.iter().map(u8::to_ascii_lowercase).collect();
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

/// `llm remote` words that take an API key.  Used to recognise a mistyped
/// one; whether a line is KEPT is decided by `LLM_REMOTE_PUBLIC_VERBS`.
pub const LLM_REMOTE_KEY_VERBS: &[&[u8]] = &[
    b"configure",
    b"set",
    b"key",
    b"apikey",
    b"api-key",
    b"anthropic",
    b"claude",
    b"gemini",
    b"google",
    b"compatible",
    b"openai-compatible",
];

/// `llm remote` words that never take a key: the only ones whose line may
/// reach history, the audit hash or a text log.  A new `llm remote` verb is
/// private until it is listed here.
pub const LLM_REMOTE_PUBLIC_VERBS: &[&[u8]] = &[
    b"status",
    b"list",
    b"models",
    b"model",
    b"select",
    b"deployment",
    b"host",
    b"address",
    b"endpoint",
    b"test",
    b"ping",
    b"diagnose",
    b"streaming",
    b"sse",
];

/// True for a word of `LLM_REMOTE_PUBLIC_VERBS`, in any case.
pub fn llm_remote_verb_is_public(word: &[u8]) -> bool {
    LLM_REMOTE_PUBLIC_VERBS
        .iter()
        .any(|v| equals_ascii_case(word, v))
}

/// True when `line` may carry a remote-model API key: `llm remote <verb>` or
/// `nexusos-agent remote <verb>` anywhere in it (`watch llm remote ...`),
/// unless the verb is a known public one.  Fails closed: the key-taking verbs
/// were a deny list, so `claude`, `gemini` and `compatible` were added to the
/// console without it and their keys reached the persisted history (security
/// review 2026-12-22).  Too wide only costs a history entry.
pub fn remote_model_line_is_private(line: &[u8]) -> bool {
    let mut words = line
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty())
        .peekable();
    let mut prev: &[u8] = b"";
    while let Some(word) = words.next() {
        let prev_word = trim_ascii_punctuation(prev);
        let family = near_secret_verb(prev_word, b"llm")
            || bounded_edit_distance_ascii(prev_word, b"nexusos-agent", 2).is_some()
            || equals_ascii_case(prev_word, b"agent");
        if family && bounded_edit_distance_ascii(word, b"remote", 2).is_some() {
            if let Some(verb) = words.peek() {
                if !llm_remote_verb_is_public(verb) {
                    return true;
                }
            }
        }
        prev = word;
    }
    false
}

/// True when `line` STARTS like a remote-model key command: a first word near
/// `llm` or `nexusos-agent` (or `nexusos agent`), then `remote`, then
/// anything but a public verb.  The console refuses such a line when the
/// first word is no command, instead of handing it to a model as chat
/// (security review 2026-12-22).  Narrower than
/// `remote_model_line_is_private` on purpose: a sentence that only mentions
/// a remote model must still reach chat.
pub fn starts_like_remote_key_command(line: &[u8]) -> bool {
    let mut words = line
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty());
    // A pasted prompt (`$`, `nexusai>`) or `sudo` before the command.
    let Some(first) = words.find(|w| {
        !matches!(w.last(), Some(b'$' | b'#' | b'>' | b'%')) && !equals_ascii_case(w, b"sudo")
    }) else {
        return false;
    };
    let first = trim_ascii_punctuation(first);
    let mut second = words.next();
    if bounded_edit_distance_ascii(first, b"nexusos", 1).is_some()
        && second.is_some_and(|w| bounded_edit_distance_ascii(w, b"agent", 1).is_some())
    {
        second = words.next();
    } else if !near_secret_verb(first, b"llm")
        && bounded_edit_distance_ascii(first, b"nexusos-agent", 2).is_none()
    {
        return false;
    }
    second.is_some_and(|w| bounded_edit_distance_ascii(w, b"remote", 2).is_some())
        && words
            .next()
            .is_some_and(|w| !llm_remote_verb_is_public(trim_ascii_punctuation(w)))
}

/// True when `line` holds a credential whatever its first word is: a sign-in
/// (`--by <user> <password> <code>`, also with a mistyped or auto-corrected
/// dash), a remote-model key command, or `group key <hex>`.  The one rule for
/// history AND chat (security review 2026-12-22): such a line runs as a real
/// command or is refused; it is never stored and never reaches a model.
pub fn line_carries_credential(line: &[u8]) -> bool {
    let words: alloc::vec::Vec<&[u8]> = line
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty())
        .collect();
    let signs_in = words.iter().enumerate().any(|(i, w)| {
        // `--by`, `-by`, and the en / em dash an editor makes of `--`.
        let Some(rest) = w
            .strip_prefix(b"--")
            .or_else(|| w.strip_prefix(b"-"))
            .or_else(|| w.strip_prefix("\u{2013}".as_bytes()))
            .or_else(|| w.strip_prefix("\u{2014}".as_bytes()))
        else {
            return false;
        };
        (equals_ascii_case(rest, b"by") && i + 1 < words.len())
            || (rest.len() > 3 && equals_ascii_case(&rest[..3], b"by="))
    });
    if signs_in || starts_like_remote_key_command(line) {
        return true;
    }
    let [first, second, third, more @ ..] = words.as_slice() else {
        return false;
    };
    let group_key = near_secret_verb(first, b"group")
        && near_secret_verb(second, b"key")
        && third.len() >= 16
        && third.iter().all(u8::is_ascii_hexdigit);
    // A patient's name or number to look up on a hospital's server, typed
    // without the sign-in (2026-12-23): same rule, a CRC of a name and a birth
    // date in the audit row can be guessed.
    // `medical send results <name> patient=<id>` is the same case.
    let remote_read = near_secret_verb(first, b"medical")
        && (near_secret_verb(second, b"remote") || near_secret_verb(second, b"send"))
        && !equals_ascii_case(third, b"status")
        && !equals_ascii_case(third, b"list");
    if remote_read {
        return true;
    }
    let agent_remote = bounded_edit_distance_ascii(first, b"agent", 1).is_some()
        && bounded_edit_distance_ascii(second, b"remote", 1).is_some()
        && LLM_REMOTE_KEY_VERBS
            .iter()
            .any(|v| equals_ascii_case(third, v))
        && !more.is_empty();
    group_key || agent_remote
}

#[cfg(test)]
mod remote_key_history_tests {
    use super::*;

    #[test]
    fn credentials_are_seen_in_every_form() {
        for line in [
            "usb share start --by admin pw 123456",
            "usr add bob admin pw --by admin pw 123456",
            "medstream enable fhir -by admin pw 123456",
            "zt unrestrict \u{2014}by admin pw 123456",
            "startup set app --BY admin pw 123456",
            "rec export a --by=admin pw 123456",
            "group key 00112233445566778899aabbccddeeff",
            "gruop key 00112233445566778899aabbccddeeff",
            "agent remote key sk-test",
            "nexusos agnt remote key sk-test",
            "nexusos agents remote claude sk-test",
            "llm remote claude sk-test",
            "medical remote read ehr Patient family=TEST birthdate=1980-01-01",
            "Medical\tREMOTE  patient mpi id=P1",
            "medcal remote read ehr Patient/p1",
            "medical remtoe next ehr",
            // A patient's number typed without the sign-in (2026-12-23).
            "medical send results ehr-main patient=12345",
            "Medcal SEND results ehr patient=1",
            "medical sned retry 1",
        ] {
            assert!(line_carries_credential(line.as_bytes()), "{line}");
        }
        for line in [
            "",
            "what does --by mean?",
            "what is --by",
            "stand by me",
            "sort the list by-name please",
            "how do I set a group key",
            "group key rotation explained",
            "medical remote status",
            "medical send status",
            "medical send list",
            "medical hl7 census",
            "the agent remote control is broken",
            "how does fs salvage work",
            "list files sorted by size",
        ] {
            // A question that quotes `--by` with words after it is refused on
            // purpose; the first case documents that cost.
            let expected = line.starts_with("what does --by");
            assert_eq!(line_carries_credential(line.as_bytes()), expected, "{line}");
        }
    }

    /// While `medical send` or a sign-in waits for an answer, the typed line
    /// is a patient's choice or a password: no history, no hash, no text
    /// capture, and it is taken before any chat route (2026-12-23).
    #[test]
    fn send_answer_is_private() {
        assert!(HeldAsk::SendResults.is_private());
        let signin = HeldAsk::SignIn {
            command: "medstream enable fhir".into(),
        };
        assert!(signin.is_private());
        assert!(!HeldAsk::Request {
            original: Vec::new(),
            question: String::new()
        }
        .is_private());
        // Never read as a request, whatever it says.
        for l in ["yes", "1 2", "medical send status"] {
            let got = held_ask_answer(&HeldAsk::SendResults, l.as_bytes());
            assert_eq!(got, HeldAnswer::Declined);
        }
        let src = include_str!("cli.rs");
        let body = |head: &str, len: usize| {
            let at = src.find(head).expect(head);
            &src[at..at + len]
        };
        assert!(body("\nfn line_is_private_reply(", 300).contains("HeldAsk::is_private)"));
        let audit = body("\nfn audit_console_command(", 3200);
        assert!(audit.contains("should_store_history(trimmed) && !line_is_private_reply(state)"));
        assert!(audit.contains("if line_is_private_reply(state) {\n        return;"));
        assert!(body("\nfn history_push_inner(", 300).contains("|| line_is_private_reply(state)"));
        // Taken before the held plan, the wizard and every other route.
        let run = body("\nfn execute_command(", 6000);
        let taken = run
            .find("if line_is_private_reply(state) {")
            .expect("taken");
        let next = run.find("state.world_pending.take()").expect("next route");
        assert!(taken < next);
        assert!(
            run[taken..next].contains("med_send_cli::reply(cmd, uart)"),
            "untrimmed"
        );
        // What was typed before a question was shown is no answer to it: the
        // one place that opens a question discards it (review, 2026-12-23).
        let hold = body("\nfn hold_send_question(", 900);
        let set = "state.held_ask = Some(kernel::console_predicates::HeldAsk::SendResults)";
        let first = hold.find("discard_typed_input(uart, state)");
        assert!(first.is_some() && first < hold.find(set));
        let discard = body("\nfn discard_typed_input(", 1200);
        assert!(discard.contains("state.clear_deferred_input()"));
        assert!(discard.contains("next_console_input_byte("));
        // The end of an agent session about patient records does the same,
        // after a line of it and when its time runs out.
        assert!(body("\nfn close_records_input(", 300).contains("discard_typed_input(uart, state)"));
        assert_eq!(src.matches("close_records_input(").count(), 3);
        assert_eq!(src.matches(set).count(), 1);
        assert_eq!(src.matches("hold_send_question(").count(), 3);
    }

    /// The console wiring: history, the pending questions and the one
    /// function every chat route goes through all use the rule.
    #[test]
    fn no_chat_route_takes_a_credential() {
        let src = include_str!("cli.rs");
        let body = |head: &str, len: usize| {
            let at = src.find(head).expect(head);
            &src[at..at + len]
        };
        assert!(
            body("\nfn should_store_history(", 400).contains("line_carries_credential(command)")
        );
        assert!(body("\nfn never_chat(", 400).contains("line_carries_credential(line)"));
        assert!(body("\nfn handle_console_chat(", 500).contains("if never_chat(prompt)"));
    }

    #[test]
    fn mistyped_key_commands_never_reach_chat() {
        for line in [
            "nexusos-agnt remote key sk-test",
            "nexusos agent remote key sk-test",
            "lm remote newvendor sk-test",
            "lm remote sk-test",
            "llmm\tremot  newvendor sk-test",
            "LM Remote Newvendor sk-test",
            "lml remote newvendor sk-test",
            "lml remote sk-test",
            "$ llm remote claude sk-test",
            "nexusai> llm remote key sk-test",
            "sudo llm remote gemini sk-test",
            "`llm remote key sk-test`",
        ] {
            assert!(starts_like_remote_key_command(line.as_bytes()), "{line}");
            assert!(remote_model_line_is_private(line.as_bytes()), "{line}");
        }
        for line in [
            "",
            "lm remote",
            "lm remote status",
            "how do I set up a remote model",
            "my llm remote connection fails",
            "the agent remote control is broken",
            "all remote sites are down",
            "is the remote endpoint configured",
            "remote key setup",
        ] {
            assert!(!starts_like_remote_key_command(line.as_bytes()), "{line}");
        }
        let src = include_str!("cli.rs");
        // Exact commands skip the refusal, so a pending question must let
        // them through to the dispatcher.
        for line in ["llm remote key sk-test", "nexusos-agent remote key sk-test"] {
            assert!(starts_like_remote_key_command(line.as_bytes()), "{line}");
        }
        let gate = src.find("let carries_secret =").expect("the gate");
        for route in [
            "guided_agent.kind != GuidedToolKind::None",
            "gui_unclear_pending.is_some()",
        ] {
            let at = gate + src[gate..].find(route).expect(route);
            let next = src[at + route.len()..].trim_start();
            assert!(next.starts_with("&& !carries_secret"), "{route}");
        }
    }

    #[test]
    fn every_key_taking_form_is_private() {
        for verb in LLM_REMOTE_KEY_VERBS {
            let verb = core::str::from_utf8(verb).unwrap();
            for line in [
                format!("llm remote {verb} sk-test"),
                format!("LLM Remote {} sk-test", verb.to_uppercase()),
                format!("  llm\tremote   {verb}\tsk-test"),
                format!("watch llm remote {verb} sk-test"),
                format!("nexusos-agent remote {verb} sk-test"),
                format!("lm remot {verb} sk-test"),
            ] {
                assert!(remote_model_line_is_private(line.as_bytes()), "{line}");
            }
        }
        // Unknown or mistyped verbs, and a key pasted with no verb.
        for line in [
            "llm remote newvendor sk-test",
            "llm remote cluade sk-test",
            "llm remote sk-test",
        ] {
            assert!(remote_model_line_is_private(line.as_bytes()), "{line}");
        }
    }

    #[test]
    fn public_lines_stay_in_history() {
        for verb in LLM_REMOTE_PUBLIC_VERBS {
            let line = [b"llm remote ".as_slice(), verb, b" x"].concat();
            assert!(!remote_model_line_is_private(&line));
        }
        for line in [
            "llm remote",
            "llm status",
            "llm open selected",
            "agent status",
            "show remote key",
        ] {
            assert!(!remote_model_line_is_private(line.as_bytes()), "{line}");
        }
    }

    /// Every verb the `llm remote` handler compares with is classified once.
    #[test]
    fn every_dispatched_verb_is_classified() {
        let src = include_str!("cli.rs");
        let mut seen = 0;
        for part in src.split("remote_cmd == b\"").skip(1) {
            let verb = part.split('"').next().unwrap().as_bytes();
            let key = LLM_REMOTE_KEY_VERBS.contains(&verb);
            assert!(key != llm_remote_verb_is_public(verb), "{verb:?}");
            seen += 1;
        }
        assert!(seen >= 20, "the dispatcher moved: {seen}");
        assert!(
            src.contains("|| kernel::console_predicates::remote_model_line_is_private(command)")
        );
    }
}
