# `gui` — responsive widget toolkit and event-loop framework for NexusAI OS

- **Source:** `micropython_port/gui.py`
- **Import:** `import gui`
- **Native FFI:** `_gui` (kernel GUI/window-manager FFI: drawing primitives, mouse/keyboard, themes, desktop chrome, widget bitmap cache, idle wait); optionally probes `_camera` (GPU-3D status badge only)
- **Category:** GUI

## Overview

`gui` is the complete device-side widget toolkit that runs on the kernel's sandboxed MicroPython VM. It provides a `Widget` base class, ~20 concrete widgets (Label, Button, CheckBox, RadioGroup/RadioButton, Panel, Card, Switch, Badge, TextBox, InputField, ProgressBar, Slider, SpinBox, ScrollBar, ListBox, Dropdown, Table, Canvas, Image, VideoPlayer), layout containers (HBox, VBox), chrome (Window, Dialog, MessageBox, ContextMenu, TabView, MenuBar, StatusBar, Toast), a `Timer` primitive, and the `App` event loop (mouse, keyboard, focus cycling, hover, tooltips, timers, shortcuts, overlay stack, z-order, partial-redraw damage tracking).

Almost all drawing and input goes through the `_gui` native module; several renderers (Button/CheckBox/RadioButton/ProgressBar/metric-rows-log cards) have native fast paths that are presence-probed at import (`HAS_NATIVE_BUTTON`, `HAS_NATIVE_PROGRESS`, `HAS_NATIVE_CHECK`, `HAS_NATIVE_METRIC_CARD`, `HAS_NATIVE_ROWS_CARD`, `HAS_NATIVE_LOG_CARD`) with pure-Python draw fallbacks, so the module also runs on older kernels. The per-widget bitmap cache, native hit-test registry, hover tint blit, exact-rect presents, and WFE idle doze are likewise capability-gated (`HAS_WIDGET_CACHE`, `HAS_NATIVE_HITTEST`, `HAS_HOVER_BLIT`, `HAS_FRAME_RECT`, `HAS_IDLE_WAIT`, `HAS_CACHE_UPDATE`). Wall-clock pacing uses `_gui.monotonic_ms()`/`monotonic_us()` when present (AArch64 `cntvct`, wrapping 30-bit ticks), falling back to a per-call soft ticker so import never hard-depends on the native clock.

Platform notes baked into the file: `TOUCH_MODE` is on by default (minimum touch target 56 px, touch metrics re-scaled per display profile); UI scale is integer-matched to the Rust `wm.rs` shell (`sc()`); `HOVER_HIGHLIGHT` defaults to `False` (hover tracking and tooltips still work, no tint paint); the module targets MicroPython, not CPython — no bignum, no generators in hot paths, and shims for `property`/`set`/`reversed` exist so the file still imports on minimal builds (these shims are internal, not API). Divergence from any CPython GUI library: this module mimics no CPython package; its `ticks_ms`/`ticks_diff` follow the MicroPython `time` convention (30-bit wrap-aware), not CPython's unbounded `time.monotonic()`.

## Constants and module variables

### Colours (ARGB `0xAARRGGBB` ints)

| Name | Value | Meaning |
|---|---|---|
| `WHITE` | `0xFFFFFFFF` | Opaque white |
| `BLACK` | `0xFF000000` | Opaque black |
| `SILVER` | `0xFFE0E0E0` | Light grey |
| `GRAY` | `0xFF808080` | Mid grey |
| `DARK_GRAY` | `0xFF404040` | Dark grey |
| `RED` | `0xFFE81123` | Standard red |
| `GREEN` | `0xFF00A000` | Standard green |
| `BLUE` | `0xFF0078D4` | Standard blue |
| `YELLOW` | `0xFFFFB900` | Standard yellow |
| `CYAN` | `0xFF00B7C3` | Standard cyan |
| `MAGENTA` | `0xFFB4009E` | Standard magenta |
| `NAVY` | `0xFF1A1A2E` | Dark navy |
| `TEAL` | `0xFF008080` | Teal |
| `ORANGE` | `0xFFD83B01` | Standard orange |
| `PURPLE` | `0xFF744DA9` | Standard purple |

### Theme

| Name | Value / Type | Meaning |
|---|---|---|
| `SHELL_THEME` | dict | "Geist" theme: colour fields (`desktop_top`, `window_bg`, `accent`, `text`, …) plus `border_radius` (12). Mutable; keys updated by `sync_shell_theme()`. |
| `ACCENT`, `ACCENT_HOVER`, `ACCENT_DARK`, `ACCENT_LIGHT` | int | Aliases into `SHELL_THEME` (`ACCENT_DARK` is a legacy alias of `ACCENT_HOVER`). Refreshed by `sync_shell_theme()`. |
| `COL_TEXT`, `COL_TEXT_SEC`, `COL_TEXT_INV`, `COL_BORDER`, `COL_BORDER_ACTIVE`, `COL_SEP`, `COL_FOCUS`, `COL_SELECT`, `COL_HOVER`, `COL_PRESSED`, `COL_DISABLED`, `COL_DISABLED_BG` | int | Semantic colour slots derived from `SHELL_THEME`. |
| `COL_TITLE_ACTIVE_TOP/BOT`, `COL_TITLE_INACTIVE_TOP/BOT`, `COL_TITLE_TEXT_ACTIVE/INACTIVE`, `COL_CLOSE_BG`, `COL_CLOSE_HOVER`, `COL_CAPTION_BG`, `COL_CAPTION_HOVER`, `COL_SCROLLBAR_TRACK`, `COL_SCROLLBAR_THUMB` | int | Window-chrome colour slots derived from `SHELL_THEME`. |
| `DESKTOP`, `WINDOW_BG`, `COL_WIN_BG`, `COL_INPUT_BG`, `TOOLTIP_BG`, `TOOLTIP_FG` | int | Background colours derived from `SHELL_THEME`. |

### Touch profile

| Name | Value | Meaning |
|---|---|---|
| `TOUCH_MODE` | `True` | Touch-first metrics on (enlarged targets/slop). |
| `TOUCH_MIN_TARGET` | 56 | Minimum touch-target size in px. |
| `TOUCH_HIT_SLOP` | 8 | Extra hit-test slop for focusable widgets. |
| `TOUCH_SCALE` | 1.0 / 1.15 / 1.3 | Finger-size scale, set by `set_touch_profile()`. |
| `TOUCH_LONG_PRESS_MS` | 650 | Press duration for `on_long_press`. |
| `TOUCH_LONG_PRESS_MOVE_PX` | 12 | Max pointer drift (scaled) that still counts as a hold. |
| `TOUCH_FLICK_MIN_ROWS_PER_SEC` | 0.45 | Flick-velocity threshold for ListBox inertia. |
| `TOUCH_INERTIA_DECAY` | 0.94 | Per-tick inertia velocity decay. |
| `TOUCH_SCROLL_VELOCITY_BLEND` | 0.35 | Velocity low-pass blend during drag. |
| `TOUCH_INERTIA_TIMER_MS` | 16 | Inertia timer interval. |

### Key codes (Linux evdev)

`KEY_ESC=1`, digits `KEY_1..KEY_0 = 2..11`, `KEY_MINUS=12`, `KEY_EQUAL=13`, `KEY_BACKSPACE=14`, `KEY_TAB=15`, letters `KEY_Q..KEY_P = 16..25`, `KEY_LBRACKET=26`, `KEY_RBRACKET=27`, `KEY_ENTER=28`, `KEY_LCTRL=29`, `KEY_A..KEY_L = 30..38`, `KEY_SEMICOLON=39`, `KEY_APOSTROPHE=40`, `KEY_GRAVE=41`, `KEY_LSHIFT=42`, `KEY_BACKSLASH=43`, `KEY_Z..KEY_M = 44..50`, `KEY_COMMA=51`, `KEY_DOT=52`, `KEY_SLASH=53`, `KEY_RSHIFT=54`, `KEY_LALT=56`, `KEY_SPACE=57`, `KEY_CAPS=58`, `KEY_F1..KEY_F10 = 59..68`, `KEY_F11=87`, `KEY_F12=88`, `KEY_RCTRL=97`, `KEY_RALT=100`, `KEY_HOME=102`, `KEY_UP=103`, `KEY_PGUP=104`, `KEY_LEFT=105`, `KEY_RIGHT=106`, `KEY_END=107`, `KEY_DOWN=108`, `KEY_PGDN=109`, `KEY_DELETE=111`. US-QWERTY only; non-printable codes map to `None` via `key_to_char()`.

### Theme field / built-in theme / icon indices

| Name | Value | Meaning |
|---|---|---|
| `THEME_FIELD_DESKTOP_TOP..THEME_FIELD_SHADOW_COLOR` | 0..31 | Colour field indices for custom themes (e.g. `THEME_FIELD_ACCENT=11`, `THEME_FIELD_TEXT=16`); `THEME_FIELD_COUNT=32`. |
| `THEME_DARK`, `THEME_GEIST`, `THEME_CATPPUCCIN`, `THEME_GITHUB`, `THEME_NORD`, `THEME_SOLARIZED` | 0..5 | Built-in theme indices. |
| `ICON_COMPUTER`, `ICON_FOLDER`, `ICON_DOCUMENT`, `ICON_RECYCLE` | 0..3 | Desktop icon kinds for `add_icon()`. |
| `THEME_WINDOW_BG..THEME_CLIENT_BG` | 0..7 | Card-slot colour indices (mirror `GUI_THEME` in `python.rs`). |
| `THEME_FW_ACCENT..THEME_FW_TEXT_INV` | 8..17 | Framework colour slots pushed to the native renderers by `_sync_framework_theme()`. |

