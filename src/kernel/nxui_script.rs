//! Model-written NXUI scripts (2026-11-03): recognise them and validate them
//! before they run.
//!
//! The local model now writes GUIs as `import ui` + an NXUI document passed
//! inline to `ui.load('''…''')` + `app.run()`, instead of a hand-rolled
//! `_gui` event loop.  A `_gui` loop has five structural parts the 1.5B kept
//! dropping one at a time (2026-10-29/30 board); an NXUI script has three,
//! and its document is validated here by the same parser the device runs
//! (`ui_markup::parse`), so a bad document is rejected with the exact
//! `line N: code: detail` the repair prompt needs instead of failing at run
//! time under the port's terse error reporting.
//!
//! The document must be an inline triple-quoted literal: `ui.load_file` or a
//! variable cannot be checked before the script runs.  Pure leaf over
//! `ui_markup`; never panics on any byte input.

#![allow(dead_code)]

use alloc::string::String;

use alloc::vec::Vec;

use super::ui_markup::{parse, Doc, Handler};

/// `s` as a single-quoted Python string literal (2026-11-04 medical final
/// review I6).  `monitor` hands the exact document it policy-checked to
/// `ui.load(...)` instead of re-reading the file with `ui.load_file`, so
/// nothing can swap the file between the check and the run.  Backslash and
/// quote are escaped, `\n`/`\r`/`\t` spelled out, any other control byte
/// `\xNN`; non-ASCII text passes through (`MicroPython` source is UTF-8).
pub fn py_str_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = core::fmt::write(&mut out, format_args!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// The module name the script imported `ui` as (`ui` or its alias).
fn module_name(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    text.lines().find_map(|line| {
        let line = line.trim();
        if line == "import ui" {
            return Some(String::from("ui"));
        }
        let alias = line.strip_prefix("import ui as ")?.trim();
        let ok = !alias.is_empty()
            && alias
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_');
        ok.then(|| String::from(alias))
    })
}

/// True for a script that imports the NXUI binding.
pub fn is_nxui_script(body: &[u8]) -> bool {
    module_name(body).is_some()
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Remove the indentation common to every non-blank line, and a single
/// leading newline (the usual `'''` + newline opening).  Public because
/// `ui_engine::load` applies the same normalization at run time (2026-11-03
/// review: the validator dedented, the runtime did not, so an indented
/// document passed review and then failed with `indent-jump`).
pub fn dedent(doc: &str) -> String {
    let doc = doc.strip_prefix('\n').unwrap_or(doc);
    let indent = doc
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let mut out = String::with_capacity(doc.len());
    for (i, line) in doc.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        // `indent` counts ASCII spaces, so slicing there is a char boundary;
        // a blank line shorter than the indent becomes empty.
        out.push_str(line.get(indent..).unwrap_or(""));
    }
    out
}

/// The document of the first `.load(` whose argument is a triple-quoted
/// literal, dedented.  `None` when there is none (or it is not UTF-8).
pub fn extract_document(body: &[u8]) -> Option<String> {
    let mut at = 0;
    while let Some(p) = find(body, b".load(", at) {
        let mut i = p + b".load(".len();
        while body.get(i).is_some_and(|c| *c == b' ') {
            i += 1;
        }
        // A raw literal (`r'''…'''`, 2026-11-07: the template documents) is
        // read the same way: the document text is taken verbatim either way.
        if matches!(body.get(i), Some(b'r' | b'R')) && matches!(body.get(i + 1), Some(b'\'' | b'"'))
        {
            i += 1;
        }
        for quote in [&b"'''"[..], &b"\"\"\""[..]] {
            if body.get(i..i + 3) == Some(quote) {
                let start = i + 3;
                let end = find(body, quote, start)?;
                let doc = core::str::from_utf8(&body[start..end]).ok()?;
                return Some(dedent(doc));
            }
        }
        at = p + 1;
    }
    None
}

/// What is wrong with an NXUI script, as one actionable sentence for the
/// repair prompt; `None` when it is acceptable.
pub fn nxui_script_problem(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    for banned in ["gui.App(", "gui.Label(", "gui.Button(", "gui.InputField("] {
        if text.contains(banned) {
            return Some(String::from(
                "do not use the `gui.App` widget framework; describe the window in NXUI and load it with `app = ui.load('''<NXUI document>''')`",
            ));
        }
    }
    if let Some(problem) = desktop_import_problem(&text) {
        return Some(problem);
    }
    let Some(doc) = extract_document(body) else {
        return Some(String::from(
            "load the window inline as `app = ui.load('''<NXUI document>''')` (ui.load_file or a variable cannot be checked before it runs)",
        ));
    };
    let parsed = match parse(&doc) {
        Ok(parsed) => parsed,
        Err(e) => {
            // `set:` codes (2026-11-28): say the whole form.  The synthesis
            // prompt does NOT teach `set:` (host eval 2026-11-28: no gain,
            // docs/evidence/2026-11-28-nxui-set-action-eval.md), so the
            // generic hints do not offer it either; these fire only when a
            // script already wrote one.
            let hint = match e.code {
                "bad-handler" => {
                    " (on= must be quit, clear, save:/var/x.txt, append:/var/x.txt or a function name)"
                }
                "bad-set" => {
                    " (write on=set:<id>:<text> where <id> is the #id of another widget in this document)"
                }
                // Host eval 2026-11-28: the 1.5B wrote `on=set:view:left`
                // and left the `view3d #view` line itself out.
                "set-target" => {
                    " (on=set:<id>:<text> needs another widget with that #id in this document: add its line, e.g. `label #out` or `view3d #view`, or use an #id that is there)"
                }
                "set-value" => {
                    " ({value} is the value of a select, toggle, check or input; a button sends fixed text: on=set:<id>:<text>)"
                }
                _ => "",
            };
            return Some(alloc::format!(
                "NXUI document invalid: {}{hint} — fix that line of the document inside ui.load('''...''')",
                e.message()
            ));
        }
    };
    let module = module_name(body).unwrap_or_else(|| String::from("ui"));
    // 0.5B (host eval 2026-11-03): `@app.run()` above a function runs the
    // window at decoration time and then calls None -- a crash the gate
    // used to wave through because `.run()` was present.
    if text
        .lines()
        .any(|l| l.trim_start().starts_with('@') && l.contains(".run("))
    {
        return Some(String::from(
            "call `app.run()` once as the last line, not as a decorator; register handlers with `@app.on('name')`",
        ));
    }
    if !text.contains(".run()") {
        return Some(alloc::format!(
            "call `app.run()` after registering handlers (app = {module}.load('''...'''))"
        ));
    }
    let app = app_variable(&text);
    wiring_problem(&parsed, &text, &app)
}

/// Desktop-Python modules the model reaches for, with the device feature that
/// does the job instead (2026-11-04 host eval, qwen2.5-1.5b: a visitor-badge
/// window imported `barcode.writer` and `PIL` inside a try/except, passed the
/// gate, and would have shown an `ImportError` string instead of a barcode).
/// A denylist, not an allowlist: device modules are loaded on demand by
/// `nexusai_mp.c` and `pip install`, so no fixed list knows them all, while
/// these names are certain to be absent.  The bare `barcode` shim exists
/// (`micropython_port/barcode.py`); only its desktop submodules do not.
const DESKTOP_MODULES: &[(&str, &str)] = &[
    ("PIL", BARCODE_HINT),
    ("qrcode", BARCODE_HINT),
    ("pyqrcode", BARCODE_HINT),
    ("segno", BARCODE_HINT),
    ("reportlab", BARCODE_HINT),
    ("matplotlib", CHART_HINT),
    ("tkinter", TOOLKIT_HINT),
    ("pygame", TOOLKIT_HINT),
    ("PyQt5", TOOLKIT_HINT),
    ("PyQt6", TOOLKIT_HINT),
    ("PySide6", TOOLKIT_HINT),
    ("wx", TOOLKIT_HINT),
    ("kivy", TOOLKIT_HINT),
];
const BARCODE_HINT: &str = "draw it with the NXUI `barcode` widget instead: a `barcode #code \"Code\" format=qr h=200` line in the document, filled by `app.set('code', text)` in a handler";
const CHART_HINT: &str =
    "draw charts on an NXUI `canvas #c h=300 on=paint` with `_gui` calls in the paint handler";
const TOOLKIT_HINT: &str = "this device has no desktop GUI toolkit; describe the window in NXUI and load it with `app = ui.load('''...''')`";

/// The first `import`/`from` statement (at any indent, so a handler's local
/// import counts) naming a module the device does not have.
fn desktop_import_problem(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim_start();
        let names: Vec<&str> = if let Some(rest) = line.strip_prefix("from ") {
            rest.split_whitespace().next().into_iter().collect()
        } else if let Some(rest) = line.strip_prefix("import ") {
            rest.split(',')
                .filter_map(|part| part.split_whitespace().next())
                .collect()
        } else {
            continue;
        };
        for name in names {
            let top = name.split('.').next().unwrap_or(name);
            let hint = if top == "barcode" && name.len() > top.len() {
                Some(BARCODE_HINT)
            } else {
                DESKTOP_MODULES
                    .iter()
                    .find(|(module, _)| *module == top)
                    .map(|(_, hint)| *hint)
            };
            if let Some(hint) = hint {
                return Some(alloc::format!(
                    "module `{name}` does not exist on this device; {hint}"
                ));
            }
        }
    }
    None
}

