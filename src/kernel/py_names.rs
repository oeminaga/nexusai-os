//! Static name resolution for generated `MicroPython` scripts.
//!
//! Split out of `cli.rs` so the host test suite can exercise the real code
//! via `#[path]` rather than a hand-kept replica: this logic gates script
//! synthesis, and a replica that drifts from the kernel silently stops
//! testing it.  Depends only on `alloc`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Python keywords — never a variable reference.
#[rustfmt::skip]
const PY_KEYWORDS: &[&[u8]] = &[
    b"False", b"None", b"True", b"and", b"as", b"assert", b"async", b"await", b"break", b"class",
    b"continue", b"def", b"del", b"elif", b"else", b"except", b"finally", b"for", b"from",
    b"global", b"if", b"import", b"in", b"is", b"lambda", b"nonlocal", b"not", b"or", b"pass",
    b"raise", b"return", b"try", b"while", b"with", b"yield", b"match", b"case",
];

/// Names `MicroPython` supplies without a definition.  Deliberately GENEROUS
/// (it lists more than the port actually exposes): a name wrongly present here
/// costs one missed detection, whereas a name wrongly absent rejects a script
/// that would have run — and this table gates synthesis, so false positives
/// are the expensive direction.
#[rustfmt::skip]
const PY_BUILTIN_NAMES: &[&[u8]] = &[
    b"abs", b"all", b"any", b"bin", b"bool", b"bytearray", b"bytes", b"callable", b"chr",
    b"classmethod", b"compile", b"complex", b"delattr", b"dict", b"dir", b"divmod", b"enumerate",
    b"eval", b"exec", b"filter", b"float", b"frozenset", b"getattr", b"globals", b"hasattr",
    b"hash", b"help", b"hex", b"id", b"input", b"int", b"isinstance", b"issubclass", b"iter",
    b"len", b"list", b"locals", b"map", b"max", b"memoryview", b"min", b"next", b"object", b"oct",
    b"open", b"ord", b"pow", b"print", b"property", b"range", b"repr", b"reversed", b"round",
    b"set", b"setattr", b"slice", b"sorted", b"staticmethod", b"str", b"sum", b"super", b"tuple",
    b"type", b"vars", b"zip", b"NotImplemented", b"Ellipsis", b"const", b"micropython",
    b"__name__", b"__file__", b"__debug__", b"self", b"cls",
    // Exceptions
    b"BaseException", b"Exception", b"ArithmeticError", b"AssertionError", b"AttributeError",
    b"BlockingIOError", b"BrokenPipeError", b"BufferError", b"ChildProcessError",
    b"ConnectionError", b"EOFError", b"FileNotFoundError", b"FloatingPointError",
    b"GeneratorExit", b"ImportError", b"IndentationError", b"IndexError", b"InterruptedError",
    b"IsADirectoryError", b"KeyError", b"KeyboardInterrupt", b"LookupError", b"MemoryError",
    b"NameError", b"NotADirectoryError", b"NotImplementedError", b"OSError", b"OverflowError",
    b"PermissionError", b"ProcessLookupError", b"RecursionError", b"RuntimeError",
    b"StopAsyncIteration", b"StopIteration", b"SyntaxError", b"SystemExit", b"TimeoutError",
    b"TypeError", b"UnicodeDecodeError", b"UnicodeEncodeError", b"UnicodeError", b"ValueError",
    b"ZeroDivisionError",
];

pub(crate) fn py_is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn py_name_in(list: &[&[u8]], name: &[u8]) -> bool {
    list.contains(&name)
}

