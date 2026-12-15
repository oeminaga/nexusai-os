"""Host port of the acceptance gates a generated script must pass on device.

Mirrors, in order:
  1. `gui_generated_script_is_compatible`  (src/kernel/cli.rs)
  2. the positional-only C binding contract (micropython_port/nexusai_mp.c)
  3. Python syntax, which the board reaches as a MicroPython SyntaxError

This is deliberately at least as strict as the kernel: the kernel catches
wrong-arity and unknown-attribute calls at RUNTIME (as TypeError /
AttributeError fed back into the repair loop), while this catches them
statically, so a harness PASS is a conservative lower bound.

What it CANNOT catch: a script that is valid `_gui` code but the wrong app --
see `example_echo` for a heuristic on that failure mode.
"""

from __future__ import annotations

import os as _os_mod
import sys as _sys_mod
_sys_mod.path.insert(0, _os_mod.path.dirname(_os_mod.path.dirname(_os_mod.path.abspath(__file__))))
import nxui_check  # noqa: E402  (tools/nxui_check.py)
TRIPLE_SQ = "'" * 3
TRIPLE_DQ = '"' * 3
import ast
import builtins
import re

from . import gui_api

# Mirrors the `forbidden` table in `gui_generated_script_is_compatible`.
_FORBIDDEN_SUBSTRINGS = [
    ("gui.app(", "gui.App widget framework"),
    ("app.run(", "gui.App widget framework"),
    ("gui.label(", "gui.App widget framework"),
    ("gui.button(", "gui.App widget framework"),
    ("gui.inputfield(", "gui.App widget framework"),
    ("gui.textfield(", "gui.TextField"),
    ("gui.input(", "gui.Input"),
    ("win.show(", "win.show"),
    ("gui.run(", "gui.run"),
    ("onclick=", "onclick="),
    ("on_click=", "on_click="),
    (".get_text(", ".get_text"),
    (".set_text(", ".set_text"),
    (".get()", ".get()"),
    (".set(", ".set("),
]

# The security scan is PARSED out of `security_scan_generated_python`
# (src/kernel/cli.rs) rather than retyped, exactly as prompts.py does for the
# prompt literals -- a hand-kept copy drifts, and a mirror that is stricter
# than the kernel reports failures the board would never produce.  These are
# needles to MATCH in generated text: nothing here is ever executed, and this
# module neither imports nor calls eval/exec itself.
#
# `chr(` is no longer among them (2026-09-13): keyboard input on the device is
# raw keycodes, so every text-input GUI must map codes to characters, and the
# trusted `CONSOLE_GUI_NATIVE_TEXT_APP` exemplar itself uses chr() nine times.
# See the "Obfuscation tricks" comment in cli.rs.
def _security_substrings() -> list[tuple[str, str]]:
    from . import prompts

    return [(pattern, reason) for _tag, pattern, reason in prompts.security_rules()]


_SECURITY_SUBSTRINGS = _security_substrings()


# The full structural contract, mirroring `GUI_STRUCTURAL_CONTRACT` in cli.rs.
# Repair feedback restates ALL of these every time; see `missing_structural`.
STRUCTURAL_CONTRACT = [
    "`import _gui`",
    "`_gui.pop_key()` in a `while` loop, ESC (1) exits",
    "`_gui.advance_frame()` when `pop_key()` is None",
    "`_gui.begin_frame()`/`_gui.end_frame()` around drawing",
]