### Animation / gesture / capability flags

| Name | Value | Meaning |
|---|---|---|
| `ANIM_FADE_IN`, `ANIM_FADE_OUT`, `ANIM_SLIDE_LEFT`, `ANIM_SLIDE_RIGHT`, `ANIM_SLIDE_DOWN` | 0..4 | Animation kinds for `anim_start()`. |
| `GESTURE_NONE`, `GESTURE_TAP`, `GESTURE_HOLD`, `GESTURE_SWIPE_LEFT/RIGHT/UP/DOWN` | 0..6 | Gesture codes returned by `touch_up()`. |
| `HAS_NATIVE_METRIC_CARD`, `HAS_NATIVE_ROWS_CARD`, `HAS_NATIVE_LOG_CARD`, `HAS_NATIVE_HITTEST`, `HAS_WIDGET_CACHE`, `HAS_CACHE_UPDATE`, `HAS_IDLE_WAIT`, `HAS_FRAME_RECT`, `HAS_HOVER_BLIT`, `HAS_NATIVE_BUTTON`, `HAS_NATIVE_PROGRESS`, `HAS_NATIVE_CHECK` | bool | True when the corresponding `_gui` native function exists (probed at import). |
| `HOVER_HIGHLIGHT` | `False` | Operator flag: when False, hover crossings do no painting (tracking/tooltips still live). |
| `EVAL_MOUSE_TRACE` | `False` | Debug: print `GUI_MOUSE` lines on state change. |

## Functions

### `ticks_us()`
- **Signature:** `ticks_us()`
- **Parameters:** none.
- **Returns:** int — monotonic microseconds, wrapping 30-bit; real `cntvct` via `_gui.monotonic_us()` when available, else `ticks_ms() * 1000`.
- **Errors:** none.
- Native-clock bridge; safe under MicroPython's 31-bit small-int limit.

### `ticks_ms()`
- **Signature:** `ticks_ms()`
- **Parameters:** none.
- **Returns:** int — monotonic milliseconds, wrapping 30-bit; real wall-clock when `_gui.monotonic_ms()` is present, else a legacy soft ticker (+16 per call).
- **Errors:** none (probe failure at import falls back silently after printing `GUI_RT_PROBE failed:`).

### `ticks_diff(a, b)`
- **Signature:** `ticks_diff(a, b)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `a` | int | — | later tick value | | `b` | int | — | earlier tick value |
- **Returns:** int — wrap-aware `a - b` for 30-bit ticks (correct for |a−b| < 2²⁹).
- **Errors:** none.

### `sync_shell_theme(theme=None)`
- **Signature:** `sync_shell_theme(theme=None)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `theme` | dict \| None | `None` | partial theme dict; present keys override `SHELL_THEME` |
- **Returns:** dict — the updated `SHELL_THEME`.
- **Errors:** none. Pushes framework colours to the native renderers and clears the widget bitmap cache.

### `draw_modal_backdrop(x, y, w, h, focus_rect=None, accent=None)`
- **Signature:** `draw_modal_backdrop(x, y, w, h, focus_rect=None, accent=None)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | top-left of scrim | | `w`, `h` | int | — | scrim size; ≤0 is a no-op | | `focus_rect` | tuple \| None | `None` | `(fx, fy, fw, fh)` rect to surround with halo/border rings | | `accent` | int \| None | `ACCENT` | accent colour for the tint |
- **Returns:** None.
- **Errors:** none. Draws a frosted gradient scrim plus optional focus halo.

### `ui_scale()`
- **Signature:** `ui_scale()`
- **Returns:** int — current UI scale factor (1 = 640×480 base, 2 = ≥720p, 3 = 2160p, 4 = 2880p, 5 = ≥4320p).

### `text_scale()`
- **Signature:** `text_scale()`
- **Returns:** int — text scale, capped at 2 so the bitmap font does not block up at 4K+.

### `set_ui_scale(screen_h)`
- **Signature:** `set_ui_scale(screen_h)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `screen_h` | int | — | screen height in px |
- **Returns:** None. Sets the module `_ui_scale` from height thresholds (4320→5, 2880→4, 2160→3, 1080/720→2, else 1).

### `sc(px)`
- **Signature:** `sc(px)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `px` | int | — | base-pixel value |
- **Returns:** int — `px * ui_scale()` (integer multiply, matches Rust `wm.rs`).

### `touch_px(px)`
- **Signature:** `touch_px(px)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `px` | int | — | logical touch size |
- **Returns:** int — `px` scaled by the current `TOUCH_SCALE` profile, rounded.

### `set_touch_profile(screen_w, screen_h)`
- **Signature:** `set_touch_profile(screen_w, screen_h)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `screen_w`, `screen_h` | int | — | display size in px |
- **Returns:** None. Sets `TOUCH_SCALE` from the shortest edge: ≤480→1.0, ≤720→1.15, else 1.3.

### `argb(a, r, g, b)`
- **Signature:** `argb(a, r, g, b)`
- **Returns:** int — packed 32-bit `0xAARRGGBB` (each component masked to 8 bits).

### `rgb(r, g, b)`
- **Signature:** `rgb(r, g, b)`
- **Returns:** int — opaque packed colour (`a=0xFF`).

### `color_components(c)`
- **Signature:** `color_components(c)`
- **Returns:** tuple `(a, r, g, b)` of 8-bit ints unpacked from a 32-bit colour.

### `color_blend(c1, c2, t)`
- **Signature:** `color_blend(c1, c2, t)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `c1`, `c2` | int | — | colours to interpolate | | `t` | int | — | 0→`c1`, 256→`c2` (clamped) |
- **Returns:** int — linearly interpolated colour.

### `color_darken(c, amount=40)`
- **Signature:** `color_darken(c, amount=40)`
- **Returns:** int — colour with each RGB channel reduced by `amount` (floored at 0); alpha unchanged.

### `color_lighten(c, amount=40)`
- **Signature:** `color_lighten(c, amount=40)`
- **Returns:** int — colour with each RGB channel increased by `amount` (capped at 255); alpha unchanged.

### `color_alpha(c, alpha)`
- **Signature:** `color_alpha(c, alpha)`
- **Returns:** int — colour `c` with its alpha channel replaced by `alpha`.

### `key_to_char(code, shift=False, caps=False)`
- **Signature:** `key_to_char(code, shift=False, caps=False)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `code` | int | — | evdev key code | | `shift` | bool | `False` | Shift held | | `caps` | bool | `False` | Caps Lock active (flips letters only) |
- **Returns:** 1-char str, or `None` when the code has no printable US-QWERTY mapping.
- **Errors:** none (sentinel `None` for non-printable keys).

### `screen_size(display=0)`
- **Signature:** `screen_size(display=0)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `display` | int | `0` | display index |
- **Returns:** tuple `(width, height)` of the given display.

### `screen_count()`
- **Signature:** `screen_count()`
- **Returns:** int — number of active physical displays (always ≥ 1).

### `display_refresh_hz()`
- **Signature:** `display_refresh_hz()`
- **Returns:** int — monitor refresh rate in Hz (EDID-derived; 60 default); clamped to 24–240, so it never returns 0.

### `frame_interval_ms()`
- **Signature:** `frame_interval_ms()`
- **Returns:** int — ms per refresh, rounded (60 Hz → 16); the cadence for one-update-per-frame animation timers.

### `clear(color=DESKTOP)`
- **Signature:** `clear(color=DESKTOP)`
- **Returns:** None. Fills the screen with `color`.

### `mouse()`
- **Signature:** `mouse()`
- **Returns:** tuple `(x, y, buttons)` — buttons bitmask: bit0=left, bit1=right, bit2=middle. FFI bridge to `_gui.mouse()`.

### `message_box(title, message, app=None, on_close=None, ok_label='OK')`
- **Signature:** `message_box(title, message, app=None, on_close=None, ok_label='OK')`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `title` | str | — | dialog title | | `message` | str | — | body text | | `app` | App \| None | `None` | host app (defaults to current) | | `on_close` | callable \| None | `None` | callback fired on close | | `ok_label` | str | `'OK'` | OK-button caption |
- **Returns:** `MessageBox` — the created box, already shown.
- Convenience wrapper around `MessageBox`.

### `show_message(title, message, app=None, on_close=None, ok_label='OK')`
- Alias of `message_box()`; same signature and returns.

### `alert(message, title='Message', app=None, on_close=None, ok_label='OK')`
- **Signature:** `alert(message, title='Message', app=None, on_close=None, ok_label='OK')`
- **Returns:** `MessageBox`. Argument order is `(message, title)` — note the reversed order vs `message_box`.

### `pop_key()`
- **Signature:** `pop_key()`
- **Returns:** tuple `(code, pressed)` with `pressed` as 0/1, or `None` when the queue is empty or the event is malformed.
- **Errors:** never raises; sanitizes malformed native events to `None`.

### `is_key_down(code)`
- **Signature:** `is_key_down(code)`
- **Returns:** bool — whether the given evdev key code is currently held.

### `set_theme(index)`
- **Signature:** `set_theme(index)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `index` | int | — | one of `THEME_*` built-in theme indices |
- **Returns:** None. FFI passthrough.

### `cycle_theme()`
- **Signature:** `cycle_theme()`
- **Returns:** the native result of advancing to the next built-in theme (index).

### `theme_count()`
- **Signature:** `theme_count()`
- **Returns:** int — number of built-in themes.

### `init_custom_theme(base_index=0)`
- **Signature:** `init_custom_theme(base_index=0)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `base_index` | int | `0` | built-in theme to clone as the custom-theme base |
- **Returns:** None.

### `apply_custom_theme()`
- **Signature:** `apply_custom_theme()`
- **Returns:** None. Activates the custom theme.

