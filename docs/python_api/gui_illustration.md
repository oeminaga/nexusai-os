# `gui_illustration` — MicroPython dashboard demos and GUI self-test probes

- **Source:** `micropython_port/gui_illustration.py`
- **Import:** `import gui_illustration`
- **Native FFI:** none directly — pure Python over the `gui` shim (which wraps the `_gui` native kernel module); probes also `__import__('cv2')` for frame-counter checks
- **Category:** GUI

## Overview

`gui_illustration` is a MicroPython replica of the native `gui run` dashboard
("Operations Hub") plus two heavier showcase apps: a standalone video-player
window and a full widget-gallery ("Operations Hub Widgets") exercising every
`gui` toolkit control. It provides custom `gui.Widget` subclasses (metric
cards, rows/log cards, a detail-sheet overlay, hero section, tab bar, and a
set of cached "showcase" backdrop/header/card/summary widgets) and a family of
`probe_*` functions used as scripted GUI smoke tests — each probe boots an app
with a `test_hook`, drives synthetic hover/click events through the app's
event-dispatch internals, and returns a result dict or a compact
`KEY=value` summary string. Theme colours come from a mutable copy of
`gui.SHELL_THEME` (`T`) synced from the live kernel theme at app start, and
are pushed back into the native `GUI_THEME` store so native widget renderers
match. The file carries extensive dated performance notes: draw paths prefer
the native card renderers (`gui.HAS_NATIVE_METRIC_CARD` etc.) when present,
cache chrome bitmaps (`gui._draw_cached_region`), and invalidate only widgets
whose highlight actually changed. Desktop mode (screen height ≥ 1800 or width
≥ 3000) selects larger chrome and a HiDPI-biased UI scale (4K stays at scale
2 for sharper bitmap text). No Cargo feature-gates appear in the file; the
video paths assume the MJPEG demo clip (`"demo:mjpeg"`) and the `cv2` shim.

## Constants and module variables

| Name | Value / Type | Meaning |
| --- | --- | --- |
| `T` | `dict` (copy of `gui.SHELL_THEME`) | Mutable theme table; initialised from `gui.SHELL_THEME` and re-synced in place from the live kernel theme by `_sync_live_theme()` at each app start. Keys used include `accent`, `success`, `warning`, `error`, `border`, `text`, `text_secondary`, `text_tertiary`, `client_bg`, `window_bg`, `taskbar_bg`, `dock_item`, `title_*`, `separator`. |
| `WIDGET_RUNTIME_AUTOSTOP_MS` | `None` or `int` (milliseconds) | When set to an int before calling `run_widget_demo()`, the demo installs a one-shot timer that stops the app after that many ms and clears the variable. Used by scripted runtime probes. |

All other module-level names (`_SEC_*` section data tables, `_SHOWCASE_PREVIEW`
palette, `_WIDGET_*` demo datasets, layout helpers) are private.

## Functions

### `run_video_player(test_hook=None)`

- **Signature:** `run_video_player(test_hook=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `test_hook` | `callable` or `None` | `None` | When given, the app is not run; instead `test_hook(app, player, relayout)` is called and its result returned (the `gui.VideoPlayer` is closed in a `finally`). |

- **Returns:** `None` normally (enters `app.run()` until the app stops); with `test_hook`, whatever the hook returns.
- **Errors:** The screen-resize handler registration is wrapped in `try/except` and silently skipped on minimal runtimes; otherwise exceptions propagate from `gui`.
- Standalone full-screen video player window ("Media Playback") playing the built-in `"demo:mjpeg"` clip (loop, 4 fps, autoplay deferred to a one-shot timer). `Ctrl+Q` stops the app.

### `probe_video_player(timeout_ms=1800)`

- **Signature:** `probe_video_player(timeout_ms=1800)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `timeout_ms` | `int` | `1800` | Time budget for the frame counter to advance (lower bound 2000 poll iterations). |

- **Returns:** `dict` with keys `ok` (bool), `error` (str), `start_frame`, `end_frame` (int frame counters from `cv2.CAP_PROP_POS_FRAMES`), `timer_attached` (bool — player refresh timer installed), `width`, `height` (int frame geometry), `playing`, `visible` (bool).
- **Errors:** Never raises for playback failure; reports `ok: False` with an `error` string ("failed to start player", "failed to open player", or "frame counter did not advance").
- Scripted smoke test: boots `run_video_player` with a hook, starts playback if needed, and polls the capture frame counter until it advances by ≥ 2 frames.