def missing_structural(body: str) -> list[str]:
    """Every unmet structural `_gui` requirement, not just the first.

    Mirrors `gui_missing_structural_requirements` in cli.rs. `gui_compatible`
    below early-returns one reason, which is what the device prints -- but
    repair feedback built from a single reason makes the model satisfy that
    one constraint and drop the others. Board 2026-09-14 burned all three
    attempts on one request that way: busy-spin (it had pop_key) -> missing
    rendering (had pop_key and advance_frame) -> missing input loop (lost
    pop_key). Enumerating keeps repairs monotone.
    """
    if is_nxui(body):
        return []  # NXUI scripts have their own three-part contract
    low = body.lower()
    out: list[str] = []
    if "import _gui" not in low:
        out.append("`import _gui`")
    if "_gui.pop_key(" not in low:
        out.append("`_gui.pop_key()` in a `while` loop, ESC (1) exits")
    if "_gui.advance_frame(" not in low and "_gui.idle_wait(" not in low:
        out.append("`_gui.advance_frame()` when `pop_key()` is None")
    if "_gui.end_frame(" not in low:
        out.append("`_gui.begin_frame()`/`_gui.end_frame()` around drawing")
    return out


def is_nxui(body: str) -> bool:
    """Mirror of `nxui_script::is_nxui_script`."""
    return any(
        line.strip() == "import ui" or line.strip().startswith("import ui as ")
        for line in body.splitlines()
    )


def _nxui_document(body: str) -> str | None:
    """Mirror of `nxui_script::extract_document`."""
    at = 0
    while True:
        p = body.find(".load(", at)
        if p < 0:
            return None
        i = p + len(".load(")
        while i < len(body) and body[i] == " ":
            i += 1
        # A raw literal (`r'''`), as the kernel reads it since 2026-11-07: the
        # builtin templates use it, and so does a script edited from one.
        if body[i : i + 1] in ("r", "R") and body[i + 1 : i + 2] in ("'", '"'):
            i += 1
        for quote in (TRIPLE_SQ, TRIPLE_DQ):
            if body.startswith(quote, i):
                end = body.find(quote, i + 3)
                if end < 0:
                    return None
                doc = body[i + 3 : end]
                if doc.startswith("\n"):
                    doc = doc[1:]
                lines = doc.split("\n")
                indents = [len(l) - len(l.lstrip(" ")) for l in lines if l.strip()]
                cut = min(indents) if indents else 0
                return "\n".join(l[cut:] for l in lines)
        at = p + 1


# Mirror of `nxui_script::DESKTOP_MODULES` (2026-11-04): desktop-Python
# modules certain to be absent on the device, each with the device feature
# that does the job.  `barcode` itself is a device shim; its submodules are not.
_BARCODE_HINT = (
    "draw it with the NXUI `barcode` widget instead: a `barcode #code \"Code\" format=qr h=200` line"
    " in the document, filled by `app.set('code', text)` in a handler"
)
_CHART_HINT = "draw charts on an NXUI `canvas #c h=300 on=paint` with `_gui` calls in the paint handler"
_TOOLKIT_HINT = (
    "this device has no desktop GUI toolkit; describe the window in NXUI and load it with `app = ui.load("
    + "\'\'\'...\'\'\')`"
)
_DESKTOP_MODULES = {
    **dict.fromkeys(("PIL", "qrcode", "pyqrcode", "segno", "reportlab"), _BARCODE_HINT),
    "matplotlib": _CHART_HINT,
    **dict.fromkeys(("tkinter", "pygame", "PyQt5", "PyQt6", "PySide6", "wx", "kivy"), _TOOLKIT_HINT),
}


def _desktop_import_problem(body: str) -> str | None:
    """Mirror of `nxui_script::desktop_import_problem`."""
    for line in body.splitlines():
        line = line.lstrip()
        if line.startswith("from "):
            names = line[5:].split()[:1]
        elif line.startswith("import "):
            names = [p.split()[0] for p in line[7:].split(",") if p.split()]
        else:
            continue
        for name in names:
            top = name.split(".")[0]
            hint = _BARCODE_HINT if top == "barcode" and name != top else _DESKTOP_MODULES.get(top)
            if hint is not None:
                return f"module `{name}` does not exist on this device; {hint}"
    return None


