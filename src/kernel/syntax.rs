//! Syntax highlighting for the console editor (`edit` / `nano`).
//!
//! Pure leaf (no kernel deps, host-tested in `tests/kernel_unit_tests.rs`).
//! Operator request 2026-11-03: "add color coding for Python and Rust".
//!
//! Model: the nano / vim approach -- a per-line lexer that assigns one
//! [`Class`] per BYTE and threads a small [`LineState`] from one line to the
//! next so constructs that span lines (Python triple-quoted strings, Rust
//! nested block comments and multi-line strings) colour correctly. It is a
//! highlighter, not a parser: unterminated or odd input never fails, it just
//! colours as far as it can. The CLI recomputes the state from line 0 each
//! frame; at the editor's 128 KiB cap that is a single linear pass.
//!
//! Colours are plain 16-colour SGR so they render on every serial terminal
//! (picocom, screen, minicom, the QEMU pipe) without 256-colour support.

use alloc::vec::Vec;

/// Languages the editor colours, chosen by file extension.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Lang {
    Python,
    Rust,
}

/// Token class of one byte. `Normal` is 0 so a zeroed buffer is uncoloured.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Class {
    Normal = 0,
    Keyword = 1,
    /// Builtins / constants (Python) and types (Rust primitives + CamelCase).
    Type = 2,
    String = 3,
    Number = 4,
    Comment = 5,
    /// Python decorators; Rust attributes, macros and lifetimes.
    Meta = 6,
    /// The name being defined after `def` / `class` / `fn` / `struct` / ...
    Definition = 7,
}

/// Lexer state carried from the end of one line to the start of the next.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum LineState {
    #[default]
    Normal,
    /// Inside a Python `'''` / `"""` string; the byte is the quote char.
    PyTriple(u8),
    /// Inside a Rust `/* */` comment at this nesting depth (>= 1).
    RustBlock(u16),
    /// Inside a Rust `"..."` / `b"..."` string.
    RustStr,
    /// Inside a Rust raw string closed by `"` + this many `#`.
    RustRaw(u8),
}

/// Pick the language from a path's extension (case-insensitive).
pub fn lang_for_path(path: &[u8]) -> Option<Lang> {
    let dot = path.iter().rposition(|&b| b == b'.')?;
    if path[dot..].contains(&b'/') {
        return None;
    }
    let ext = &path[dot + 1..];
    if ext.eq_ignore_ascii_case(b"py") {
        Some(Lang::Python)
    } else if ext.eq_ignore_ascii_case(b"rs") {
        Some(Lang::Rust)
    } else {
        None
    }
}

/// Short display name for the status bar / toggle message.
pub fn lang_name(lang: Lang) -> &'static str {
    match lang {
        Lang::Python => "Python",
        Lang::Rust => "Rust",
    }
}

/// SGR parameters (without `ESC [` / `m`) for a class; empty = default.
pub fn sgr(class: u8) -> &'static [u8] {
    match class {
        1 => b"36",   // keyword: cyan
        2 => b"35",   // builtin / type: magenta
        3 => b"32",   // string: green
        4 => b"33",   // number: yellow
        5 => b"90",   // comment: grey (bright black)
        6 => b"95",   // decorator / attribute / macro: bright magenta
        7 => b"1;34", // defined name: bold blue
        _ => b"",
    }
}

const PY_KEYWORDS: &[&[u8]] = &[
    b"and",
    b"as",
    b"assert",
    b"async",
    b"await",
    b"break",
    b"class",
    b"continue",
    b"def",
    b"del",
    b"elif",
    b"else",
    b"except",
    b"finally",
    b"for",
    b"from",
    b"global",
    b"if",
    b"import",
    b"in",
    b"is",
    b"lambda",
    b"nonlocal",
    b"not",
    b"or",
    b"pass",
    b"raise",
    b"return",
    b"try",
    b"while",
    b"with",
    b"yield",
    b"match",
    b"case",
];