### `probe_video_player_summary(timeout_ms=1800)`

- **Signature:** `probe_video_player_summary(timeout_ms=1800)`
- **Parameters:** same as `probe_video_player`.
- **Returns:** `str` — one-line `GUI_VIDEO ok=... start=... end=... timer=... width=... height=... visible=... playing=... err=...` summary.
- **Errors:** none (formatting only; failure state is encoded in the string).
- Convenience wrapper for log-greppable test output.

### `pv()`

- **Signature:** `pv()`
- **Parameters:** none.
- **Returns:** `str` — same as `probe_video_player_summary()` with default `timeout_ms`.
- **Errors:** none.
- Short alias for `probe_video_player_summary()`.

### `run_demo(test_hook=None)`

- **Signature:** `run_demo(test_hook=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `test_hook` | `callable` or `None` | `None` | When given, the app is not run; instead `test_hook(app, state, media_preview, on_section, sync_section)` is called and its result returned (the video preview is closed in a `finally`). |

- **Returns:** `None` normally (enters `app.run()`); with `test_hook`, whatever the hook returns.
- **Errors:** Theme/touch-profile/screen-size calls inside `relayout()` are individually wrapped in `try/except`; other exceptions propagate from `gui`.
- Main dashboard entry (documented in the file docstring). Builds the "Operations Hub" app: a `HeroSection`, three `MetricCard`s, a `SectionTabs` bar (Console / Media / Network / Settings), a `RowsCard` + `LogCard` pair, an inline-overlay `DetailSheet`, a `gui.VideoPlayer` media preview (visible only in the Media section), five action buttons (Window / Icon / Theme / Reset / Close), desktop icons and a compositor window via `gui.DesktopController`, an 800 ms pulse timer rotating card highlights, and `Ctrl+Q` to quit. Responsive relayout adapts metric columns, card stacking, and hero height to the client size; the Media section swaps the visible widget set and plays/pauses the video preview.

### `probe_demo_media_preview(timeout_ms=1800)`

- **Signature:** `probe_demo_media_preview(timeout_ms=1800)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `timeout_ms` | `int` | `1800` | Frame-advance poll budget, passed to `_probe_player_progress`. |

- **Returns:** `dict` — same shape as `probe_video_player()` (`ok`, `error`, `start_frame`, `end_frame`, `timer_attached`, `width`, `height`, `playing`, `visible`).
- **Errors:** Never raises for playback failure; `ok: False` with `error` string.
- Scripted smoke test: boots `run_demo`, switches to the Media section via the section callback, then checks the embedded video preview's frame counter advances.

### `probe_demo_media_preview_summary(timeout_ms=1800)`

- **Signature:** `probe_demo_media_preview_summary(timeout_ms=1800)`
- **Parameters:** same as `probe_demo_media_preview`.
- **Returns:** `str` — `GUI_MEDIA ok=... start=... end=... timer=... width=... height=... visible=... playing=... err=...`.
- **Errors:** none (failure encoded in the string).

### `pm()`

- **Signature:** `pm()`
- **Parameters:** none.
- **Returns:** `str` — same as `probe_demo_media_preview_summary()` with defaults.
- **Errors:** none.
- Short alias for `probe_demo_media_preview_summary()`.

### `probe_widget_tab_switch(tab_index=1)`