### `deactivate_custom_theme()`
- **Signature:** `deactivate_custom_theme()`
- **Returns:** None. Returns to the built-in theme.

### `set_custom_theme_color(field, color, refresh=True)`
- **Signature:** `set_custom_theme_color(field, color, refresh=True)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `field` | int | — | `THEME_FIELD_*` index | | `color` | int | — | ARGB colour | | `refresh` | bool | `True` | also `mark_dirty()` |
- **Returns:** None.

### `get_theme_color(field)`
- **Signature:** `get_theme_color(field)`
- **Returns:** int — current colour for the `THEME_FIELD_*` index.

### `set_wallpaper(top_color, bottom_color=None, grid_color=None, refresh=True)`
- **Signature:** `set_wallpaper(top_color, bottom_color=None, grid_color=None, refresh=True)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `top_color` | int | — | desktop gradient top | | `bottom_color` | int \| None | `top_color` | gradient bottom | | `grid_color` | int \| None | `None` | desktop grid colour (only set when given) | | `refresh` | bool | `True` | repaint after applying |
- **Returns:** None.

### `apply_shell_theme(ctl=None, refresh=True)`
- **Signature:** `apply_shell_theme(ctl=None, refresh=True)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `ctl` | DesktopController \| None | `None` | when given, drive the native shell through it instead of module functions | | `refresh` | bool | `True` | repaint after applying |
- **Returns:** None. Pushes the whole `SHELL_THEME` (base `THEME_GEIST`) into the native theme store and wallpaper.

### `add_icon(x, y, label, kind=ICON_COMPUTER)`
- **Signature:** `add_icon(x, y, label, kind=ICON_COMPUTER)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | desktop position | | `label` | str | — | icon caption | | `kind` | int | `ICON_COMPUTER` | one of `ICON_*` kinds |
- **Returns:** native result (icon index). Desktop chrome FFI.

### `remove_icon(index)`
- **Signature:** `remove_icon(index)`
- **Returns:** bool — success.

### `icon_count()`
- **Signature:** `icon_count()`
- **Returns:** int — number of desktop icons.

### `add_window(x, y, w, h, title="Window")`
- **Signature:** `add_window(x, y, w, h, title="Window")`
- **Returns:** native result (window index). Adds a native desktop window (the Rust shell chrome, not the `Window` widget class).

### `close_window(index)`
- **Signature:** `close_window(index)`
- **Returns:** bool — success.

### `move_window(index, x, y)`
- **Signature:** `move_window(index, x, y)`
- **Returns:** bool — success.

### `resize_window(index, w, h)`
- **Signature:** `resize_window(index, w, h)`
- **Returns:** bool — success.

### `set_window_title(index, title)`
- **Signature:** `set_window_title(index, title)`
- **Returns:** bool — success.

### `window_count()`
- **Signature:** `window_count()`
- **Returns:** int — number of native desktop windows.

### `get_window_geom(index)`
- **Signature:** `get_window_geom(index)`
- **Returns:** native window geometry tuple.

### `mark_dirty()`
- **Signature:** `mark_dirty()`
- **Returns:** None. Marks the whole native scene dirty.

### `in_partial_redraw()`
- **Signature:** `in_partial_redraw()`
- **Returns:** bool — True while `App.redraw_widgets` is painting an in-place partial pass. Widgets that blend over pixels outside their rect (shadows, modal scrims) must skip those parts during partial passes to avoid frame-over-frame accumulation.

### `gui_screen_size()`
- **Signature:** `gui_screen_size()`
- **Returns:** native `get_screen_size()` result.

### `focus_window(index)`
- **Signature:** `focus_window(index)`
- **Returns:** bool — success; activates and raises the native desktop window.

### `active_window()`
- **Signature:** `active_window()`
- **Returns:** int — focused native window index, or −1 if none.

### `responsive_width()`
- **Signature:** `responsive_width()`
- **Returns:** int — usable content width for the current screen size.

### `responsive_height()`
- **Signature:** `responsive_height()`
- **Returns:** int — usable content height for the current screen size.

### `content_padding()`
- **Signature:** `content_padding()`
- **Returns:** int — recommended content padding in px for the current screen DPI.

### `grid_layout()`
- **Signature:** `grid_layout()`
- **Returns:** tuple `(columns, gap, padding)` for a responsive grid on the current screen.

### `advance_frame()`
- **Signature:** `advance_frame()`
- **Returns:** None. Ticks the internal frame counter (call once per render loop iteration).

### `is_input_responsive()`
- **Signature:** `is_input_responsive()`
- **Returns:** bool — True when enough frames have passed since the last user action (input-debounce gate).

### `record_user_action()`
- **Signature:** `record_user_action()`
- **Returns:** None. Notifies the debounce system that a user action just occurred.

### `_gui.do_not_interrupt(flag)` (native only)
- **Signature:** `_gui.do_not_interrupt(flag)`, called on the native module (`import _gui`). `gui.py` and `ui.py` have no wrapper.
- **Parameters:** `flag`, truthy or falsy.
- **Returns:** None. While set, no scheduled background job may hold the core under this app. Today that job is the trust-bundle check-in (`cert sync` schedule), which otherwise freezes the screen for up to 15 s. Use it for a procedure step, a recording or anything people watch without touching it. The kernel already detects medical widgets, a running video stream or camera preview, audio recording and the USB-share window by itself. Cleared by `_gui.do_not_interrupt(False)` or when the script that set it ends, unless a background GUI app survives the script. While it is set, `cert status` shows the deferral reason `app-do-not-interrupt`. A board whose app never clears it never checks in online, and its trust bundle expires (`HANDBOOK.md`, "Online check-in"). Added 2026-11-26. The gate is host-tested; this switch has not been exercised end to end in QEMU or on a board.

### `_gui.mark_live_video()` (native only)
- **Signature:** `_gui.mark_live_video()`, called on the native module. `gui.py`'s `VideoPlayer` calls it for every frame it serves (file playback, camera, native blit).
- **Returns:** None. Stamps the kernel's `Video` live-content marker, the same one the NXUI engine sets for its video panes: for 3 s afterwards no scheduled background check-in starts under the app. Call it per frame from your own video or camera drawing code. Added 2026-11-26. Host-tested gate; not exercised end to end in QEMU or on a board.

### `anim_start(win_idx, kind=ANIM_FADE_IN, speed=16)`
- **Signature:** `anim_start(win_idx, kind=ANIM_FADE_IN, speed=16)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `win_idx` | int | — | native window index | | `kind` | int | `ANIM_FADE_IN` | one of `ANIM_*` constants | | `speed` | int | `16` | per-frame increment, 1–256 (16 ≈ 16 frames to complete) |
- **Returns:** None.

### `anim_tick()`
- **Signature:** `anim_tick()`
- **Returns:** int — number of animations still running after advancing one frame.

### `anim_offsets(win_idx)`
- **Signature:** `anim_offsets(win_idx)`
- **Returns:** tuple `(tx, ty, alpha)` — pixel translation offsets (0 when idle) and opacity 0–256 (256 = opaque) for the window's current animation frame.

### `scroll_set_max(view, max_offset)`
- **Signature:** `scroll_set_max(view, max_offset)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `view` | int | — | scroll-view index (0-based) | | `max_offset` | int | — | maximum pixel scroll offset |
- **Returns:** None.

### `scroll_push(view, delta)`
- **Signature:** `scroll_push(view, delta)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `view` | int | — | scroll-view index | | `delta` | int | — | velocity impulse (positive = down) |
- **Returns:** None.

### `scroll_tick()`
- **Signature:** `scroll_tick()`
- **Returns:** bool — True while any scroll physics is still animating.

### `scroll_offset(view)`
- **Signature:** `scroll_offset(view)`
- **Returns:** int — current pixel scroll offset for the view.

### `touch_down(x, y)`
- **Signature:** `touch_down(x, y)`
- **Returns:** None. Notifies the native gesture engine of a press at `(x, y)`.

### `touch_move(x, y)`
- **Signature:** `touch_move(x, y)`
- **Returns:** None. Updates the gesture engine with the current pointer position.

### `touch_up()`
- **Signature:** `touch_up()`
- **Returns:** int — one of the `GESTURE_*` constants.

### `is_holding()`
- **Signature:** `is_holding()`
- **Returns:** bool — True when the current touch is classified as a long-press hold.

### `drag_delta()`
- **Signature:** `drag_delta()`
- **Returns:** tuple `(dx, dy)` — pixel delta since the last `touch_down()`.

### `hwbar_setup(x, y, w, h)`
- **Signature:** `hwbar_setup(x, y, w, h)`
- **Returns:** bool — False on non-RK3588 builds or when the native FFI is absent.
- Prepares the VOP2 ESMART hardware overlay window for a boot/splash progress bar. **Quiescent display only**: setup re-routes the VP2 pipeline, so call it before any `App` event loop presents frames; for in-app progress use the `ProgressBar` widget instead.

### `hwbar_paint(pct, track=0x202020, fill=0x00C853)`
- **Signature:** `hwbar_paint(pct, track=0x202020, fill=0x00C853)`
- **Returns:** bool — True when the overlay was repainted.
- Repaints the overlay: `pct` (0–100) of the window in `fill` colour, the rest in `track`. Hardware scans the overlay out — zero CPU cost per frame.

### `hwbar(x, y, w, h, pct, track=0x202020, fill=0x00C853)`
- **Signature:** `hwbar(x, y, w, h, pct, track=0x202020, fill=0x00C853)`
- **Returns:** bool — True on success (RK3588, quiescent display only).
- One-shot setup (if needed) + paint convenience wrapper.

### `hwbar_off()`
- **Signature:** `hwbar_off()`
- **Returns:** None.
- Disables the hardware overlay plane and returns the display to normal.

### `theme_set(idx, color)`
- **Signature:** `theme_set(idx, color)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `idx` | int | — | card-slot colour index (`THEME_WINDOW_BG`..`THEME_CLIENT_BG`, `THEME_FW_*`) | | `color` | int | — | ARGB colour |
- **Returns:** None. No-op when the native `theme_set` is absent.