const PY_BUILTINS: &[&[u8]] = &[
    b"True",
    b"False",
    b"None",
    b"self",
    b"cls",
    b"print",
    b"len",
    b"range",
    b"int",
    b"str",
    b"float",
    b"bool",
    b"bytes",
    b"bytearray",
    b"list",
    b"dict",
    b"set",
    b"tuple",
    b"object",
    b"type",
    b"isinstance",
    b"enumerate",
    b"zip",
    b"map",
    b"filter",
    b"open",
    b"min",
    b"max",
    b"sum",
    b"abs",
    b"sorted",
    b"reversed",
    b"iter",
    b"next",
    b"super",
    b"getattr",
    b"setattr",
    b"hasattr",
    b"repr",
    b"hex",
    b"ord",
    b"chr",
    b"input",
    b"any",
    b"all",
    b"Exception",
    b"ValueError",
    b"TypeError",
    b"KeyError",
    b"IndexError",
    b"OSError",
    b"RuntimeError",
    b"StopIteration",
    b"KeyboardInterrupt",
    b"NotImplementedError",
    b"AttributeError",
];

const RUST_KEYWORDS: &[&[u8]] = &[
    b"as",
    b"async",
    b"await",
    b"break",
    b"const",
    b"continue",
    b"crate",
    b"dyn",
    b"else",
    b"enum",
    b"extern",
    b"fn",
    b"for",
    b"if",
    b"impl",
    b"in",
    b"let",
    b"loop",
    b"match",
    b"mod",
    b"move",
    b"mut",
    b"pub",
    b"ref",
    b"return",
    b"self",
    b"static",
    b"struct",
    b"super",
    b"trait",
    b"type",
    b"unsafe",
    b"use",
    b"where",
    b"while",
    b"true",
    b"false",
];

const RUST_TYPES: &[&[u8]] = &[
    b"u8", b"u16", b"u32", b"u64", b"u128", b"usize", b"i8", b"i16", b"i32", b"i64", b"i128",
    b"isize", b"f32", b"f64", b"bool", b"char", b"str",
];

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn ident_end(line: &[u8], mut i: usize) -> usize {
    while i < line.len() && is_ident(line[i]) {
        i += 1;
    }
    i
}