/// The variable the window is bound to (`app = ui.load(...)` → `app`).
fn app_variable(text: &str) -> String {
    text.lines()
        .find_map(|line| {
            let (lhs, rhs) = line.split_once('=')?;
            rhs.contains(".load(").then(|| String::from(lhs.trim()))
        })
        .filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        .unwrap_or_else(|| String::from("app"))
}

/// Every string literal passed as the first argument of `<app>.<method>(`.
fn literal_args(text: &str, app: &str, method: &str) -> Vec<String> {
    let needle = alloc::format!("{app}.{method}(");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(&needle) {
        let after = rest[at + needle.len()..].trim_start();
        if let Some(quote) = after.chars().next().filter(|c| *c == '\'' || *c == '"') {
            if let Some(end) = after[1..].find(quote) {
                out.push(String::from(&after[1..=end]));
            }
        }
        rest = &rest[at + needle.len()..];
    }
    out
}

/// Small-model wiring mistakes (host eval 2026-11-03, qwen2.5-0.5b): each
/// passed the old gate and failed only when the operator pressed a button.
/// A widget whose handler names Python code nobody wrote does nothing; a
/// handler no widget names never runs; `app.set('todo', ...)` on a missing
/// id raises at run time.  Named here so the repair prompt can fix them.
fn wiring_problem(doc: &Doc, text: &str, app: &str) -> Option<String> {
    let mut wanted: Vec<(String, String)> = Vec::new();
    for idx in 0..doc.nodes.len() {
        if let Some(Handler::Python(name)) = doc.handler(idx) {
            let node = &doc.nodes[idx];
            let label = if node.text.is_empty() {
                node.id.clone()
            } else {
                node.text.clone()
            };
            wanted.push((label, String::from(name)));
        }
    }
    let defined = literal_args(text, app, "on");
    for (label, name) in &wanted {
        if !defined.iter().any(|d| d == name) {
            return Some(alloc::format!(
                "'{label}' calls Python handler '{name}' but the script has no @{app}.on('{name}') function; add it, or give that widget on=quit, on=clear, on=save:/var/x.txt or on=append:/var/x.txt"
            ));
        }
    }
    for name in &defined {
        if name == "quit" || name == "clear" {
            return Some(alloc::format!(
                "'{name}' is built in: delete the @{app}.on('{name}') function and give the widget on={name} (a button named \"{name}\" already does this)"
            ));
        }
        // A widget whose id IS this handler's name but whose on= is a builtin
        // (the 0.5B wants both: `button "Add" on=append:...` + `@app.on('add')`).
        let shadowed = doc
            .nodes
            .iter()
            .find(|n| n.id == *name && n.attr("on").is_some());
        if let (Some(node), true) = (shadowed, name != "error") {
            let label = if node.text.is_empty() {
                node.id.as_str()
            } else {
                node.text.as_str()
            };
            let on = node.attr("on").unwrap_or("");
            // A `set:` already does the whole job (review 2026-11-28): the
            // old advice put "remove that on=" first and sent the model back
            // to a Python handler.
            if on.starts_with("set:") {
                return Some(alloc::format!(
                    "handler '{name}' is never called: '{label}' already does on={on} with no Python; delete the {name} function"
                ));
            }
            return Some(alloc::format!(
                "handler '{name}' is never called: '{label}' already does on={on}; remove that on= to call {name}() instead (save inside it if needed), or delete the {name} function"
            ));
        }
        if name != "error" && !wanted.iter().any(|(_, w)| w == name) {
            let mut called: Vec<&str> = wanted.iter().map(|(_, w)| w.as_str()).collect();
            called.dedup();
            let called = if called.is_empty() {
                String::from("none")
            } else {
                called.join(", ")
            };
            return Some(alloc::format!(
                "handler '{name}' is never called: no widget has on={name} or the id {name} (widgets call: {called})"
            ));
        }
    }
    let ids: Vec<&str> = doc
        .nodes
        .iter()
        .map(|n| n.id.as_str())
        .filter(|id| !id.is_empty())
        .collect();
    for method in ["set", "get", "rect", "focus"] {
        for id in literal_args(text, app, method) {
            if doc.find(&id).is_none() {
                return Some(alloc::format!(
                    "{app}.{method}('{id}') names no widget: the document has no #{id} (ids: {})",
                    ids.join(", ")
                ));
            }
        }
    }
    None
}