def nxui_problem(body: str) -> str | None:
    """Mirror of `nxui_script::nxui_script_problem`: the kernel's acceptance
    of an `import ui` GUI script.  The document is validated by
    tools/nxui_check.py, itself held to the kernel parser by tests/fixtures/nxui/."""
    for banned in ("gui.App(", "gui.Label(", "gui.Button(", "gui.InputField("):
        if banned in body:
            return "do not use the `gui.App` widget framework"
    desktop = _desktop_import_problem(body)
    if desktop is not None:
        return desktop
    doc = _nxui_document(body)
    if doc is None:
        return "load the window inline as `app = ui.load(" + TRIPLE_SQ + "<NXUI document>" + TRIPLE_SQ + ")`"
    err = nxui_check.check(doc)
    if err is not None:
        line, code, detail = err
        # Mirror of the `set:` hints in nxui_script::nxui_script_problem.
        hint = {
            "bad-set": " (write on=set:<id>:<text> where <id> is the #id of another widget in this document)",
            "set-target": " (on=set:<id>:<text> needs another widget with that #id in this document: add its line, e.g. `label #out` or `view3d #view`, or use an #id that is there)",
            "set-value": " ({value} is the value of a select, toggle, check or input; a button sends fixed text: on=set:<id>:<text>)",
        }.get(code, "")
        return f"NXUI document invalid: line {line}: {code}: {detail}{hint}"
    if re.search(r"(?<![\w.])input\s*\(", body):
        return "GUI scripts cannot use terminal input()"
    if any(l.lstrip().startswith("@") and ".run(" in l for l in body.splitlines()):
        return "call `app.run()` once as the last line, not as a decorator"
    if ".run()" not in body:
        return "call `app.run()` after registering handlers"
    return _wiring_problem(nxui_check.parse(doc), body)


def _python_handlers(nodes) -> list[tuple[str, str]]:
    """(widget label, Python handler) per widget; mirror of Doc::handler."""
    out = []
    for n in nodes:
        on = next((v for k, v in n["attrs"] if k == "on"), None)
        if on is None and n["kind"] in nxui_check.DEFAULT_HANDLER_KINDS and n["id"]:
            on = n["id"]
        if on is None or on in ("quit", "clear") or on.startswith(("save:", "append:", "set:")):
            continue
        out.append((n["text"] or n["id"], on))
    return out


def _literal_args(body: str, app: str, method: str) -> list[str]:
    return re.findall(re.escape(app + "." + method + "(") + r"\s*['\"]([^'\"]*)['\"]", body)


def _wiring_problem(nodes, body: str) -> str | None:
    """Mirror of `nxui_script::wiring_problem`."""
    m = re.search(r"^\s*(\w+)\s*=.*\.load\(", body, re.M)
    app = m.group(1) if m else "app"
    wanted = _python_handlers(nodes)
    defined = _literal_args(body, app, "on")
    for label, name in wanted:
        if name not in defined:
            return f"'{label}' calls Python handler '{name}' but the script has no @{app}.on('{name}') function"
    called = [w for _, w in wanted]
    for name in defined:
        shadow = next((n for n in nodes if n["id"] == name and any(k == "on" for k, _ in n["attrs"])), None)
        if shadow is not None and name != "error":
            on = next(v for k, v in shadow["attrs"] if k == "on")
            if on.startswith("set:"):
                return f"handler '{name}' is never called: '{shadow['text'] or name}' already does on={on} with no Python; delete the {name} function"
            return f"handler '{name}' is never called: '{shadow['text'] or name}' already does on={on}; remove that on= to call {name}() instead"
        if name != "error" and name not in called:
            return f"handler '{name}' is never called (widgets call: {', '.join(called) or 'none'})"
    ids = {n["id"] for n in nodes if n["id"]}
    for method in ("set", "get", "rect"):
        for wid in _literal_args(body, app, method):
            if wid not in ids:
                return f"{app}.{method}('{wid}') names no widget (ids: {', '.join(sorted(ids))})"
    return None