### `draw_metric_card(x, y, w, h, scale, desktop, active, progress, accent, title, value, subtitle)`
- **Signature:** `draw_metric_card(x, y, w, h, scale, desktop, active, progress, accent, title, value, subtitle)`
- **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | card rect | | `scale` | int | — | UI scale | | `desktop` | bool | — | desktop-mode chrome | | `active` | bool | — | active/highlighted | | `progress` | int | — | progress value 0–100 | | `accent`, `desktop` | int/bool | — | colours/flags | | `title`, `value`, `subtitle` | str | — | texts (coerced via `str()`) |
- **Returns:** None. Native whole-card renderer (no-op path only exists when the native fn is absent — call sites gate on `HAS_NATIVE_METRIC_CARD`).

### `draw_rows_card(x, y, w, h, scale, desktop, accent, active_row, title, badge, footer, rows)`
- **Signature:** `draw_rows_card(x, y, w, h, scale, desktop, accent, active_row, title, badge, footer, rows)`
- **Parameters:** `rows` is a list of `(label, status, color)` tuples with pre-resolved colours; other params as in `draw_metric_card`. `title`/`badge`/`footer` coerced via `str()`.
- **Returns:** None. Native rows-card renderer (gated by `HAS_NATIVE_ROWS_CARD` at call sites).

### `draw_log_card(x, y, w, h, scale, desktop, accent, active_row, title, badge, lines)`
- **Signature:** `draw_log_card(x, y, w, h, scale, desktop, accent, active_row, title, badge, lines)`
- **Parameters:** `lines` is a list of `(text, color)` tuples with pre-resolved colours; other params as above.
- **Returns:** None. Native log-card renderer (gated by `HAS_NATIVE_LOG_CARD` at call sites).

### Low-level drawing wrappers

One-line FFI bridges; coordinates in px, colours ARGB ints.

- **`fill_rect(x, y, w, h, color)`** — filled rectangle. Returns None.
- **`draw_text(x, y, text, fg=BLACK, bg=0, scale=0, font=None, bold=False)`** — text; `text` coerced via `str()`. Without `font` this is the bitmap font and `scale=0` resolves to the capped `text_scale()`. With `font='<family>'` (a name from `fonts()`, e.g. `'inter'`) the text is drawn anti-aliased and proportional from a font pack, `bold=True` selects the family's bold weight, and `scale` is not capped (`scale=n` is a `16*n` px row; packs carry 1, 2, 3, 4 and 6). A family that is not installed, `'builtin'`, or an older kernel draws the bitmap font. Returns the x after the last glyph.
- **`text_width(text, scale=0, font=None, bold=False)`** (2026-11-28) — the pixel width the matching `draw_text` call advances, without drawing. Use it to centre or right-align text drawn with `font=`.
- **`fonts()`** (2026-11-28) — list of font family names available to `font=`; the first is always `'builtin'`. Families are added on the device with the console verb `font install` (see `docs/gui/fonts.md`). The toolkit widgets (`Label`, `Button`, ...) do not take a font: their layout counts 8-px cells and they stay on the bitmap font.
- **`_gui.text_width(text, scale=1)`** — raw FFI: pixel width of `text` in the bitmap font at `scale` (`scale` is NOT auto-resolved). Wide/CJK glyphs advance two 8px cells and Arabic shaping is accounted for, so the result matches what `draw_text` actually advances; returns 0 on invalid input. Used internally by `Label` auto-width, `Button` label centering, and `_fit_text_width`, each with a `len(text) * 8 * scale` fallback when the FFI is absent (host CPython / older images).
- **`draw_button(x, y, w, h, label, pressed=False)`** — native bevel-button renderer.
- **`draw_raised(x, y, w, h)`** — raised 3D frame.
- **`draw_sunken(x, y, w, h)`** — sunken 3D frame.
- **`draw_rgb(x, y, w, h, data)`** — blit an RGB888 byte buffer.
- **`fill_rounded_rect(x, y, w, h, r, color)`** — filled rounded rectangle.
- **`fill_gradient_v(x, y, w, h, top, bot)`** — vertical two-colour gradient.
- **`draw_shadow(x, y, w, h, offset, layers)`** — layered drop shadow.
- **`draw_hline(x, y, length, color)`** — horizontal line.
- **`draw_vline(x, y, length, color)`** — vertical line.
- **`begin_frame()` / `end_frame()`** — frame begin/end bracket for native present management.

### `draw_rect(x, y, w, h, color)`
- **Signature:** `draw_rect(x, y, w, h, color)`
- **Returns:** None. Rectangle outline built from hlines/vlines; no-op when `w` or `h` ≤ 0.

### `fill_top_rounded_rect(x, y, w, h, r, color)`
- **Signature:** `fill_top_rounded_rect(x, y, w, h, r, color)`
- **Returns:** None. Rounded top corners, square bottom; radius clamped to `w//2`/`h`, falls back to `fill_rect` when radius ≤ 0.


### `screenshot(path=None) -> str`

Saves the screen as a PNG and returns the path (default: the next free
`/rec/shot-screen-<n>.png`). Runs to completion before returning. Raises
`OSError(13)` when the operator FS ACL forbids the path, `OSError(19)` with
no display. Every capture is an audit row. Added 2026-11-30.

## Classes

### `DesktopController`
Convenience facade over the module-level theme/desktop functions for scripted customization. Methods delegate 1:1 to the functions of the same names above.

- **`__init__()`** — no arguments.
- **`set_theme(index)`** → delegates `set_theme()`.
- **`cycle_theme()`** → returns next theme index.
- **`use_custom_theme(base_index=0)`** — `init_custom_theme()` + `apply_custom_theme()`.
- **`disable_custom_theme()`** → delegates `deactivate_custom_theme()`.
- **`set_color(field, color, refresh=True)`** → delegates `set_custom_theme_color()`.
- **`color(field)`** → delegates `get_theme_color()`.
- **`set_wallpaper(top_color, bottom_color=None, grid_color=None, refresh=True)`** → delegates `set_wallpaper()`.
- **`add_icon(x, y, label, kind=ICON_COMPUTER)`** / **`remove_icon(index)`** / **`icon_count()`** — icon management.
- **`add_window(x, y, w, h, title="Window")`** / **`close_window(index)`** / **`move_window(index, x, y)`** / **`resize_window(index, w, h)`** / **`set_window_title(index, title)`** / **`window_count()`** / **`window_geom(index)`** — native desktop window management; mutators return bool (except `add_window`, which returns the native index; `window_geom` returns the geometry tuple).
- **`screen_size()`** → delegates `gui_screen_size()`.
- **`refresh()`** → delegates `mark_dirty()`.
- **`focus_window(index)`** — returns bool; activates/raises a native window.
- **`active_window()`** — returns focused window index or −1.

### `Widget`
Base widget. Subclass and override `draw()` and event handlers. Public instance attributes set by `__init__`: `x`, `y`, `w`, `h`, `visible` (True), `enabled` (True — False greys out and suppresses events), `focusable` (False), `focused`, `hovered`, `pressed`, `name` (for `App.find()`), `tooltip` (shown after 600 ms hover), `tag` (free user data), `hit_slop` (0 — extra hit-test margin).

- **`__init__(x, y, w, h)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | top-left position (px) | | `w`, `h` | int | — | size (px) |
- **`move(x, y)`** — move and queue a redraw (union damage with the vacated rect).
- **`resize(w, h)`** — resize and queue a redraw.
- **`bounds()`** — returns `(x, y, w, h)`.
- **`contains(mx, my)`** — bool point-in-rect, including `hit_slop` (and touch slop for focusable widgets in `TOUCH_MODE`).
- **`hit_test(mx, my)`** — bool; `visible and contains()`.
- **`invalidate()`** — request a partial redraw of this widget via the current `App`.
- **`draw()`** — no-op base; override to paint. Painting outside the widget rect must be skipped when `in_partial_redraw()` is True.
- Event handlers (all overridable; base implementations set state flags and no-op):
  - **`on_press(mx, my)`** — left button down over the widget; sets `pressed=True`.
  - **`on_release(mx, my)`** — left button up; clears `pressed`.
  - **`on_click(mx, my)`** — left-button press (same frame as `on_press`). Base: no-op.
  - **`on_right_click(mx, my)`** — right-button press. Base: no-op.
  - **`on_double_click(mx, my)`** — second click within 400 ms (the dispatcher actually uses a 500 ms window). Base: no-op.
  - **`on_drag(mx, my, ox, oy)`** — each frame the left button is held and moves; `ox`/`oy` = click offset from widget origin.
  - **`on_long_press(mx, my)`** — press held ≥ `TOUCH_LONG_PRESS_MS` without moving beyond the slop.
  - **`on_hover_enter(mx, my)`** — cursor entered bounds; sets `hovered=True`.
  - **`on_hover_leave()`** — cursor left bounds.
  - **`on_key(code, pressed)`** — every key event while focused. Base: no-op.
  - **`on_focus()`** / **`on_blur()`** — focus gained/lost visuals.
- **`focusable_children()`** — returns `[]`; containers override to expose focusable descendants.

### `Label`
Static text label with left/center/right alignment.

- **Constants:** `ALIGN_LEFT = 0`, `ALIGN_CENTER = 1`, `ALIGN_RIGHT = 2`.
- **`__init__(x, y, text, fg=COL_TEXT, bg=0, scale=0, align=0, w=0)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `text` | str | — | content | | `fg` | int | `COL_TEXT` | text colour | | `bg` | int | `0` | background colour (0 = transparent) | | `scale` | int | `0` | text scale (0 = auto from `text_scale()`, capped) | | `align` | int | `0` | one of the `ALIGN_*` constants | | `w` | int | `0` | forced width (0 = auto-fit to text) |
- **`text`** (property, get/set) — set is a no-op when unchanged; invalidates on change.
- **`set_text(value)`** — same as setting `.text`.
- **`.value`** — alias of `.text` (get and set), for LLM-generated code.
- **`draw()`** — renders the aligned line; greys out when disabled.

