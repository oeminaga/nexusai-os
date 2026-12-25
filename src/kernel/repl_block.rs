//! Multiline-REPL continuation / auto-indent / history escaping (2026-10-22).
//!
//! Pure, host-testable port of the decision logic the `MicroPython` REPL uses
//! to decide whether the accumulated console input is a complete statement.
//! `needs_more_input` mirrors `mp_repl_continue_with_input` in
//! `third_party/micropython/py/repl.c` (lines ~56-155) byte for byte;
//! `auto_indent_for_next_line` replaces `MICROPY_REPL_AUTO_INDENT`
//! (`shared/readline/readline.c::readline_auto_indent`), which is compiled
//! OFF in `micropython_port/mpconfigport.h:33`, so the Rust console owns
//! indentation itself.
//!
//! DELIBERATE PURE-RUST PORT (repo rule): the kernel console accumulates
//! REPL lines joined with '\n' and asks this module on every Enter whether
//! to submit or keep reading.  An FFI call into the `MicroPython` VM per
//! keystroke/Enter is not acceptable (the VM may not even be booted), so
//! the semantics are re-implemented here as a `core`-only leaf and pinned
//! against upstream by `tests/kernel_unit_tests.rs::repl_block_tests`.
//!
//! Faithful-port notes / upstream subtleties preserved:
//!   * Byte-based scanning.  Input may be UTF-8, but every byte the
//!     decision logic cares about (brackets, quotes, backslash, newline)
//!     is ASCII, and UTF-8 continuation bytes can never alias them.
//!   * Quote state (`Q_*`) survives newlines exactly like upstream: the
//!     C scan runs over the whole NUL-terminated buffer with no per-line
//!     reset, and so does this one.
//!   * The compound-keyword probe anchors at byte 0 (no leading-whitespace
//!     skip) and requires a non-identifier byte after the keyword —
//!     `ifdef x:` does NOT open a block (`unichar_isident` = ASCII
//!     alnum or '_').
//!   * Backslash only escapes a following quote/backslash INSIDE a quote
//!     state; outside quotes it is inert for the scan (but a trailing
//!     `\` still forces continuation).
//!   * Only UNMATCHED-OPEN brackets continue the input (`n > 0`); stray
//!     closers (negative counts) do not.
//!   * Unlike the C original there is no NUL terminator to read past:
//!     the lookbehind/lookahead bytes use 0-padded bounds checks, which
//!     is exactly what C's `i[1]`/`i[2]` see at end-of-string.
//!   * Upstream reads C strings; a console buffer here can in principle
//!     contain a NUL byte.  We keep scanning past it (C would stop) —
//!     console input is line-oriented and NUL-free in practice, so this
//!     only affects malformed buffers and errs on the side of more data.

// Upstream quote states (repl.c Q_NONE..Q_3_DOUBLE).  Kept as plain
// constants; the toggle `in_quote = Q_X_SINGLE - in_quote` arithmetic in C
// only works because the pairs are (0, N) — written out as explicit
// branches here so the invariant is visible instead of numerological.
const Q_NONE: u8 = 0;
const Q_1_SINGLE: u8 = 1;
const Q_1_DOUBLE: u8 = 2;
const Q_3_SINGLE: u8 = 3;
const Q_3_DOUBLE: u8 = 4;

const COMPOUND_KEYWORDS: [&[u8]; 8] = [
    b"if", b"while", b"for", b"try", b"with", b"def", b"class", b"async",
];

/// Port of `unichar_isident` (py/unicode.c:141): ASCII alnum or '_'.
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Port of `str_startswith_word` (repl.c:46): `input` starts with `head`
/// followed by end-of-input or a non-identifier byte.
fn starts_with_word(input: &[u8], head: &[u8]) -> bool {
    if input.len() < head.len() || input[..head.len()] != *head {
        return false;
    }
    match input.get(head.len()) {
        None => true,
        Some(&next) => !is_ident_byte(next),
    }
}