def gui_compatible(body: str) -> str | None:
    """Return the kernel's rejection reason, or None if the script is accepted."""
    if is_nxui(body):
        return nxui_problem(body)
    low = body.lower()
    if "import _gui" not in low:
        return "missing `import _gui`"
    if "_gui.pop_key(" not in low:
        return "missing input loop (_gui.pop_key)"
    if "_gui.end_frame(" not in low:
        return "missing rendering (_gui.end_frame)"
    if re.search(r"(?<![\w.])input\s*\(", body):
        return "GUI scripts cannot use terminal input()"
    for pat, hint in _FORBIDDEN_SUBSTRINGS:
        if pat in low:
            return f"forbidden pattern: {hint}"
    return None


def security_blocked(body: str) -> list[str]:
    """Patterns the on-device security scan rejects before execution."""
    low = body.lower()
    return [why for pat, why in _SECURITY_SUBSTRINGS if pat in low]


def runtime_call_errors(body: str) -> list[str]:
    """Statically predict the AttributeError/TypeError the C bindings would raise."""
    try:
        tree = ast.parse(body)
    except SyntaxError:
        return []
    errs = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        f = node.func
        if not (
            isinstance(f, ast.Attribute)
            and isinstance(f.value, ast.Name)
            and f.value.id == "_gui"
        ):
            continue
        if f.attr not in gui_api.NAME_ARITY:
            errs.append(f"AttributeError: _gui.{f.attr} does not exist")
            continue
        lo, hi = gui_api.NAME_ARITY[f.attr]
        if node.keywords:
            errs.append(
                f"TypeError: _gui.{f.attr}() given keyword args "
                "(the C bindings are positional-only)"
            )
        n = len(node.args)
        if not lo <= n <= hi:
            want = str(lo) if lo == hi else f"{lo}..{hi}"
            errs.append(f"TypeError: _gui.{f.attr}() takes {want} args, called with {n}")
    return sorted(set(errs))



# Names the device's MicroPython provides without a definition.  Anything used
# but neither bound in the script nor listed here raises NameError on the first
# frame.  Kept deliberately GENEROUS: a name wrongly listed here costs a missed
# detection, while a name wrongly omitted rejects a working script.
# NB: `dir(__builtins__)` is wrong here -- inside an imported module
# `__builtins__` is the builtins *dict*, so dir() returns dict methods and
# `open`/`len`/`print` all read as undefined.  Import the module explicitly.
_MP_BUILTINS = frozenset(dir(builtins)) | frozenset(
    (
        "const",
        "micropython",
        "__name__",
        "__file__",
        "__debug__",
    )
)


def _scope_bindings(node) -> set[str]:
    """Names bound DIRECTLY in this scope — not inside nested function bodies.

    A nested function contributes only its own name; its locals belong to it.
    """
    bound: set[str] = set()
    aug_targets = {
        id(n.target)
        for n in ast.walk(node)
        if isinstance(n, ast.AugAssign) and isinstance(n.target, ast.Name)
    }

    def own(n) -> bool:
        return True

    for child in ast.iter_child_nodes(node):
        for sub in _walk_own_scope(child):
            if id(sub) in aug_targets:
                continue  # `buf += c` READS buf; it is not a binding
            if isinstance(sub, ast.Name) and isinstance(sub.ctx, (ast.Store, ast.Del)):
                bound.add(sub.id)
            elif isinstance(sub, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                bound.add(sub.name)
            elif isinstance(sub, (ast.Import, ast.ImportFrom)):
                for alias in sub.names:
                    bound.add((alias.asname or alias.name).split(".")[0])
            elif isinstance(sub, (ast.Global, ast.Nonlocal)):
                bound.update(sub.names)
            elif isinstance(sub, ast.ExceptHandler) and sub.name:
                bound.add(sub.name)
    return bound


def _walk_own_scope(node):
    """Yield node and descendants, NOT descending into nested function bodies."""
    yield node
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)):
        return
    for child in ast.iter_child_nodes(node):
        yield from _walk_own_scope(child)