/// Replace every comment and string-literal body with spaces, preserving both
/// length and newlines so byte offsets and line structure still line up.
///
/// Without this a name mentioned inside a string (`'buf'`) would read as a
/// reference, and `#`-commented-out code would bind names that do not exist.
pub fn py_blank_strings_and_comments(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0usize;
    while i < body.len() {
        let c = body[i];
        if c == b'#' {
            while i < body.len() && body[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        if c != b'"' && c != b'\'' {
            out.push(c);
            i += 1;
            continue;
        }
        let quote = c;
        let triple = i + 2 < body.len() && body[i + 1] == quote && body[i + 2] == quote;
        let qlen = if triple { 3 } else { 1 };
        // Pad with one space per quote byte so offsets still line up.
        out.resize(out.len() + qlen, b' ');
        i += qlen;
        loop {
            if i >= body.len() {
                break;
            }
            if body[i] == b'\\' {
                out.push(b' ');
                i += 1;
                if i < body.len() {
                    out.push(if body[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
                continue;
            }
            if body[i] == quote {
                if !triple {
                    out.push(b' ');
                    i += 1;
                    break;
                }
                if i + 2 < body.len() && body[i + 1] == quote && body[i + 2] == quote {
                    out.push(b' ');
                    out.push(b' ');
                    out.push(b' ');
                    i += 3;
                    break;
                }
            }
            // An unterminated single-quoted string ends at the newline; the
            // syntax check reports that separately.
            if !triple && body[i] == b'\n' {
                break;
            }
            out.push(if body[i] == b'\n' { b'\n' } else { b' ' });
            i += 1;
        }
    }
    out
}

/// Record every name `line` binds, appending into `bound`.
///
/// Liberal by construction: when a construct is ambiguous this binds the name
/// rather than leaving it out, because an over-binding misses a defect while an
/// under-binding rejects a working script.
// One pass per construct, kept in a single function so the binding rules stay
// readable as one list; splitting it would scatter the rules across helpers
// that only ever run together.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn py_collect_bindings<'a>(line: &'a [u8], bound: &mut Vec<&'a [u8]>) {
    let mut idents: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < line.len() {
        if !py_is_ident_byte(line[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < line.len() && py_is_ident_byte(line[i]) {
            i += 1;
        }
        // The WHOLE run must be consumed before deciding it is a number:
        // skipping just the leading digit of `0xFF0F1420` leaves `xFF0F1420`,
        // which then reads as an undefined variable and rejects every script
        // that writes a hex colour.
        if !line[start].is_ascii_digit() {
            idents.push((start, i));
        }
    }
    if idents.is_empty() {
        return;
    }

    let prev_non_space = |mut p: usize| -> Option<u8> {
        while p > 0 {
            p -= 1;
            if line[p] != b' ' && line[p] != b'\t' {
                return Some(line[p]);
            }
        }
        None
    };
    let next_non_space = |mut p: usize| -> Option<u8> {
        while p < line.len() {
            if line[p] != b' ' && line[p] != b'\t' {
                return Some(line[p]);
            }
            p += 1;
        }
        None
    };

    let word = |k: usize| -> &[u8] { &line[idents[k].0..idents[k].1] };

    // `def f(a, b)` / `class C` / `import x` / `from m import a as b` /
    // `global x` / `lambda a:` / `for x in ...` / `... as name`.
    for k in 0..idents.len() {
        let w = word(k);
        if w == b"def" || w == b"class" {
            // The defined name, plus (for def) every identifier in the
            // parameter list — over-binds default-value names, which is safe.
            for j in (k + 1)..idents.len() {
                bound.push(word(j));
            }
            return;
        }
        if w == b"import" || w == b"global" || w == b"nonlocal" || w == b"as" {
            for j in (k + 1)..idents.len() {
                let n = word(j);
                if n != b"as" && n != b"import" {
                    bound.push(n);
                }
            }
        }
        if w == b"lambda" {
            for j in (k + 1)..idents.len() {
                bound.push(word(j));
            }
        }
        if w == b"for" {
            // Everything between `for` and the matching `in` is a target.
            for j in (k + 1)..idents.len() {
                if word(j) == b"in" {
                    break;
                }
                bound.push(word(j));
            }
        }
    }

    // Assignment: the first `=` at bracket depth 0 that is not `==`/`!=`/
    // `<=`/`>=`/`:=` and not an augmented assignment.
    //
    // Augmented assignment (`buf += c`) binds NOTHING here on purpose: `+=`
    // reads the target before writing it, so it *requires* a prior definition.
    // That single distinction is what catches the real failure — the model
    // emits `msg += ' '` having never written `msg = ''`.
    let mut depth = 0i32;
    let mut eq: Option<usize> = None;
    let mut p = 0usize;
    while p < line.len() {
        match line[p] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'=' if depth == 0 => {
                let next_is_eq = p + 1 < line.len() && line[p + 1] == b'=';
                let prev = prev_non_space(p);
                let augmented = matches!(
                    prev,
                    Some(
                        b'+' | b'-'
                            | b'*'
                            | b'/'
                            | b'%'
                            | b'&'
                            | b'|'
                            | b'^'
                            | b'<'
                            | b'>'
                            | b'!'
                            | b'='
                            | b':'
                            | b'@'
                            | b'~'
                    )
                );
                if !next_is_eq && !augmented {
                    eq = Some(p);
                }
                break;
            }
            _ => {}
        }
        p += 1;
    }
    let Some(eq) = eq else { return };

    // Bind every identifier left of `=` that is a plain name: not an attribute
    // (`a.b = 1` rebinds nothing) and not a call/subscript target
    // (`a[0] = 1` uses `a`).
    for &(start, end) in &idents {
        if start >= eq {
            break;
        }
        let name = &line[start..end];
        if py_name_in(PY_KEYWORDS, name) {
            continue;
        }
        if prev_non_space(start) == Some(b'.') {
            continue;
        }
        if let Some(b'.' | b'[' | b'(') = next_non_space(end) {
            continue;
        }
        bound.push(name);
    }
}

/// Every function the `_gui` module exposes, sorted.
///
/// Mirrors the `gui_module_globals_table` in `micropython_port/nexusai_mp.c`.
/// A host test parses that table and asserts this list matches it exactly, so
/// the two cannot drift: a binding added in C without updating this list would
/// make the gate reject scripts that would have run.
#[rustfmt::skip]
const GUI_FUNCTIONS: &[&[u8]] = &[
    b"active_window", b"add_icon", b"add_window", b"advance_frame", b"anim_offsets",
    b"anim_start", b"anim_tick", b"apply_custom_theme", b"barcode_matrix", b"scan_barcode", b"ui_set_frame", b"begin_frame", b"clear",
    b"close_window", b"content_padding", b"cursor_overlay_clear", b"cursor_overlay_move",
    b"cursor_overlay_reset", b"cycle_theme", b"deactivate_custom_theme", b"display_refresh_hz",
    b"do_not_interrupt",
    b"drag_delta", b"draw_barcode", b"draw_live", b"live_run", b"keys_at_open", b"draw_button", b"draw_button2", b"draw_check", b"draw_hline",
    b"draw_log_card", b"draw_metric_card", b"draw_progress", b"draw_raised", b"draw_rgb",
    b"draw_rows_card", b"draw_shadow", b"draw_sunken", b"draw_text", b"draw_text_font", b"draw_vline",
    b"end_frame", b"fill_gradient_v", b"fill_rect", b"fill_rounded_rect", b"focus_window", b"fonts",
    b"frame_rect", b"get_screen_size", b"get_theme_color", b"get_window_geom", b"grid_layout",
    b"hittest_add", b"hittest_begin", b"hittest_query", b"hwbar", b"hwbar_off", b"hwbar_paint",
    b"hwbar_setup", b"icon_count", b"idle_wait", b"init_custom_theme", b"is_holding",
    b"is_input_responsive", b"is_key_down", b"key_char", b"mark_dirty", b"mark_live_video",
    b"message_box",
    b"monotonic_ms", b"monotonic_us", b"mouse", b"mouse_state_word", b"move_window",
    b"persistence_state", b"pop_key",
    b"record_user_action", b"remove_icon", b"resize_window", b"responsive_height",
    b"responsive_width", b"scene_cache_valid", b"scene_restore_rect", b"scene_snapshot",
    b"scene_update_rect", b"screen_count", b"screen_h", b"screen_info", b"screen_w", b"screenshot",
    b"scroll_offset", b"scroll_push", b"scroll_set_max", b"scroll_tick",
    b"set_background_active", b"set_custom_theme_color", b"set_display", b"set_theme", b"set_window_title",
    b"text_width", b"text_width_font", b"theme_count", b"theme_set", b"touch_down", b"touch_move", b"touch_up",
    b"ui_close", b"ui_dirty", b"ui_draw_barcode", b"ui_focus", b"ui_get", b"ui_load", b"ui_node", b"ui_poll", b"ui_set",
    b"widget_cache_blit", b"widget_cache_capture", b"widget_cache_clear", b"widget_cache_hover",
    b"widget_cache_update_rect", b"window_count"
];

/// The drawing primitives that actually exist, quoted back when a script
/// invents one.  The local model reaches for shapes this toolkit does not
/// have -- `draw_ellipse`, `ellipse_text` (2026-09-14) -- so naming the real
/// options is what makes the repair actionable.
const GUI_DRAW_HINT: &str =
    "fill_rect, draw_text, clear, draw_hline, draw_vline, fill_rounded_rect, fill_gradient_v, draw_raised, draw_sunken, draw_button, draw_progress, draw_check";

/// Report the first `_gui.<name>(` call whose name does not exist.
///
/// The host harness has predicted these as `AttributeError` since the
/// synthesis evaluator was written, but the kernel only ever method-checked
/// `_firewall`.  So a script calling `_gui.draw_ellipse(...)` passed review,
/// was written, launched, and died at runtime -- and `MicroPython`'s terse
/// reporting gives the repair loop no line number to work from.
///
/// Matches only `_gui.<ident>(`: a bare attribute read is left alone, since
/// nothing in the surface is a value rather than a function.
pub fn first_unknown_gui_call(body: &[u8]) -> Option<String> {
    let stripped = py_blank_strings_and_comments(body);
    let prefix = b"_gui.";
    let mut i = 0usize;
    while i + prefix.len() < stripped.len() {
        if &stripped[i..i + prefix.len()] != prefix {
            i += 1;
            continue;
        }
        let start = i + prefix.len();
        let mut end = start;
        while end < stripped.len() && py_is_ident_byte(stripped[end]) {
            end += 1;
        }
        // Only calls: `_gui.foo(`.  Skip whitespace so `_gui.foo ()` counts.
        let mut j = end;
        while j < stripped.len() && (stripped[j] == b' ' || stripped[j] == b'\t') {
            j += 1;
        }
        if end > start && j < stripped.len() && stripped[j] == b'(' {
            let name = &stripped[start..end];
            if !py_name_in(GUI_FUNCTIONS, name) {
                let text = core::str::from_utf8(name).unwrap_or("?");
                return Some(format!(
                    "`_gui.{text}` does not exist — there is no such function in the `_gui` module. Available drawing calls: {GUI_DRAW_HINT}. Screen size is `_gui.screen_w()`/`_gui.screen_h()`; text is `_gui.draw_text(x, y, text, fg, bg, scale)`"
                ));
            }
        }
        i = end.max(i + 1);
    }
    None
}

/// File extensions that make a whole string literal "a file name".
#[rustfmt::skip]
const SAVE_FILE_EXTS: &[&[u8]] = &[
    b"txt", b"csv", b"tsv", b"json", b"log", b"dat", b"md", b"out", b"bin", b"ini", b"cfg",
    b"yaml", b"yml", b"html", b"xml", b"png", b"wav",
];

fn save_name_ok(name: &[u8]) -> bool {
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    dot > 0
        && name[0] != b'.'
        && name
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && SAVE_FILE_EXTS
            .iter()
            .any(|e| name[dot + 1..].eq_ignore_ascii_case(e))
}

/// Does the code before a literal's opening quote end in `<callee>(`?
fn literal_is_first_arg_of(blank: &[u8], quote_at: usize, callee: &[u8]) -> bool {
    let mut i = quote_at;
    while i > 0 && blank[i - 1] == b' ' {
        i -= 1;
    }
    if i == 0 || blank[i - 1] != b'(' {
        return false;
    }
    i -= 1;
    while i > 0 && blank[i - 1] == b' ' {
        i -= 1;
    }
    if i < callee.len() || &blank[i - callee.len()..i] != callee {
        return false;
    }
    let start = i - callee.len();
    start == 0 || !(blank[start - 1].is_ascii_alphanumeric() || blank[start - 1] == b'_')
}

/// Is the argument after an `open("path"` literal a write mode (`'w'`, `'a'`,
/// `'x'`, `'r+'`, also as `mode=`)?
fn open_mode_writes(body: &[u8], after_quote: usize) -> bool {
    let mut i = after_quote;
    let skip = |i: &mut usize| {
        while *i < body.len() && body[*i] == b' ' {
            *i += 1;
        }
    };
    skip(&mut i);
    if i >= body.len() || body[i] != b',' {
        return false;
    }
    i += 1;
    skip(&mut i);
    if body[i..].starts_with(b"mode") {
        i += 4;
        skip(&mut i);
        if i >= body.len() || body[i] != b'=' {
            return false;
        }
        i += 1;
        skip(&mut i);
    }
    if i >= body.len() || (body[i] != b'"' && body[i] != b'\'') {
        return false;
    }
    let q = body[i];
    body[i + 1..]
        .iter()
        .take_while(|&&b| b != q && b != b'\n')
        .any(|b| matches!(b, b'w' | b'a' | b'x' | b'+'))
}

/// Generated scripts save under `/var/` only (owner decision 2026-12-06).
/// The synthesis prompt already says so, and the local model still writes
/// `open("results.txt", 'a')`: the Python working directory is `/`, which the
/// operator FS ACL keeps read-only, so the script dies with a bare
/// `OSError: 13` (board 2026-12-06, `/var/tdtty.py`).  This is the
/// deterministic repair, applied to model-written scripts only:
///
/// * a string literal that is WHOLLY a bare file name (`"results.txt"`,
///   `"./out.csv"`; known extension, no directory) becomes `"/var/<name>"` —
///   wherever it stands, so a default argument or a variable later handed to
///   `open()` is covered, and a read of the same name follows the write;
/// * the path literal of a write call (`write_text(...)`, `append_text(...)`,
///   `open(..., 'w'|'a'|'x'|'+')`) that names any other directory becomes
///   `"/var/<basename>"`.
///
/// A `/var/` path with a `..` component (`/var/../etc/x.txt`) is not under
/// `/var/` and is moved like any other directory.
///
/// Triple-quoted strings (NXUI documents, docstrings), comments, bytes
/// literals and text that merely mentions a file name are never touched.
/// Returns `None` when nothing changes.  The FS ACL stays the enforcement;
/// this only keeps a correct script from failing on its path.
pub fn save_paths_to_var(body: &[u8]) -> Option<Vec<u8>> {
    let blank = py_blank_strings_and_comments(body);
    let mut out = Vec::with_capacity(body.len() + 16);
    let mut changed = false;
    let mut i = 0usize;
    while i < body.len() {
        let c = body[i];
        // Strings are skipped whole below, so a `#` seen here opens a comment.
        if c == b'#' {
            while i < body.len() && body[i] != b'\n' {
                out.push(body[i]);
                i += 1;
            }
            continue;
        }
        if c != b'"' && c != b'\'' {
            out.push(c);
            i += 1;
            continue;
        }
        let triple = i + 2 < body.len() && body[i + 1] == c && body[i + 2] == c;
        if triple {
            // Copy the whole triple-quoted string verbatim.
            let mut j = i + 3;
            while j < body.len() {
                if body[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if j + 2 < body.len() && body[j] == c && body[j + 1] == c && body[j + 2] == c {
                    j += 3;
                    break;
                }
                j += 1;
            }
            let j = j.min(body.len());
            out.extend_from_slice(&body[i..j]);
            i = j;
            continue;
        }
        let mut j = i + 1;
        while j < body.len() && body[j] != c && body[j] != b'\n' {
            j += if body[j] == b'\\' { 2 } else { 1 };
        }
        if j >= body.len() || body[j] != c {
            // Unterminated: leave the rest of the line to the syntax check.
            let j = j.min(body.len());
            out.extend_from_slice(&body[i..j]);
            i = j;
            continue;
        }
        let content = &body[i + 1..j];
        let bytes_literal = i > 0 && matches!(body[i - 1], b'b' | b'B');
        let mut new_name: Option<&[u8]> = None;
        if !bytes_literal {
            let bare = content.strip_prefix(b"./").unwrap_or(content);
            if !bare.contains(&b'/') && save_name_ok(bare) {
                new_name = Some(bare);
            } else if content.contains(&b'/')
                && !(content.starts_with(b"/var/")
                    && !content.split(|&b| b == b'/').any(|seg| seg == b".."))
            {
                let base = content.rsplit(|&b| b == b'/').next().unwrap_or(b"");
                let write_call = literal_is_first_arg_of(&blank, i, b"write_text")
                    || literal_is_first_arg_of(&blank, i, b"append_text")
                    || (literal_is_first_arg_of(&blank, i, b"open")
                        && open_mode_writes(body, j + 1));
                if write_call && save_name_ok(base) {
                    new_name = Some(base);
                }
            }
        }
        out.push(c);
        if let Some(name) = new_name {
            out.extend_from_slice(b"/var/");
            out.extend_from_slice(name);
            changed = true;
        } else {
            out.extend_from_slice(content);
        }
        out.push(c);
        i = j + 1;
    }
    changed.then_some(out)
}

/// Rewrite a script that spells the native module `gui` into the canonical
/// `_gui` form, or `None` when there is nothing to rewrite.
///
/// The Python package `gui` (gui.py) is the widget toolkit; `_gui` is the
/// native module underneath it.  The local model reaches for `import gui`
/// and `gui.fill_rect(...)` whenever the request says "gui", and the
/// structural gate then burns a repair attempt on a spelling problem
/// (2026-10-29: calculator request).  This accepts `import gui` and
/// `import _gui as gui` as an alias of `_gui` — but ONLY when every
/// `gui.<name>` the script touches is a native `_gui` function.  A single
/// toolkit name (`gui.App`, `gui.Label`, `gui.WHITE`, ...) returns `None`
/// and the script is left alone for the framework refusal to handle, so the
/// alias can never launder the widget framework (EC=0x25 / EC=0x21 GC
/// corruption) past the gate.  Strings and comments are never rewritten.
pub fn alias_gui_to_native(body: &[u8]) -> Option<Vec<u8>> {
    let stripped = py_blank_strings_and_comments(body);
    // Locate alias import lines (offsets into `body`, same as `stripped`).
    let mut imports: Vec<(usize, usize)> = Vec::new();
    let mut line_start = 0usize;
    while line_start <= stripped.len() {
        let line_end = stripped[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(stripped.len(), |p| line_start + p);
        let line = &stripped[line_start..line_end];
        let trimmed_start = line.iter().take_while(|&&b| b == b' ').count();
        let text = core::str::from_utf8(&line[trimmed_start..])
            .unwrap_or("")
            .trim_end();
        if text == "import gui" || text == "import _gui as gui" || text == "import gui as gui" {
            imports.push((
                line_start + trimmed_start,
                line_start + trimmed_start + text.len(),
            ));
        }
        if line_end >= stripped.len() {
            break;
        }
        line_start = line_end + 1;
    }
    if imports.is_empty() {
        return None;
    }
    // Every free-standing `gui.<name>` must be a native function.
    let mut edits: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i + 4 <= stripped.len() {
        let free_standing = i == 0 || !py_is_ident_byte(stripped[i - 1]);
        if free_standing && &stripped[i..i + 4] == b"gui." {
            let start = i + 4;
            let mut end = start;
            while end < stripped.len() && py_is_ident_byte(stripped[end]) {
                end += 1;
            }
            if end == start || !py_name_in(GUI_FUNCTIONS, &stripped[start..end]) {
                return None;
            }
            edits.push(i);
            i = end;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(body.len() + edits.len() + 8);
    let mut at = 0usize;
    let mut next_import = 0usize;
    let mut next_edit = 0usize;
    while at < body.len() {
        if next_import < imports.len() && at == imports[next_import].0 {
            out.extend_from_slice(b"import _gui");
            at = imports[next_import].1;
            next_import += 1;
        } else if next_edit < edits.len() && at == edits[next_edit] {
            out.push(b'_');
            next_edit += 1;
            out.push(body[at]);
            at += 1;
        } else {
            out.push(body[at]);
            at += 1;
        }
    }
    Some(out)
}

/// One lexical scope: the names it binds and the scope enclosing it.
/// Module scope is index 0 and is its own parent.
struct ScopeRec<'a> {
    parent: usize,
    names: Vec<&'a [u8]>,
}

/// Report the first name a generated script reads but never defines.
///
/// This is the gate whose absence produced the 2026-09-13 local-synthesis
/// failure.  The model dropped the four module-level setup lines of the
/// few-shot example (`_W, _H = _gui.get_screen_size()`, the `_KM` keymap,
/// `buf = ''`, `msg = ''`) and went straight from `import _gui` to
/// `def draw():`.  Every existing check passed — the output is valid Python
/// with a correct `_gui` event loop — so it shipped to execution and died on
/// the first frame.
///
/// The repair loop could not recover because the port is built with
/// `MICROPY_ERROR_REPORTING_TERSE` and `MICROPY_ENABLE_SOURCE_LINE (0)`
/// (`micropython_port/mpconfigport.h`), which render the failure as the
/// name-free, line-free `NameError: name not defined`.  Feeding that back asks
/// the model to fix an error that identifies neither symbol nor location, and
/// all three attempts regenerated the identical defect.  Catching it HERE
/// sidesteps the terse runtime entirely: the hint below names the symbol.
///
/// Resolution is flow-INSENSITIVE and deliberately over-binds (see
/// `py_collect_bindings`): a name assigned anywhere counts as defined, so
/// genuine use-before-assignment slips through.  That is the safe direction —
/// this function rejects scripts, and refusing one that runs is worse than
/// missing one that does not.
pub fn first_undefined_name_reason(body: &[u8]) -> Option<String> {
    let stripped = py_blank_strings_and_comments(body);
    let lines: Vec<&[u8]> = stripped.split(|b| *b == b'\n').collect();

    // Lexical scopes.  Index 0 is module scope; every `def`/`class` opens one
    // whose body is the following lines indented deeper than the opener.
    // `parent` chains a scope to its enclosing one, so a read resolves the way
    // Python resolves it: own scope, then enclosing, then module.
    //
    // Scope awareness is the whole point.  A flat "bound anywhere in the file"
    // rule calls `buf` defined when the only assignment is a LOCAL of some
    // other function -- the board failure on 2026-09-15, where `gui()` assigned
    // `buf`/`msg` and `draw()` read them.  `draw()` raised NameError on the
    // first frame while this gate passed the script.
    let mut scopes: Vec<ScopeRec> = Vec::new();
    scopes.push(ScopeRec {
        parent: 0,
        names: Vec::new(),
    });
    // Innermost scope index for each line, so pass 2 resolves in context.
    let mut scope_of: Vec<usize> = Vec::with_capacity(lines.len());
    // (body_indent, scope index) for each open block.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    stack.push((0usize, 0usize));

    for line in &lines {
        if py_line_is_blank(line) {
            scope_of.push(stack[stack.len() - 1].1);
            continue;
        }
        let indent = py_indent_of(line);
        while stack.len() > 1 && indent < stack[stack.len() - 1].0 {
            stack.pop();
        }
        let cur = stack[stack.len() - 1].1;

        if let Some(ids) = py_block_opener(line) {
            // The declared name lands in the ENCLOSING scope; parameters open
            // the new one.  The opener line itself stays in the enclosing
            // scope, which is where default-value expressions are evaluated.
            scopes[cur].names.push(ids[0]);
            let mut params: Vec<&[u8]> = Vec::new();
            for id in ids.iter().skip(1) {
                params.push(*id);
            }
            let idx = scopes.len();
            scopes.push(ScopeRec {
                parent: cur,
                names: params,
            });
            scope_of.push(cur);
            stack.push((indent + 1, idx));
            continue;
        }

        let ids = py_idents_on(line);
        if !ids.is_empty() && (ids[0] == b"global" || ids[0] == b"nonlocal") {
            // `global x` publishes into module scope, which is exactly what
            // the trusted exemplar relies on for `_status` / `_status_ok`.
            for id in ids.iter().skip(1) {
                scopes[0].names.push(*id);
            }
            scope_of.push(cur);
            continue;
        }

        let mut acc: Vec<&[u8]> = Vec::new();
        py_collect_bindings(line, &mut acc);
        scopes[cur].names.extend(acc);
        scope_of.push(cur);
    }

    // Pass 2: first read that no scope on its chain binds.  Resolution stays
    // flow-INSENSITIVE within a scope (a name assigned later in the same scope
    // counts), which keeps genuine use-before-assignment out of scope here --
    // the conservative direction for a check that rejects scripts.
    for (idx, line) in lines.iter().enumerate() {
        if py_line_is_blank(line) {
            continue;
        }
        // Skip `def`/`class` opener lines.  Their line sits in the ENCLOSING
        // scope (correct: default-value expressions evaluate there), but the
        // parameter names on it belong to the scope being opened -- checking
        // them here reported every parameter as undefined.  Default values are
        // the only reads this skips, and a generated script that puts an
        // undefined name in one is a case worth missing to keep parameters
        // from being flagged.
        if py_block_opener(line).is_some() {
            continue;
        }
        let scope = scope_of[idx];
        if let Some(name) = py_first_unbound_read(line, scope, &scopes) {
            let text = core::str::from_utf8(name).unwrap_or("?");
            return Some(if name == b"_W" || name == b"_H" {
                format!(
                    "`{text}` is used but never defined — add `_W, _H = _gui.get_screen_size()` at module level, before `def draw():`"
                )
            } else {
                format!(
                    "`{text}` is used but never defined in this scope — assign it at MODULE level (e.g. `{text} = ''` before `def draw():`), or declare `global {text}` in every function that sets it; a name assigned only inside another function is not visible here"
                )
            });
        }
    }
    None
}

/// True for a line that is empty or only whitespace.
fn py_line_is_blank(line: &[u8]) -> bool {
    line.iter()
        .all(|b| *b == b' ' || *b == b'\t' || *b == b'\r')
}

/// Leading-whitespace width.
fn py_indent_of(line: &[u8]) -> usize {
    let mut n = 0usize;
    while n < line.len() && (line[n] == b' ' || line[n] == b'\t') {
        n += 1;
    }
    n
}

/// Identifiers on a line, in order, excluding numeric literals.
fn py_idents_on(line: &[u8]) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = Vec::new();
    let mut i = 0usize;
    while i < line.len() {
        if !py_is_ident_byte(line[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < line.len() && py_is_ident_byte(line[i]) {
            i += 1;
        }
        if !line[start].is_ascii_digit() {
            out.push(&line[start..i]);
        }
    }
    out
}

/// Identifiers of a `def`/`class` opener: name first, then parameters.
fn py_block_opener(line: &[u8]) -> Option<Vec<&[u8]>> {
    let rest = &line[py_indent_of(line)..];
    if !(rest.starts_with(b"def ")
        || rest.starts_with(b"async def ")
        || rest.starts_with(b"class "))
    {
        return None;
    }
    let mut ids = py_idents_on(rest);
    while !ids.is_empty() && py_name_in(PY_KEYWORDS, ids[0]) {
        ids.remove(0);
    }
    if ids.is_empty() {
        None
    } else {
        Some(ids)
    }
}

/// First identifier read on `line` that is bound by no scope on its chain.
fn py_first_unbound_read<'a>(
    line: &'a [u8],
    scope: usize,
    scopes: &[ScopeRec<'_>],
) -> Option<&'a [u8]> {
    let mut i = 0usize;
    while i < line.len() {
        if !py_is_ident_byte(line[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < line.len() && py_is_ident_byte(line[i]) {
            i += 1;
        }
        let name = &line[start..i];
        if name[0].is_ascii_digit() {
            continue;
        }
        // Attribute access names a member, not a variable.
        let mut p = start;
        let mut prev = None;
        while p > 0 {
            p -= 1;
            if line[p] != b' ' && line[p] != b'\t' {
                prev = Some(line[p]);
                break;
            }
        }
        if prev == Some(b'.') {
            continue;
        }
        if py_name_in(PY_KEYWORDS, name) || py_name_in(PY_BUILTIN_NAMES, name) {
            continue;
        }
        // A keyword argument (`f(x=1)`) names a parameter, not a variable.
        let mut q = i;
        while q < line.len() && (line[q] == b' ' || line[q] == b'\t') {
            q += 1;
        }
        if q < line.len() && line[q] == b'=' && (q + 1 >= line.len() || line[q + 1] != b'=') {
            continue;
        }
        // Walk the scope chain: own scope, enclosing, ... , module.
        let mut sc = scope;
        let mut found = false;
        loop {
            if py_name_in(&scopes[sc].names, name) {
                found = true;
                break;
            }
            if sc == 0 {
                break;
            }
            sc = scopes[sc].parent;
        }
        if !found {
            return Some(name);
        }
    }
    None
}

/// Case-sensitive substring search over bytes.  The haystacks here are
/// task descriptions and generated scripts — small enough that the naive
/// window scan beats pulling in a matcher.
fn py_contains(haystack: &[u8], needle: &[u8]) -> bool {
    py_find(haystack, needle).is_some()
}

/// First offset of `needle` in `haystack` (see `py_contains`).
fn py_find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Number word → count, for the count phrasings an operator actually types
/// (2026-10-19: "repeat only one time before exiting" — the digit-only
/// parser saw no count, the model copied the few-shot exemplar's `3`, and
/// the review had nothing to enforce).  `once`/`twice` stand alone; the
/// plain number words need a count context (checked by the caller) so
/// "print one line" stays count-free.
fn word_number(w: &[u8]) -> Option<usize> {
    let n = if w == b"once".as_slice() || w == b"one".as_slice() {
        1
    } else if w == b"twice".as_slice() || w == b"two".as_slice() {
        2
    } else if w == b"three".as_slice() {
        3
    } else if w == b"four".as_slice() {
        4
    } else if w == b"five".as_slice() {
        5
    } else if w == b"six".as_slice() {
        6
    } else if w == b"seven".as_slice() {
        7
    } else if w == b"eight".as_slice() {
        8
    } else if w == b"nine".as_slice() {
        9
    } else if w == b"ten".as_slice() {
        10
    } else {
        return None;
    };
    Some(n)
}

/// Repetition count requested by a synthesis task description, when the
/// operator stated one.  Recognises the shapes people actually type —
/// `3x`, `x3`, `3 x`, `3 times`, `repeat 3`, `repeat for 3`, `3 repetitions`,
/// and the number words (`once`, `twice`, `three times`, `repeat one`) —
/// case-insensitively.  Words are capped at two digits: a larger number in
/// prose is almost never a loop trip count, and a MISSED count only keeps
/// the unbounded-loop review check silent, never a wrong rejection.
pub fn requested_repetition_count(task: &[u8]) -> Option<usize> {
    let mut lower = task.to_vec();
    lower.make_ascii_lowercase();
    // Split into alphanumeric words so trailing punctuation ("3x,") cannot
    // poison a token.
    let mut words: Vec<&[u8]> = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &c) in lower.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s) = start.take() {
            words.push(&lower[s..i]);
        }
    }
    if let Some(s) = start {
        words.push(&lower[s..]);
    }
    let number = |w: &[u8]| -> Option<usize> {
        if w.is_empty() || w.len() > 2 || !w.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let mut n = 0usize;
        for &c in w {
            n = n * 10 + usize::from(c - b'0');
        }
        (1..=99).contains(&n).then_some(n)
    };
    for (i, &w) in words.iter().enumerate() {
        // "3x"
        if w.len() >= 2 && w[w.len() - 1] == b'x' {
            if let Some(n) = number(&w[..w.len() - 1]) {
                return Some(n);
            }
        }
        // "x3" — the same shorthand with the x FIRST (2026-10-23 board
        // incident: "takes inputs x3 before exiting" extracted no count, so
        // `synth_gate::check_script` had nothing to enforce and all three
        // local repair attempts got the count-free unbounded-loop feedback
        // instead of "use `for _ in range(3):`").
        if w.len() >= 2 && w[0] == b'x' {
            if let Some(n) = number(&w[1..]) {
                return Some(n);
            }
        }
        // Number words: "once"/"twice" stand alone; "one"/"two"/.../ "ten"
        // need a count context so "print one line" stays count-free.
        if let Some(n) = word_number(w) {
            if w == b"once".as_slice() || w == b"twice".as_slice() {
                return Some(n);
            }
            if let Some(&nw) = words.get(i + 1) {
                if nw == b"time".as_slice()
                    || nw == b"times".as_slice()
                    || nw == b"repetitions".as_slice()
                {
                    return Some(n);
                }
            }
            if i > 0 && words[i - 1] == b"repeat".as_slice() {
                return Some(n);
            }
        }
        if let Some(n) = number(w) {
            if let Some(&nw) = words.get(i + 1) {
                if nw == b"x".as_slice()
                    || nw == b"time".as_slice()
                    || nw == b"times".as_slice()
                    || nw == b"repetitions".as_slice()
                {
                    return Some(n);
                }
            }
            if i > 0 {
                let pw = words[i - 1];
                if pw == b"repeat".as_slice() {
                    return Some(n);
                }
                if pw == b"for".as_slice() && i > 1 && words[i - 2] == b"repeat".as_slice() {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// All literal trip counts of a generated script's `for ... in range(...):`
/// loops — single-arg `range(N)` and zero-based two-arg `range(0, N)`, in
/// source order.  Used by the review's loop-count check to catch a script
/// whose loop count disagrees with the task (2026-10-19, second sighting of
/// the copied-exemplar failure class: "repeat only one time" produced
/// `range(3)`; 2026-10-20 gap fill: `range(0, N)` used to parse as
/// "no opinion" and slip the count check, and only the FIRST loop was
/// inspected, so a second mismatched loop hid behind a correct first one).
/// Computed bounds (`range(n)`, `range(a, b)` with a != 0) contribute
/// nothing — no opinion, no check.  Strings and comments are blanked first
/// so a quoted "range(9)" does not trip it.
pub fn bounded_loop_counts(body: &[u8]) -> Vec<usize> {
    let blanked = py_blank_strings_and_comments(body);
    let mut counts = Vec::new();
    let mut at = 0usize;
    while let Some(off) = py_find(&blanked[at..], b"range(") {
        let s = at + off + 6;
        at = s;
        let mut e = s;
        while e < blanked.len() && blanked[e].is_ascii_digit() {
            e += 1;
        }
        if e == s {
            continue; // range( with a non-literal first operand
        }
        let first = parse_usize_digits(&blanked[s..e]);
        if blanked.get(e) == Some(&b')') {
            counts.push(first);
            continue;
        }
        // Two-arg form: only `range(0, N)` has a literal opinion.
        if blanked.get(e) == Some(&b',') && first == 0 {
            let mut s2 = e + 1;
            while blanked.get(s2) == Some(&b' ') {
                s2 += 1;
            }
            let mut e2 = s2;
            while e2 < blanked.len() && blanked[e2].is_ascii_digit() {
                e2 += 1;
            }
            if e2 > s2 && blanked.get(e2) == Some(&b')') {
                counts.push(parse_usize_digits(&blanked[s2..e2]));
            }
        }
    }
    counts
}

fn parse_usize_digits(digits: &[u8]) -> usize {
    let mut n = 0usize;
    for &c in digits {
        n = n * 10 + usize::from(c - b'0');
    }
    n
}

/// True when a generated script loops on `while True` / `while 1` reading
/// `input(` with no `break` — the slurp-until-EOF shape that never
/// terminates at an interactive console.  Echo-3x incident (2026-10-19):
/// the synthesizer answered "take text inputs and print it back, repeat 3x"
/// with exactly this shape; it passed every mechanical review check and
/// then never printed.  Strings and comments are blanked first so a quoted
/// "while True" does not trip the check.  `while 1` also matches
/// `while 100:` — accepted: this only gates a repair attempt, and a counted
/// task has no business in an unbounded numeric loop anyway.
pub fn has_unbounded_input_loop(body: &[u8]) -> bool {
    let blanked = py_blank_strings_and_comments(body);
    let loops = py_contains(&blanked, b"while True") || py_contains(&blanked, b"while 1");
    loops && py_contains(&blanked, b"input(") && !py_contains(&blanked, b"break")
}

/// Lowercased ASCII-alphanumeric word tokens of a task description, owned so
/// callers do not borrow a temporary lowercase copy.  Shared tokenizer for
/// the task-text requirement heuristics below (`requested_repetition_count`
/// predates it and keeps its inline copy).
fn py_task_words(task: &[u8]) -> Vec<Vec<u8>> {
    let mut lower = task.to_vec();
    lower.make_ascii_lowercase();
    let mut words: Vec<Vec<u8>> = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &c) in lower.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s) = start.take() {
            words.push(lower[s..i].to_vec());
        }
    }
    if let Some(s) = start {
        words.push(lower[s..].to_vec());
    }
    words
}

/// True when a synthesis task asks the script to READ console input — the
/// heuristic fallback for `synth_gate::Requirements::reads_input` when the
/// first gate abstains or is unavailable (2026-10-20 incident: gate probe
/// unavailable, task "console takes inputs texts and print it … For input
/// field, print … 'Input field'" produced `for _ in range(3):
/// print("Input field")` — no `input()` at all — which passed every review
/// check, ran cleanly, and was then pinned in the script-recall cache and
/// replayed on every exact task match).
///
/// Recognises the phrasings an operator actually types: an input verb
/// (`take(s)`/`read(s)`/`accept(s)`/`get(s)`) with `input(s)`/`text(s)` as
/// its object within two words, plus fixed phrases (`input field`, `console
/// input`, `ask the user`, `from the user`, `enter text`, …).  A MISS only
/// keeps the review check silent (the old behaviour); a false positive costs
/// one repair attempt against a script that reads no input the task never
/// asked for.  The miss direction is therefore the safe one — keep the
/// phrase list narrow.
pub fn task_requests_console_input(task: &[u8]) -> bool {
    const INPUT_VERBS: &[&[u8]] = &[
        b"take", b"takes", b"read", b"reads", b"accept", b"accepts", b"get", b"gets",
    ];
    const INPUT_OBJECTS: &[&[u8]] = &[b"input", b"inputs", b"text", b"texts"];
    const PAIRS: &[(&[u8], &[u8])] = &[
        (b"input", b"field"),
        (b"input", b"text"),
        (b"console", b"input"),
        (b"user", b"input"),
        (b"enter", b"text"),
        (b"enter", b"input"),
        (b"type", b"text"),
        (b"type", b"input"),
        (b"ask", b"input"),
        (b"asks", b"input"),
        (b"ask", b"text"),
        (b"asks", b"text"),
    ];
    const TRIPLES: &[(&[u8], &[u8], &[u8])] = &[
        (b"ask", b"the", b"user"),
        (b"asks", b"the", b"user"),
        (b"prompt", b"the", b"user"),
        (b"the", b"user", b"enters"),
        (b"from", b"the", b"user"),
    ];
    let words = py_task_words(task);
    for (i, w) in words.iter().enumerate() {
        let w = w.as_slice();
        if INPUT_VERBS.contains(&w) {
            // "takes inputs texts", "read the input" — object within two words.
            for next in words.iter().skip(i + 1).take(2) {
                if INPUT_OBJECTS.contains(&next.as_slice()) {
                    return true;
                }
            }
        }
        if let Some(n1) = words.get(i + 1) {
            if PAIRS.iter().any(|&(a, b)| w == a && n1.as_slice() == b) {
                return true;
            }
            if let Some(n2) = words.get(i + 2) {
                if TRIPLES
                    .iter()
                    .any(|&(a, b, c)| w == a && n1.as_slice() == b && n2.as_slice() == c)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// True when a synthesis task asks the script to PRINT THE INPUT BACK — the
/// heuristic fallback for `synth_gate::Requirements::echoes_input` (same
/// 2026-10-20 incident class as `task_requests_console_input`).
///
/// Deliberately requires echo-of-input phrasing (`echo`, `print it`,
/// `print the input`, `print it back`, `output the input`, …): a bare
/// `print` appears in nearly every task ("print hello 3 times") and must
/// NOT arm this check.  The enforcement it feeds is only a `print(`
/// substring test, so even a false positive here is satisfied by any script
/// that prints anything at all — the miss direction stays the safe one.
pub fn task_requests_input_echo(task: &[u8]) -> bool {
    const ECHO_PAIRS: &[(&[u8], &[u8])] = &[
        (b"print", b"it"),
        (b"print", b"them"),
        (b"print", b"back"),
        (b"print", b"input"),
        (b"print", b"inputs"),
        (b"output", b"it"),
        (b"output", b"input"),
        (b"output", b"inputs"),
    ];
    const ECHO_TRIPLES: &[(&[u8], &[u8], &[u8])] = &[
        (b"print", b"the", b"input"),
        (b"print", b"the", b"inputs"),
        (b"output", b"the", b"input"),
        (b"output", b"the", b"inputs"),
        (b"print", b"it", b"back"),
        (b"repeat", b"it", b"back"),
    ];
    let words = py_task_words(task);
    for (i, w) in words.iter().enumerate() {
        let w = w.as_slice();
        if w == b"echo" {
            return true;
        }
        if let Some(n1) = words.get(i + 1) {
            if ECHO_PAIRS
                .iter()
                .any(|&(a, b)| w == a && n1.as_slice() == b)
            {
                return true;
            }
            if let Some(n2) = words.get(i + 2) {
                if ECHO_TRIPLES
                    .iter()
                    .any(|&(a, b, c)| w == a && n1.as_slice() == b && n2.as_slice() == c)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// True when a synthesis task explicitly asks for an ENDLESS / forever
/// loop — the ONE phrasing class under which a gate answer of
/// `must_terminate: false` is honored (2026-10-24 board incident: the
/// planner-0.5B gate answered `"must_terminate":false` on a "Repeat 3x and
/// then exit" task, and `synth_gate::check_script`'s unconditional trust
/// would have LICENSED the `while True` input loop the check exists to
/// kill).  `must_terminate` is the only gate field whose `false` REMOVES
/// enforcement, so it is corroborated against the task text: the gate can
/// permit an unbounded loop only when the operator's own words ask for
/// one.  "until I say quit" TERMINATES and must not match; "then exit"
/// must not match.
pub fn task_requests_endless_loop(task: &[u8]) -> bool {
    const ENDLESS_WORDS: &[&[u8]] = &[
        b"forever",
        b"endless",
        b"endlessly",
        b"indefinitely",
        b"infinitely",
        b"nonstop",
    ];
    const ENDLESS_PAIRS: &[(&[u8], &[u8])] = &[
        (b"never", b"stop"),
        (b"never", b"stops"),
        (b"never", b"exit"),
        (b"without", b"stopping"),
        // "non-stop" tokenizes to ("non", "stop").
        (b"non", b"stop"),
    ];
    let words = py_task_words(task);
    for (i, w) in words.iter().enumerate() {
        let w = w.as_slice();
        if ENDLESS_WORDS.contains(&w) {
            return true;
        }
        if let Some(n1) = words.get(i + 1) {
            if ENDLESS_PAIRS
                .iter()
                .any(|&(a, b)| w == a && n1.as_slice() == b)
            {
                return true;
            }
        }
    }
    false
}

/// True when a synthesis task asks the script to SAVE/STORE the inputs in
/// a file — the heuristic fallback for `synth_gate::Requirements::
/// writes_file` when the first gate abstains or is unavailable (2026-10-25
/// board transcript follow-up: the echo-3x + prompt + file task shed the
/// file write during repair because nothing derived or enforced it).
///
/// Recognises a storage verb (save/store/write/log/record) with `file` as
/// its object within six words ("save the inputs to a file", "store them
/// in a text file").  The `write` verb gets one guard: the universal
/// request prefix "write a script/program" must not arm the check — that
/// phrasing describes the TASK, not a file write.  A MISS only keeps the
/// review check silent (the old behaviour); a false positive costs one
/// repair attempt — the miss direction stays the safe one.
pub fn task_requests_file_write(task: &[u8]) -> bool {
    const FILE_VERBS: &[&[u8]] = &[
        b"save", b"saves", b"store", b"stores", b"write", b"writes", b"log", b"logs", b"record",
        b"records",
    ];
    const FILE_OBJECTS: &[&[u8]] = &[b"file", b"files"];
    let words = py_task_words(task);
    for (i, w) in words.iter().enumerate() {
        let w = w.as_slice();
        if !FILE_VERBS.contains(&w) {
            continue;
        }
        // "write a script"/"write a program" is the request prefix, not a
        // file write — skip THIS occurrence; later verbs still qualify.
        if (w == b"write" || w == b"writes")
            && words.get(i + 1).map(Vec::as_slice) == Some(b"a".as_slice())
            && matches!(
                words.get(i + 2).map(Vec::as_slice),
                Some(s) if s == b"script" || s == b"program" || s == b"python"
            )
        {
            continue;
        }
        // "save the inputs to a file" — the object within six words
        // ("save the inputs in a file" already puts it five out).
        // 2026-11-16 board transcript: "save the inputs in a text in var"
        // means a text file (in /var), so "a text"/"an text" and "txt" are
        // file objects too.  A bare "text" is not ("save the text input"
        // names the data, not the destination).
        for (j, next) in words.iter().enumerate().skip(i + 1).take(6) {
            let next = next.as_slice();
            if FILE_OBJECTS.contains(&next) || next == b"txt" {
                return true;
            }
            if next == b"text"
                && matches!(words[j - 1].as_slice(), b"a" | b"an")
                && !matches!(
                    words.get(j + 1).map(Vec::as_slice),
                    Some(b"input" | b"inputs" | b"field" | b"box" | b"message")
                )
            {
                return true;
            }
        }
    }
    false
}

/// True when the task asks for the echo to be printed IN PLACE, i.e.
/// rewriting the line the operator just typed instead of printing a second
/// copy below it (2026-11-16 board transcript: "the console takes text
/// inputs and print in-place" got a plain `print(line)`).  Recognises
/// "in-place", "in place", "inplace", "same line", "overwrite".
pub fn task_requests_in_place_output(task: &[u8]) -> bool {
    let words = py_task_words(task);
    words
        .windows(2)
        .any(|w| (w[0] == b"in" && w[1] == b"place") || (w[0] == b"same" && w[1] == b"line"))
        || words
            .iter()
            .any(|w| matches!(w.as_slice(), b"inplace" | b"overwrite" | b"overwrites"))
}

/// True when the body rewrites a terminal line: a `\r` or ANSI `\x1b[`
/// escape inside a string literal (the satisfying shape for
/// `task_requests_in_place_output`).
pub fn body_prints_in_place(body: &[u8]) -> bool {
    [b"\\r".as_slice(), b"\\x1b[", b"\\033["]
        .iter()
        .any(|pat| body.windows(pat.len()).any(|w| w == *pat))
}

/// True when the generated body writes a file — via `_os.write_text(` (the
/// atomic whole-file spelling) or via `open(` with a write-mode literal
/// (w/a/x/+), which the port has supported since 2026-10-26 (whole-file
/// file object over the _os FFI, `nexusai_mp.c`, `MICROPY_PORT_BUILTINS`).
/// Before that date `open()` did not exist on-device (`MICROPY_PY_IO=0`) and
/// this check accepted only the `_os.write_text` spelling (2026-10-25
/// transcript follow-up).  Strings and comments are blanked first (same
/// discipline as `body_calls`), so a quoted or commented-out call is prose,
/// not a write.  A bare `open(path)` (no mode literal) is a READ and does
/// not satisfy the check.
pub fn body_writes_file(body: &[u8]) -> bool {
    let blanked = py_blank_strings_and_comments(body);
    if py_find_call(&blanked, b"_os.write_text", 0).is_some() {
        return true;
    }
    let mut from = 0usize;
    while let Some(pos) = py_find_call(&blanked, b"open", from) {
        if open_call_writes(body, &blanked, pos) {
            return true;
        }
        from = pos + 1;
    }
    false
}

/// True when the `open(` call at `pos` (an offset into `blanked`, which has
/// the same length as `body`) passes a string-literal mode containing a
/// write letter (w/a/x/+).  The argument boundary comes from the blanked
/// body (string contents are blanked, so commas inside literals don't
/// count); the literal text itself is read from the ORIGINAL body at the
/// same offsets — same discipline as `body_input_call_has_prompt`.
fn open_call_writes(body: &[u8], blanked: &[u8], pos: usize) -> bool {
    let mut j = pos + 4;
    while j < blanked.len() && blanked[j] != b'(' {
        j += 1;
    }
    if j >= blanked.len() {
        return false;
    }
    j += 1;
    // First top-level comma separates path from mode.
    let mut depth = 1usize;
    let mut comma = None;
    let mut k = j;
    while k < blanked.len() {
        match blanked[k] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break; // open(...) ended with no mode argument
                }
            }
            b',' if depth == 1 => {
                comma = Some(k);
                break;
            }
            _ => {}
        }
        k += 1;
    }
    let Some(comma) = comma else {
        return false; // open(path) — read mode
    };
    // The next string literal in the ORIGINAL body is the mode argument; a
    // non-literal mode (name, number) is treated as a read — the review's
    // repair loop can always regenerate with a literal.
    let mut m = comma + 1;
    while m < body.len() && body[m] != b'"' && body[m] != b'\'' {
        if body[m] == b')' || body[m] == b'\n' {
            return false;
        }
        m += 1;
    }
    if m >= body.len() {
        return false;
    }
    let quote = body[m];
    m += 1;
    while m < body.len() && body[m] != quote {
        if matches!(body[m], b'w' | b'a' | b'x' | b'+') {
            return true;
        }
        m += 1;
    }
    false
}

/// The prompt string a synthesis task asks the script to show when reading
/// console input, if it names one (2026-10-24 board incident: the task
/// ended "Add \"Input now:\" so the user know where to type" and the
/// synthesized `for _ in range(3): print(input())` dropped it — the gate
/// contract has no field for the prompt text, every review check passed,
/// and the prompt-less script was pinned in the script-recall cache).
///
/// Arms only when the task ALSO reads console input
/// (`task_requests_console_input`) AND the quoted string looks like a
/// prompt: it either ends with prompt punctuation (`:`, `?`, `>`) or the
/// word immediately before the quote is a presentation verb (add, show,
/// display, use, prompt, say, label, with, give, include, set, put).
/// 2026-10-25 board transcript follow-up: when that word is a form of BE
/// (`be`/`is`/`are`/`been`/`being` — "Text before input should be \"Write
/// here please\""), walk one more word back and accept the quote when THAT
/// word is an auxiliary (should/shall/must/will/would/can/could/to) or a
/// presentation verb.  `print` is deliberately NOT a qualifier — "take
/// input and print \"hello\" when done" quotes output text, not a prompt.
/// A miss only keeps the check silent (the old behaviour); a false positive
/// costs one repair attempt.  Cap at 64 bytes: longer quotes are prose,
/// not prompts.
pub fn task_input_prompt_text(task: &[u8]) -> Option<Vec<u8>> {
    const PRESENTATION_VERBS: &[&[u8]] = &[
        b"add", b"show", b"display", b"use", b"prompt", b"say", b"label", b"with", b"give",
        b"include", b"set", b"put",
    ];
    const AUX_WORDS: &[&[u8]] = &[
        b"should", b"shall", b"must", b"will", b"would", b"can", b"could", b"to",
    ];
    if !task_requests_console_input(task) {
        return None;
    }
    let mut at = 0usize;
    while at < task.len() {
        let rel = task[at..].iter().position(|&b| b == b'"' || b == b'\'')?;
        let open = at + rel;
        let quote = task[open];
        let mut end = open + 1;
        while end < task.len() && task[end] != quote && task[end] != b'\n' {
            end += 1;
        }
        if end >= task.len() || task[end] != quote {
            // Unterminated quote (e.g. the apostrophe in "don't") — skip it
            // and keep scanning for a later, properly closed one.
            at = open + 1;
            continue;
        }
        let mut s = open + 1;
        let mut e = end;
        while s < e && task[s].is_ascii_whitespace() {
            s += 1;
        }
        while e > s && task[e - 1].is_ascii_whitespace() {
            e -= 1;
        }
        let content = &task[s..e];
        let usable = !content.is_empty()
            && content.len() <= 64
            && content.iter().any(u8::is_ascii_alphanumeric);
        if usable {
            let prompt_shaped = matches!(content[content.len() - 1], b':' | b'?' | b'>');
            // The word immediately before the opening quote.
            let mut we = open;
            while we > 0 && (task[we - 1] == b' ' || task[we - 1] == b'\t') {
                we -= 1;
            }
            let mut ws = we;
            while ws > 0 && py_is_ident_byte(task[ws - 1]) {
                ws -= 1;
            }
            let mut prev = task[ws..we].to_vec();
            prev.make_ascii_lowercase();
            if prompt_shaped || PRESENTATION_VERBS.contains(&prev.as_slice()) {
                return Some(content.to_vec());
            }
            // "… should be \"X\"" / "… is to be \"X\"": the word before the
            // quote is a form of BE, which carries no presentation meaning
            // of its own — walk one more word back and qualify on the
            // auxiliary or presentation verb there (2026-10-25 transcript:
            // `Text before input should be "Write here please"` derived no
            // prompt requirement, and the bare input() passed review).
            if matches!(prev.as_slice(), b"be" | b"is" | b"are" | b"been" | b"being") {
                let mut we2 = ws;
                while we2 > 0 && (task[we2 - 1] == b' ' || task[we2 - 1] == b'\t') {
                    we2 -= 1;
                }
                let mut ws2 = we2;
                while ws2 > 0 && py_is_ident_byte(task[ws2 - 1]) {
                    ws2 -= 1;
                }
                let mut prev2 = task[ws2..we2].to_vec();
                prev2.make_ascii_lowercase();
                if AUX_WORDS.contains(&prev2.as_slice())
                    || PRESENTATION_VERBS.contains(&prev2.as_slice())
                {
                    return Some(content.to_vec());
                }
            }
        }
        at = end + 1;
    }
    None
}

/// Offset of a call to `name` in `blanked` (a strings/comments-blanked
/// body) at or after `from`: the bare identifier, then optional
/// spaces/tabs, then `(`.  Identifier bytes on either side disqualify the
/// match, so `inputs(` and `my_input(` are not `input(`.
fn py_find_call(blanked: &[u8], name: &[u8], from: usize) -> Option<usize> {
    let mut at = from.min(blanked.len());
    while let Some(p) = py_find(&blanked[at..], name) {
        let off = at + p;
        let left_ok = off == 0 || !py_is_ident_byte(blanked[off - 1]);
        let after = off + name.len();
        let end_ok = after >= blanked.len() || !py_is_ident_byte(blanked[after]);
        let mut j = after;
        while j < blanked.len() && (blanked[j] == b' ' || blanked[j] == b'\t') {
            j += 1;
        }
        if left_ok && end_ok && j < blanked.len() && blanked[j] == b'(' {
            return Some(off);
        }
        at = off + 1;
    }
    None
}

/// True when the generated body CALLS `name` (`name(` with identifier
/// boundaries, strings and comments blanked).  Review enforcement goes
/// through this rather than a raw substring scan: a script that merely
/// prints the literal text "input(" must not satisfy the reads-input
/// requirement (2026-10-20 gap fill — the raw-substring check was a known
/// false-pass, documented in `synth_gate.rs` since the gate landed).
pub fn body_calls(body: &[u8], name: &[u8]) -> bool {
    let blanked = py_blank_strings_and_comments(body);
    py_find_call(&blanked, name, 0).is_some()
}

/// True when `name` appears in `text` as a whole word (identifier bytes on
/// neither side).
fn word_in_bytes(text: &[u8], name: &[u8]) -> bool {
    let mut at = 0usize;
    while let Some(p) = py_find(&text[at.min(text.len())..], name) {
        let off = at.min(text.len()) + p;
        let left_ok = off == 0 || !py_is_ident_byte(text[off - 1]);
        let right = off + name.len();
        let right_ok = right >= text.len() || !py_is_ident_byte(text[right]);
        if left_ok && right_ok {
            return true;
        }
        at = off + 1;
    }
    false
}

/// True when a generated script actually prints what `input()` returned,
/// not merely calls `print(` — the enforcement behind the echoes-input
/// requirement (2026-10-20 gap fill: the raw `print(` substring check let
/// `text = input()` + `print("done")` pass an echo task).
///
/// Accepts the two shapes the synthesis prompt teaches:
///   * nested:  `print(input(...))`
///   * bound:   `<ident> = input(...)` followed by a `print(...)` whose line
///     mentions that identifier.
///
/// Call detection runs on the strings/comments-blanked body, but the
/// identifier search runs on the ORIGINAL line: blanking erases f-string
/// interpolation (`print(f"you typed {text}")`), and a coincidental word
/// match inside a literal is a lenient pass — the safe direction for a
/// review check (a false pass costs one missed repair attempt; a false fail
/// burns one).  Misses (augmented targets, `x = int(input())` casts, echo
/// via `sys.stdout.write`) simply leave the check silent.
pub fn body_echoes_input(body: &[u8]) -> bool {
    let blanked = py_blank_strings_and_comments(body);
    // Identifiers bound from an input() call: `<ident> = input(`.
    let mut bound: Vec<&[u8]> = Vec::new();
    let mut from = 0usize;
    while let Some(ipos) = py_find_call(&blanked, b"input", from) {
        let line_start = blanked[..ipos]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |p| p + 1);
        if let Some(eq_rel) = blanked[line_start..ipos].iter().rposition(|&b| b == b'=') {
            let eq = line_start + eq_rel;
            let prev = if eq > line_start { blanked[eq - 1] } else { 0 };
            let is_comparison = prev == b'=' || prev == b'!' || prev == b'>' || prev == b'<';
            if !is_comparison && blanked.get(eq + 1) != Some(&b'=') {
                let mut s = eq;
                while s > line_start && (blanked[s - 1] == b' ' || blanked[s - 1] == b'\t') {
                    s -= 1;
                }
                let mut e = s;
                while e > line_start && py_is_ident_byte(blanked[e - 1]) {
                    e -= 1;
                }
                // The identifier sits outside strings/comments, so the same
                // offsets name the same bytes in the original body.
                if e < s && !bound.iter().any(|n| *n == &body[e..s]) {
                    bound.push(&body[e..s]);
                }
            }
        }
        from = ipos + 1;
    }
    let mut from = 0usize;
    while let Some(ppos) = py_find_call(&blanked, b"print", from) {
        let line_end = blanked[ppos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(blanked.len(), |p| ppos + p);
        // Nested form: `print(` directly followed by an input( call.
        let mut k = ppos + 5;
        while k < line_end && blanked[k] != b'(' {
            k += 1;
        }
        k += 1;
        while k < line_end && (blanked[k] == b' ' || blanked[k] == b'\t') {
            k += 1;
        }
        if py_find_call(&blanked[k..line_end], b"input", 0) == Some(0) {
            return true;
        }
        // Bound form: the print line mentions an input-bound identifier.
        if bound
            .iter()
            .any(|name| word_in_bytes(&body[ppos..line_end], name))
        {
            return true;
        }
        from = ppos + 1;
    }
    false
}

/// True when some `input(` call in the body passes a string-literal
/// argument containing `prompt` — the enforcement behind
/// `task_input_prompt_text` (2026-10-24 incident: `print(input())`
/// satisfied every other check while never showing the prompt the task
/// named).  Call sites are located on the strings/comments-blanked body,
/// but the literal text is read from the ORIGINAL body at the same offsets
/// (blanking preserves byte length).  Case-insensitive containment: the
/// model may append the customary trailing space ("Input now: ") or vary
/// capitalization.  An empty `prompt` imposes nothing.
pub fn body_input_call_has_prompt(body: &[u8], prompt: &[u8]) -> bool {
    if prompt.is_empty() {
        return true;
    }
    let blanked = py_blank_strings_and_comments(body);
    let mut from = 0usize;
    while let Some(ipos) = py_find_call(&blanked, b"input", from) {
        // py_find_call guarantees a `(` after the name + optional spaces;
        // the same offsets address the original body.
        let mut j = ipos + 5;
        while j < body.len() && body[j] != b'(' {
            j += 1;
        }
        j += 1;
        while j < body.len() && (body[j] == b' ' || body[j] == b'\t') {
            j += 1;
        }
        if j < body.len() && (body[j] == b'"' || body[j] == b'\'') {
            let quote = body[j];
            let mut k = j + 1;
            while k < body.len() {
                if body[k] == b'\\' {
                    k += 2;
                    continue;
                }
                if body[k] == quote {
                    break;
                }
                k += 1;
            }
            let literal = &body[j + 1..k.min(body.len())];
            if literal
                .windows(prompt.len())
                .any(|w| w.eq_ignore_ascii_case(prompt))
            {
                return true;
            }
        }
        from = ipos + 1;
    }
    false
}

/// True when a generated script loops on `while True` / `while 1` with no
/// `break`, regardless of whether the loop reads input — the counted-task
/// gap behind `has_unbounded_input_loop` (2026-10-20 gap fill: a counted
/// task answered with `while True: print("x")` passed review because the
/// unbounded check required `input(` in the loop).  Strings and comments
/// are blanked first so a quoted "while True" does not trip it.
pub fn has_unbounded_loop(body: &[u8]) -> bool {
    let blanked = py_blank_strings_and_comments(body);
    (py_contains(&blanked, b"while True") || py_contains(&blanked, b"while 1"))
        && !py_contains(&blanked, b"break")
}

/// Words that may legally open a Python statement and be followed by a
/// second bare word (`for x`, `import os`, `not done`).  `print` / `exec`
/// are listed so Python-2 style statements are left for the syntax error
/// they deserve instead of being read as English.
const PY_STATEMENT_WORDS: &[&[u8]] = &[
    b"False",
    b"None",
    b"True",
    b"and",
    b"as",
    b"assert",
    b"async",
    b"await",
    b"break",
    b"case",
    b"class",
    b"continue",
    b"def",
    b"del",
    b"elif",
    b"else",
    b"except",
    b"exec",
    b"finally",
    b"for",
    b"from",
    b"global",
    b"if",
    b"import",
    b"in",
    b"is",
    b"lambda",
    b"match",
    b"nonlocal",
    b"not",
    b"or",
    b"pass",
    b"print",
    b"raise",
    b"return",
    b"try",
    b"type",
    b"while",
    b"with",
    b"yield",
];

/// True when a logical line (strings and comments already blanked) cannot be
/// Python because it opens with two bare words and the first is no keyword:
/// `This script prompts ...`, `The ``input()`` function ...`.  A syntactic
/// fact, not a guess — NAME NAME never starts a Python statement.
fn py_line_is_prose(blank_line: &[u8]) -> bool {
    let line = blank_line.trim_ascii_start();
    let first_len = line.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    if first_len == 0 || py_name_in(PY_STATEMENT_WORDS, &line[..first_len]) {
        return false;
    }
    let rest = &line[first_len..];
    let gap = rest.iter().take_while(|&&b| b == b' ').count();
    if gap == 0 {
        return false;
    }
    matches!(rest.get(gap), Some(&b) if b.is_ascii_alphabetic() || b == b'_' || b == b'`')
}

/// Drop the explanation a chat model writes around its code (2026-12-08,
/// board: the coder slot answered "write a good script" with three correct
/// lines and then `This script will prompt the user ...` — a `SyntaxError` on
/// every one of the three attempts, because nothing removed the sentence and
/// the review has no parser).  Leading prose lines are skipped; the first
/// prose line after code ends the script.  Lines inside brackets, strings and
/// backslash continuations are never judged.  `None` = nothing to remove.
pub fn strip_non_python_prose(body: &[u8]) -> Option<Vec<u8>> {
    let blank = py_blank_strings_and_comments(body);
    if blank.len() != body.len() {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(body.len());
    let mut depth = 0i32;
    let mut continued = false;
    let mut seen_code = false;
    let mut changed = false;
    let mut start = 0usize;
    while start < body.len() {
        let end = blank[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(body.len(), |p| start + p + 1);
        let bl = &blank[start..end];
        let raw = &body[start..end];
        let judged = depth == 0 && !continued;
        if judged && py_line_is_prose(bl) {
            changed = true;
            if seen_code {
                break;
            }
            start = end;
            continue;
        }
        for &b in bl {
            match b {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = (depth - 1).max(0),
                _ => {}
            }
        }
        continued = bl.trim_ascii_end().ends_with(b"\\");
        if !raw.trim_ascii().is_empty() {
            seen_code = true;
        }
        out.extend_from_slice(raw);
        start = end;
    }
    if !changed {
        return None;
    }
    while out.last().is_some_and(|b| b.is_ascii_whitespace()) {
        out.pop();
    }
    if !out.is_empty() {
        out.push(b'\n');
    }
    Some(out)
}