/// What a new line makes of the open block: the block, `\n`, the line; the
/// length of it in `out`.  This whole text is what runs, so it is what is
/// judged (`cli.rs private_line`, 2026-12-24).
///
/// A whitespace-only continuation line IS the blank line that ends the block
/// (2026-10-22).  The console's auto-indent prefill fills the line buffer with
/// spaces, so the "blank" Enter arrives containing the prefill; appending it
/// verbatim would leave the candidate ending in spaces, and
/// [`needs_more_input`] (which terminates a compound block only on a trailing
/// `\n`) would keep the block open forever.  `CPython` and `MicroPython` both
/// treat a whitespace-only line as the terminating blank, so it is folded to
/// empty.  With NO pending block the line stays as it is (`MicroPython` no-op).
pub fn candidate(block: &[u8], line: &[u8], out: &mut [u8]) -> usize {
    let blank = line.iter().all(u8::is_ascii_whitespace);
    let parts: [&[u8]; 3] = match (block.is_empty(), blank) {
        (true, _) => [b"", b"", line],
        (false, true) => [block, b"\n", b""],
        (false, false) => [block, b"\n", line],
    };
    let mut len = 0;
    for (to, from) in out.iter_mut().zip(parts.into_iter().flatten()) {
        *to = *from;
        len += 1;
    }
    len
}

/// True when the accumulated REPL input is not yet a complete statement
/// and the console must keep reading lines.  Faithful port of
/// `mp_repl_continue_with_input` (py/repl.c:56-155).
pub fn needs_more_input(accumulated: &str) -> bool {
    let input = accumulated.as_bytes();

    // check for blank input
    if input.is_empty() {
        return false;
    }

    // check if input starts with a certain keyword
    let starts_with_compound_keyword = input[0] == b'@'
        || COMPOUND_KEYWORDS
            .iter()
            .any(|kw| starts_with_word(input, kw));

    // check for unmatched open bracket, quote or escape quote
    let mut n_paren: i32 = 0;
    let mut n_brack: i32 = 0;
    // `n_curly` is upstream's `n_brace` (renamed so it doesn't read as a
    // near-duplicate of `n_brack`).
    let mut n_curly: i32 = 0;
    let mut in_quote = Q_NONE;
    let mut i = 0usize;
    while i < input.len() {
        let c = input[i];
        // C reads i[1]/i[2] through the NUL terminator; pad with 0 at the
        // buffer end so the comparisons see exactly the same bytes.
        let next1 = input.get(i + 1).copied().unwrap_or(0);
        let next2 = input.get(i + 2).copied().unwrap_or(0);
        if c == b'\'' {
            if (in_quote == Q_NONE || in_quote == Q_3_SINGLE) && next1 == b'\'' && next2 == b'\'' {
                i += 2;
                in_quote = if in_quote == Q_NONE {
                    Q_3_SINGLE
                } else {
                    Q_NONE
                };
            } else if in_quote == Q_NONE || in_quote == Q_1_SINGLE {
                in_quote = if in_quote == Q_NONE {
                    Q_1_SINGLE
                } else {
                    Q_NONE
                };
            }
        } else if c == b'"' {
            if (in_quote == Q_NONE || in_quote == Q_3_DOUBLE) && next1 == b'"' && next2 == b'"' {
                i += 2;
                in_quote = if in_quote == Q_NONE {
                    Q_3_DOUBLE
                } else {
                    Q_NONE
                };
            } else if in_quote == Q_NONE || in_quote == Q_1_DOUBLE {
                in_quote = if in_quote == Q_NONE {
                    Q_1_DOUBLE
                } else {
                    Q_NONE
                };
            }
        } else if c == b'\\' && (next1 == b'\'' || next1 == b'"' || next1 == b'\\') {
            if in_quote != Q_NONE {
                i += 1;
            }
        } else if in_quote == Q_NONE {
            match c {
                b'(' => n_paren += 1,
                b')' => n_paren -= 1,
                b'[' => n_brack += 1,
                b']' => n_brack -= 1,
                b'{' => n_curly += 1,
                b'}' => n_curly -= 1,
                _ => {}
            }
        }
        i += 1;
    }

    let last = input[input.len() - 1];

    // continue if unmatched 3-quotes
    if in_quote == Q_3_SINGLE || in_quote == Q_3_DOUBLE {
        return true;
    }

    // continue if unmatched brackets, but only if not in a 1-quote
    if (n_paren > 0 || n_brack > 0 || n_curly > 0) && in_quote == Q_NONE {
        return true;
    }

    // continue if last character was backslash (for line continuation)
    if last == b'\\' {
        return true;
    }

    // continue if compound keyword and last line was not empty
    if starts_with_compound_keyword && last != b'\n' {
        return true;
    }

    // otherwise, don't continue
    false
}

