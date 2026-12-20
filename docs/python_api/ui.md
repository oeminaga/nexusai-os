# `ui` — GUIs from NXUI documents, wired to Python

- **Source:** `micropython_port/ui.py`
- **Import:** `import ui`
- **Native FFI:** `_gui` (`ui_load`, `ui_poll`, `ui_get`, `ui_set`, `ui_set_frame`, `ui_focus`, `ui_close`, `ui_dirty`, `ui_node`)
- **Category:** GUI

## Overview

You describe a window in NXUI, the NexusAI GUI language
([language reference](../gui/nxui.md)). The kernel parses, validates and
lays it out, then runs it natively: focus, typing, clicks, toggles,
selects, timers, and the builtin actions `on=quit`, `on=clear`,
`on=save:/var/x.txt` and `on=append:/var/x.txt`. Your Python code only
receives events for widgets whose handler is a Python name.

```python
import ui

app = ui.load('''
window "Vitals" accent=green
  input "Pulse" kind=number
  input #temp "Temperature"
  row
    button "Save" on=append:/var/vitals.txt
    button "Check"
  label #status
''')

@app.on('check')
def check(ev):
    pulse = app.get('pulse') or '0'
    app.set('status', 'High pulse!' if int(pulse) > 120 else 'OK')

app.run()
```

**Saving needs no Python.** `Save` appends one JSON line per press to
`/var/vitals.txt`, such as `{"pulse":"72","temp":"37"}`.

**Keys.** TAB or DOWN moves to the next widget and UP to the previous. ENTER
or SPACE presses the focused button, toggle, check or select; LEFT and RIGHT
change a select. ESC closes the window. Clicking a widget focuses it, and
presses it when it is pressable.

## Connecting a widget to a Python function

`ui.load` only opens the window; it connects nothing. The connection has
two halves that meet in a **handler name**:

1. In the document, a widget names its handler with `on=<name>`.
2. In Python, `@app.on('<name>')` attaches a function to that name.

`app.run()` then calls the function each time the widget fires.

```python
import ui

app = ui.load('''
window "Greeting"
  input #name "Name" on=greet
  select #lang options="en,de" on=greet
  button "Greet" on=greet
  button "Reset"
  label #out
''')

@app.on('greet')                 # the name after on=
def greet(ev):
    word = 'Hallo' if app.get('lang') == 'de' else 'Hello'
    app.set('out', word + ' ' + (app.get('name') or ''))

@app.on('reset')                 # no on= : a button's name is its id
def reset(ev):
    app.set('name', '')
    app.set('out', '')

app.run()
```

The rules:

- **Register before `run()`.** `run()` does not return until the window
  closes, so a function attached after it is never called.
- **One function per name.** Several widgets may share a name, as `greet`
  does above; `ev.id` says which widget fired and `ev.kind` says how
  (`click`, `change`, `submit`, `done`, `draw`). Attaching a second function
  to the same name replaces the first.
- **A button needs no `on=`.** Its handler name is its id, and its id comes
  from its caption (`button "Reset"` → `reset`) unless you write `#id`.
  An `input` fires only when it has `on=`, on ENTER.
- **A name with no function is ignored.** Nothing is raised when a widget
  fires a name you did not attach, so check the spelling on both sides when
  a press does nothing.
- **Read and write through the app.** Inside the function use
  `app.get(id)` and `app.set(id, value)`; `ev.app` is the same `App`.
- **Built-in actions never reach Python.** `on=quit`, `on=clear`,
  `on=save:<path>`, `on=append:<path>` and `on=set:<id>:<text>` are done by
  the kernel. Two names are reserved for the window itself: `quit` (about
  to close) and `error` (a save failed), described under `App` and `Event`
  below.

**Prefer this to `gui.App` for generated or long-running apps.** The event
loop lives in the kernel, so an idle frame allocates nothing in
MicroPython. The `gui.App` framework allocates every frame and has carried a
recurring GC corruption, which is why generated scripts are not allowed to
use it.

## Functions

### `ui.load(src, renderer='native') -> App`

Start a window from NXUI source.

