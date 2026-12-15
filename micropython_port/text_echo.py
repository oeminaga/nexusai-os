"""text_echo — a minimal GUI app: type text, press Enter, it prints on screen.

A single-window app built from the shared ``gui`` widget toolkit.  The user
types into an input field at the bottom; pressing **Enter** (or clicking
**Print**) appends the line to a read-only "screen" area above, so each entry
is echoed onto the display.  **Esc** exits (App default).

GC discipline (important — see the `gui text-echo` launcher in cli.rs):
    Importing ``gui`` and building its widgets via super().__init__() allocates
    past MicroPython's 64 KiB auto-collect threshold.  If a collection fires
    mid-construction it can free the live ``code_state`` and the VM faults on
    the next opcode/byte fetch (Data Abort, FAR=0x3860692651000408, EC=0x25).
    To avoid that, construction must run with the collector held off, while the
    long-lived ``app.run()`` event loop must run with NORMAL GC (it allocates
    per frame and would otherwise exhaust the heap).  So this module separates
    *building* from *running*:

      prebuild()    – import gui + construct the app (run under a GC lock)
      run_prebuilt()– run the already-built app's event loop (normal GC)

    The kernel launcher arms a one-shot GC lock, calls prebuild() in one exec,
    then run_prebuilt() in a second exec.  ``run_text_echo()`` is the
    single-call convenience entry (probe / `python -c`) and guards construction
    with ``gc.disable()`` as a self-contained fallback.

``gui`` is imported lazily (not at module top) so the heavy import happens
inside the protected build, not during ``import text_echo``.
"""

# Rolling cap on retained history so a long session can't grow unbounded.
MAX_HISTORY = 500

_gui = None          # lazily-bound gui module
_PREPARED = None     # app built by prebuild(), consumed by run_prebuilt()


def _join_history_tail(history, max_lines):
    """Join history after normalizing values returned by native input code."""
    values = []
    start = max(0, len(history) - max_lines)
    index = len(history) - 1
    while index >= start:
        item = history[index]
        if isinstance(item, bytes):
            try:
                item = item.decode()
            except Exception:
                item = str(item)
        else:
            item = str(item)
        values.append(item)
        index -= 1
    return "\n".join(values)


def _g():
    """Import and cache the gui module on first use."""
    global _gui
    if _gui is None:
        import gui as g
        _gui = g
    return _gui


def _error_text(exc):
    try:
        text = repr(exc)
    except Exception:
        text = ""
    return text if text else "runtime error"