### `Separator`
Thin horizontal or vertical divider.

- **`__init__(x, y, length, vertical=False, color=COL_SEP)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `length` | int | — | line length in px | | `vertical` | bool | `False` | orientation | | `color` | int | `COL_SEP` | line colour |
- **`draw()`** — 2 px-wide line.

### `Button`
Clickable button with hover/press/disabled states. In `TOUCH_MODE`, `w`/`h` are raised to at least `touch_px(96)` / `touch_px(TOUCH_MIN_TARGET)`.

- **`__init__(x, y, w, h, label, callback=None, bg=ACCENT, fg=COL_TEXT_INV, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `label` | str | — | caption | | `callback` | callable \| None | `None` | `callback(button)` fired on release/Enter/Space | | `bg` | int | `ACCENT` | fill colour | | `fg` | int | `COL_TEXT_INV` | label colour | | `tooltip` | str | `''` | hover tooltip |
- **`draw()`** — native renderer when `HAS_NATIVE_BUTTON` (flags: enabled/pressed/hovered/focused), else themed rounded Python draw.
- **`on_release(mx, my)`** — fires `callback` if the release lands inside after a press here.
- **`on_key(code, pressed)`** — Enter/Space activates.

### `CheckBox`
Toggle checkbox with label.

- **Constant:** `BOX = 22` (box edge, base px; re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, label, checked=False, callback=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `label` | str | — | caption | | `checked` | bool | `False` | initial state | | `callback` | callable \| None | `None` | `callback(checkbox)` on toggle | | `tooltip` | str | `''` | tooltip |
- **`checked`** — bool state attribute.
- **`draw()`** — native renderer when `HAS_NATIVE_CHECK`, else Python checkmark draw.
- **`on_click(mx, my)`** / **`on_key(code, pressed)`** (Space) — toggle (no-op when disabled).

### `RadioGroup`
Mutual-exclusion manager for `RadioButton`s (not a `Widget`).

- **`__init__()`** — no arguments. Attributes: `selected` (current `RadioButton` or None), `on_change` (`callback(group)`).
- **`add(btn)`** — register a button; stamps `btn._group`.
- **`select(btn)`** — clear the previous selection, check `btn`, fire `on_change` (no-op when `btn` is already selected).

### `RadioButton`
Radio button that belongs to a `RadioGroup`.

- **Constant:** `DOT = 22` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, label, group=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `label` | str | — | caption | | `group` | RadioGroup \| None | `None` | auto-registered when given | | `tooltip` | str | `''` | tooltip |
- **`draw()`** — dot + label; native path shares `draw_check` with radio flag bit.
- **`on_click(mx, my)`** / **`on_key(code, pressed)`** (Space) — select via the group.

### `Panel`
Rectangular container with optional border and child widgets.

- **`__init__(x, y, w, h, style='raised', bg=WINDOW_BG)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `style` | str | `'raised'` | `'raised'` \| `'sunken'` \| `'flat'` \| `'none'` | | `bg` | int | `WINDOW_BG` | fill colour |
  - Attribute: `padding = 4` (auto-layout hint), `children = []`.
- **`add(widget)`** / **`remove(widget)`** — child management (stamps `_parent`).
- **`focusable_children()`** — visible+enabled+focusable children.
- **`draw()`** — border/fill plus cache-routed children.
- **`on_click(mx, my)`** / **`on_right_click(mx, my)`** — dispatch to children (top-most first).

### `Card`
Elevated surface with optional accent bar, title rule, and children.

- **`__init__(x, y, w, h, title='', accent_color=None, bg=None, padding=12)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `title` | str | `''` | header text (empty = no header) | | `accent_color` | int \| None | `None` | left-edge accent bar colour (None = no bar) | | `bg` | int \| None | `COL_WIN_BG` | body colour | | `padding` | int | `12` | inner padding, logical px |
- **`add(widget)`** / **`remove(widget)`** / **`focusable_children()`** — as `Panel`.
- **`draw()`** — drop shadow, border, accent bar, title + separator, cached children.
- **`on_click(mx, my)`** / **`on_right_click(mx, my)`** — child dispatch.

### `Switch`
iOS/Material-style pill toggle for settings screens.

- **Constants:** `PILL_W = 44`, `PILL_H = 24` (base px, scaled).
- **`__init__(x, y, label='', checked=False, callback=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `label` | str | `''` | trailing caption | | `checked` | bool | `False` | initial state | | `callback` | callable \| None | `None` | `callback(switch)` on toggle | | `tooltip` | str | `''` | tooltip |
- **`draw()`** — sliding-knob pill.
- **`on_click(mx, my)`** / **`on_key(code, pressed)`** (Space) — toggle with callback.

### `Badge`
Small coloured pill label for status/counts/tags.

- **`__init__(x, y, text, bg=None, fg=WHITE)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `text` | str | — | content (auto-sizes the pill) | | `bg` | int \| None | `ACCENT` | pill colour | | `fg` | int | `WHITE` | text colour |
- **`text`** (property, get/set) — re-setting resizes the pill with union-damage redraw.
- **`draw()`** — rounded pill + centred text.

### `TextBox`
Sunken display-only (read-only) text field; supports multi-line `\n` content clipped to the box height.

- **`__init__(x, y, w, h=20, text='', fg=COL_TEXT, bg=COL_INPUT_BG)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w` | int | — | rect | | `h` | int | `20` | height | | `text` | str | `''` | content | | `fg` | int | `COL_TEXT` | text colour | | `bg` | int | `COL_INPUT_BG` | fill colour |
- **`text`** (property, get/set; no-op guard) / **`set_text(value)`**.
- **`draw()`** — sunken frame + fitted lines.

### `InputField`
Single-line editable text field with cursor, scrolling view, placeholder, password masking, and Ctrl+A/C/X/V clipboard shortcuts.

- **`__init__(x, y, w, h=40, text='', placeholder='', fg=COL_TEXT, bg=COL_INPUT_BG, max_len=255, read_only=False, password_char='', tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w` | int | — | rect | | `h` | int | `40` | height (raised to touch minimum in `TOUCH_MODE`) | | `text` | str | `''` | initial content | | `placeholder` | str | `''` | hint shown when empty and unfocused | | `fg` | int | `COL_TEXT` | text colour | | `bg` | int | `COL_INPUT_BG` | fill colour | | `max_len` | int | `255` | max characters | | `read_only` | bool | `False` | navigation allowed, editing blocked | | `password_char` | str | `''` | mask char (e.g. `'*'`); empty = plain | | `tooltip` | str | `''` | tooltip |
  - Callback attributes: `on_change(field)`, `on_enter(field)` (Enter), `on_escape(field)` (Esc).
- **`text`** (property, get/set; set moves cursor to end and resets scroll) / **`set_text(value)`**.
- **`.value`** — alias of `.text`.
- **`draw()`** — themed frame, caret, placeholder, read-only rule.
- **`on_click(mx, my)`** — position cursor by click column.
- **`on_double_click(mx, my)`** — select all (cursor to end, view reset).
- **`on_key(code, pressed)`** — full editing: Backspace/Delete, arrows, Home/End, Enter/Esc callbacks, Ctrl+A/C/X/V against the module clipboard, printable insert honouring `max_len` and Caps/Shift.

### `ProgressBar`
Horizontal progress bar (0–100) with optional percentage label.

- **`__init__(x, y, w, h=20, value=0, fg=ACCENT, bg=COL_SEP, show_text=False, indeterminate=False)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w` | int | — | rect | | `h` | int | `20` | height | | `value` | int | `0` | percent 0–100 | | `fg` | int | `ACCENT` | bar colour | | `bg` | int | `COL_SEP` | track colour | | `show_text` | bool | `False` | draw the `%d%%` label | | `indeterminate` | bool | `False` | animated shuttle mode |
- **`step(delta=5)`** — increase value by `delta`, capped at 100; invalidates.
- **`tick()`** — advance the indeterminate shuttle one step.
- **`draw()`** — native renderer when `HAS_NATIVE_PROGRESS` (non-indeterminate only), else Python track/fill/label.

### `Slider`
Horizontal/vertical slider; drag, click track, arrow/Home/End keys.

- **Constant:** `THUMB = 20` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, h=32, min_val=0.0, max_val=100.0, value=0.0, vertical=False, callback=None, show_value=False, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w` | int | — | rect | | `h` | int | `32` | height | | `min_val`, `max_val` | float | `0.0`/`100.0` | value range | | `value` | float | `0.0` | initial value | | `vertical` | bool | `False` | orientation | | `callback` | callable \| None | `None` | `callback(slider)` on change | | `show_value` | bool | `False` | numeric label beside the track | | `tooltip` | str | `''` | tooltip |
  - Attribute: `clear_bg` (None, or a colour a container sets so partial redraws erase the overhanging thumb — see source comment).
- **`preferred_width(min_track=None)`** — int ideal width given a minimum track length (default `max(sc(96), THUMB + sc(12))`).
- **`draw()`** — track, filled portion, round thumb, optional value label.
- **`on_press(mx, my)`** / **`on_drag(mx, my, ox, oy)`** — set value from pointer (fires callback).
- **`on_release(mx, my)`** — clear pressed.
- **`on_click(mx, my)`** — no-op (handled by `on_press`).
- **`on_key(code, pressed)`** — arrows step by range/20; Home/End jump to min/max.

### `SpinBox`
Integer spin box with +/- buttons; keyboard arrows, PgUp/PgDn (×10), Home/End.

- **Constant:** `BTN_W = 28` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w=96, h=40, min_val=0, max_val=100, value=0, step=1, callback=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `w` | int | `96` | total width | | `h` | int | `40` | height | | `min_val`, `max_val` | int | `0`/`100` | value range (clamped) | | `value` | int | `0` | initial value | | `step` | int | `1` | increment | | `callback` | callable \| None | `None` | `callback(spinbox)` on change | | `tooltip` | str | `''` | tooltip |
- **`draw()`** — field + split +/- shell.
- **`on_click(mx, my)`** — top half +step, bottom half −step.
- **`on_key(code, pressed)`** — Up/Down ±step, PgUp/PgDn ±10×step, Home/End min/max.

### `ScrollBar`
Standalone vertical/horizontal scroll bar with proportional thumb.

- **Constant:** `BTN = 24` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, h, total=100, visible_count=10, vertical=True, callback=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `total` | int | `100` | total items (≥1) | | `visible_count` | int | `10` | items visible at once (≥1) | | `vertical` | bool | `True` | orientation | | `callback` | callable \| None | `None` | `callback(scrollbar)` on position change |
  - Attribute: `pos` — current scroll position (0..`total − visible_count`).
- **`draw()`** — track + hover/press-highlighted thumb.
- **`on_press(mx, my)`** — grab thumb or arm track jump.
- **`on_click(mx, my)`** — page toward click.
- **`on_drag(mx, my, ox, oy)`** — thumb drag.
- **`on_release(mx, my)`** — clear pressed/grab.

### `ListBox`
Scrollable single-selection list with hover row highlight, touch drag + flick inertia, optional internal scrollbar.

- **Constant:** `ROW_H = 30` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, h, items=None, callback=None, on_double_click=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `items` | list \| None | `None` | initial item strings | | `callback` | callable \| None | `None` | `callback(listbox)` on selection | | `on_double_click` | callable \| None | `None` | `callback(listbox)` on row activation (double-click / Enter / long-press) | | `tooltip` | str | `''` | tooltip |
  - Attributes: `items`, `selected` (−1 = none), `hover_row`, `scroll`.
- **`move(x, y)`** / **`resize(w, h)`** — geometry; rebuilds the internal scrollbar.
- **`dispose()`** — stops the inertia timer (called by `App` on removal).
- **`set_items(items)`** — replace items (no-op guard on identical content); resets selection/scroll.
- **`draw()`** — border, zebra rows, selection/hover highlight, scrollbar.
- **`on_hover_enter(mx, my)`** / **`on_hover_leave()`** — row hover tracking.
- **`on_click(mx, my)`** — select row (routes to internal scrollbar first).
- **`on_press(mx, my)`** — begin touch drag; stop inertia.
- **`on_drag(mx, my, ox, oy)`** — touch scroll with velocity tracking.
- **`on_release(mx, my)`** — launch flick inertia when the flick velocity exceeds `TOUCH_FLICK_MIN_ROWS_PER_SEC`.
- **`on_long_press(mx, my)`** — activate row (double-click callback).
- **`on_double_click(mx, my)`** — select + activate row.
- **`on_key(code, pressed)`** — Up/Down/Home/End/PgUp/PgDn navigate + select; Enter activates.

### `Dropdown`
Combo-box: closed control + chevron; click opens a light (non-modal) overlay `ListBox` popup below/above, clamped to the screen.

- **Constants:** `ARROW_W = 28`, `POP_ROWS = 5` (both re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, h=40, items=None, callback=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w` | int | — | rect | | `h` | int | `40` | height | | `items` | list \| None | `None` | option strings | | `callback` | callable \| None | `None` | `callback(dropdown)` after a popup selection | | `tooltip` | str | `''` | tooltip |
  - Attribute: `selected` (0 when items exist, else −1).
- **`move(x, y)`** / **`resize(w, h)`** — keep the popup geometry in sync.
- **`draw()`** — closed control with chevron (up when open).
- **`on_click(mx, my)`** — toggle the popup.
- **`on_key(code, pressed)`** — Enter/Space toggle popup; Up/Down change selection when closed; Esc closes.

### `Table`
Simple data grid: header row, weighted columns, selection, optional scrollbar.

- **Constants:** `HEADER_H = 28`, `ROW_H = 26` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, h, columns=None, rows=None, callback=None, on_double_click=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `columns` | list \| None | `None` | column specs: label str or `(label, weight, align)` tuple; `weight` ≥ 1 int, `align` one of `Label.ALIGN_*` or `'left'/'center'/'right'` | | `rows` | list \| None | `None` | row tuples (ragged rows padded with `''`) | | `callback` | callable \| None | `None` | `callback(table)` on selection change | | `on_double_click` | callable \| None | `None` | `callback(table)` on row activation | | `tooltip` | str | `''` | tooltip |
  - Attribute: `selected` (−1 = none), `scroll`.
- **`set_columns(columns)`** — replace column specs (no-op guard on identical content).
- **`set_rows(rows, preserve_selection=False)`** — replace rows; keeps selection only when `preserve_selection` and still valid.
- **`selected_row()`** — the selected row tuple, or None.
- **`select(index, notify=True)`** — select a row, scroll it into view, fire callback (idempotent — re-selecting the same row does nothing).
- **`move(x, y)`** / **`resize(w, h)`** — geometry; rebuilds the scrollbar.
- **`draw()`** — header, accent underline, zebra/selection rows, per-column dividers, scrollbar.
- **`on_hover_enter/leave`**, **`on_click`**, **`on_press`**, **`on_release`**, **`on_drag`** — row hover + selection/scrollbar routing.
- **`on_double_click(mx, my)`** — select without callback, then activate.
- **`on_key(code, pressed)`** — Up/Down/Home/End/PgUp/PgDn via `select()`; Enter activates.

### `Canvas`
Custom-drawn widget: fill background, then invoke your painter.

- **`__init__(x, y, w, h, bg=WHITE, on_paint=None, on_click_cb=None, on_right_click_cb=None, tooltip='')`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `bg` | int | `WHITE` | background colour | | `on_paint` | callable \| None | `None` | `on_paint(canvas)` each redraw | | `on_click_cb` | callable \| None | `None` | `on_click_cb(canvas, mx, my)` | | `on_right_click_cb` | callable \| None | `None` | `on_right_click_cb(canvas, mx, my)` | | `tooltip` | str | `''` | tooltip |
- **`draw()`** — fills `bg`, calls `on_paint`.
- **`on_click(mx, my)`** / **`on_right_click(mx, my)`** — invoke the corresponding callback.

### `Image`
Displays an RGB888 byte buffer.

- **`__init__(x, y, w, h, data=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `data` | bytes/buffer \| None | `None` | RGB888 pixel data |
- **`draw()`** — `_gui.draw_rgb()` blit when `data` is set.

### `LiveView`
The open camera, live, with a drawing over it (2026-12-18). The kernel fits the newest frame of the OPEN camera (HDMI input, USB or CSI) into the widget and paints the overlay into the same pixels; it is the same painter as the NXUI `camera src=live` widget. The script opens the camera; the widget only shows it. QEMU-tested with the test pattern; board-untested, rate unmeasured. On RK3588 with the HDMI input at its own size the picture takes the RGA2 route described in `docs/gui/nxui.md` ("Speed"); the app loop makes none of its per-widget copies for this widget.

- **`__init__(x=0, y=0, w=0, h=0, fit='contain', mirror=False, fps=60)`** — no size = the rest of the screen from (`x`, `y`), so `gui.LiveView()` is the whole screen. `fit='contain'` keeps the whole picture with black bars, `'cover'` fills and crops. `fps` is how often the widget asks for a new frame when it is a box inside a window. A whole-screen view does not use it: the kernel shows the frames itself, one per frame of the source, and the app loop runs only when one of its timers is due or the user presses something (`_gui.live_run`; `overlay()` then costs no redraw of the scene). Not measured on a board.
- **`overlay(shapes=())`** — replace the drawing; no argument removes it. Shapes are the tuples of `ui.App.overlay` (`rect`, `fill`, `line`, `text`), positions in thousandths of the picture. A shape the kernel does not know raises `ValueError('bad-value')` at the next draw.
- **`has_picture`** — whether the last draw showed a camera picture.
- **`dispose()`** — stop its timer.

```python
import gui, camera
cap = camera.open_hdmi()
app = gui.App('Live')
view = gui.LiveView()
view.overlay([('rect', 400, 300, 200, 250, '#ff8800', 4),
              ('text', 410, 250, 'box', '#ff8800', 2)])
app.add(view)
app.run()
cap.release()
```

A complete app: `examples/nxtools/hdmi-overlay-gui` (type `hdmi-overlay-gui` on the 5B / 5 Plus images).

### `Browser`
An HTML page drawn with its formatting, with address bar, back, forward, reload, scroll bar and links (2026-12-29). The kernel lays the page out and draws it. Tested in QEMU, not on a board.

```python
import gui
app = gui.App('Help')
b = gui.Browser(0, 0, 1000, 700, url='/sandbox/myapp/help/index.html')
app.add(b)
app.set_focus(b)
app.run()
```

- **`__init__(x, y, w, h, url=None, bar=True, on_navigate=None, on_load=None, scale=0)`** — `bar=False` hides the address bar and its buttons. `scale` = pixels of the screen for one of the page (1 to 4), 0 = by screen size.
- **`open(source)`** — load an `https://` address or a file (full path). It loads when the widget is on the screen.
- **`show(html, base=None)`** — show HTML the app has, as str or bytes. Its links are relative to `base`, an address or the path of a file.
- **`back()`**, **`forward()`**, **`reload()`**, **`stop()`** — a page given with `show()` cannot be loaded again: you can go back to it only while it is one of the last four pages.
- **`url`**, **`title`**, **`error`** — read only. `url` is `''` for a page given with `show()`, `error` is `''` when the page is there.
- **`on_navigate(url)`** — asked before each move of the user (link, address bar, back, forward, reload). Return `False` to stay. If the function fails, the user stays too. The app's own `open()`, `back()` and so on do not ask.
- **`on_load(browser)`** — called when a page is shown or has failed. Pictures may still follow.
- **Keys:** arrows, Page Up / Down, Home, End move the page; Tab goes to the address bar, from link to link and then to the next widget; Enter follows a link; Backspace goes back. Escape closes the app, as everywhere.

What it draws: headings, text, lists, tables, links, PNG and JPEG pictures, and CSS from `<style>`, `style=` and stylesheets (colours, sizes, margins, borders, widths, `@media` with widths). What it does not do:

- No JavaScript, forms, sign-in, cookies, video, SVG, GIF or WebP. Form fields are drawn, but cannot be used.
- Flexbox, grid, floats and positioned boxes are stacked one below the other. A modern public site looks plain or is empty; pages made for it look right.
- Redirects are not followed; the page says so.
- The window does not react while one request runs (up to about 30 seconds with a slow server); it says "Loading". Between requests **Stop** and all other moves work.
- A very large page is cut and says so: 4 MiB of HTML, 1 MiB of CSS, 64 pictures. A server that sends more than 4 MiB for one page, 1 MiB for a stylesheet or 8 MiB for a picture is refused.
- A page from a file can only use files in or below its own folder, and `https://` addresses. A page from a server never reaches files on the device.

**To load from a server** the device must allow it; the page names what is missing, one thing at a time. An Admin

1. puts the server's name on the outbound allow-list (for a private address such as 10.x also the address), with the signed network policy: `make ops-bundle SIGNER_ID=<id> HOSTS=<host> CIDRS=<address>/32`. The new policy replaces the old list, so name every server the device needs;
2. trusts it: `server-pin add <host> <sha256 of its certificate>` or `server-pin add-ca` ([guide](../security/OUTBOUND_TLS_SERVER_AUTH.md)).

The server must offer TLS 1.3 with post-quantum keys. Pictures and stylesheets on other servers need the same. A script also needs the right to use the network. Nothing is loaded while patient records are held. Files need none of this.

A complete app: `examples/nxtools/help-browser`.

### `VideoPlayer`
Plays video or camera frames inside the GUI compositor, driven by a `Timer` at the source fps. Frame source is the `cv2` device shim (`cv2.VideoCapture`); a `demo:` string source selects the built-in synthetic stream.

- **`__init__(x, y, w, h, source, autoplay=True, loop=False, bg=BLACK, fps=None, tooltip='', toggle_on_input=True)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect; ≤0 dimension auto-sizes from the capture | | `source` | str | — | `cv2.VideoCapture` source (path/device) or `'demo:…'` synthetic source | | `autoplay` | bool | `True` | open + play immediately | | `loop` | bool | `False` | restart at end of stream | | `bg` | int | `BLACK` | idle background | | `fps` | int \| None | `None` | forced frame rate (None = capture rate, fallback 30) | | `tooltip` | str | `''` | tooltip | | `toggle_on_input` | bool | `True` | click/Enter/Space toggles play/pause |
  - Properties: `playing` (bool), `error` (str — last failure reason).
- **`open()`** — open the capture; returns bool, records `error` on failure.
- **`play()`** — open (if needed) + start the frame timer; returns bool.
- **`pause()`** — stop decoding, keep the capture open.
- **`stop()`** — pause + rewind to frame 0 + drop the buffered frame.
- **`close()`** — pause + release the capture.
- **`resize(w, h)`** — geometry; a resized `demo:` source re-opens to the new size.
- **`draw()`** — blit frame (native `capture.blit()` fast path when offered, else `_gui.draw_rgb`), with centered status/error text overlays.
- **`on_click(mx, my)`** / **`on_key(code, pressed)`** — play/pause toggle (when `toggle_on_input`).
- **`on_hover_enter(mx, my)`** / **`on_hover_leave()`** — tooltip-driven invalidation.
- **`dispose()`** — `close()`; called by `App` on removal.
- **Errors:** failures are reported via the `error` property and on-screen text, not exceptions; `MemoryError` during decode triggers a GC pass and skips the tick.

### `HBox`
Horizontal auto-layout container: children placed left-to-right, sizes recomputed on `add`.

- **`__init__(x, y, gap=8, children=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | origin | | `gap` | int | `8` | px between children | | `children` | list \| None | `None` | initial widgets |
- **`add(widget)`** — append and reflow (positions the child, recomputes `w`/`h`).
- **`focusable_children()`** — visible+enabled+focusable children.
- **`draw()`** — cache-routed children.
- **`hit_test(mx, my)`** — True when any child hits.
- **`on_click(mx, my)`** / **`on_right_click(mx, my)`** — child dispatch (first-match order).

### `VBox`
Vertical auto-layout container: children placed top-to-bottom. Identical API to `HBox` with **`__init__(x, y, gap=6, children=None)`**.

### `TabView`
Tabbed container; each tab is `(label, [widgets])`. Tab switching blits per-tab cached composites when the widget cache is available.

- **Constant:** `TAB_H = 28` (base tab height; strip metrics also touch-scaled).
- **`__init__(x, y, w, h, content_bg=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `content_bg` | int \| None | `None` | content pane colour (None = `COL_WIN_BG`) |
  - Attribute: `active` (tab index), `on_tab_change` — `callback(tabview, new_index)`.
- **`add_tab(label, widgets=None)`** — append a tab; returns the tab index.
- **`add_to_tab(tab_index, widget)`** — append a widget to an existing tab.
- **`focusable_children()`** — focusable widgets of the active tab.
- **`draw()`** — cached chrome shell + per-tab buttons + active tab children.
- **`on_click(mx, my)`** — tab-strip hit switches tabs; body clicks dispatch to active-tab children.
- **`on_right_click(mx, my)`** — dispatch to active-tab children.
- **`on_key(code, pressed)`** — Left/Right cycle tabs.
- **`on_hover_enter(mx, my)`** / **`on_hover_leave()`** — tab hover tracking (chrome-only fast path).

### `MenuBar`
Horizontal menu bar; menus open as light overlay `ListBox` popups.

- **Constant:** `HEIGHT = 24` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `w` | int | — | width |
- **`add_menu(label, items, callback=None)`** — append a menu; `items` is a list of strings (`'-'` = separator row); `callback(menu_i, item_i, label)` fires on selection. Returns the menu index.
- **`draw()`** — bar with open/hover menu highlighting.
- **`on_hover_enter(mx, my)`** / **`on_hover_leave()`** — menu hover.
- **`on_mouse_move(mx, my)`** — hover follows the pointer; with a menu open, hovering another menu switches to it.
- **`on_click(mx, my)`** — open/close/toggle menus.

### `StatusBar`
Thin status bar with optional right-side panes.

- **Constant:** `HEIGHT = 28` (re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, text='', bg=None, fg=COL_TEXT_SEC)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x`, `y` | int | — | position | | `w` | int | — | width | | `text` | str | `''` | default (no-pane) text | | `bg` | int \| None | `SHELL_THEME["taskbar_bg"]` | background | | `fg` | int | `COL_TEXT_SEC` | text colour |
- **`text`** (property, get/set; no-op guard).
- **`add_pane(text, width)`** — append a fixed-width pane; returns None.
- **`set_pane(index, text)`** — update pane text (no-op when unchanged).
- **`draw()`** — bar + panes with divider rules (or plain text when no panes).

### `Window`
Draggable window with title bar, close button, and children. Double-clicking the title bar toggles maximize.

- **Constants:** `TITLE_H = 40`, `BORDER = 1` (TITLE_H re-scaled by `_apply_touch_metrics()`).
- **`__init__(x, y, w, h, title='Window', resizable=False, on_close=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `title` | str | `'Window'` | title-bar text | | `resizable` | bool | `False` | enable the bottom-right resize grip | | `on_close` | callable \| None | `None` | `on_close(window)` fired by the close button |
  - Attribute: `active` (active-chrome flag), `children = []`.
- **`add(widget)`** / **`remove(widget)`** — child management.
- **`move(x, y)`** — move the window and shift all children by the delta.
- **`client_origin()`** — `(cx, cy)` top-left of the client area.
- **`client_size()`** — `(cw, ch)` usable client size.
- **`focusable_children()`** — visible+enabled+focusable children.
- **`draw()`** — layered shadow, border, gradient title bar, close button, client area, cached children.
- **`on_click(mx, my)`** — close-button hit hides the window and fires `on_close`; otherwise child dispatch.
- **`on_right_click(mx, my)`** — child dispatch.
- **`on_drag(mx, my, ox, oy)`** — title-bar drag moves the window; grip drag resizes (clamped to min 120×60).
- **`on_double_click(mx, my)`** — title-bar double-click toggles maximize.
- **`toggle_maximize(screen_w, screen_h)`** — maximize to the given screen size, or restore the saved geometry.

### `Dialog`
Modal dialog (subclass of `Window`); pushed/popped on the app overlay stack, grabs keyboard focus, dims the full screen behind it (full passes only).

- **`__init__(x, y, w, h, title, app=None, on_close=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `title` | str | — | title-bar text | | `app` | App \| None | `None` | host app (defaults to current) | | `on_close` | callable \| None | `None` | close callback |
- **`show()`** — make visible and `push_overlay()` onto the app.
- **`close()`** — hide, pop the overlay, fire `on_close`.
- **`draw()`** — modal frosted backdrop (only when topmost and not a partial pass) + window chrome.
- **`on_click(mx, my)`** — close-button or child dispatch.
- **`on_key(code, pressed)`** — Esc closes.

### `MessageBox`
Simple modal message box: fitted message label + OK button. Not a `Widget`-tree input itself; `message`/`text`/`value` attributes alias the message string (settable).

- **`__init__(title='Message', message='', app=None, on_close=None, ok_label='OK', w=360, h=176)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `title` | str | `'Message'` | dialog title | | `message` | str | `''` | body text | | `app` | App \| None | `None` | host app | | `on_close` | callable \| None | `None` | close callback | | `ok_label` | str | `'OK'` | OK caption | | `w`, `h` | int | `360`/`176` | size (auto-centered on screen, minimum 220×132 scaled) |
- **`set_message(message)`** — set the body text (width-fitted into the label).
- **`show_message(message=None)`** — optionally update the message, then `show()`.
- **`message` / `text` / `value`** — get/set aliases for the body text.

### `ContextMenu`
Popup menu at a position; closes on item selection or an outside click.

- **Constants:** `ITEM_H = 28`, `PAD = 6`, `MIN_W = 140` (all scaled by `sc()`).
- **`__init__(items, on_select=None)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `items` | list | — | strings; `'-'` draws a separator | | `on_select` | callable \| None | `None` | `on_select(index, label)` on a non-separator pick |
- **`open(x, y, app)`** — size to content, clamp to the app screen, `push_overlay()`.
- **`close()`** — hide and pop the overlay.
- **`draw()`** — shadowed rounded menu with hover-highlighted rows.
- **`on_mouse_move(mx, my)`** — hover row tracking.
- **`on_click(mx, my)`** — select + close, or close on outside click.
- **`hit_test(mx, my)`** — bounds test for overlay routing.

### `MultiLineText`
Basic multi-line text editor with line numbers, cursor, scrolling, and a module-level clipboard (Ctrl+A/C/V; no Ctrl+X).

- **Constant:** `LINE_H = 18` (scaled).
- **`__init__(x, y, w, h, text="", **kw)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `x, y, w, h` | int | — | rect | | `text` | str | `""` | initial content (`\n`-separated) | | `kw` | dict | — | supports `on_change` (callable), plus `bg`/`fg` themable attributes |
  - Attribute: `cursor_row`, `cursor_col`, `scroll_row`.
- **`text`** (property, get/set) / **`set_text(value)`**.
- **`.value`** — alias of `.text`.
- **`draw()`** — border, line numbers, separator, text, caret, scroll indicator.
- **`on_click(mx, my)`** — focus + position cursor.
- **`on_focus_lost()`** — clears the focused visual.
- **`on_key(code, pressed)`** — full editing: printable insert, Backspace (join lines), Enter (split line), arrows, Home/End, Ctrl+A/C/V.

### `Toast`
Auto-dismissing notification sliding in at the bottom-right. Single-active policy: showing one dismisses any other Toast. Non-modal inline overlay.

- **`__init__(message, duration_ms=3000, kind="info")`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `message` | str | — | text (auto-sizes the toast) | | `duration_ms` | int | `3000` | time on screen | | `kind` | str | `"info"` | `"info"` \| `"success"` \| `"warning"` \| `"error"` — selects the theme colour |
- **`show(app, x=None, y=None)`** — position (default bottom-right), dismiss other toasts, push overlay, arm the one-shot expiry timer. Custom positions must be passed here, not set as `x`/`y` afterwards.
- **`draw()`** — tinted pill + message; self-dismisses when expired (timer is the authoritative path).
- **`hit_test(mx, my)`** — bounds test.
- **`on_click(mx, my)`** — dismiss early.

### `Timer`
Periodic or one-shot callback timer; must be registered with `App.add_timer()`.

- **`__init__(interval_ms, callback, repeat=True)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `interval_ms` | int | — | fire interval | | `callback` | callable | — | `callback(timer)`; return `False` to tell the loop "no redraw needed" | | `repeat` | bool | `True` | False = one-shot |
- **`stop()`** — deactivate (stays in the app's list until the loop reaps it).
- **`restart()`** — reactivate and re-arm from now.
- **`reset()`** — re-arm the deadline without changing `active`.

### `App`
Top-level application container and event loop. One `App` is current at a time (the constructor sets the module-global `_current_app`); it owns the widget list, overlay stack, focus, timers, shortcuts, hover/tooltip state, and the full-vs-partial redraw machinery.

- **`__init__(title='NexusAI OS App', bg=DESKTOP, display=0)`**
  - **Parameters:** | Name | Type | Default | Description | |---|---|---|---| | `title` | str | `'NexusAI OS App'` | app title | | `bg` | int | `DESKTOP` | scene clear colour | | `display` | int | `0` | display index |
  - Also computes UI scale and touch profile from the screen, applies touch metrics, and prepares the GPU-3D badge, which is off by default since 2026-12-18 (set `app.show_gpu_3d_badge = True` to show it; click the badge for a diagnostics panel).
- **Properties:** `caps_lock` (bool), `mouse_pos` (`(x, y)`), `mouse_buttons` (bitmask, bit0=left/bit1=right/bit2=middle).
- **`set_screen_resize_handler(callback)`** — register `callback(sw, sh, old_sw, old_sh)` for runtime resolution changes.
- **`add(widget)`** — append a top-level widget; returns the widget (chainable).
- **`remove(widget)`** — remove and dispose a widget tree.
- **`clear()`** — remove all widgets.
- **`bring_to_front(widget)`** / **`send_to_back(widget)`** — z-order ops (full redraw).
- **`find(name)`** — first top-level widget whose `.name` matches, else None.
- **`push_overlay(widget)`** — push a popup/dialog/toast. Widgets with `modal = False` (and when the scene cache + native cursor exist) draw incrementally over the live scene; modal overlays force a full redraw.
- **`pop_overlay(widget)`** — remove an overlay; inline (non-modal) overlays restore their rect from the scene snapshot, others force a full redraw.
- **`add_timer(timer)`** / **`remove_timer(timer)`** — timer registration.
- **`add_shortcut(code, callback, ctrl=False, shift=False, alt=False)`** — global key combo, e.g. `app.add_shortcut(gui.KEY_Q, app.stop, ctrl=True)`. Callback takes no arguments.
- **`set_focus(widget, show=False)`** — move keyboard focus. `show=False` (pointer clicks) keeps focus visuals off unless the widget needs them (text entry); `show=True` (Tab navigation) shows them.
- **`redraw(mx=0, my=0)`** — full-scene redraw: clear, widgets (via the bitmap cache), overlays, badges/banners, scene snapshot, cursor.
- **`invalidate()`** — request a full redraw.
- **`invalidate_widget(w, front=False)`** — queue widget `w` for a scene-cache-backed partial redraw (its rect is restored from the last full-scene snapshot, then `w` is redrawn). Falls back to a full redraw when there is no scene cache yet, the loop is not ready, the widget is hidden, or the queue overflows.
- **`redraw_widgets(widgets)`** — scene-cache-backed partial redraw of the given widgets (per-widget rects restored from the snapshot, then redrawn; escalates to a full redraw only for near-total damage; ~24 ms frame budget defers the remainder).
- **`stop()`** — leave the event loop at the next step.
- **`run()`** — enter the interactive loop; returns on `stop()` or Esc with no open overlay. Ctrl-C on the serial console stops the loop cleanly (`KeyboardInterrupt` ends `run()` after `_finish_loop()`). When the launching script returns to the console, the kernel restores the NexusAI boot-logo screen (unless a background app is installed via `run_background()`).
- **`run_background()`** — prepare the loop without blocking and make this the single background app stepped by the shell's periodic `_poll_background_apps()` pump (stops/finishes any other background app). While a background app is installed it owns the screen: the boot-logo restore on script exit is suppressed so the keep-alive poll can keep repainting the app. If preparing the loop raises, background ownership is released again before the exception propagates, and loop teardown (`_finish_loop()`) always releases it — including when the loop was never prepared.
- **Errors:** event-dispatch faults are contained, not raised: a failing widget handler/callback is reported (serial log + on-screen fault banner), the widget is disabled (and hidden when its `draw()` failed), and the loop continues. `MemoryError` anywhere in the loop triggers an immediate GC pass with no banner.

## Example

From the module's own usage block:

```python
import gui

app = gui.App("My App")
field = gui.InputField(10, 10, 200, text="hello", tooltip="Enter text here")
btn = gui.Button(10, 40, 100, 28, "OK", callback=lambda b: app.stop())
app.add(field)
app.add(btn)
app.run()
```

A slightly larger example using containers, a timer, and a toast:

```python
import gui

app = gui.App("Demo")
bar = gui.ProgressBar(20, 20, 200, show_text=True)
box = gui.VBox(20, 60, gap=6)
box.add(gui.CheckBox(0, 0, "Enable feature"))
box.add(gui.Slider(0, 0, 180, show_value=True))
app.add(bar)
app.add(box)
app.add_timer(gui.Timer(100, lambda t: bar.step(2), repeat=True))
gui.Toast("Ready", kind="success").show(app)
app.run()
```