/// Remove `value=` attributes whose value is empty (`value=` or `value=""`)
/// from one document line.
fn drop_empty_values(line: &str) -> String {
    let mut out = String::from(line);
    for empty in [" value=\"\"", " value="] {
        while let Some(at) = out.find(empty) {
            let end = at + empty.len();
            if matches!(out.as_bytes().get(end).copied(), None | Some(b' ')) {
                out.replace_range(at..end, "");
            } else {
                break;
            }
        }
    }
    out
}

/// Generated windows save under `/var/` only (owner decision 2026-12-06,
/// the same rule `py_names::save_paths_to_var` applies to plain scripts):
/// the path of an `on=save:` / `on=append:` action on one document line
/// that is not under `/var/` becomes `/var/<file name>` — a bare name, a
/// `./` path, and the other writable roots `/rec/` and `/sandbox/` alike.
/// `src=` paths are reads and stay as written.  Applied to model-written
/// documents only; templates and paths the operator states are not touched.
fn force_var_save_paths(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    let mut rest = line;
    loop {
        let hit = ["on=save:", "on=append:"]
            .iter()
            .filter_map(|k| rest.find(k).map(|at| at + k.len()))
            .min();
        let Some(start) = hit else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let path = &tail[..end];
        let name = path.rsplit('/').next().unwrap_or("");
        // `/var/../etc/x.txt` is not under /var/; a path that ENDS in `.` or
        // `..` names no file and is left for the validator to refuse.
        let under_var = path.starts_with("/var/") && !path.split('/').any(|seg| seg == "..");
        if under_var || name.is_empty() || name == "." || name == ".." {
            out.push_str(path);
        } else {
            out.push_str("/var/");
            out.push_str(name);
        }
        rest = &tail[end..];
    }
}