def _build(autostop_ms=None):
    """Construct the window and all widgets; return the live App.

    Heavy (gui import + super()-heavy widget construction) — callers run this
    with the GC collector held off (see module docstring).
    """
    g = _g()
    app = g.App("Text Echo", bg=g.color_blend(g.DESKTOP, g.WINDOW_BG, 48))
    pad = g.sc(20)
    scale = g.ui_scale()
    sb_h = g.StatusBar.HEIGHT

    # ── Frame ────────────────────────────────────────────────────────────────
    panel_w = max(g.sc(360), app._screen_w - pad * 2)
    panel_h = max(g.sc(220), app._screen_h - pad * 2 - sb_h)
    panel = g.Panel(pad, pad, panel_w, panel_h, style='raised', bg=g.WINDOW_BG)

    inner_x = pad + g.sc(18)
    inner_w = max(g.sc(280), panel_w - g.sc(36))

    title = g.Label(inner_x, pad + g.sc(14),
                    "Text Echo", fg=g.COL_TEXT, scale=scale)
    hint = g.Label(inner_x, pad + g.sc(38),
                   "Type below, then press Enter (or click Print) to show it on screen.",
                   fg=g.COL_TEXT_SEC, scale=scale)

    # ── Input row (anchored to the bottom of the panel) ──────────────────────
    field_h = g.sc(40)
    btn_w = g.sc(110)
    gap = g.sc(10)
    input_y = pad + panel_h - g.sc(18) - field_h

    # ── Output "screen" (read-only, fills the space between hint and input) ──
    screen_y = pad + g.sc(66)
    screen_h = max(g.sc(120), input_y - screen_y - g.sc(12))
    screen = g.TextBox(inner_x, screen_y, inner_w, screen_h, text="")

    field = g.InputField(inner_x, input_y, inner_w - btn_w - gap, field_h,
                         placeholder="Enter text…",
                         tooltip="Type text and press Enter to print it")
    print_btn = g.Button(inner_x + inner_w - btn_w, input_y, btn_w, field_h,
                         "Print", bg=g.ACCENT, fg=g.WHITE,
                         tooltip="Print the typed text on screen")

    status = g.StatusBar(0, app._screen_h - sb_h, app._screen_w,
                         text="0 lines printed — Esc to exit",
                         bg=g.color_blend(g.COL_INPUT_BG, g.WINDOW_BG, 18),
                         fg=g.COL_TEXT_SEC)

    history = []

    def _visible_tail():
        # TextBox renders only the lines that fit from the top, so feed it the
        # most-recent tail (same line-height math the widget uses internally).
        line_step = g._char_h() + g.sc(4)
        max_lines = max(1, screen.h // max(1, line_step))
        return _join_history_tail(history, max_lines)

    def _emit(_evt=None):
        text = field.text
        if not text:
            status.text = "Nothing to print — type something first."
            return
        history.append(text)
        if len(history) > MAX_HISTORY:
            del history[0:len(history) - MAX_HISTORY]
        screen.text = _visible_tail()
        field.text = ""          # clears the field and resets the cursor
        app.invalidate()          # repaint the updated history immediately
        n = len(history)
        status.text = "%d line%s printed — Esc to exit" % (n, "" if n == 1 else "s")

    field.on_enter = _emit
    print_btn.callback = _emit

    app.add(panel)
    app.add(title)
    app.add(hint)
    app.add(screen)
    app.add(field)
    app.add(print_btn)
    app.add(status)
    app.set_focus(field)        # ready to type immediately

    if autostop_ms is not None:
        def _stop(_t):
            app.stop()
            return False
        app.add_timer(g.Timer(int(autostop_ms), _stop, repeat=False))

    # Expose the interactive widgets for run_prebuilt() / test hooks.
    app.te_field = field
    app.te_screen = screen
    app.te_emit = _emit
    return app


def prebuild(autostop_ms=None):
    """Build the app and stash it for run_prebuilt(). Run under the GC lock."""
    global _PREPARED
    _PREPARED = _build(autostop_ms)
    return _PREPARED


def run_prebuilt():
    """Run the app built by prebuild(); normal GC (event loop allocates)."""
    global _PREPARED
    app = _PREPARED
    _PREPARED = None
    if app is None:
        # prebuild() didn't run or raised — build now, guarding construction.
        import gc
        gc.disable()
        try:
            app = _build()
        finally:
            gc.enable()
    app.redraw()
    app.run()


def run_text_echo(test_hook=None, autostop_ms=None):
    """Single-call entry (probe / `python -c`): build then run.

    Disables the threshold GC during the heavy import+construction as a
    self-contained mirror of the launcher's kernel GC lock, then restores it
    before the event loop.
    """
    import gc
    gc.disable()
    try:
        app = _build(autostop_ms)
    finally:
        gc.enable()
    if test_hook is not None:
        # Headless/probe path: hand the caller the live widgets + emit closure.
        return test_hook(app, app.te_field, app.te_screen, app.te_emit)
    app.redraw()
    app.run()


# Convenience aliases so the launcher and other callers can use a common name.
run = run_text_echo
run_demo = run_text_echo


def probe_text_echo():
    """Non-interactive smoke check (requires native _gui, e.g. on the OS image).

    Simulates typing two lines and verifies they are echoed onto the screen.
    Returns a short summary string.
    """
    def _hook(app, field, screen, emit):
        field.text = "hello"
        emit()
        field.text = "world"
        emit()
        ok = ("hello" in screen.text) and ("world" in screen.text) and field.text == ""
        return "probe_text_echo: %s (screen=%r)" % ("PASS" if ok else "FAIL", screen.text)

    return run_text_echo(test_hook=_hook)


# Short alias matching the repo's probe-naming habit (e.g. gui_demo's pv/pm/...).
pte = probe_text_echo


if __name__ == "__main__":
    run_text_echo()
