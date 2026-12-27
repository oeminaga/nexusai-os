//! "Ask AI" core for the `edit` / `nano` editor (^T).
//!
//! PURE like its sibling `editor`: no drivers, no UART, no model calls. The
//! terminal panel, the model routing and the streaming live in `cli.rs`
//! (`EditUi::ai_*`); this module holds the byte logic those need, so the
//! host-native unit tests exercise it exactly as the kernel runs it:
//!
//!   * [`parse_command`]  -- the prompt box's slash commands.
//!   * [`fill_template`]  -- `{{name}}` substitution into the prompt TEXT,
//!     which is data (`.agents/nexusai/prompts/editor/*.md`, served by
//!     `kernel::prompts` as `editor.*`), never a Rust literal.
//!   * [`context_window`] -- which lines around the target fit the budget.
//!   * [`extract_code`] / [`reindent`] -- turn a model reply into the lines
//!     that go into the file.
//!   * [`diff_lines`] / [`review_rows`] -- the red/green review the operator
//!     accepts or rejects before anything touches the buffer.
//!
//! Every edit is LINE-granular: a request targets the half-open line range
//! `start..end` (`start == end` = insert before line `start`), and the
//! accepted reply replaces exactly those lines as one undo step
//! (`EditorBuffer::replace_lines`).

use alloc::string::String;
use alloc::vec::Vec;

use super::unicode_width as uw;

/// What the operator typed into the prompt box.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Command<'a> {
    /// Plain request: write at the cursor, or rewrite the marked lines.
    Ask(&'a [u8]),
    /// `/explain [question]` -- answer in the panel, change nothing.
    Explain(&'a [u8]),
    /// `/fix [what]` -- rewrite the marked lines (or the whole file).
    Fix(&'a [u8]),
    /// `/file <request>` -- rewrite the whole file.
    File(&'a [u8]),
    /// `/model` -- cycle auto / local / remote.
    Model,
    /// `/help`.
    Help,
    /// A `/word` this editor does not know (the word, without the slash).
    Unknown(&'a [u8]),
    /// Nothing but whitespace.
    Empty,
}

fn trim(text: &[u8]) -> &[u8] {
    let start = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(text.len());
    let end = text
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &text[start..end]
}

/// True for a `<name>.py` path (any case). The panel's `auto` model choice
/// sends such a file to the coder slot when one is loaded.
pub fn is_python_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).as_bytes();
    name.len() > 3 && name[name.len() - 3..].eq_ignore_ascii_case(b".py")
}

/// Classify one prompt-box line. Slash commands are ASCII-case-insensitive;
/// anything not starting with `/` is a plain request.
pub fn parse_command(input: &[u8]) -> Command<'_> {
    let input = trim(input);
    if input.is_empty() {
        return Command::Empty;
    }
    if input[0] != b'/' {
        return Command::Ask(input);
    }
    let word_end = input
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(input.len());
    let word = &input[1..word_end];
    let rest = trim(&input[word_end..]);
    if word.eq_ignore_ascii_case(b"explain") {
        Command::Explain(rest)
    } else if word.eq_ignore_ascii_case(b"fix") {
        Command::Fix(rest)
    } else if word.eq_ignore_ascii_case(b"file") {
        Command::File(rest)
    } else if word.eq_ignore_ascii_case(b"model") {
        Command::Model
    } else if word.eq_ignore_ascii_case(b"help") || word == b"?" {
        Command::Help
    } else {
        Command::Unknown(word)
    }
}

/// Substitute `{{name}}` placeholders in one pass (inserted values are never
/// re-scanned, so file text containing `{{...}}` cannot inject a slot).
/// Unknown placeholders are left as written. Values are bytes from the file;
/// invalid UTF-8 becomes U+FFFD.
pub fn fill_template(template: &str, vars: &[(&str, &[u8])]) -> String {
    let mut out = String::with_capacity(template.len() + 256);
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = after[..close].trim();
        match vars.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(&String::from_utf8_lossy(value)),
            None => out.push_str(&rest[open..open + 2 + close + 2]),
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Pick the context lines around the target `start..end` that fit `budget`
/// bytes (each line costs its length + 1). Returns `(ctx_start, ctx_end)`
/// with `ctx_start <= start` and `ctx_end >= end`. Code ABOVE the target
/// tells a model far more than code below it, so the lines above get two
/// thirds of the budget and whatever they leave unused goes below.
pub fn context_window(
    line_len: impl Fn(usize) -> usize,
    line_count: usize,
    start: usize,
    end: usize,
    budget: usize,
) -> (usize, usize) {
    let start = start.min(line_count);
    let end = end.clamp(start, line_count);
    let mut above_left = budget / 3 * 2;
    let mut ctx_start = start;
    while ctx_start > 0 {
        let cost = line_len(ctx_start - 1) + 1;
        if cost > above_left {
            break;
        }
        above_left -= cost;
        ctx_start -= 1;
    }
    let mut below_left = budget - budget / 3 * 2 + above_left;
    let mut ctx_end = end;
    while ctx_end < line_count {
        let cost = line_len(ctx_end) + 1;
        if cost > below_left {
            break;
        }
        below_left -= cost;
        ctx_end += 1;
    }
    (ctx_start, ctx_end)
}

fn is_fence(line: &[u8]) -> bool {
    trim(line).starts_with(b"```")
}

/// The code a model reply carries: the body of its first fenced block (an
/// unterminated fence runs to the end, so a partial streamed reply previews
/// correctly), or the whole reply when it has no fence. `\r` is dropped and
/// blank lines at either end are removed; the result has no trailing `\n`.
pub fn extract_code(reply: &[u8]) -> Vec<u8> {
    let clean: Vec<u8> = reply.iter().copied().filter(|&b| b != b'\r').collect();
    let lines: Vec<&[u8]> = clean.split(|&b| b == b'\n').collect();
    let body: &[&[u8]] = match lines.iter().position(|line| is_fence(line)) {
        Some(open) => {
            let rest = &lines[open + 1..];
            let close = rest
                .iter()
                .position(|line| is_fence(line))
                .unwrap_or(rest.len());
            &rest[..close]
        }
        None => &lines[..],
    };
    let blank = |line: &&[u8]| trim(line).is_empty();
    let first = body.iter().position(|l| !blank(l)).unwrap_or(body.len());
    let last = body
        .iter()
        .rposition(|l| !blank(l))
        .map_or(first, |i| i + 1);
    let mut out = Vec::new();
    for (i, line) in body[first..last].iter().enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(line);
    }
    out
}

/// Leading spaces/tabs of `line`.
pub fn leading_whitespace(line: &[u8]) -> &[u8] {
    let n = line
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(line.len());
    &line[..n]
}

/// Shift `code` under `indent` when the model wrote it flush-left (small
/// models answer at column 0 whatever the surrounding block's depth). Code
/// that already carries indentation on every non-blank line is returned
/// unchanged -- the model placed it deliberately.
pub fn reindent(code: &[u8], indent: &[u8]) -> Vec<u8> {
    let flush_left = code
        .split(|&b| b == b'\n')
        .any(|line| !line.is_empty() && leading_whitespace(line).is_empty());
    if indent.is_empty() || !flush_left {
        return code.to_vec();
    }
    let mut out = Vec::with_capacity(code.len() + indent.len() * 8);
    for (i, line) in code.split(|&b| b == b'\n').enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        if !trim(line).is_empty() {
            out.extend_from_slice(indent);
        }
        out.extend_from_slice(line);
    }
    out
}