/// Delete every `@app.on('<name>')` function whose widget `#<name>` already
/// carries an explicit `on=` action (2026-11-28).  The engine runs the
/// widget's own action, so that function can never be called, and
/// `wiring_problem` rejects the script for it.  Host eval 2026-11-28
/// (`tools/local_synth_eval`, 14 tasks, 3 attempts): Qwen2.5-Coder-1.5B,
/// Qwen3-4B, Granite 4.0 Micro and MiniCPM5-2B each wrote this and then
/// repeated the same script after the repair feedback; removing the dead
/// function was worth +2 to +3 tasks on each (no change on Qwen2.5-1.5B,
/// which does not make the mistake).  Removing code that cannot run changes
/// no behaviour.  A handler that NO widget names is left for the gate: there
/// the model meant something the document does not do, and accepting it
/// would hide a wrong app.  `error` is the engine's own hook and is kept.
fn drop_shadowed_handlers(lines: &mut Vec<String>, app: &str) -> bool {
    let joined = lines.join("\n");
    let Some(doc) = extract_document(joined.as_bytes()) else {
        return false;
    };
    let Ok(doc) = parse(&doc) else {
        return false;
    };
    let shadowed = |name: &str| {
        name != "error"
            && doc
                .nodes
                .iter()
                .any(|n| n.id == name && n.attr("on").is_some())
    };
    let indent_of = |l: &str| l.len() - l.trim_start().len();
    let prefix = alloc::format!("@{app}.on(");
    let mut changed = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        let name = line
            .strip_prefix(prefix.as_str())
            .and_then(|r| r.strip_suffix(')'))
            .map(str::trim)
            .and_then(|r| {
                r.strip_prefix('\'')
                    .and_then(|r| r.strip_suffix('\''))
                    .or_else(|| r.strip_prefix('"').and_then(|r| r.strip_suffix('"')))
            });
        let is_def = lines
            .get(i + 1)
            .is_some_and(|l| l.trim_start().starts_with("def "));
        if let (Some(name), true) = (name, is_def) {
            if shadowed(name) {
                let indent = indent_of(&lines[i]);
                let mut end = i + 2;
                while end < lines.len()
                    && (lines[end].trim().is_empty() || indent_of(&lines[end]) > indent)
                {
                    end += 1;
                }
                // Keep the blank lines that separated it from what follows.
                while end > i + 2 && lines[end - 1].trim().is_empty() {
                    end -= 1;
                }
                lines.drain(i..end);
                changed = true;
                continue;
            }
        }
        i += 1;
    }
    changed
}