- **Signature:** `probe_widget_tab_switch(tab_index=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `tab_index` | `int` | `1` | Target tab index in `["Controls", "Inputs", "Data", "Layout"]`; must be in range. |

- **Returns:** `dict` with keys `ok` (bool), `tab_index`, `target` (tab name), `step` (last step: `init`/`validate`/`lookup`/`hover`/`hit`/`click`/`release`/`redraw`), `active_before`, `active_after` (int tab view index), `hover_tab` (int), `current_before`, `current_after` (str demo state tab), `error` (str).
- **Errors:** Does not raise; all failures are returned as `ok: False` with `step` and `error` ("invalid tab index", "tab view not found", "no hit widget", the exception text, or "tab state did not update").
- Scripted tab-switch test: hovers the tab strip, resolves the hit widget, synthesizes press/click/release, redraws, and verifies the tab view and demo state both switched.

### `probe_widget_tab_switch_summary(tab_index=1)`

- **Signature:** `probe_widget_tab_switch_summary(tab_index=1)`
- **Parameters:** same as `probe_widget_tab_switch`.
- **Returns:** `str` — `GUI_WIDGET_TAB ok=... target=... step=... before=... after=... hover=... current_before=... current_after=... err=...`.
- **Errors:** none.

### `pwt(tab_index=1)`

- **Signature:** `pwt(tab_index=1)`
- **Parameters:** same as `probe_widget_tab_switch_summary`.
- **Returns:** `str` — same as `probe_widget_tab_switch_summary()`.
- **Errors:** none.
- Short alias for the tab-switch summary.

### `probe_widget_all_tabs(tab_indices=None)`

- **Signature:** `probe_widget_all_tabs(tab_indices=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `tab_indices` | `list` of `int` or `None` | `None` | Tab indices to exercise; defaults to `[1, 2, 3]` (all tabs except Controls). |

- **Returns:** `list` of result dicts, one per index, each in the shape returned by `probe_widget_tab_switch()`.
- **Errors:** none (per-tab failures are `ok: False` entries).
- Runs the tab-switch probe across multiple tabs in one app boot.

### `probe_widget_all_tabs_summary(tab_indices=None)`

- **Signature:** `probe_widget_all_tabs(tab_indices=None)`
- **Parameters:** same as `probe_widget_all_tabs`.
- **Returns:** `str` — `GUI_WIDGET_TABS ok=... passed=... total=... details=<target>:<ok>:<step>,... err=...` (whitespace compacted to `_`).
- **Errors:** none.

### `pwa(tab_indices=None)`

- **Signature:** `pwa(tab_indices=None)`
- **Parameters:** same as `probe_widget_all_tabs_summary`.
- **Returns:** `str` — same as `probe_widget_all_tabs_summary()`.
- **Errors:** none.
- Short alias for the all-tabs summary.

### `probe_widget_interactions(case_ids=None)`

- **Signature:** `probe_widget_interactions(case_ids=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `case_ids` | `list` of `str` or `None` | `None` | Cases to run from `["controls.actions", "controls.tuning", "controls.toggles", "inputs.form", "inputs.choices", "inputs.editor", "data.table", "data.activity", "data.detail", "layout.groups", "layout.canvas", "layout.overlay"]`; defaults to all 12. |

- **Returns:** `list` of dicts `{case, ok, step, error}` — `step` is the last executed step (`reset`/`activate`/`click`/`select`/`toggle`/`apply`/`open`/`assert`/`assert-open`/`assert-close`/`lookup`); an unknown case id raises internally and is captured as an `ok: False` entry.
- **Errors:** Per-case exceptions are caught (`sys.print_exception`) and reported as `ok: False` with a compacted error string (annotated with the failing child-draw path when redraw fails). The only uncaught path is a failure inside the probe-handle lookup itself, which still returns an `ok: False` result.
- Scripted end-to-end interaction test over the widget gallery: resets demo state per case, activates the right tab, drives a specific control (primary button, dropdown, checkbox, preset list, editor stamp, table row, activity list, advance-state button, grouped apply, canvas click, overlay dialog open/close), and asserts the expected state change.

### `probe_widget_interactions_summary(case_ids=None)`

- **Signature:** `probe_widget_interactions_summary(case_ids=None)`
- **Parameters:** same as `probe_widget_interactions`.
- **Returns:** `str` — `GUI_WIDGET_INTERACTIONS ok=... passed=... total=... details=<case>:<ok>:<step>,... err=...`.
- **Errors:** none.

### `pwi(case_ids=None)`

- **Signature:** `pwi(case_ids=None)`
- **Parameters:** same as `probe_widget_interactions_summary`.
- **Returns:** `str` — same as `probe_widget_interactions_summary()`.
- **Errors:** none.
- Short alias for the interactions summary.

### `probe_widget_runtime(runtime_ms=480)`

- **Signature:** `probe_widget_runtime(runtime_ms=480)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `runtime_ms` | `int` | `480` | How long to actually run the app event loop before a one-shot timer stops it. |

- **Returns:** `dict` with keys `ok` (bool), `step` (`setup`/`run`/`stopped`), `error` (str), `activity_head` (str — first entry of the demo activity feed, if any), `tab` (str current tab).
- **Errors:** Exceptions from `app.run()` are caught, printed via `sys.print_exception`, and reported as `ok: False` with `error` set.
- Scripted runtime soak: boots the widget demo and runs its real event loop for `runtime_ms`.

### `probe_widget_runtime_summary(runtime_ms=480)`

- **Signature:** `probe_widget_runtime_summary(runtime_ms=480)`
- **Parameters:** same as `probe_widget_runtime`.
- **Returns:** `str` — `GUI_WIDGET_RUNTIME ok=... step=... tab=... activity=... err=...` (whitespace compacted to `_`).
- **Errors:** none.

### `pwr(runtime_ms=480)`

- **Signature:** `pwr(runtime_ms=480)`
- **Parameters:** same as `probe_widget_runtime_summary`.
- **Returns:** `str` — same as `probe_widget_runtime_summary()`.
- **Errors:** none.
- Short alias for the runtime summary.

### `probe_widget_dialog_frame()`

- **Signature:** `probe_widget_dialog_frame()`
- **Parameters:** none.
- **Returns:** `dict` with keys `ok` (bool), `step` (`lookup`/`open`), `tab` (always `"Layout"`), `title` (str dialog title), `size` (str `"<w>x<h>"`), `error` (str).
- **Errors:** caught and reported as `ok: False` (including "widget probe handles missing" and "overlay dialog did not open").
- Scripted dialog test: opens the sample modal dialog from the Layout tab, redraws, and reports the dialog's title and geometry.

### `probe_widget_dialog_frame_summary()`

- **Signature:** `probe_widget_dialog_frame_summary()`
- **Parameters:** none.
- **Returns:** `str` — `GUI_WIDGET_DIALOG ok=... step=... tab=... title=... size=... err=...` (whitespace compacted to `_`).
- **Errors:** none.

### `pwd()`

- **Signature:** `pwd()`
- **Parameters:** none.
- **Returns:** `str` — same as `probe_widget_dialog_frame_summary()`.
- **Errors:** none.
- Short alias for the dialog-frame summary. (Note: shadows the Unix `pwd` notion only in name; it prints nothing by itself — call it inside `print(...)`.)

### `run_widget_demo(test_hook=None)`

- **Signature:** `run_widget_demo(test_hook=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `test_hook` | `callable` or `None` | `None` | When given, the app is not run; instead `test_hook(app, state, relayout)` is called and its result returned. |

- **Returns:** `None` normally (enters `app.run()`); with `test_hook`, whatever the hook returns.
- **Errors:** Prints `WD: phase ...` progress lines to the console; theme/touch-metric calls are individually wrapped in `try/except`. Exceptions propagate from `gui`.
- Widget-gallery entry: builds the "Operations Hub Widgets" shell (`gui.MenuBar`, `ShowcaseHeader`, `gui.TabView` with Controls/Inputs/Data/Layout tabs, `gui.StatusBar`, `ShowcaseBackdrop`) hosting 11 `ShowcaseCard`s that exercise Button, Dropdown, RadioGroup/RadioButton, CheckBox, Slider, ProgressBar, SpinBox, InputField (incl. password-masked), ListBox, MultiLineText, Table, Canvas, Panel groups, a modal dialog, and toasts. Probe handles are published on the app as `_widget_demo_probe` (`{"tabs", "widgets", "actions"}`) for the scripted probes. Honors `WIDGET_RUNTIME_AUTOSTOP_MS`.

## Classes

### `WrapLabel(gui.Widget)`

Word-wrapped multi-line text label; height auto-reflows to the wrapped line count.

Constructor: `WrapLabel(x, y, w, text, fg=None, scale=0, line_gap=None, max_lines=None)`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y` | `int` | — | Position in screen pixels |
| `w` | `int` | — | Width in pixels; text wraps at this width |
| `text` | `str` | — | Initial text |
| `fg` | `int` (0xAARRGGBB) or `None` | `None` | Text colour; `None` uses `T["text"]` |
| `scale` | `int` | `0` | Font scale; `0` (or ≤ 0) uses `gui.ui_scale()` |
| `line_gap` | `int` or `None` | `None` | Vertical gap between lines in pixels; `None` uses `gui.sc(4)` |
| `max_lines` | `int` or `None` | `None` | Cap on wrapped lines; excess is trimmed with a "..." ellipsis |

#### `set_text(text)`

- **Signature:** `set_text(text)`
- **Parameters:** `text` (`str`) — new text; converted with `str()`.
- **Returns:** `None`
- **Errors:** none.
- Reflows the wrap and invalidates the widget.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; returns immediately when the widget is not visible.
- Draws each wrapped line with `gui.draw_text`.

### `MetricCard(gui.Widget)`

Dashboard metric card matching the native `draw_dashboard_metric_card`
renderer. Class attribute `hover_visual = False` (no repaint on mouse-over).

Constructor: `MetricCard(x, y, w, h)`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y`, `w`, `h` | `int` | — | Geometry in pixels |

Public instance attributes: `title`, `value`, `subtitle` (str), `accent`
(0xAARRGGBB), `progress` (int 0–100), `active` (bool highlight), `metric_idx`
(int, appended to `"m"` for the detail key), `detail_callback` (callable or
`None`).

#### `set_content(title, value, subtitle, accent, progress)`

- **Signature:** `set_content(title, value, subtitle, accent, progress)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Card title |
  | `value` | `str` | — | Large metric value |
  | `subtitle` | `str` | — | Bottom caption |
  | `accent` | `int` | — | Accent colour (0xAARRGGBB) for progress bar and pulse dot |
  | `progress` | `int` | — | Progress 0–100; clamped to that range |

- **Returns:** `None`
- **Errors:** none.
- Always invalidates (no no-op guard) — the active-state highlight relies on this call to repaint.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none.
- Uses the native `gui.draw_metric_card()` one-call renderer when
  `gui.HAS_NATIVE_METRIC_CARD` is true (requires `_sync_native_theme()` to have
  pushed theme colours); otherwise falls back to interpreted primitives
  (`_card_surface` + text + progress bar).

#### `on_click(mx, my)`

- **Signature:** `on_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — click position in pixels (unused).
- **Returns:** `None`
- **Errors:** none; does nothing when `detail_callback` is `None`.
- Invokes `detail_callback("m" + str(metric_idx))`.

### `RowsCard(gui.Widget)`

Status-rows card matching the native `draw_dashboard_rows_card` renderer.
Class attribute `hover_visual = False`.

Constructor: `RowsCard(x, y, w, h)` — geometry in pixels.

Public instance attributes: `title`, `badge`, `footer` (str), `rows` (list of
`(label, status, tone_key)` tuples; `tone_key` is `"accent"`, `"success"`,
`"warning"`, `"net"`, `"text"`, or `"text_secondary"`), `accent`,
`active_row` (int), `detail_callback`.

#### `set_content(title, badge, rows, footer, accent)`

- **Signature:** `set_content(title, badge, rows, footer, accent)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Card title |
  | `badge` | `str` | — | Right-aligned badge text |
  | `rows` | `list` of `(str, str, str)` | — | Row tuples `(label, status, tone_key)` |
  | `footer` | `str` | — | Footer pill text |
  | `accent` | `int` | — | Accent colour |

- **Returns:** `None`
- **Errors:** none.
- Invalidates the card.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none.
- Native path (`gui.HAS_NATIVE_ROWS_CARD`): clamps rows to what fits and makes
  one `gui.draw_rows_card()` call. Fallback: interpreted row pills with the
  `active_row` highlight.

#### `on_click(mx, my)`

- **Signature:** `on_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — click position in pixels; `my` selects the row by y-coordinate.
- **Returns:** `None`
- **Errors:** none; no-op without `detail_callback`.
- Calls `detail_callback("p<i>")` for the clicked row index `i`, or `detail_callback("pc")` if the click lands outside the row list.

### `LogCard(gui.Widget)`

Console-log card matching the native `draw_dashboard_log_card` renderer.
Class attribute `hover_visual = False`.

Constructor: `LogCard(x, y, w, h)` — geometry in pixels.

Public instance attributes: `title`, `badge`, `footer` (str), `lines` (list of
`(text, tone_key)` tuples), `accent`, `active_row` (int), `detail_callback`.

#### `set_content(title, badge, lines, footer, accent)`

- **Signature:** `set_content(title, badge, lines, footer, accent)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Card title |
  | `badge` | `str` | — | Right-aligned badge text |
  | `lines` | `list` of `(str, str)` | — | Log lines `(text, tone_key)` |
  | `footer` | `str` | — | Footer pill text |
  | `accent` | `int` | — | Accent colour |

- **Returns:** `None`
- **Errors:** none.
- Invalidates the card.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none.
- Native path (`gui.HAS_NATIVE_LOG_CARD`): one `gui.draw_log_card()` call;
  fallback is an interpreted line list with the `active_row` highlight.

#### `on_click(mx, my)`

- **Signature:** `on_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — click position; `my` selects the log line.
- **Returns:** `None`
- **Errors:** none; no-op without `detail_callback`.
- Calls `detail_callback("s<i>")` for line index `i`, or `detail_callback("sc")` outside the line list.

### `DetailSheet(gui.Widget)`

Bottom-sheet detail overlay drawn over the live scene via
`app.push_overlay()` / `pop_overlay()` (no full-scene redraw on open/close).
Class attributes: `hover_visual = False`, `modal = False`.

Constructor: `DetailSheet(x, y, w, h)` — full client-area geometry in pixels.
Starts hidden (`visible = False`).

Public instance attributes: `title`, `badge` (str), `body` (list of up to 5
str lines; a 5th "Tap anywhere to dismiss." line is drawn if fewer are
supplied), `accent`, `close_callback` (callable or `None`).

#### `show(title, badge, body, accent)`

- **Signature:** `show(title, badge, body, accent)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Sheet title |
  | `badge` | `str` | — | Badge in the header |
  | `body` | `list` of `str` | — | Body lines (up to 5 drawn) |
  | `accent` | `int` | — | Accent colour |

- **Returns:** `None`
- **Errors:** none; if no app is current it falls back to a plain invalidate.
- Pushes the sheet onto the current app's overlay stack.

#### `hide()`

- **Signature:** `hide()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; idempotent — a second call while already hidden is a no-op (guards against the close-callback re-entrancy pop-overlay escalation).
- Pops the sheet from the overlay stack.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; no-op when not visible.
- Draws the modal backdrop, sheet surface, header gradient, badge, body lines, and footer pill.

#### `on_click(mx, my)`

- **Signature:** `on_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — unused (any click dismisses).
- **Returns:** `None`
- **Errors:** none.
- Hides the sheet and invokes `close_callback` if set.

### `HeroSection(gui.Widget)`

Gradient hero banner with title/subtitle and per-section tab chips.
Class attribute `hover_visual = False`.

Constructor: `HeroSection(x, y, w, h)` — geometry in pixels.

Public instance attributes: `title`, `subtitle` (str), `accent`,
`chips` (list of str), `chip_sel` (int), `section_callback` (unused by the
demo; set but never invoked), `focus_open` (bool — "Detail Focus" badge and
accent bar when true).

#### `set_section(section)`

- **Signature:** `set_section(section)`
- **Parameters:** `section` (`str`) — one of `"Console"`, `"Media"`, `"Network"`, `"Settings"` (keys of the private `_SEC_HERO` / `_SEC_ACCENT` / `_SEC_TABS` tables).
- **Returns:** `None`
- **Errors:** raises `KeyError` for an unknown section.
- Loads the section's title, subtitle, accent, and chips and invalidates.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none.
- Draws the gradient banner, border (accent when `focus_open`), optional
  "Detail Focus" badge, and the chip row; skips the drop shadow during
  partial redraws to avoid shadow accumulation.

### `SectionTabs(gui.Widget)`

Pill tab bar for the four dashboard sections.

Constructor: `SectionTabs(x, y, w, h, callback=None)`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y`, `w`, `h` | `int` | — | Geometry in pixels |
| `callback` | `callable` or `None` | `None` | Invoked as `callback(label)` with the clicked tab name |

Public instance attributes: `labels` (`["Console", "Media", "Network", "Settings"]`), `active` (str, default `"Console"`), `callback`.

#### `set_active(s)`

- **Signature:** `set_active(s)`
- **Parameters:** `s` (`str`) — label to mark active; converted with `str()`.
- **Returns:** `None`
- **Errors:** none.
- Invalidates the bar.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none.
- Draws the pill bar; each chip is tinted with its section accent
  (`_SEC_ACCENT`) when selected.

#### `on_click(mx, my)`

- **Signature:** `on_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — click position; `mx` selects the chip.
- **Returns:** `None`
- **Errors:** none.
- Updates `active`, invokes `callback(label)` if set, and invalidates.

### `ShowcaseBackdrop(gui.Widget)`

Full-screen gallery backdrop: cached page gradient, launcher chip strip, and
the stage panel behind the card grid.

Constructor: `ShowcaseBackdrop(x, y, w, h, accent=None)`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y`, `w`, `h` | `int` | — | Geometry in pixels |
| `accent` | `int` or `None` | `None` | Accent colour; `None` uses `T["accent"]` |

Public instance attributes: `accent`, `enabled` (bool, default `False`,
unused by draw), `shell_title` (str), `launcher_items` (list of str),
`launcher_active` (str), `launcher_y`, `launcher_h` (int),
`stage_rect` (`(x, y, w, h)` tuple).

#### `set_accent(accent)`

- **Signature:** `set_accent(accent)`
- **Parameters:** `accent` (`int`) — new accent colour.
- **Returns:** `None`
- **Errors:** none.
- No-op invalidation guard: only invalidates when the accent actually changes.

#### `set_shell(title, items, active, launcher_y, launcher_h)`

- **Signature:** `set_shell(title, items, active, launcher_y, launcher_h)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Shell title |
  | `items` | `list` of `str` | — | Launcher chip labels |
  | `active` | `str` | — | Active launcher label |
  | `launcher_y` | `int` | — | Launcher strip y position (px) |
  | `launcher_h` | `int` | — | Launcher strip height (px) |

- **Returns:** `None`
- **Errors:** none.
- Diffed setter — skips invalidation when nothing changed (called on every interaction from `refresh_header`).

#### `set_stage(x, y, w, h)`

- **Signature:** `set_stage(x, y, w, h)`
- **Parameters:** `x`, `y`, `w`, `h` (`int`) — stage rectangle.
- **Returns:** `None`
- **Errors:** none.
- Diffed setter; invalidates only on change.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; no-op when not visible.
- Blits the page gradient from the native bitmap cache
  (`gui._draw_cached_region`, key `'_grad_cache'`), then draws the launcher
  chip strip and the soft-rounded stage panel.

### `ShowcaseHeader(gui.Widget)`

Gallery page header with title, subtitle, up to three `label=value` metrics,
and a divider rule.

Constructor: `ShowcaseHeader(x, y, w, h, title='', subtitle='')`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y`, `w`, `h` | `int` | — | Geometry in pixels |
| `title` | `str` | `''` | Header title |
| `subtitle` | `str` | `''` | Header subtitle (affects preferred height) |

Public instance attributes: `title`, `subtitle` (str), `accent` (int, default
`T["accent"]`), `metrics` (list of `(label, value)` tuples; first 3 drawn).

#### `set_content(title, subtitle, metrics, accent=None)`

- **Signature:** `set_content(title, subtitle, metrics, accent=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Header title |
  | `subtitle` | `str` | — | Header subtitle |
  | `metrics` | `list` of `(label, value)` | — | Metric pairs rendered as `label=value` (max 3) |
  | `accent` | `int` or `None` | `None` | New accent; `None` keeps the current one |

- **Returns:** `None`
- **Errors:** none.
- Invalidates the header.

#### `preferred_height()`

- **Signature:** `preferred_height()`
- **Parameters:** none.
- **Returns:** `int` — header height in pixels for the current desktop mode and subtitle presence.
- **Errors:** none.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; no-op when not visible.
- Draws title (ellipsized to fit around the metrics), metrics line, subtitle,
  and divider; title/metric layout shares the row.

### `ShowcaseCard(gui.Widget)`

Chrome card with header (title/subtitle/badge/rule), an opaque body that acts
as a partial-redraw background for bg-less children, and child dispatch.
Class attribute `hover_visual = False`.

Constructor: `ShowcaseCard(x, y, w, h, title='', subtitle='', accent=None, badge='')`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y`, `w`, `h` | `int` | — | Geometry in pixels |
| `title` | `str` | `''` | Card title |
| `subtitle` | `str` | `''` | Card subtitle |
| `accent` | `int` or `None` | `None` | Accent colour; `None` uses `T["accent"]` |
| `badge` | `str` | `''` | Right-aligned badge text |

Public instance attributes: `title`, `subtitle`, `accent`, `badge`, `bg`
(opaque, set to `T["window_bg"]`), `children` (list).

#### `add(widget)`

- **Signature:** `add(widget)`
- **Parameters:** `widget` (`gui.Widget`) — child widget; its `_parent` is set to this card.
- **Returns:** `None`
- **Errors:** none.

#### `remove(widget)`

- **Signature:** `remove(widget)`
- **Parameters:** `widget` (`gui.Widget`) — child to detach.
- **Returns:** `None`
- **Errors:** none; silently ignores widgets not in `children`.

#### `focusable_children()`

- **Signature:** `focusable_children()`
- **Parameters:** none.
- **Returns:** `list` of children where `focusable and visible and enabled` are all true.
- **Errors:** none.

#### `header_height()`

- **Signature:** `header_height()`
- **Parameters:** none.
- **Returns:** `int` — header chrome height in pixels for the current desktop mode and subtitle presence.
- **Errors:** none.

#### `content_rect()`

- **Signature:** `content_rect()`
- **Parameters:** none.
- **Returns:** `(x, y, w, h)` tuple of ints — the padded body rectangle below the header.
- **Errors:** none.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; no-op when not visible.
- Skips the drop shadow during partial redraws, blits cached chrome
  (`gui._draw_cached_region`, key `'_chrome_cache'`), then routes each child
  through the native recursive bitmap cache (`gui._draw_child`).

#### `on_click(mx, my)`

- **Signature:** `on_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — click position in pixels.
- **Returns:** `None`
- **Errors:** none.
- Dispatches the click to children in reverse z-order
  (`gui._dispatch_child_pointer_event`).

#### `on_right_click(mx, my)`

- **Signature:** `on_right_click(mx, my)`
- **Parameters:** `mx`, `my` (`int`) — click position in pixels.
- **Returns:** `None`
- **Errors:** none.
- Same reverse-order dispatch as `on_click`.

### `ShowcaseSummary(gui.Widget)`

Structured summary panel: multi-line text where the first line is the title,
`- ` lines render as bullets, and `label: value` lines render as aligned
label/value pairs.

Constructor: `ShowcaseSummary(x, y, w, h, text='', accent=None, fg=None, bg=None)`

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `x`, `y`, `w`, `h` | `int` | — | Geometry in pixels |
| `text` | `str` | `''` | Multi-line content (`\n`-separated) |
| `accent` | `int` or `None` | `None` | Marker/bullet colour; `None` uses `T["accent"]` |
| `fg` | `int` or `None` | `None` | Value text colour; `None` uses the preview palette text colour |
| `bg` | `int` or `None` | `None` | Panel top colour; `None` uses the preview palette field background |

Public instance attributes: `text` (str), `accent`, `fg`, `bg`.

#### `set_text(value)`

- **Signature:** `set_text(value)`
- **Parameters:** `value` (`str`) — new multi-line text; converted with `str()`.
- **Returns:** `None`
- **Errors:** none.
- No-op guard: skips invalidation when the text is unchanged (its draw is the dominant per-click partial cost in the demo).

#### `preferred_height()`

- **Signature:** `preferred_height()`
- **Parameters:** none.
- **Returns:** `int` — height in pixels that fits the title, marker, divider, and all body lines at the current desktop mode.
- **Errors:** none.

#### `draw()`

- **Signature:** `draw()`
- **Parameters:** none.
- **Returns:** `None`
- **Errors:** none; no-op when not visible or when `text` is empty.
- Draws the soft panel, title, accent marker, divider, and the typed body
  lines (bullets, `label: value` pairs, plain section lines).

## Example

From the module docstring — run the main dashboard from the MicroPython
console:

```python
import gui_illustration
gui_illustration.run_demo()
```

Scripted smoke-test usage (e.g. from a test harness or the console; each
prints a one-line, log-greppable result):

```python
import gui_illustration
print(gui_illustration.pv())    # GUI_VIDEO ok=...   (video player probe)
print(gui_illustration.pm())    # GUI_MEDIA ok=...   (dashboard media preview)
print(gui_illustration.pwa())   # GUI_WIDGET_TABS ok=... (all widget-demo tabs)
print(gui_illustration.pwi())   # GUI_WIDGET_INTERACTIONS ok=... (12 cases)
```