def _params_of(fn) -> set[str]:
    a = fn.args
    names = {
        arg.arg for arg in list(a.posonlyargs) + list(a.args) + list(a.kwonlyargs)
    }
    if a.vararg:
        names.add(a.vararg.arg)
    if a.kwarg:
        names.add(a.kwarg.arg)
    return names


def _globals_declared(tree) -> set[str]:
    return {
        n for node in ast.walk(tree) if isinstance(node, (ast.Global, ast.Nonlocal))
        for n in node.names
    }


def undefined_names(body: str) -> list[str]:
    """NameErrors the script would raise, predicted statically.

    Mirrors `first_undefined_name_reason` (src/kernel/py_names.rs), including
    its SCOPE awareness: a name bound only as another function's local is not
    visible here.  That is the 2026-09-15 board failure -- `gui()` assigned
    `buf`/`msg`, `draw()` read them, and a flat "bound anywhere" rule called
    them defined while `draw()` raised NameError on the first frame.

    Resolution is flow-INSENSITIVE within a scope on purpose: a name assigned
    later in the same scope counts as bound.  This gate rejects scripts, so
    refusing one that would have run is the expensive direction.
    """
    try:
        tree = ast.parse(body)
    except SyntaxError:
        return []

    module_bound = _scope_bindings(tree) | _globals_declared(tree) | _MP_BUILTINS
    missing: list[str] = []

    def check_scope(node, visible: set[str]) -> None:
        for child in ast.iter_child_nodes(node):
            for sub in _walk_own_scope(child):
                if isinstance(sub, ast.AugAssign) and isinstance(sub.target, ast.Name):
                    if sub.target.id not in visible:
                        missing.append(sub.target.id)
                elif isinstance(sub, ast.Name) and isinstance(sub.ctx, ast.Load):
                    if sub.id not in visible:
                        missing.append(sub.id)
        # Recurse into functions defined IN this scope.  `_walk_own_scope`
        # stops at a nested def, so it yields the def node without its body --
        # using `ast.walk` here would yield `node` itself and recurse forever.
        for child in ast.iter_child_nodes(node):
            for sub in _walk_own_scope(child):
                if isinstance(sub, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    inner = visible | _params_of(sub) | _scope_bindings(sub)
                    check_scope(sub, inner)

    check_scope(tree, module_bound)
    seen: set[str] = set()
    ordered = []
    for n in missing:
        if n not in seen:
            seen.add(n)
            ordered.append(n)
    return ordered


def check(body: str, gui: bool) -> list[str]:
    """All problems, most structural first. Empty list == the board would run it."""
    problems: list[str] = []
    try:
        compile(body, "<generated>", "exec")
    except SyntaxError as e:
        problems.append(f"SyntaxError: line {e.lineno}: {e.msg}")
    if gui:
        reason = gui_compatible(body)
        if reason:
            # Structural misses are enumerated in full so the repair loop can
            # feed back the whole checklist (see `missing_structural`); any
            # other rejection (forbidden pattern, terminal input()) is a
            # "remove X" and does not cycle, so one reason is enough.
            structural = missing_structural(body)
            if structural:
                problems.extend("gate: missing " + m for m in structural)
            else:
                problems.append("gate: " + reason)
        problems.extend(runtime_call_errors(body))
    for name in undefined_names(body):
        problems.append(f"NameError: `{name}` is used but never defined")
    problems.extend("security: " + s for s in security_blocked(body))
    return problems


def example_echo(body: str, task_name: str) -> bool:
    """Heuristic for "valid code, wrong app": the model copied the prompt's example.

    No gate on the device detects this -- a counter app titled 'Notes' that
    saves to /var/notes.txt passes every check and is still not what was asked.
    """
    if task_name == "notes":
        return False
    title = re.search(r"draw_text\([^,]+,\s*[^,]+,\s*'([^']*)'", body)
    # NXUI copies of the notes example (2026-11-03: the 0.5B renamed the
    # window and kept the note input + "Typed N characters" handler).
    nxui_copy = "#note" in body and "characters" in body
    return (
        "/var/notes.txt" in body
        or nxui_copy
        or (title is not None and title.group(1) == "Notes")
    )



def _few_shot_example() -> str:
    """The runnable skeleton embedded in the local GUI system instruction.

    Parsed out of the live instruction (never retyped) so it cannot drift from
    what the model is actually shown.  Returns "" if the marker moves, which
    the caller treats as "nothing to assert" rather than a failure.
    """
    from . import prompts

    instr = prompts.system_instruction(gui=True)
    marker = "Working example"
    if marker not in instr:
        return ""
    tail = instr[instr.index(marker) :]
    if "\n" not in tail:
        return ""
    return tail[tail.index("\n") + 1 :]

def selfcheck() -> list[str]:
    """Contradiction checks that need no model and no board.

    The invariant that matters: **the exemplar must pass the gate that judges
    its imitations.**  `CONSOLE_GUI_NATIVE_TEXT_APP` is what the synthesis
    prompt tells the model to copy, but it is executed as a trusted builtin
    and so never meets the security scan itself.  When a scan rule matches
    the exemplar, every faithful imitation of it is rejected and the repair
    loop cannot converge -- the model is being asked to copy something the
    gate forbids.  That is exactly how `chr(` cost three attempts and a
    failed synthesis on 2026-09-13.

    Returns a list of contradiction descriptions; empty means consistent.
    """
    from . import prompts

    problems = []
    template = prompts.trusted_gui_template()

    for tag, pattern, reason in prompts.security_rules():
        if pattern.lower() in template.lower():
            problems.append(
                f"security rule [{tag}] {pattern!r} ({reason}) matches the trusted "
                f"GUI exemplar CONSOLE_GUI_NATIVE_TEXT_APP -- every imitation of "
                f"the exemplar will be BLOCKED and no repair can succeed"
            )

    reason = gui_compatible(template)
    if reason is not None:
        problems.append(f"gui-compat gate rejects the trusted GUI exemplar: {reason}")

    # Same invariant, applied to the undefined-name gate.  Both the exemplar
    # AND the few-shot example embedded in the system instruction must survive
    # it: the example is literally what the model is told to copy, so a gate
    # that flags a name the example leaves undefined would make every faithful
    # imitation unsatisfiable -- the `chr(` failure mode, one gate over.
    for label, text in (
        ("trusted GUI exemplar CONSOLE_GUI_NATIVE_TEXT_APP", template),
        ("few-shot example in the local GUI system instruction", _few_shot_example()),
    ):
        if not text:
            continue
        missing = undefined_names(text)
        if missing:
            problems.append(
                f"undefined-name gate flags {', '.join(repr(m) for m in missing)} in the "
                f"{label} -- the model is told to copy something the gate rejects"
            )

    # NXUI-first GUI synthesis (2026-11-03): the example the model copies
    # must be an NXUI script, and it must pass the NXUI acceptance path --
    # otherwise the model is taught the old five-part `_gui` loop it kept
    # breaking, or taught something the gate refuses.
    example = _few_shot_example()
    # The fragment holds several examples (2026-11-03, for the 0.5B); judge
    # each on its own, as the gate judges one script.
    parts = [p for p in re.split(r"(?m)^(?=import ui$)", example) if p.strip()]
    for part in parts[1:]:
        reason = gui_compatible(part)
        if reason is not None:
            problems.append(f"gate rejects an NXUI few-shot example: {reason}")
    example = parts[0] if parts else example
    if example and not is_nxui(example):
        problems.append(
            "the GUI few-shot example is not an NXUI script (`import ui`, "
            "`app = ui.load('''...''')`, `app.run()`) -- the model is taught the old `_gui` loop"
        )
    elif example:
        reason = gui_compatible(example)
        if reason is not None:
            problems.append(f"gate rejects the NXUI few-shot example: {reason}")

    # Prompt literals that no longer exist in cli.rs: the harness and the
    # kernel disagree about what the model is actually told.
    problems.extend(prompts.DRIFT)

    # The mirror is parsed from cli.rs so it cannot drift by construction --
    # but assert the parse actually found the table, or every security check
    # in this harness would silently pass everything.
    if len(_SECURITY_SUBSTRINGS) < 20:
        problems.append(
            f"only {len(_SECURITY_SUBSTRINGS)} security rules parsed out of cli.rs -- "
            f"the rule-table parser has broken and the harness is scanning nothing"
        )

    return problems


def normalize(body: str) -> str:
    """Mirror of `nxui_script::normalize` (applied by the kernel's sanitizer
    before review): add missing `import _os`/`import _firewall`, drop empty
    `value=` inside the document, make `app.run()` a single final call, delete
    handlers a widget's built-in on= shadows."""
    if not is_nxui(body):
        return body
    m = re.search(r"^\s*(\w+)\s*=.*\.load\(", body, re.M)
    app = m.group(1) if m else "app"
    lines = [l for l in body.split("\n") if not (l.lstrip().startswith("@") and ".run(" in l)]
    quote = None
    for i, line in enumerate(lines):
        if quote:
            if quote in line:
                quote = None
            else:
                fixed = line
                for empty in (' value=""', " value="):
                    while True:
                        at = fixed.find(empty)
                        if at < 0:
                            break
                        end = at + len(empty)
                        if end < len(fixed) and fixed[end] != " ":
                            break
                        fixed = fixed[:at] + fixed[end:]
                lines[i] = fixed
        else:
            for q in (TRIPLE_SQ, TRIPLE_DQ):
                at = line.find(".load(" + q)
                if at >= 0 and q not in line[at + 9 :]:
                    quote = q
    lines = drop_shadowed_handlers("\n".join(lines)).split("\n")
    ui = next((i for i, l in enumerate(lines) if l.strip() == "import ui" or l.strip().startswith("import ui as ")), None)
    if ui is None:
        return body
    at = ui + 1
    for mod in ("_os", "_firewall"):
        if mod + "." in body and not any(l.strip() == "import " + mod for l in lines):
            lines.insert(at, "import " + mod)
            at += 1
    if not any(".run()" in l and not l.strip().startswith("@") for l in lines):
        while lines and not lines[-1].strip():
            lines.pop()
        lines += [app + ".run()", ""]
    return "\n".join(lines)


def drop_shadowed_handlers(body: str) -> str:
    """Mirror of `nxui_script::drop_shadowed_handlers` (2026-11-28): delete
    every `@app.on('<name>')` function whose widget `#<name>` already carries
    an explicit `on=` action.  That function can never run, and
    `_wiring_problem` rejects the script for it.  A handler no widget names
    at all is NOT touched: there the model meant something the document does
    not do, and passing it would hide a wrong app."""
    if not is_nxui(body):
        return body
    doc = _nxui_document(body)
    if doc is None or nxui_check.check(doc) is not None:
        return body
    nodes = nxui_check.parse(doc)
    m = re.search(r"^\s*(\w+)\s*=.*\.load\(", body, re.M)
    app = m.group(1) if m else "app"
    shadowed = {
        n["id"] for n in nodes if n["id"] and n["id"] != "error" and any(k == "on" for k, _ in n["attrs"])
    }
    lines = body.split("\n")
    out, i = [], 0
    while i < len(lines):
        dm = re.match(r"^(\s*)@" + re.escape(app) + r"\.on\(\s*['\"]([^'\"]*)['\"]\s*\)\s*$", lines[i])
        if dm and dm.group(2) in shadowed and i + 1 < len(lines) and lines[i + 1].lstrip().startswith("def "):
            indent = len(dm.group(1))
            j = i + 2
            while j < len(lines) and (not lines[j].strip() or len(lines[j]) - len(lines[j].lstrip()) > indent):
                j += 1
            while j > i + 2 and not lines[j - 1].strip():
                j -= 1  # keep the blank lines that separated it from what follows
            i = j
            continue
        out.append(lines[i])
        i += 1
    return "\n".join(out)