/// Repair the mechanical omissions a small model makes, before review
/// (2026-11-03, designed for the 0.5B: host eval showed ten of its failed
/// attempts were a missing `import _os`, an empty `value=`, or `app.run()`
/// written as a decorator or left out).  Deterministic, and it only ever
/// adds imports of the two OS bindings the prompt documents, drops empty
/// `value=` attributes inside the NXUI document, and places one
/// `app.run()` last; since 2026-11-28 it also deletes handler functions a
/// widget's built-in `on=` shadows (`drop_shadowed_handlers`).  The result is still reviewed and security-scanned in
/// full, like `py_names::alias_gui_to_native`'s rewrite.  `None` when
/// nothing changes (or the body is not an NXUI script).
pub fn normalize(body: &[u8]) -> Option<Vec<u8>> {
    if !is_nxui_script(body) {
        return None;
    }
    let text = core::str::from_utf8(body).ok()?;
    let app = app_variable(text);
    let mut lines: Vec<String> = text.split('\n').map(String::from).collect();
    let mut changed = false;

    let before = lines.len();
    lines.retain(|l| !(l.trim_start().starts_with('@') && l.contains(".run(")));
    changed |= lines.len() != before;

    // Empty value= attributes, on document lines only.
    let mut quote: Option<&str> = None;
    for line in &mut lines {
        match quote {
            Some(q) => {
                if line.contains(q) {
                    quote = None;
                } else {
                    let fixed = force_var_save_paths(&drop_empty_values(line));
                    if fixed != *line {
                        *line = fixed;
                        changed = true;
                    }
                }
            }
            None => {
                for q in ["\'\'\'", "\"\"\""] {
                    if let Some(at) = line.find(&alloc::format!(".load({q}")) {
                        // A document closed on the same line has no body lines.
                        if !line[at + 6 + 3..].contains(q) {
                            quote = Some(q);
                        }
                    }
                }
            }
        }
    }

    changed |= drop_shadowed_handlers(&mut lines, &app);

    let ui_line = lines.iter().position(|l| {
        let t = l.trim();
        t == "import ui" || t.starts_with("import ui as ")
    })?;
    let mut insert_at = ui_line + 1;
    for module in ["_os", "_firewall"] {
        let used = text.contains(&alloc::format!("{module}."));
        let imported = lines
            .iter()
            .any(|l| l.trim() == alloc::format!("import {module}"));
        if used && !imported {
            lines.insert(insert_at, alloc::format!("import {module}"));
            insert_at += 1;
            changed = true;
        }
    }

    let has_run = lines.iter().any(|l| {
        let t = l.trim();
        t.contains(".run()") && !t.starts_with('@')
    });
    if !has_run {
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        lines.push(alloc::format!("{app}.run()"));
        lines.push(String::new());
        changed = true;
    }
    changed.then(|| lines.join("\n").into_bytes())
}

/// Balanced `(`/`)` outside string literals, for the generated-script review
/// (cli.rs Check 2).  Triple-quoted strings are single delimiters
/// (2026-11-03 review: the old scan toggled on each quote of `\'\'\'`, so an
/// apostrophe in an NXUI label such as `"Today's vitals"` flipped it into a
/// string and hid the closing `)` of `ui.load(`).  `#` comments are skipped.
pub fn python_parens_balanced(body: &[u8]) -> bool {
    let mut depth: i64 = 0;
    let mut i = 0usize;
    // Open quote: (byte, triple).
    let mut quote: Option<(u8, bool)> = None;
    while i < body.len() {
        let c = body[i];
        match quote {
            Some((q, triple)) => {
                if c == b'\\' {
                    i += 2;
                    continue;
                }
                if c == q {
                    if !triple {
                        quote = None;
                    } else if body.get(i..i + 3) == Some(&[q, q, q][..]) {
                        quote = None;
                        i += 3;
                        continue;
                    }
                }
                if c == b'\n' && !triple {
                    quote = None;
                }
            }
            None => match c {
                b'#' => {
                    while i < body.len() && body[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                b'\'' | b'"' => {
                    let triple = body.get(i..i + 3) == Some(&[c, c, c][..]);
                    quote = Some((c, triple));
                    if triple {
                        i += 3;
                        continue;
                    }
                }
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    depth == 0
}