- `src` (`str`): the NXUI document.
- `renderer` (`str`): `'native'` (the kernel draws) or `'python'` (`App.draw_widget` draws).
- **Raises:** `ValueError('line N: code: detail')` when the document is
  invalid (codes in the [language reference](../gui/nxui.md#limits-and-errors)),
  or for an unknown renderer.

### `ui.load_file(path, renderer='native') -> App`

Same as `load`, reading the document from `path` (e.g. `/var/screen.nxui`).

## Classes

### `App`

| Member | Description |
|---|---|
| `on(name)` | Decorator: call `fn(event)` for every event whose handler is `name`. A button's handler defaults to its id (`button "Check"` → `check`). |
| `get(id) -> str \| None` | Current value: input/textarea text, `on`/`off`, the selected option, a number, list rows joined by newlines, or timer seconds left. `None` for an unknown id. |
| `set(id, value)` | Set a value or caption (`value` goes through `str()`). Raises `ValueError` with `no-such-id`, `read-only` (containers) or `bad-value` (outside the widget's domain, e.g. a select value that is not an option). |
| `focus(id)` | Put the keyboard focus on a widget Tab can reach (2026-11-28), for example back on the first field after a form was saved and cleared. Raises `ValueError` with `no-such-id` or `read-only` (a label, a container). |
| `overlay(id, shapes=())` | Draw over the picture of `camera` widget `id` (2026-12-18), pushed or live (`camera src=live\|hdmi`). The kernel paints the shapes into every frame until the next call; no argument removes them. Tuples, numbers in thousandths of the picture: `('rect', x, y, w, h[, color[, thickness]])`, `('fill', x, y, w, h[, color[, percent]])`, `('line', x1, y1, x2, y2[, color[, thickness]])`, `('text', x, y, words[, color[, size 1..4]])`; colour `'#rgb'` / `'#rrggbb'`; at most 64 shapes, 64 bytes a text. Raises `ValueError` with `no-such-id`, `read-only` or `bad-value`. See "Live picture and overlay" in `docs/gui/nxui.md`. |
| `frame(id, data, width, height, channels=3)` | Show a picture in `camera` widget `id` (2026-11-30). `data` is packed RGB888 (`channels=3`, what `camera.VideoCapture.read()` returns) or gray bytes (`channels=1`), exactly `width * height * channels` long, at most 1280x800 pixels. The kernel copies it; the widget keeps only the latest frame. Raises `ValueError` with `no-such-id`, `read-only` (not a camera widget) or `bad-value`. |
| `idle(fn)` | Call `fn()` whenever the window has no event to report (2026-11-30), between frames of the UI loop. `fn` must return quickly. |
| `rect(id) -> (x, y, w, h) \| None` | Screen rectangle of a widget (for `canvas` drawing). |
| `mesh(id, verts, faces)` | Show your own mesh in `view3d` widget `id`: `verts` is a list of `(x, y, z)` in any unit, `faces` a list of 0-based vertex index tuples (3 or more per face). At most 2048 vertices and 4096 triangles; raises `ValueError` for a mesh the kernel refuses. |
| `run()` | Process events until quit (ESC or an `on=quit` widget). Always closes the window, even when a handler raises. |
| `run_async()` | The same loop as an [`asyncio`](asyncio.md) task: `await app.run_async()` or `asyncio.run(app.run_async())`. Every idle frame gives the other tasks a turn. A handler may be `async def`; it is started as a task and the window goes on (keep a `quit` handler plain: it decides at once). Always closes. |
| `on('quit')` | Optional handler called when the window is about to close (ESC or an `on=quit` widget). Returning `False` keeps it open, for example to warn about unsaved text; any other return value closes it. |
| `close()` | Release the window (idempotent). |
| `draw_widget(node)` | Python renderer only: paint one widget. `node` is `(kind, id, text, x, y, w, h, value, focused, on)`. Override in a subclass to restyle. |

### `Event`

Passed to handlers. `ev.app` is the `App`, `ev.id` is the widget id, and
`ev.kind` is one of the following:

| `kind` | When |
|---|---|
| `click` | a button was pressed |
| `change` | a toggle, check or select changed |
| `submit` | ENTER in an `input` that has `on=` |
| `done` | a `timer` reached zero |
| `draw` | a `canvas` must be painted inside `app.rect(ev.id)` (on start and after `app.set(canvas_id, ...)`); wrap the drawing in `_gui.begin_frame()` / `_gui.end_frame()` |

If a `save:` or `append:` write fails (for example, the operator FS ACL
denies the path), the handler registered as `error` is called. In that call,
`ev.id` is the path and `ev.kind` is `save-failed` or `append-failed`.
Without an `error` handler, `run()` raises `OSError('<path>: save-failed')`.

A window with any medical widget (vitals, waveforms, `alarm_bar`, imaging,
`video`, trends, ...) counts as live content: the scheduled trust-bundle check-in never freezes it
and waits until the window closes. For other screens that must not stall,
call `_gui.do_not_interrupt(True)` (`gui.md`).

## Renderers

The behaviour is the same with both renderers; only the drawing differs.

- **`native`:** the kernel draws with the same widget painters as the rest of
  the GUI.
- **`python`:** `App.draw_widget` draws the widgets that changed, using
  `_gui` primitives.

`canvas` widgets are always drawn by Python through the `draw` event.

`view3d` widgets are always drawn by the kernel, in both renderers. Drive one
with `app.set(id, cmd)` (`left`, `right`, `up`, `down`, `in`, `out`, `spin`,
`stop`, `solid`, `wire`, `spin=on|off`, `wire=on|off`, `reset`, `yaw=N`, `pitch=N`, `zoom=N`,
`model=<name>`, `obj:<text>`); `app.get(id)` returns `"yaw,pitch,zoom"`.
Full reference: `docs/gui/nxui.md`, section "3D view".

A control that only changes another widget needs no handler: write
`on=set:<id>:<text>` in the document (`button "<" on=set:view:left`,
`select #color options="red,green" on=set:out:{value}`). The kernel applies
it as `app.set(id, text)`; no event reaches Python for that widget.

## Error contract

| Situation | Result |
|---|---|
| Invalid document | `ValueError('line N: code: detail')` from `load` |
| Bad `set` value | `ValueError('bad-value')` (or `no-such-id`, `read-only`) |
| Using a closed or evicted window | `ValueError('bad-handle')` |
| Failed `save:` or `append:` | `error` handler, or `OSError` from `run()` |

At most 4 windows can be open at once; opening a fifth evicts the oldest.
