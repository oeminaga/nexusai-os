"""text_save — minimal GUI app: type text, press Enter, it is saved to a .txt file.

A single-window app built from the shared ``gui`` widget toolkit (same
structure as ``text_echo.py``).  The user types into an input field at the
bottom; pressing **Enter** (or clicking **Save**) appends the line to
``SAVE_PATH`` on the EFS2 volume and echoes it into the read-only "saved"
area above.  **Esc** exits (App default).

GC discipline: identical to text_echo.py — the heavy ``gui`` import and
widget construction must run with the collector held off, while the
long-lived ``app.run()`` event loop must run with NORMAL GC.  This module
therefore separates *building* from *running*:

  prebuild()     – import gui + construct the app (run under a GC lock)
  run_prebuilt() – run the already-built app's event loop (normal GC)

``run_text_save()`` is the single-call convenience entry and guards
construction with ``gc.disable()`` as a self-contained fallback.
"""

# Where the entered lines are appended (EFS2 volume root — survives reboot
# when a persistent backend is mounted; one line per entry).
# 2026-10-26: moved from /input_log.txt to /var — the operator FS ACL marks
# the rw roots (/var, /rec, /sandbox, /opt/nxskills, /videos) and the root
# volume is read-only for scripts (fs_write_policy).
SAVE_PATH = "/var/input_log.txt"

# Rolling cap on retained on-screen history so a long session can't grow
# unbounded (the file itself keeps every line).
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


def _append_line(text):
    """Append one line to SAVE_PATH; return (ok, error_text).

    Whole-file convention (2026-10-26): read-modify-write via
    ``_os.read_text``/``_os.write_text`` — EFS2 has no partial write.  The
    port's ``open()`` builtin also works now, but the atomic single call is
    the convention for bundled apps (same shape as the native template's
    ``_save`` in src/kernel/cli.rs).
    """
    try:
        import _os
        try:
            old = _os.read_text(SAVE_PATH)
        except Exception:
            old = ""
        _os.write_text(SAVE_PATH, old + text + "\n")
        return True, ""
    except Exception as exc:
        try:
            err = repr(exc)
        except Exception:
            err = ""
        return False, err if err else "write failed"


def _build(autostop_ms=None):
    """Construct the window and all widgets; return the live App.

    Heavy (gui import + super()-heavy widget construction) — callers run this
    with the GC collector held off (see module docstring).
    """
    g = _g()
    app = g.App("Text Save", bg=g.color_blend(g.DESKTOP, g.WINDOW_BG, 48))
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
                    "Text Save", fg=g.COL_TEXT, scale=scale)
    hint = g.Label(inner_x, pad + g.sc(38),
                   "Type below, then press Enter (or click Save) to append to " + SAVE_PATH,
                   fg=g.COL_TEXT_SEC, scale=scale)

    # ── Input row (anchored to the bottom of the panel) ──────────────────────
    field_h = g.sc(40)
    btn_w = g.sc(110)
    gap = g.sc(10)
    input_y = pad + panel_h - g.sc(18) - field_h

    # ── "Saved" view (read-only, fills the space between hint and input) ─────
    screen_y = pad + g.sc(66)
    screen_h = max(g.sc(120), input_y - screen_y - g.sc(12))
    screen = g.TextBox(inner_x, screen_y, inner_w, screen_h, text="")

    field = g.InputField(inner_x, input_y, inner_w - btn_w - gap, field_h,
                         placeholder="Enter text…",
                         tooltip="Type text and press Enter to save it")
    save_btn = g.Button(inner_x + inner_w - btn_w, input_y, btn_w, field_h,
                        "Save", bg=g.ACCENT, fg=g.WHITE,
                        tooltip="Append the typed text to " + SAVE_PATH)

    status = g.StatusBar(0, app._screen_h - sb_h, app._screen_w,
                         text="0 lines saved to " + SAVE_PATH + " — Esc to exit",
                         bg=g.color_blend(g.COL_INPUT_BG, g.WINDOW_BG, 18),
                         fg=g.COL_TEXT_SEC)

    history = []

    def _load_saved_history():
        # 2026-10-28 (board report): the "saved" area only ever showed lines
        # from the CURRENT session — the flat file's existing content was
        # invisible, which read as "the save didn't work". Preload the tail
        # of SAVE_PATH so reopening the app shows what was saved before.
        try:
            import _os
            try:
                data = _os.read_text(SAVE_PATH)
            except Exception:
                return
            if isinstance(data, bytes):
                data = data.decode()
            for line in data.split("\n"):
                if line:
                    history.append(line)
            if len(history) > MAX_HISTORY:
                del history[0:len(history) - MAX_HISTORY]
        except Exception:
            pass

    _load_saved_history()

    def _visible_tail():
        # TextBox renders only the lines that fit from the top, so feed it the
        # most-recent tail (same line-height math the widget uses internally).
        line_step = g._char_h() + g.sc(4)
        max_lines = max(1, screen.h // max(1, line_step))
        return _join_history_tail(history, max_lines)

    def _emit(_evt=None):
        text = field.text
        if not text:
            status.text = "Nothing to save — type something first."
            return
        ok, err = _append_line(text)
        if not ok:
            status.text = "Save failed: " + err
            return
        history.append(text)
        if len(history) > MAX_HISTORY:
            del history[0:len(history) - MAX_HISTORY]
        screen.text = _visible_tail()
        field.text = ""          # clears the field and resets the cursor
        app.invalidate()          # repaint the updated history immediately
        n = len(history)
        status.text = "%d line%s saved to %s — Esc to exit" % (
            n, "" if n == 1 else "s", SAVE_PATH)

    field.on_enter = _emit
    save_btn.callback = _emit

    if history:
        # Show the preloaded file tail immediately (see _load_saved_history).
        screen.text = _visible_tail()
        status.text = "%d line%s saved to %s — Esc to exit" % (
            len(history), "" if len(history) == 1 else "s", SAVE_PATH)

    app.add(panel)
    app.add(title)
    app.add(hint)
    app.add(screen)
    app.add(field)
    app.add(save_btn)
    app.add(status)
    app.set_focus(field)        # ready to type immediately

    if autostop_ms is not None:
        def _stop(_t):
            app.stop()
            return False
        app.add_timer(g.Timer(int(autostop_ms), _stop, repeat=False))

    # Expose the interactive widgets for run_prebuilt() / test hooks.
    app.ts_field = field
    app.ts_screen = screen
    app.ts_emit = _emit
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


def run_text_save(test_hook=None, autostop_ms=None):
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
        return test_hook(app, app.ts_field, app.ts_screen, app.ts_emit)
    app.redraw()
    app.run()


# Convenience aliases so the launcher and other callers can use a common name.
run = run_text_save
run_demo = run_text_save


if __name__ == "__main__":
    run_text_save()