/// A numeric literal starting at `i` (a digit): digits, `_`, letters for
/// radix prefixes / suffixes / exponents, a `.` followed by a digit, and an
/// exponent sign. Good enough for both languages.
fn number_end(line: &[u8], mut i: usize) -> usize {
    let start = i;
    while i < line.len() {
        let b = line[i];
        if b.is_ascii_alphanumeric() || b == b'_' {
            if (b == b'e' || b == b'E')
                && i + 1 < line.len()
                && (line[i + 1] == b'+' || line[i + 1] == b'-')
                && !line[start..i].iter().any(|c| *c == b'x' || *c == b'X')
            {
                i += 2;
                continue;
            }
            i += 1;
        } else if b == b'.' && i + 1 < line.len() && line[i + 1].is_ascii_digit() {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn fill(classes: &mut [u8], from: usize, to: usize, class: Class) {
    for c in &mut classes[from..to] {
        *c = class as u8;
    }
}

/// Classify every byte of `line` given the state at its start; returns the
/// state at its end. `classes` is resized to `line.len()`.
pub fn highlight_line(
    lang: Lang,
    line: &[u8],
    state: LineState,
    classes: &mut Vec<u8>,
) -> LineState {
    classes.clear();
    classes.resize(line.len(), Class::Normal as u8);
    match lang {
        Lang::Python => python_line(line, state, classes),
        Lang::Rust => rust_line(line, state, classes),
    }
}

/// End of a Python triple-quoted string body starting at `i`; `None` when it
/// runs past the line. Returns the index just past the closing quotes.
fn py_triple_end(line: &[u8], mut i: usize, q: u8) -> Option<usize> {
    while i < line.len() {
        if line[i] == b'\\' {
            i += 2;
            continue;
        }
        if line[i] == q && i + 2 < line.len() && line[i + 1] == q && line[i + 2] == q {
            return Some(i + 3);
        }
        i += 1;
    }
    None
}

fn python_line(line: &[u8], state: LineState, classes: &mut [u8]) -> LineState {
    let n = line.len();
    let mut i = 0usize;
    if let LineState::PyTriple(q) = state {
        let Some(end) = py_triple_end(line, 0, q) else {
            fill(classes, 0, n, Class::String);
            return state;
        };
        fill(classes, 0, end, Class::String);
        i = end;
    }
    let mut define_next = false;
    let first_non_ws = line.iter().position(|b| *b != b' ' && *b != b'\t');
    while i < n {
        let b = line[i];
        if b == b'#' {
            fill(classes, i, n, Class::Comment);
            return LineState::Normal;
        }
        if b == b'@' && Some(i) == first_non_ws {
            let mut end = i + 1;
            while end < n && (is_ident(line[end]) || line[end] == b'.') {
                end += 1;
            }
            fill(classes, i, end, Class::Meta);
            i = end;
            continue;
        }
        // String, with an optional r/b/f/u prefix of up to two letters.
        // Identifiers are consumed whole below, so `i` is always at a token
        // start here and `rb"x"` cannot be the tail of a longer name.
        let mut q_at = i;
        while q_at < n && q_at - i < 2 && b"rRbBfFuU".contains(&line[q_at]) {
            q_at += 1;
        }
        if q_at < n && (line[q_at] == b'"' || line[q_at] == b'\'') {
            let q = line[q_at];
            if q_at + 2 < n && line[q_at + 1] == q && line[q_at + 2] == q {
                let Some(end) = py_triple_end(line, q_at + 3, q) else {
                    fill(classes, i, n, Class::String);
                    return LineState::PyTriple(q);
                };
                fill(classes, i, end, Class::String);
                i = end;
                continue;
            }
            let mut end = q_at + 1;
            while end < n && line[end] != q {
                end += if line[end] == b'\\' { 2 } else { 1 };
            }
            let end = (end + 1).min(n);
            fill(classes, i, end, Class::String);
            i = end;
            continue;
        }
        if b.is_ascii_digit() {
            let end = number_end(line, i);
            fill(classes, i, end, Class::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let end = ident_end(line, i);
            let word = &line[i..end];
            if define_next {
                fill(classes, i, end, Class::Definition);
                define_next = false;
            } else if PY_KEYWORDS.contains(&word) {
                fill(classes, i, end, Class::Keyword);
                define_next = word == b"def" || word == b"class";
            } else if PY_BUILTINS.contains(&word) {
                fill(classes, i, end, Class::Type);
            }
            i = end;
            continue;
        }
        if b != b' ' && b != b'\t' {
            define_next = false;
        }
        i += 1;
    }
    LineState::Normal
}

/// Scan a Rust nested block comment body from `i` at `depth`; returns
/// (index past the close, 0) when it closes on this line, or (n, depth) when
/// it is still open at end of line.
fn rust_block_end(line: &[u8], mut i: usize, mut depth: u16) -> (usize, u16) {
    let n = line.len();
    while i < n {
        if line[i] == b'/' && i + 1 < n && line[i + 1] == b'*' {
            depth = depth.saturating_add(1);
            i += 2;
        } else if line[i] == b'*' && i + 1 < n && line[i + 1] == b'/' {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return (i, 0);
            }
        } else {
            i += 1;
        }
    }
    (n, depth)
}

/// Rust `"..."` body from `i`: index past the closing quote, or None.
fn rust_str_end(line: &[u8], mut i: usize) -> Option<usize> {
    while i < line.len() {
        match line[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// Rust raw string body from `i` closed by `"` + `hashes` `#`s.
fn rust_raw_end(line: &[u8], mut i: usize, hashes: u8) -> Option<usize> {
    let h = usize::from(hashes);
    while i < line.len() {
        if line[i] == b'"' && i + h < line.len() && line[i + 1..=i + h].iter().all(|b| *b == b'#') {
            return Some(i + 1 + h);
        }
        i += 1;
    }
    None
}

/// Length of the UTF-8 sequence led by `b` (1 for ASCII / invalid bytes).
fn utf8_len(b: u8) -> usize {
    match b {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

/// Classify the continuation of a construct left open by the previous line.
/// Returns `Err(state)` when it stays open past this line too, else the
/// index where normal lexing resumes.
fn rust_resume(line: &[u8], state: LineState, classes: &mut [u8]) -> Result<usize, LineState> {
    let n = line.len();
    let (end, class) = match state {
        LineState::Normal | LineState::PyTriple(_) => return Ok(0),
        LineState::RustBlock(depth) => {
            let (end, depth) = rust_block_end(line, 0, depth);
            fill(classes, 0, end, Class::Comment);
            return if depth > 0 {
                Err(LineState::RustBlock(depth))
            } else {
                Ok(end)
            };
        }
        LineState::RustStr => (rust_str_end(line, 0), Class::String),
        LineState::RustRaw(h) => (rust_raw_end(line, 0, h), Class::String),
    };
    let Some(end) = end else {
        fill(classes, 0, n, class);
        return Err(state);
    };
    fill(classes, 0, end, class);
    Ok(end)
}

#[allow(clippy::too_many_lines)]
fn rust_line(line: &[u8], state: LineState, classes: &mut [u8]) -> LineState {
    let n = line.len();
    let mut i = match rust_resume(line, state, classes) {
        Ok(i) => i,
        Err(still_open) => return still_open,
    };
    let mut define_next = false;
    while i < n {
        let b = line[i];
        let next = if i + 1 < n { line[i + 1] } else { 0 };
        if b == b'/' && next == b'/' {
            fill(classes, i, n, Class::Comment);
            return LineState::Normal;
        }
        if b == b'/' && next == b'*' {
            let (end, depth) = rust_block_end(line, i + 2, 1);
            fill(classes, i, end, Class::Comment);
            if depth > 0 {
                return LineState::RustBlock(depth);
            }
            i = end;
            continue;
        }
        // Attributes: #[...] / #![...] to the matching bracket on this line.
        if b == b'#' && (next == b'[' || (next == b'!' && i + 2 < n && line[i + 2] == b'[')) {
            let mut end = i + 1;
            let mut depth = 0i32;
            while end < n {
                match line[end] {
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            end += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                end += 1;
            }
            fill(classes, i, end, Class::Meta);
            i = end;
            continue;
        }
        // Strings: "..", b"..", r"..", r#".."#, br#".."#.
        let ident_before = i > 0 && is_ident(line[i - 1]);
        if !ident_before && (b == b'r' || (b == b'b' && next == b'r')) {
            let mut j = if b == b'b' { i + 2 } else { i + 1 };
            let mut hashes = 0u8;
            while j < n && line[j] == b'#' && hashes < u8::MAX {
                hashes += 1;
                j += 1;
            }
            if j < n && line[j] == b'"' {
                let Some(end) = rust_raw_end(line, j + 1, hashes) else {
                    fill(classes, i, n, Class::String);
                    return LineState::RustRaw(hashes);
                };
                fill(classes, i, end, Class::String);
                i = end;
                continue;
            }
        }
        if b == b'"' || (b == b'b' && next == b'"' && !ident_before) {
            let body = if b == b'"' { i + 1 } else { i + 2 };
            let Some(end) = rust_str_end(line, body) else {
                fill(classes, i, n, Class::String);
                return LineState::RustStr;
            };
            fill(classes, i, end, Class::String);
            i = end;
            continue;
        }
        // Char literal ('a', '\n', b'x', 'é') vs lifetime ('a, 'static).
        if b == b'\'' || (b == b'b' && next == b'\'' && !ident_before) {
            let q = if b == b'b' { i + 1 } else { i };
            if q + 1 < n {
                let close = if line[q + 1] == b'\\' {
                    line[q + 2..]
                        .iter()
                        .position(|c| *c == b'\'')
                        .map(|p| q + 2 + p)
                } else {
                    let after = q + 1 + utf8_len(line[q + 1]);
                    (after < n && line[after] == b'\'').then_some(after)
                };
                if let Some(close) = close {
                    fill(classes, i, close + 1, Class::String);
                    i = close + 1;
                    continue;
                }
                if b == b'\'' && is_ident_start(line[q + 1]) {
                    let end = ident_end(line, q + 1);
                    fill(classes, i, end, Class::Meta);
                    i = end;
                    continue;
                }
            }
        }
        if b.is_ascii_digit() && !ident_before {
            let end = number_end(line, i);
            fill(classes, i, end, Class::Number);
            i = end;
            continue;
        }
        if is_ident_start(b) {
            let end = ident_end(line, i);
            let word = &line[i..end];
            if define_next {
                fill(classes, i, end, Class::Definition);
                define_next = false;
            } else if end < n && line[end] == b'!' && !(end + 1 < n && line[end + 1] == b'=') {
                fill(classes, i, end + 1, Class::Meta);
                i = end + 1;
                continue;
            } else if RUST_KEYWORDS.contains(&word) {
                fill(classes, i, end, Class::Keyword);
                define_next = matches!(
                    word,
                    b"fn" | b"struct" | b"enum" | b"trait" | b"type" | b"mod" | b"union"
                );
            } else if RUST_TYPES.contains(&word) || word[0].is_ascii_uppercase() {
                fill(classes, i, end, Class::Type);
            }
            i = end;
            continue;
        }
        if b != b' ' && b != b'\t' {
            define_next = false;
        }
        i += 1;
    }
    LineState::Normal
}