/// One step of a line diff: indices into the old / new line slices.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum DiffOp {
    Keep(usize, usize),
    Del(usize),
    Add(usize),
}

/// LCS table cells allowed for one diff (u16 each = 1 MiB). Past it the
/// changed middle is shown as "all removed, then all added" -- still a
/// correct diff, just not a minimal one.
const DIFF_MAX_CELLS: usize = 512 * 1024;

/// Line diff of `old` against `new`: common head and tail are matched
/// directly, the middle by longest common subsequence.
pub fn diff_lines(old: &[&[u8]], new: &[&[u8]]) -> Vec<DiffOp> {
    let mut head = 0usize;
    while head < old.len() && head < new.len() && old[head] == new[head] {
        head += 1;
    }
    let mut tail = 0usize;
    while tail < old.len() - head
        && tail < new.len() - head
        && old[old.len() - 1 - tail] == new[new.len() - 1 - tail]
    {
        tail += 1;
    }
    let a = &old[head..old.len() - tail];
    let b = &new[head..new.len() - tail];

    let mut ops = Vec::with_capacity(old.len() + new.len());
    for i in 0..head {
        ops.push(DiffOp::Keep(i, i));
    }
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 || n.saturating_mul(m) > DIFF_MAX_CELLS || n.min(m) >= usize::from(u16::MAX)
    {
        ops.extend((0..n).map(|i| DiffOp::Del(head + i)));
        ops.extend((0..m).map(|j| DiffOp::Add(head + j)));
    } else {
        // lcs[i][j] = LCS length of a[i..] and b[j..].
        let width = m + 1;
        let mut lcs = alloc::vec![0u16; (n + 1) * width];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * width + j] = if a[i] == b[j] {
                    lcs[(i + 1) * width + j + 1] + 1
                } else {
                    lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < n && j < m {
            if a[i] == b[j] {
                ops.push(DiffOp::Keep(head + i, head + j));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * width + j] >= lcs[i * width + j + 1] {
                ops.push(DiffOp::Del(head + i));
                i += 1;
            } else {
                ops.push(DiffOp::Add(head + j));
                j += 1;
            }
        }
        ops.extend((i..n).map(|i| DiffOp::Del(head + i)));
        ops.extend((j..m).map(|j| DiffOp::Add(head + j)));
    }
    for k in 0..tail {
        ops.push(DiffOp::Keep(old.len() - tail + k, new.len() - tail + k));
    }
    ops
}