/// Indentation (count of leading spaces) the console should emit for the
/// NEXT line of a multiline block.  Rust-side replacement for
/// `MICROPY_REPL_AUTO_INDENT` (compiled off, mpconfigport.h:33):
/// indent of the last line in `accumulated`, +4 when that line's trimmed
/// content ends with ':'.  Empty input -> 0.
///
/// Upstream subtleties kept/dropped on purpose:
///   * Tab handling mirrors upstream: `readline_auto_indent` only counts
///     leading SPACES (a tab is a non-space and stops the count), so a
///     tab-indented line contributes 0.  The console expands tabs itself.
///   * Upstream snaps the space count DOWN to a multiple of 4
///     (`(j - i) / 4` chunks of four).  Dropped: the console buffer here
///     is authoritative text, not a live edit line, so re-indenting a
///     6-space line to 4 would silently rewrite user indentation.
///   * Upstream's "don't auto-indent if the last two lines are all
///     spaces" suppression is also dropped for the same reason — it
///     guards interactive double-blank-line handling that the '\n'-
///     terminated block check in `needs_more_input` already covers.
pub fn auto_indent_for_next_line(accumulated: &str) -> usize {
    let Some(last_line) = accumulated.rsplit('\n').next() else {
        return 0;
    };
    let mut indent = last_line.bytes().take_while(|&b| b == b' ').count();
    if last_line.trim_end().ends_with(':') {
        indent += 4;
    }
    indent
}

/// Escape a multiline REPL block so it fits one line of the persisted
/// console-history file: `\` -> `\\` and newline -> `\n` (backslash-n).
/// All other bytes pass through verbatim.  Writes at most `out.len()`
/// bytes and NEVER splits an escape pair at the capacity boundary (a
/// dangling `\` would corrupt the unescape of the following line).
/// Returns the number of bytes written.
pub fn escape_history_entry(entry: &[u8], out: &mut [u8]) -> usize {
    let mut w = 0usize;
    for &b in entry {
        match b {
            b'\\' | b'\n' => {
                if out.len() - w < 2 {
                    break;
                }
                out[w] = b'\\';
                out[w + 1] = if b == b'\\' { b'\\' } else { b'n' };
                w += 2;
            }
            _ => {
                if w == out.len() {
                    break;
                }
                out[w] = b;
                w += 1;
            }
        }
    }
    w
}

/// Reverse of `escape_history_entry` for one history line: `\\` -> `\`,
/// `\n` -> newline.  Unknown or dangling escapes (trailing `\`, `\t`, …)
/// are emitted LITERALLY so a hand-edited or truncated history file
/// round-trips byte-for-byte instead of dropping characters.  Stops at
/// `out` capacity; returns the number of bytes written.
pub fn unescape_history_entry(line: &[u8], out: &mut [u8]) -> usize {
    let mut w = 0usize;
    let mut i = 0usize;
    while i < line.len() {
        let b = line[i];
        if b == b'\\' && i + 1 < line.len() {
            let esc = line[i + 1];
            if esc == b'\\' || esc == b'n' {
                if w == out.len() {
                    break;
                }
                out[w] = if esc == b'\\' { b'\\' } else { b'\n' };
                w += 1;
                i += 2;
                continue;
            }
            // Unknown escape: fall through and emit the backslash
            // literally; the following byte is handled next iteration.
        }
        if w == out.len() {
            break;
        }
        out[w] = b;
        w += 1;
        i += 1;
    }
    w
}