/// `(added, removed)` line counts of a diff.
pub fn diff_stat(ops: &[DiffOp]) -> (usize, usize) {
    let added = ops.iter().filter(|op| matches!(op, DiffOp::Add(_))).count();
    let removed = ops.iter().filter(|op| matches!(op, DiffOp::Del(_))).count();
    (added, removed)
}

/// One row of the review screen.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ReviewRow {
    /// Unchanged line (index into the old lines).
    Keep(usize),
    /// Removed line (index into the old lines).
    Del(usize),
    /// Added line (index into the new lines).
    Add(usize),
    /// This many unchanged lines folded away.
    Skip(usize),
}

/// Turn a diff into review rows, folding every unchanged run down to
/// `context` lines next to each change (a run is folded only when that hides
/// at least two lines -- a one-line fold would cost the row it saves).
pub fn review_rows(ops: &[DiffOp], context: usize) -> Vec<ReviewRow> {
    let mut rows = Vec::with_capacity(ops.len());
    let mut i = 0usize;
    while i < ops.len() {
        match ops[i] {
            DiffOp::Del(old) => {
                rows.push(ReviewRow::Del(old));
                i += 1;
            }
            DiffOp::Add(new) => {
                rows.push(ReviewRow::Add(new));
                i += 1;
            }
            DiffOp::Keep(..) => {
                let run_start = i;
                while i < ops.len() && matches!(ops[i], DiffOp::Keep(..)) {
                    i += 1;
                }
                let run = &ops[run_start..i];
                let lead = if run_start == 0 { 0 } else { context };
                let trail = if i == ops.len() { 0 } else { context };
                let keep = |op: &DiffOp| match *op {
                    DiffOp::Keep(old, _) => ReviewRow::Keep(old),
                    DiffOp::Del(old) => ReviewRow::Del(old),
                    DiffOp::Add(new) => ReviewRow::Add(new),
                };
                if run.len() < lead + trail + 2 {
                    rows.extend(run.iter().map(keep));
                } else {
                    rows.extend(run[..lead].iter().map(keep));
                    rows.push(ReviewRow::Skip(run.len() - lead - trail));
                    rows.extend(run[run.len() - trail..].iter().map(keep));
                }
            }
        }
    }
    rows
}

/// Word-wrap plain text to `cols` display cells for the `/explain` panel.
/// Breaks at spaces where it can and mid-word where it must; `\r` is
/// dropped, tabs become single spaces, and blank lines are kept.
pub fn wrap_text(text: &[u8], cols: usize) -> Vec<Vec<u8>> {
    let cols = cols.max(8);
    let mut rows = Vec::new();
    for raw in text.split(|&b| b == b'\n') {
        let line: Vec<u8> = raw
            .iter()
            .filter(|&&b| b != b'\r')
            .map(|&b| if b == b'\t' { b' ' } else { b })
            .collect();
        let mut pos = 0usize;
        loop {
            let mut end = pos;
            let mut width = 0usize;
            let mut last_space = None;
            while end < line.len() {
                let next = uw::next_char_boundary(&line, end);
                let w = uw::bytes_width(&line[end..next]);
                if width + w > cols {
                    break;
                }
                if line[end] == b' ' {
                    last_space = Some(end);
                }
                width += w;
                end = next;
            }
            if end >= line.len() {
                rows.push(line[pos..].to_vec());
                break;
            }
            match last_space {
                Some(space) if space > pos => {
                    rows.push(line[pos..space].to_vec());
                    pos = space + 1;
                }
                _ => {
                    // No break point: cut mid-word (always advance).
                    let cut = if end > pos {
                        end
                    } else {
                        uw::next_char_boundary(&line, pos)
                    };
                    rows.push(line[pos..cut].to_vec());
                    pos = cut;
                }
            }
        }
    }
    while rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    rows
}
