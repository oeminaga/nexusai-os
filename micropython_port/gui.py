# gui.py — NexusAI OS GUI framework for Python
#
# Complete, responsive widget toolkit on top of the _gui native module.
#
# Widgets:  Label, Separator, Button, CheckBox, RadioGroup, RadioButton,
#           Panel, TextBox, InputField, ProgressBar, Slider, SpinBox,
#           ScrollBar, ListBox, Dropdown, Canvas, Image, VideoPlayer, LiveView,
#           Browser
# Layout:   HBox, VBox
# Chrome:   Window, Dialog, TabView, MenuBar, StatusBar
# App:      App (event loop: mouse, keyboard, focus, hover, timers, shortcuts)
#
# Responsiveness features per widget
# ───────────────────────────────────
#   • enabled / disabled  – greyed-out, non-interactive when disabled
#   • hovered             – visual highlight on mouse-over
#   • focused             – keyboard focus ring
#   • pressed             – depressed visual on mouse-down (Button, CheckBox…)
#   • on_press            – fires on mouse-button-down
#   • on_release          – fires on mouse-button-up
#   • on_click            – fires on press  (left button)
#   • on_right_click      – fires on right-button press
#   • on_double_click     – fires when same widget clicked twice within 400 ms
#   • on_hover_enter      – fires when cursor enters widget bounds
#   • on_hover_leave      – fires when cursor leaves widget bounds
#   • on_key              – fires for every key event while focused
#   • on_focus / on_blur  – fires when focus is gained / lost
#   • on_drag / on_release– fires while left button held + mouse moves
#   • tooltip             – shown after 600 ms hover
#
# Usage:
#   import gui
#   app = gui.App("My App")
#   field = gui.InputField(10, 10, 200, text="hello", tooltip="Enter text here")
#   btn   = gui.Button(10, 40, 100, 28, "OK", callback=lambda b: app.stop())
#   app.add(field)
#   app.add(btn)
#   app.run()

import _gui

_native_gui = _gui

try:
    import _camera as _camera
    _HAS_CAMERA_NATIVE = True
except ImportError:
    _camera = None
    _HAS_CAMERA_NATIVE = False

try:
    import _html
except ImportError:
    _html = None        # an older image: no Browser

_GPU_3D_STARTUP_LOGGED = False
_GPU_3D_STATUS_CACHE = {
    'feature': 'unavailable',
    'capsets': 0,
    'guest_submit': False,
    'resource_path': False,
    'virgl_capset': 0,
    'virgl_version': 0,
    'virgl_size': 0,
}
_GPU_3D_BADGE_TEXT = '2D HW: RGA2/VOP2'
_GPU_3D_BADGE_READY = False


def _set_gpu_3d_status(feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size, resource_path=False):
    """Update cached GPU 3D status for logging + on-screen badge."""
    global _GPU_3D_STATUS_CACHE, _GPU_3D_BADGE_TEXT, _GPU_3D_BADGE_READY
    _GPU_3D_STATUS_CACHE = {
        'feature': feature,
        'capsets': int(capsets),
        'guest_submit': bool(guest_submit),
        'resource_path': bool(resource_path),
        'virgl_capset': int(virgl_capset),
        'virgl_version': int(virgl_version),
        'virgl_size': int(virgl_size),
    }
    _GPU_3D_BADGE_READY = bool(guest_submit)
    if resource_path:
        _GPU_3D_BADGE_TEXT = 'OpenGL: HW VIRGL'
    else:
        # The kernel GL falls back to the software (CPU) backend whenever
        # VirGL is absent — that includes all real boards — so GL is always
        # usable when a display mode exists.
        _GPU_3D_BADGE_TEXT = 'OpenGL: SW (CPU)'


def _gpu_3d_startup_status_once():
    """Query kernel GPU 3D status for the GUI badge.

    ``_camera.gpu_3d_status()`` only reads cached atomic values set
    during boot — no I/O or probing — so it is safe to call here.
    """
    global _GPU_3D_STARTUP_LOGGED
    if _GPU_3D_STARTUP_LOGGED:
        return
    _GPU_3D_STARTUP_LOGGED = True
    if _HAS_CAMERA_NATIVE and hasattr(_camera, 'gpu_3d_status'):
        feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size = _camera.gpu_3d_status()
        resource_path = bool(guest_submit) and 'virgl' in str(feature)
        _set_gpu_3d_status(feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size, resource_path=resource_path)
    else:
        _set_gpu_3d_status('unavailable', 0, False, 0, 0, 0)

# Some minimal MicroPython builds disable built-in `property` to save space.
# Provide a small compatible fallback so class definitions still import.
try:
    property
except NameError:
    class property:
        def __init__(self, fget):
            self.fget = fget
            self.fset = None

        def __get__(self, obj, objtype=None):
            if obj is None:
                return self
            return self.fget(obj)

        def __set__(self, obj, value):
            if self.fset is None:
                raise AttributeError("can't set attribute")
            self.fset(obj, value)

        def setter(self, fset):
            self.fset = fset
            return self

try:
    reversed
except NameError:
    def reversed(seq):
        # Return a reversed slice — NOT a generator.  The earlier
        # ``yield``-based implementation created an mp_code_state_t on the
        # GC heap on every call; the recursive hover/redraw paths invoke
        # ``reversed()`` 6+ times per mouse event, and the GC could
        # mis-trace one of those code_states during the next collection,
        # producing the EC=0x25 / FAR=0x0080008000800080 (RGB565 pixel
        # bleed) fault in ``mp_execute_bytecode``.  A plain slice keeps
        # every allocation a small one-shot list, never a long-lived
        # generator frame.
        try:
            return seq[::-1]
        except Exception:
            # Fallback for objects that don't support slice indexing
            # (e.g. custom iterables).  Still returns a list rather than
            # a generator.
            try:
                return list(seq)[::-1]
            except Exception:
                return []

try:
    set
except NameError:
    class set:
        def __init__(self):
            self._items = []

        def add(self, item):
            if item not in self._items:
                self._items.append(item)

        def __contains__(self, item):
            return item in self._items

try:
    import gc as _gc
except ImportError:
    _gc = None

_HAS_REAL_TICKS = False
_soft_ticks = 0

# Real wall-clock source from the AArch64 virtual counter (cntvct), exposed via
# the _gui FFI. Probed once; falls back to the legacy per-call soft ticker if
# absent so import never hard-depends on it.
_RT_PROBE_ERR = ''
_mono_us = None
_mono_ms = None
# The kernel returns WRAPPING 30-bit ticks (this MicroPython build has no
# bignum: a raw µs-since-boot value overflows the 31-bit small int minutes
# after boot — OverflowError('small int overflow') — which silently demoted
# the GUI to the fake +16/call soft ticker for its entire history).
_TICKS_PERIOD = 1 << 30
_TICKS_HALF = 1 << 29
try:
    _mono_ms = _native_gui.monotonic_ms
    _mono_ms()  # probe
    _mono_us = getattr(_native_gui, 'monotonic_us', None)
    if _mono_us is not None:
        _mono_us()
    _HAS_REAL_TICKS = True
except Exception as _rt_exc:
    _mono_us = None
    _mono_ms = None
    try:
        _RT_PROBE_ERR = repr(_rt_exc)
    except Exception:
        _RT_PROBE_ERR = '?'
    try:
        print('GUI_RT_PROBE failed:', _RT_PROBE_ERR)
    except Exception:
        pass


def ticks_us():
    """Monotonic microseconds, wrapping 30-bit — real cntvct when available."""
    if _mono_us is not None:
        return _mono_us()
    return ticks_ms() * 1000


def ticks_ms():
    """Monotonic milliseconds, wrapping 30-bit. Real wall-clock (cntvct) when
    available, else a legacy per-call soft ticker. Real time paces the
    event/animation loop off wall-clock instead of frame count, so animations
    advance at the correct speed regardless of frame rate."""
    if _mono_ms is not None:
        return _mono_ms()
    global _soft_ticks
    _soft_ticks += 16
    return _soft_ticks


def ticks_diff(a, b):
    """Wrap-aware difference for 30-bit ticks (MicroPython convention).
    Correct for |a-b| < 2^29 in either tick space; degenerates to plain
    subtraction for the soft ticker's small values."""
    return ((a - b + _TICKS_HALF) & (_TICKS_PERIOD - 1)) - _TICKS_HALF

# ── Colour constants (ARGB 0xAARRGGBB) ──────────────────────────────────────

WHITE         = 0xFFFFFFFF
BLACK         = 0xFF000000
SILVER        = 0xFFE0E0E0
GRAY          = 0xFF808080
DARK_GRAY     = 0xFF404040
RED           = 0xFFE81123
GREEN         = 0xFF00A000
BLUE          = 0xFF0078D4
YELLOW        = 0xFFFFB900
CYAN          = 0xFF00B7C3
MAGENTA       = 0xFFB4009E
NAVY          = 0xFF1A1A2E
TEAL          = 0xFF008080
ORANGE        = 0xFFD83B01
PURPLE        = 0xFF744DA9

SHELL_THEME = {
    "name":                "Geist",
    "desktop_top":         0xFFF7F7F4,
    "desktop_bot":         0xFFEEEEE8,
    "desktop_grid":        0xFFDDDDD5,
    "window_bg":           0xFFF8F8F5,
    "client_bg":           0xFFFFFFFC,
    "title_active_top":    0xFFEBEBE5,
    "title_active_bot":    0xFFE4E4DE,
    "title_inactive_top":  0xFFF1F1EC,
    "title_inactive_bot":  0xFFEAEAE4,
    "title_text_active":   0xFF000000,
    "title_text_inactive": 0xFF666660,
    "accent":              0xFF171B23,
    "accent_hover":        0xFF353B46,
    "success":             0xFF0C0C75,
    "warning":             0xFFFFB813,
    "error":               0xFFFF5757,
    "border":              0xFFCECEC5,
    "border_active":       0xFF171B23,
    "separator":           0xFFDBDBD2,
    "text":                0xFF171B23,
    "text_secondary":      0xFF5C6169,
    "text_tertiary":       0xFF8B9098,
    "taskbar_bg":          0xFFF3F3ED,
    "clock_text":          0xFF171B23,
    "dock_item":           0xFFECECE4,
    "close_bg":            0xFFFF5757,
    "close_hover":         0xFFE53E3E,
    "caption_bg":          0xFFE7E7E0,
    "caption_hover":       0xFFDADAD2,
    "scrollbar_track":     0xFFE8E8E1,
    "scrollbar_thumb":     0xFFBEBEB5,
    "shadow":              0xFFD8D8D0,
    "border_radius":       12,
}

ACCENT        = SHELL_THEME["accent"]
ACCENT_HOVER  = SHELL_THEME["accent_hover"]   # lighter tint for hover
ACCENT_DARK   = SHELL_THEME["accent_hover"]   # legacy alias — same as ACCENT_HOVER
ACCENT_LIGHT  = SHELL_THEME["dock_item"]

COL_TEXT      = SHELL_THEME["text"]
COL_TEXT_SEC  = SHELL_THEME["text_secondary"]
COL_TEXT_INV  = 0xFFFFFFFF
COL_BORDER    = SHELL_THEME["border"]
COL_BORDER_ACTIVE = SHELL_THEME["border_active"]
COL_SEP       = SHELL_THEME["separator"]
COL_FOCUS     = SHELL_THEME["border_active"]
COL_SELECT    = SHELL_THEME["caption_hover"]
COL_HOVER     = SHELL_THEME["title_active_top"]
COL_PRESSED   = SHELL_THEME["caption_hover"]
COL_DISABLED  = SHELL_THEME["text_tertiary"]
COL_DISABLED_BG = SHELL_THEME["dock_item"]

COL_TITLE_ACTIVE_TOP = SHELL_THEME["title_active_top"]
COL_TITLE_ACTIVE_BOT = SHELL_THEME["title_active_bot"]
COL_TITLE_INACTIVE_TOP = SHELL_THEME["title_inactive_top"]
COL_TITLE_INACTIVE_BOT = SHELL_THEME["title_inactive_bot"]
COL_TITLE_TEXT_ACTIVE = SHELL_THEME["title_text_active"]
COL_TITLE_TEXT_INACTIVE = SHELL_THEME["title_text_inactive"]
COL_CLOSE_BG = SHELL_THEME["close_bg"]
COL_CLOSE_HOVER = SHELL_THEME["close_hover"]
COL_CAPTION_BG = SHELL_THEME["caption_bg"]
COL_CAPTION_HOVER = SHELL_THEME["caption_hover"]
COL_SCROLLBAR_TRACK = SHELL_THEME["scrollbar_track"]
COL_SCROLLBAR_THUMB = SHELL_THEME["scrollbar_thumb"]

DESKTOP       = SHELL_THEME["desktop_top"]
WINDOW_BG     = SHELL_THEME["window_bg"]
COL_WIN_BG    = SHELL_THEME["client_bg"]
COL_INPUT_BG  = SHELL_THEME["taskbar_bg"]
TOOLTIP_BG    = SHELL_THEME["window_bg"]
TOOLTIP_FG    = SHELL_THEME["text"]


def _refresh_theme_globals():
    global ACCENT, ACCENT_HOVER, ACCENT_DARK, ACCENT_LIGHT
    global COL_TEXT, COL_TEXT_SEC, COL_TEXT_INV, COL_BORDER, COL_BORDER_ACTIVE
    global COL_SEP, COL_FOCUS, COL_SELECT, COL_HOVER, COL_PRESSED
    global COL_DISABLED, COL_DISABLED_BG
    global COL_TITLE_ACTIVE_TOP, COL_TITLE_ACTIVE_BOT
    global COL_TITLE_INACTIVE_TOP, COL_TITLE_INACTIVE_BOT
    global COL_TITLE_TEXT_ACTIVE, COL_TITLE_TEXT_INACTIVE
    global COL_CLOSE_BG, COL_CLOSE_HOVER, COL_CAPTION_BG, COL_CAPTION_HOVER
    global COL_SCROLLBAR_TRACK, COL_SCROLLBAR_THUMB
    global DESKTOP, WINDOW_BG, COL_WIN_BG, COL_INPUT_BG, TOOLTIP_BG, TOOLTIP_FG

    ACCENT = SHELL_THEME["accent"]
    ACCENT_HOVER = SHELL_THEME["accent_hover"]
    ACCENT_DARK = SHELL_THEME["accent_hover"]
    ACCENT_LIGHT = SHELL_THEME["dock_item"]

    COL_TEXT = SHELL_THEME["text"]
    COL_TEXT_SEC = SHELL_THEME["text_secondary"]
    COL_TEXT_INV = 0xFFFFFFFF
    COL_BORDER = SHELL_THEME["border"]
    COL_BORDER_ACTIVE = SHELL_THEME["border_active"]
    COL_SEP = SHELL_THEME["separator"]
    COL_FOCUS = SHELL_THEME["border_active"]
    COL_SELECT = SHELL_THEME["caption_hover"]
    COL_HOVER = SHELL_THEME["title_active_top"]
    COL_PRESSED = SHELL_THEME["caption_hover"]
    COL_DISABLED = SHELL_THEME["text_tertiary"]
    COL_DISABLED_BG = SHELL_THEME["dock_item"]

    COL_TITLE_ACTIVE_TOP = SHELL_THEME["title_active_top"]
    COL_TITLE_ACTIVE_BOT = SHELL_THEME["title_active_bot"]
    COL_TITLE_INACTIVE_TOP = SHELL_THEME["title_inactive_top"]
    COL_TITLE_INACTIVE_BOT = SHELL_THEME["title_inactive_bot"]
    COL_TITLE_TEXT_ACTIVE = SHELL_THEME["title_text_active"]
    COL_TITLE_TEXT_INACTIVE = SHELL_THEME["title_text_inactive"]
    COL_CLOSE_BG = SHELL_THEME["close_bg"]
    COL_CLOSE_HOVER = SHELL_THEME["close_hover"]
    COL_CAPTION_BG = SHELL_THEME["caption_bg"]
    COL_CAPTION_HOVER = SHELL_THEME["caption_hover"]
    COL_SCROLLBAR_TRACK = SHELL_THEME["scrollbar_track"]
    COL_SCROLLBAR_THUMB = SHELL_THEME["scrollbar_thumb"]

    DESKTOP = SHELL_THEME["desktop_top"]
    WINDOW_BG = SHELL_THEME["window_bg"]
    COL_WIN_BG = SHELL_THEME["client_bg"]
    COL_INPUT_BG = SHELL_THEME["taskbar_bg"]
    TOOLTIP_BG = SHELL_THEME["window_bg"]
    TOOLTIP_FG = SHELL_THEME["text"]
    _sync_framework_theme()


def _sync_framework_theme():
    """Push the framework colours the native widget renderers use into the
    Rust GUI_THEME store. Called whenever theme globals change so native
    Button/CheckBox/RadioButton/ProgressBar match the current theme."""
    ts = getattr(_native_gui, 'theme_set', None)
    if ts is None:
        return
    try:
        ts(0, WINDOW_BG)
        ts(THEME_FW_ACCENT, ACCENT)
        ts(THEME_FW_BORDER, COL_BORDER)
        ts(THEME_FW_BORDER_ACTIVE, COL_BORDER_ACTIVE)
        ts(THEME_FW_INPUT_BG, COL_INPUT_BG)
        ts(THEME_FW_DISABLED_BG, COL_DISABLED_BG)
        ts(THEME_FW_DISABLED, COL_DISABLED)
        ts(THEME_FW_TEXT, COL_TEXT)
        ts(THEME_FW_WHITE, WHITE)
        ts(THEME_FW_SEP, COL_SEP)
        ts(THEME_FW_TEXT_INV, COL_TEXT_INV)
        # Colours changed → cached widget bitmaps are stale.
        clr = getattr(_native_gui, 'widget_cache_clear', None)
        if clr is not None:
            clr()
    except Exception:
        pass


def sync_shell_theme(theme=None):
    if theme is not None:
        for key in SHELL_THEME:
            if key in theme:
                SHELL_THEME[key] = theme[key]
    _refresh_theme_globals()
    return SHELL_THEME


def draw_modal_backdrop(x, y, w, h, focus_rect=None, accent=None):
    """Draw a light frosted scrim over an existing surface."""
    if w <= 0 or h <= 0:
        return

    if accent is None:
        accent = ACCENT

    frost_top = color_alpha(color_blend(SHELL_THEME["desktop_top"], WHITE, 154), 164)
    frost_bot = color_alpha(color_blend(SHELL_THEME["desktop_bot"], WINDOW_BG, 88), 196)
    haze = color_alpha(color_blend(COL_WIN_BG, WHITE, 148), 84)
    tint = color_alpha(color_blend(WHITE, accent, 22), 24)

    _gui.fill_gradient_v(x, y, w, h, frost_top, frost_bot)
    _gui.fill_rect(x, y, w, h, haze)
    _gui.fill_rect(x, y, w, h, tint)

    if focus_rect is not None:
        fx, fy, fw, fh = focus_rect
        outer_pad_x = max(sc(34), min(sc(92), w // 9))
        outer_pad_y = max(sc(28), min(sc(80), h // 9))
        outer_x = max(x + sc(4), fx - outer_pad_x)
        outer_y = max(y + sc(4), fy - outer_pad_y)
        outer_r = max(sc(12), min(sc(28), min(fw, fh) // 8))
        outer_right = min(x + w - sc(4), fx + fw + outer_pad_x)
        outer_bottom = min(y + h - sc(4), fy + fh + outer_pad_y)
        outer_w = outer_right - outer_x
        outer_h = outer_bottom - outer_y
        if outer_w > 2 and outer_h > 2:
            outer_border = color_alpha(color_blend(WHITE, accent, 16), 28)
            outer_fill = color_alpha(color_blend(WINDOW_BG, WHITE, 132), 76)
            _gui.fill_rounded_rect(outer_x, outer_y, outer_w, outer_h, outer_r, outer_border)
            _gui.fill_rounded_rect(outer_x + 1, outer_y + 1, outer_w - 2, outer_h - 2, max(1, outer_r - 1), outer_fill)

        pad_x = max(sc(20), min(sc(64), w // 12))
        pad_y = max(sc(18), min(sc(56), h // 12))
        halo_x = max(x + sc(8), fx - pad_x)
        halo_y = max(y + sc(8), fy - pad_y)
        halo_r = max(sc(12), min(sc(24), min(fw, fh) // 9))
        halo_right = min(x + w - sc(8), fx + fw + pad_x)
        halo_bottom = min(y + h - sc(8), fy + fh + pad_y)
        halo_w = halo_right - halo_x
        halo_h = halo_bottom - halo_y
        if halo_w > 2 and halo_h > 2:
            halo_border = color_alpha(color_blend(WHITE, accent, 24), 78)
            halo_fill = color_alpha(color_blend(WINDOW_BG, WHITE, 92), 138)
            _gui.fill_rounded_rect(halo_x, halo_y, halo_w, halo_h, halo_r, halo_border)
            _gui.fill_rounded_rect(halo_x + 1, halo_y + 1, halo_w - 2, halo_h - 2, max(1, halo_r - 1), halo_fill)

# ── Touch mode defaults ─────────────────────────────────────────────────────

TOUCH_MODE       = True
TOUCH_MIN_TARGET = 56
TOUCH_MIN_PX     = 44   # the least size of anything a finger must hit
TOUCH_HIT_SLOP   = 8
TOUCH_SCALE      = 1.0
TOUCH_LONG_PRESS_MS = 650
TOUCH_LONG_PRESS_MOVE_PX = 12
TOUCH_FLICK_MIN_ROWS_PER_SEC = 0.45
TOUCH_INERTIA_DECAY = 0.94
TOUCH_SCROLL_VELOCITY_BLEND = 0.35
TOUCH_INERTIA_TIMER_MS = 16

# In-memory clipboard shared across all InputField / MultiLineText widgets.
_clipboard = ''

# ── Resolution-aware UI scale ────────────────────────────────────────────────
# Integer scale matching Rust wm.rs so Python widgets render at the same
# proportional size as native chrome.

_ui_scale = 1

def ui_scale():
    """Current UI scale factor (1 = 640×480 base, 2 = 1080p, …)."""
    return _ui_scale

def text_scale():
    """Text scale is capped to keep the bitmap font from becoming blocky at 4K+."""
    return 2 if _ui_scale > 2 else _ui_scale

def _resolve_text_scale(scale=0):
    s = scale if scale > 0 else text_scale()
    limit = text_scale()
    return s if s <= limit else limit

def set_ui_scale(screen_h):
    """Compute and store the UI scale from screen height."""
    global _ui_scale
    if screen_h >= 4320:
        _ui_scale = 5
    elif screen_h >= 2880:
        _ui_scale = 4
    elif screen_h >= 2160:
        _ui_scale = 3
    elif screen_h >= 1080:
        _ui_scale = 2
    elif screen_h >= 720:
        _ui_scale = 2
    else:
        _ui_scale = 1

def sc(px):
    """Scale a base-pixel value by ui_scale (integer multiply)."""
    return px * _ui_scale

def _char_w():
    return 8 * text_scale()

def _char_h():
    return 16 * text_scale()

# Pixel-accurate text measurement via the kernel font (2026-10-27, W7.24):
# wide/CJK glyphs advance two 8px cells and Arabic shaping is accounted for,
# where the len()*char_w estimate assumes one cell per char.  None on hosts
# or older images without the FFI — callers fall back to the estimate.
_NATIVE_TEXT_WIDTH = getattr(_native_gui, 'text_width', None)

def _text_width(text, scale):
    """Pixel width of `text` rendered at `scale` (same basis as draw_text)."""
    s = str(text)
    if _NATIVE_TEXT_WIDTH is not None:
        return int(_NATIVE_TEXT_WIDTH(s, scale))
    return len(s) * 8 * scale

def _wrap_text(text, width, max_lines=0):
    """`text` as lines no wider than `width` pixels: broken at blanks and
    at '\n', a word wider than a line is cut.  With `max_lines` the last
    line kept ends in '...' when text is left over."""
    ts = text_scale()
    width = max(1, int(width))
    lines = []
    for para in str(text).split('\n'):
        cur = ''
        for word in para.split(' '):
            trial = word if not cur else cur + ' ' + word
            if _text_width(trial, ts) <= width:
                cur = trial
                continue
            if cur:
                lines.append(cur)
            while _text_width(word, ts) > width and len(word) > 1:
                n = len(word) - 1
                while n > 1 and (_text_width(word[:n], ts) > width
                                 or not _cp_start(word, n)):
                    n -= 1
                lines.append(word[:n])
                word = word[n:]
            cur = word
        lines.append(cur)
    if max_lines > 0 and len(lines) > max_lines:
        lines = lines[:max_lines]
        lines[-1] = _fit_text_width(lines[-1] + ' ...', width)
        if not lines[-1].endswith('...'):
            lines[-1] = _fit_text_width(lines[-1] + '....', width)
    return lines


# `str` on the device counts and slices BYTES (len('é') is 2), on a host
# characters.  The text widgets step over whole characters with these.
_STR_IS_BYTES = len('é') == 2


def _cp_start(s, i):
    """True when index `i` of `s` is the start of a character (or its end)."""
    if not _STR_IS_BYTES or i <= 0 or i >= len(s):
        return True
    return (ord(s[i]) & 0xC0) != 0x80


def _cp_prev(s, i):
    """Index of the character before index `i`."""
    i -= 1
    while i > 0 and not _cp_start(s, i):
        i -= 1
    return max(0, i)


def _cp_next(s, i):
    """Index after the character at index `i`."""
    i += 1
    while i < len(s) and not _cp_start(s, i):
        i += 1
    return min(len(s), i)


def _index_at_x(s, start, px):
    """Index in `s` of the character boundary nearest to `px` pixels right
    of the boundary `start` (where a click puts the caret)."""
    ts = text_scale()
    i = start
    while i < len(s):
        n = _cp_next(s, i)
        if _text_width(s[start:n], ts) > px + (_text_width(s[i:n], ts) // 2):
            break
        i = n
    return i


def _fit_text_width(text, width):
    value = str(text)
    usable_w = max(0, int(width))
    if usable_w <= 0:
        return ''
    if _NATIVE_TEXT_WIDTH is not None:
        ts = text_scale()
        if _NATIVE_TEXT_WIDTH(value, ts) <= usable_w:
            return value
        # Longest prefix that fits WITH the ellipsis; a charwise walk keeps
        # the cut on a codepoint boundary (a CJK char costs two cells).
        ell_w = _NATIVE_TEXT_WIDTH('...', ts)
        n = len(value)
        while n > 0 and _NATIVE_TEXT_WIDTH(value[:n], ts) + ell_w > usable_w:
            n -= 1
        if n > 0:
            return value[:n] + '...'
        # Even '<prefix>...' does not fit: bare prefix, no ellipsis.
        n = len(value)
        while n > 0 and _NATIVE_TEXT_WIDTH(value[:n], ts) > usable_w:
            n -= 1
        return value[:n]
    char_w = max(1, _char_w())
    if len(value) * char_w <= usable_w:
        return value
    max_chars = max(1, usable_w // char_w)
    if max_chars <= 3:
        return value[:max_chars]
    return value[:max_chars - 3] + '...'


class _GuiProxy:
    def __init__(self, native):
        self._native = native

    def __getattr__(self, name):
        return getattr(self._native, name)

    def draw_text(self, x, y, text, fg=BLACK, bg=0, scale=0):
        return self._native.draw_text(x, y, str(text), fg, bg, _resolve_text_scale(scale))


_gui = _GuiProxy(_native_gui)

# Hot-path natives bound ONCE: every _GuiProxy access pays an interpreted
# __getattr__ per call; these run per loop step / per mouse move (measured
# as a real share of the 0.4-0.7 ms moved-step cost on the board).
_NATIVE_MOUSE = getattr(_native_gui, 'mouse', None)
_NATIVE_POP_KEY = getattr(_native_gui, 'pop_key', None)
_NATIVE_CURSOR_MOVE = getattr(_native_gui, 'cursor_overlay_move', None)

def touch_px(px):
    """Scale a logical touch size to the current profile."""
    return int(px * TOUCH_SCALE + 0.5)

def set_touch_profile(screen_w, screen_h):
    """Adjust touch scale based on display size for consistent finger ergonomics."""
    global TOUCH_SCALE
    shortest = screen_w if screen_w < screen_h else screen_h
    if shortest <= 480:
        TOUCH_SCALE = 1.0
    elif shortest <= 720:
        TOUCH_SCALE = 1.15
    else:
        TOUCH_SCALE = 1.3

# ── Colour utilities ─────────────────────────────────────────────────────────

def argb(a, r, g, b):
    """Pack 8-bit ARGB components into a 32-bit colour integer."""
    return ((a & 0xFF) << 24 | (r & 0xFF) << 16 | (g & 0xFF) << 8 | (b & 0xFF))

def rgb(r, g, b):
    """Pack 8-bit RGB components (opaque) into a 32-bit colour integer."""
    return argb(0xFF, r, g, b)

def color_components(c):
    """Unpack a 32-bit colour into (a, r, g, b) tuple."""
    return ((c >> 24) & 0xFF, (c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF)

def color_blend(c1, c2, t):
    """Linear interpolate between c1 and c2.  t=0 → c1, t=256 → c2."""
    t  = max(0, min(256, t))
    t2 = 256 - t
    a1, r1, g1, b1 = color_components(c1)
    a2, r2, g2, b2 = color_components(c2)
    return argb((a1 * t2 + a2 * t) >> 8,
                (r1 * t2 + r2 * t) >> 8,
                (g1 * t2 + g2 * t) >> 8,
                (b1 * t2 + b2 * t) >> 8)

def color_darken(c, amount=40):
    """Return the colour darkened by *amount* per channel."""
    a, r, g, b = color_components(c)
    return argb(a, max(0, r - amount), max(0, g - amount), max(0, b - amount))

def color_lighten(c, amount=40):
    """Return the colour lightened by *amount* per channel."""
    a, r, g, b = color_components(c)
    return argb(a, min(255, r + amount), min(255, g + amount), min(255, b + amount))

def color_alpha(c, alpha):
    """Return *c* with a replaced alpha channel."""
    _, r, g, b = color_components(c)
    return argb(alpha, r, g, b)

# ── Key codes (Linux evdev) ──────────────────────────────────────────────────

KEY_ESC       = 1
KEY_1  = 2;  KEY_2  = 3;  KEY_3  = 4;  KEY_4  = 5;  KEY_5  = 6
KEY_6  = 7;  KEY_7  = 8;  KEY_8  = 9;  KEY_9  = 10; KEY_0  = 11
KEY_MINUS = 12; KEY_EQUAL = 13
KEY_BACKSPACE = 14
KEY_TAB       = 15
KEY_Q = 16; KEY_W = 17; KEY_E = 18; KEY_R = 19; KEY_T = 20
KEY_Y = 21; KEY_U = 22; KEY_I = 23; KEY_O = 24; KEY_P = 25
KEY_LBRACKET = 26; KEY_RBRACKET = 27
KEY_ENTER     = 28
KEY_LCTRL     = 29
KEY_A = 30; KEY_S = 31; KEY_D = 32; KEY_F = 33; KEY_G = 34
KEY_H = 35; KEY_J = 36; KEY_K = 37; KEY_L = 38
KEY_SEMICOLON = 39; KEY_APOSTROPHE = 40; KEY_GRAVE = 41
KEY_LSHIFT    = 42
KEY_BACKSLASH = 43
KEY_Z = 44; KEY_X = 45; KEY_C = 46; KEY_V = 47; KEY_B = 48
KEY_N = 49; KEY_M = 50
KEY_COMMA = 51; KEY_DOT = 52; KEY_SLASH = 53
KEY_RSHIFT    = 54
KEY_LALT      = 56
KEY_SPACE     = 57
KEY_CAPS      = 58
KEY_F1  = 59; KEY_F2  = 60; KEY_F3  = 61; KEY_F4  = 62
KEY_F5  = 63; KEY_F6  = 64; KEY_F7  = 65; KEY_F8  = 66
KEY_F9  = 67; KEY_F10 = 68; KEY_F11 = 87; KEY_F12 = 88
KEY_RCTRL     = 97
KEY_RALT      = 100
KEY_HOME      = 102
KEY_UP        = 103
KEY_PGUP      = 104
KEY_LEFT      = 105
KEY_RIGHT     = 106
KEY_END       = 107
KEY_DOWN      = 108
KEY_PGDN      = 109
KEY_DELETE    = 111

# US QWERTY: evdev code → (normal_char, shifted_char)
_KEYMAP = {
    KEY_1:('1','!'), KEY_2:('2','@'), KEY_3:('3','#'), KEY_4:('4','$'),
    KEY_5:('5','%'), KEY_6:('6','^'), KEY_7:('7','&'), KEY_8:('8','*'),
    KEY_9:('9','('), KEY_0:('0',')'), KEY_MINUS:('-','_'), KEY_EQUAL:('=','+'),
    KEY_Q:('q','Q'), KEY_W:('w','W'), KEY_E:('e','E'), KEY_R:('r','R'),
    KEY_T:('t','T'), KEY_Y:('y','Y'), KEY_U:('u','U'), KEY_I:('i','I'),
    KEY_O:('o','O'), KEY_P:('p','P'),
    KEY_LBRACKET:('[','{'), KEY_RBRACKET:(']','}'),
    KEY_A:('a','A'), KEY_S:('s','S'), KEY_D:('d','D'), KEY_F:('f','F'),
    KEY_G:('g','G'), KEY_H:('h','H'), KEY_J:('j','J'), KEY_K:('k','K'),
    KEY_L:('l','L'), KEY_SEMICOLON:(';',':'), KEY_APOSTROPHE:("'",'"'),
    KEY_GRAVE:('`','~'), KEY_BACKSLASH:('\\','|'),
    KEY_Z:('z','Z'), KEY_X:('x','X'), KEY_C:('c','C'), KEY_V:('v','V'),
    KEY_B:('b','B'), KEY_N:('n','N'), KEY_M:('m','M'),
    KEY_COMMA:(',','<'), KEY_DOT:('.','>'), KEY_SLASH:('/','?'),
    KEY_SPACE:(' ',' '),
}

def key_to_char(code, shift=False, caps=False):
    """Return the character produced by *code*, honouring Shift and Caps Lock."""
    pair = _KEYMAP.get(code)
    if pair is None:
        return None
    flipped = shift
    if caps and pair[0].isalpha():
        flipped = not flipped
    return pair[1] if flipped else pair[0]

def _shift_now():
    """True if either Shift key is currently held."""
    return bool(_gui.is_key_down(KEY_LSHIFT) or _gui.is_key_down(KEY_RSHIFT))

def _ctrl_now():
    return bool(_gui.is_key_down(KEY_LCTRL) or _gui.is_key_down(KEY_RCTRL))

def _alt_now():
    return bool(_gui.is_key_down(KEY_LALT) or _gui.is_key_down(KEY_RALT))

# Minimal Linux scancode → character map (unshifted, US layout).
_SCANCODE_MAP = {
    2:'1',3:'2',4:'3',5:'4',6:'5',7:'6',8:'7',9:'8',10:'9',11:'0',
    12:'-',13:'=',16:'q',17:'w',18:'e',19:'r',20:'t',21:'y',22:'u',
    23:'i',24:'o',25:'p',26:'[',27:']',30:'a',31:'s',32:'d',33:'f',
    34:'g',35:'h',36:'j',37:'k',38:'l',39:';',40:"'",43:'\\',
    44:'z',45:'x',46:'c',47:'v',48:'b',49:'n',50:'m',51:',',52:'.',
    53:'/',57:' ',
}

def _scancode_to_char(code):
    """Convert a Linux scancode to a printable character (or None)."""
    return _SCANCODE_MAP.get(code)

# ── Global app reference ─────────────────────────────────────────────────────

_current_app = None


def _report_event_fault(context, exc, widget=None, hide=False):
    app = _current_app
    report = getattr(app, '_report_fault', None) if app is not None else None
    if report is not None:
        report(context, exc, widget=widget, hide=hide)
        return
    label = 'widget'
    if widget is not None:
        try:
            name = getattr(widget, 'name', '')
            if name:
                label = str(name)
            else:
                label = widget.__class__.__name__
        except Exception:
            pass
    try:
        print('gui %s fault in %s: %s' % (context, label, exc))
    except Exception:
        pass
    if widget is not None:
        try:
            widget.enabled = False
        except Exception:
            pass
        if hide:
            try:
                widget.visible = False
            except Exception:
                pass


def _safe_hit_test(widget, mx, my, hide=False):
    if widget is None:
        return False
    try:
        return bool(widget.hit_test(mx, my))
    except Exception as exc:
        _report_event_fault('hit test', exc, widget=widget, hide=hide)
        return False


def _safe_widget_event(widget, context, method_name, *args):
    if widget is None:
        return False
    try:
        getattr(widget, method_name)(*args)
        return True
    except Exception as exc:
        _report_event_fault(context, exc, widget=widget)
        return False


def _safe_invoke_callback(owner, callback, context, *args):
    if callback is None:
        return None
    try:
        return callback(*args)
    except Exception as exc:
        _report_event_fault(context, exc, widget=owner)
        return None


def _native_set_background_active(active):
    # Tell the kernel whether a background GUI app owns the screen.  While
    # one is installed the MicroPython exec epilogue must NOT restore the
    # boot-logo screen when the launching script returns — the keep-alive
    # poll keeps the app's UI alive.  When the last background app finishes
    # (or a plain foreground run() exits), the kernel restores the logo.
    # Guarded: host-side test mocks of `_gui` may not carry the binding.
    # 2026-11-04 (hw-bus): also report how many background apps remain, so
    # the kernel clears its background-poll agent taint only when none is
    # left; older 1-arg mocks fall back to the plain call.
    n_left = len(_background_apps)
    try:
        _gui.set_background_active(active, n_left)
    except TypeError:
        try:
            _gui.set_background_active(active)
        except Exception:
            pass
    except Exception:
        pass


def _dispatch_child_pointer_event(children, mx, my, method_name, context, reverse=False):
    if not children:
        return None
    if reverse:
        idx = len(children) - 1
        while idx >= 0:
            child = children[idx]
            if _safe_hit_test(child, mx, my, hide=True) and getattr(child, 'enabled', True):
                _safe_widget_event(child, context, method_name, mx, my)
                return child
            idx -= 1
        return None
    idx = 0
    while idx < len(children):
        child = children[idx]
        if _safe_hit_test(child, mx, my, hide=True) and getattr(child, 'enabled', True):
            _safe_widget_event(child, context, method_name, mx, my)
            return child
        idx += 1
    return None

# ── Screen helpers ───────────────────────────────────────────────────────────

def screen_size(display=0):
    """Return (width, height) of the given display (default display 0)."""
    _gui.set_display(display)
    return _gui.screen_info()

def screen_count():
    """Return the number of active physical displays (always >= 1)."""
    return _gui.screen_count()

def display_refresh_hz():
    """The monitor's refresh rate in Hz (EDID-derived at boot; 60 default).
    Falls back to 60 on runtimes/hosts that don't expose the getter."""
    fn = getattr(_native_gui, 'display_refresh_hz', None)
    if fn is None:
        return 60
    try:
        hz = int(fn())
    except Exception:
        return 60
    # Clamp to the sane range the driver enforces; guard against a 0 that
    # would divide-by-zero in frame_interval_ms().
    if hz < 24:
        return 24
    if hz > 240:
        return 240
    return hz

def frame_interval_ms():
    """Milliseconds per monitor refresh — the cadence an animation timer
    should use to run at exactly one update per displayed frame (vsync-paced),
    never faster than the panel can show. 60 Hz → 16, 30 Hz → 33."""
    return max(1, (1000 + display_refresh_hz() // 2) // display_refresh_hz())

def clear(color=DESKTOP):
    _gui.clear(color)

def mouse():
    """Return (x, y, buttons).  buttons: bit0=left, bit1=right, bit2=middle."""
    return _gui.mouse()

_NATIVE_CURSOR_OVERLAY = False
if hasattr(_gui, 'cursor_overlay_move'):
    _NATIVE_CURSOR_OVERLAY = True
_LAST_MOUSE_STATE = (0, 0, 0)
EVAL_MOUSE_TRACE = False
# GUIPERF per-2s telemetry to serial: off by default (it flooded the console).
# Flip to True to re-enable the step-cost profiling lines when investigating
# GUI performance.
_GUIPERF_LOG = False
_EVAL_MOUSE_TRACE_LAST = None
_MAX_KEY_EVENTS_PER_STEP = 64
# Disabled while investigating EC=0x25 / LDRB W0,[X26=-1] crash on mouse
# hover.  The packed path takes a different FFI (_gui.mouse_state_word →
# nexusai_gui_mouse_state with extra packing) and is called every event
# loop iteration; routing through _gui.mouse() (3-tuple) takes the simpler
# already-validated path with try/except guards in _sanitize_mouse_state.
# Re-enable only after the underlying bytecode-VM register corruption is
# diagnosed via on-target objdump of the kernel binary at the faulting ELR.
_USE_PACKED_MOUSE_STATE = False
# One-shot diagnostic latch for _mouse_state() FFI failures (2026-10-27): the
# except paths below serve _LAST_MOUSE_STATE forever, so a dead mouse FFI
# looked exactly like a frozen pointer with zero trace. Log ONE line on the
# first failure (rate-limited to once per process) so the UART/console log
# shows the pointer is stale, not parked.
_MOUSE_FFI_FAULT_LOGGED = False

def _note_mouse_ffi_fault(exc):
    global _MOUSE_FFI_FAULT_LOGGED
    if _MOUSE_FFI_FAULT_LOGGED:
        return
    _MOUSE_FFI_FAULT_LOGGED = True
    try:
        print("gui: mouse FFI failed:", exc, "-- serving last known pointer state")
    except Exception:
        pass

# Cached screen bounds for the per-poll mouse clamp. The old code fetched
# _gui.screen_info() — a full native VgaStatus assembly + tuple alloc — on
# EVERY mouse poll (each loop step), i.e. tens of ms/s of pure waste during
# motion. Refreshed by App._sync_display_metrics on its 250 ms cadence; a
# 250 ms-stale clamp is harmless (the C side clamps to mode dims anyway).
_SCREEN_BOUNDS_CACHE = None

def _safe_screen_bounds(refresh=False):
    global _SCREEN_BOUNDS_CACHE
    if _SCREEN_BOUNDS_CACHE is not None and not refresh:
        return _SCREEN_BOUNDS_CACHE
    try:
        sw, sh = _gui.screen_info()
        sw = int(sw)
        sh = int(sh)
        if sw > 0 and sh > 0:
            _SCREEN_BOUNDS_CACHE = (sw, sh)
            return _SCREEN_BOUNDS_CACHE
    except Exception:
        pass
    return _SCREEN_BOUNDS_CACHE

def _sanitize_mouse_state(raw):
    global _LAST_MOUSE_STATE
    try:
        if not isinstance(raw, tuple) or len(raw) != 3:
            return _LAST_MOUSE_STATE
        x = int(raw[0])
        y = int(raw[1])
        btns = int(raw[2])
        if x < 0:
            x = 0
        if y < 0:
            y = 0
        bounds = _safe_screen_bounds()
        if bounds is not None:
            sw, sh = bounds
            if x < 0:
                x = 0
            elif x >= sw:
                x = sw - 1
            if y < 0:
                y = 0
            elif y >= sh:
                y = sh - 1
        btns &= 0x7
        _LAST_MOUSE_STATE = (x, y, btns)
        return _LAST_MOUSE_STATE
    except Exception:
        return _LAST_MOUSE_STATE

def _mouse_state():
    global _LAST_MOUSE_STATE, _EVAL_MOUSE_TRACE_LAST
    if _USE_PACKED_MOUSE_STATE:
        try:
            packed = _gui.mouse_state_word()
        except Exception:
            packed = None
        if packed is not None:
            x = packed & 0x1FFF
            y = (packed >> 13) & 0x1FFF
            btns = (packed >> 26) & 0x7
            _LAST_MOUSE_STATE = (x, y, btns)
            if EVAL_MOUSE_TRACE and _LAST_MOUSE_STATE != _EVAL_MOUSE_TRACE_LAST:
                print("GUI_MOUSE", x, y, btns)
                _EVAL_MOUSE_TRACE_LAST = _LAST_MOUSE_STATE
            return _LAST_MOUSE_STATE
    try:
        state = _sanitize_mouse_state(
            _NATIVE_MOUSE() if _NATIVE_MOUSE is not None else _gui.mouse())
        if EVAL_MOUSE_TRACE and state != _EVAL_MOUSE_TRACE_LAST:
            print("GUI_MOUSE", state[0], state[1], state[2])
            _EVAL_MOUSE_TRACE_LAST = state
        return state
    except Exception as exc:
        _note_mouse_ffi_fault(exc)
        return _LAST_MOUSE_STATE

def message_box(title, message, app=None, on_close=None, ok_label='OK'):
    box = MessageBox(title, message, app=app, on_close=on_close, ok_label=ok_label)
    box.show()
    return box

def show_message(title, message, app=None, on_close=None, ok_label='OK'):
    return message_box(title, message, app=app, on_close=on_close, ok_label=ok_label)

def alert(message, title='Message', app=None, on_close=None, ok_label='OK'):
    return message_box(title, message, app=app, on_close=on_close, ok_label=ok_label)

def pop_key():
    """Return (code, pressed) or None if no event queued."""
    try:
        ev = _NATIVE_POP_KEY() if _NATIVE_POP_KEY is not None else _gui.pop_key()
    except Exception:
        return None
    if ev is None:
        return None
    try:
        if not isinstance(ev, tuple) or len(ev) != 2:
            return None
        code = int(ev[0])
        pressed = 1 if bool(ev[1]) else 0
        if code < 0 or code > 255:
            return None
        return (code, pressed)
    except Exception:
        return None

def is_key_down(code):
    return bool(_gui.is_key_down(code))

# ── Theme customization API ────────────────────────────────────────────────

THEME_FIELD_DESKTOP_TOP = 0
THEME_FIELD_DESKTOP_BOT = 1
THEME_FIELD_DESKTOP_GRID = 2
THEME_FIELD_WINDOW_BG = 3
THEME_FIELD_CLIENT_BG = 4
THEME_FIELD_TITLE_ACTIVE_TOP = 5
THEME_FIELD_TITLE_ACTIVE_BOT = 6
THEME_FIELD_TITLE_INACTIVE_TOP = 7
THEME_FIELD_TITLE_INACTIVE_BOT = 8
THEME_FIELD_TITLE_TEXT_ACTIVE = 9
THEME_FIELD_TITLE_TEXT_INACTIVE = 10
THEME_FIELD_ACCENT = 11
THEME_FIELD_ACCENT_HOVER = 12
THEME_FIELD_BORDER = 13
THEME_FIELD_BORDER_ACTIVE = 14
THEME_FIELD_SEPARATOR = 15
THEME_FIELD_TEXT = 16
THEME_FIELD_TEXT_SECONDARY = 17
THEME_FIELD_TEXT_TERTIARY = 18
THEME_FIELD_SUCCESS = 19
THEME_FIELD_WARNING = 20
THEME_FIELD_ERROR = 21
THEME_FIELD_TASKBAR_BG = 22
THEME_FIELD_CLOCK_TEXT = 23
THEME_FIELD_DOCK_ITEM = 24
THEME_FIELD_CLOSE_BG = 25
THEME_FIELD_CLOSE_HOVER = 26
THEME_FIELD_CAPTION_BG = 27
THEME_FIELD_CAPTION_HOVER = 28
THEME_FIELD_SCROLLBAR_TRACK = 29
THEME_FIELD_SCROLLBAR_THUMB = 30
THEME_FIELD_SHADOW_COLOR = 31
THEME_FIELD_COUNT = 32

# Built-in theme indices
THEME_DARK       = 0  # Classic dark (default)
THEME_GEIST      = 1  # Geist/Vercel-inspired
THEME_CATPPUCCIN = 2  # Catppuccin Mocha
THEME_GITHUB     = 3  # GitHub Dark
THEME_NORD       = 4  # Nord palette
THEME_SOLARIZED  = 5  # Solarized Dark

ICON_COMPUTER = 0
ICON_FOLDER = 1
ICON_DOCUMENT = 2
ICON_RECYCLE = 3

def set_theme(index):
    _gui.set_theme(index)

def cycle_theme():
    return _gui.cycle_theme()

def theme_count():
    return _gui.theme_count()

def init_custom_theme(base_index=0):
    _gui.init_custom_theme(base_index)

def apply_custom_theme():
    _gui.apply_custom_theme()

def deactivate_custom_theme():
    _gui.deactivate_custom_theme()

def set_custom_theme_color(field, color, refresh=True):
    _gui.set_custom_theme_color(field, color)
    if refresh:
        mark_dirty()

def get_theme_color(field):
    return _gui.get_theme_color(field)

def set_wallpaper(top_color, bottom_color=None, grid_color=None, refresh=True):
    set_custom_theme_color(THEME_FIELD_DESKTOP_TOP, top_color, refresh=False)
    set_custom_theme_color(
        THEME_FIELD_DESKTOP_BOT,
        top_color if bottom_color is None else bottom_color,
        refresh=False,
    )
    if grid_color is not None:
        set_custom_theme_color(THEME_FIELD_DESKTOP_GRID, grid_color, refresh=False)
    if refresh:
        mark_dirty()


_SHELL_THEME_COLOR_FIELDS = (
    (THEME_FIELD_TITLE_ACTIVE_TOP, "title_active_top"),
    (THEME_FIELD_TITLE_ACTIVE_BOT, "title_active_bot"),
    (THEME_FIELD_TITLE_INACTIVE_TOP, "title_inactive_top"),
    (THEME_FIELD_TITLE_INACTIVE_BOT, "title_inactive_bot"),
    (THEME_FIELD_TITLE_TEXT_ACTIVE, "title_text_active"),
    (THEME_FIELD_TITLE_TEXT_INACTIVE, "title_text_inactive"),
    (THEME_FIELD_ACCENT, "accent"),
    (THEME_FIELD_ACCENT_HOVER, "accent_hover"),
    (THEME_FIELD_WINDOW_BG, "window_bg"),
    (THEME_FIELD_CLIENT_BG, "client_bg"),
    (THEME_FIELD_SUCCESS, "success"),
    (THEME_FIELD_WARNING, "warning"),
    (THEME_FIELD_ERROR, "error"),
    (THEME_FIELD_BORDER, "border"),
    (THEME_FIELD_BORDER_ACTIVE, "border_active"),
    (THEME_FIELD_SEPARATOR, "separator"),
    (THEME_FIELD_TEXT, "text"),
    (THEME_FIELD_TEXT_SECONDARY, "text_secondary"),
    (THEME_FIELD_TEXT_TERTIARY, "text_tertiary"),
    (THEME_FIELD_TASKBAR_BG, "taskbar_bg"),
    (THEME_FIELD_CLOCK_TEXT, "clock_text"),
    (THEME_FIELD_DOCK_ITEM, "dock_item"),
    (THEME_FIELD_CLOSE_BG, "close_bg"),
    (THEME_FIELD_CLOSE_HOVER, "close_hover"),
    (THEME_FIELD_CAPTION_BG, "caption_bg"),
    (THEME_FIELD_CAPTION_HOVER, "caption_hover"),
    (THEME_FIELD_SCROLLBAR_TRACK, "scrollbar_track"),
    (THEME_FIELD_SCROLLBAR_THUMB, "scrollbar_thumb"),
    (THEME_FIELD_SHADOW_COLOR, "shadow"),
)


def apply_shell_theme(ctl=None, refresh=True):
    _refresh_theme_globals()
    if ctl is None:
        init_custom_theme(THEME_GEIST)
        apply_custom_theme()
        set_wallpaper(
            SHELL_THEME["desktop_top"],
            SHELL_THEME["desktop_bot"],
            SHELL_THEME["desktop_grid"],
            refresh=False,
        )
        setter = set_custom_theme_color
    else:
        ctl.use_custom_theme(base_index=THEME_GEIST)
        ctl.set_wallpaper(
            SHELL_THEME["desktop_top"],
            SHELL_THEME["desktop_bot"],
            SHELL_THEME["desktop_grid"],
            refresh=False,
        )
        setter = ctl.set_color
    for field, key in _SHELL_THEME_COLOR_FIELDS:
        setter(field, SHELL_THEME[key], refresh=False)
    if refresh:
        if ctl is None:
            mark_dirty()
        else:
            ctl.refresh()

def add_icon(x, y, label, kind=ICON_COMPUTER):
    return _gui.add_icon(x, y, str(label), kind)

def remove_icon(index):
    return bool(_gui.remove_icon(index))

def icon_count():
    return _gui.icon_count()

def add_window(x, y, w, h, title="Window"):
    return _gui.add_window(x, y, w, h, str(title))

def close_window(index):
    return bool(_gui.close_window(index))

def move_window(index, x, y):
    return bool(_gui.move_window(index, x, y))

def resize_window(index, w, h):
    return bool(_gui.resize_window(index, w, h))

def set_window_title(index, title):
    return bool(_gui.set_window_title(index, str(title)))

def window_count():
    return _gui.window_count()

def get_window_geom(index):
    return _gui.get_window_geom(index)

def mark_dirty():
    _gui.mark_dirty()


def _draw_child(child):
    """Draw a container child THROUGH the Rust per-widget bitmap cache when
    available: unchanged children blit their cached pixels (native), only a
    changed child re-runs its Python draw(). Containers call this instead of
    child.draw() so the cache is recursive — Python involvement drops to just
    the leaves whose content changed. Falls back to a plain draw()."""
    if child is None or not getattr(child, 'visible', True):
        return
    app = _current_app
    if app is not None and HAS_WIDGET_CACHE and getattr(app, '_loop_prepared', False):
        app._cached_widget_draw(child)
    else:
        try:
            child.draw()
        except Exception:
            pass


def _draw_cached_region(owner, attr, key, x, y, w, h, render):
    """Blit a sub-region bitmap (chrome, gradient, ...) from the native
    widget cache when `key` (geometry + everything the pixels depend on)
    matches the last render; otherwise run `render()` once and capture the
    rect. Collapses interpreter-heavy chrome draws (~100-300 ms of
    color_blend/sc() calls in TabView) into one native/RGA blit. The cache
    id is reused across re-renders so stale entries never accumulate."""
    app = _current_app
    if app is None or not HAS_WIDGET_CACHE or not getattr(app, '_loop_prepared', False):
        render()
        return
    st = getattr(owner, attr, None)
    if st is not None and st[0] == key:
        try:
            if _native_gui.widget_cache_blit(st[1], int(x), int(y), int(w), int(h)):
                return
        except Exception:
            pass
    render()
    if st is not None:
        cid = st[1]
    else:
        app._cache_seq = getattr(app, '_cache_seq', 0) + 1
        cid = app._cache_seq
    try:
        _native_gui.widget_cache_capture(cid, int(x), int(y), int(w), int(h))
        setattr(owner, attr, (key, cid))
    except Exception:
        setattr(owner, attr, None)


def in_partial_redraw():
    """True while App.redraw_widgets is painting an in-place partial pass.
    Widgets whose draw() blends OVER existing pixels outside/inside their rect
    (drop shadows, modal backdrop dims) must skip those parts during partial
    passes or the blend accumulates frame over frame."""
    app = _current_app
    return bool(app is not None and getattr(app, '_partial_pass', False))

def gui_screen_size():
    return _gui.get_screen_size()

# ── Window focus ──────────────────────────────────────────────────────────────

def focus_window(index):
    """Activate and raise a desktop window by index. Returns True on success."""
    return bool(_gui.focus_window(index))

def active_window():
    """Return index of the currently focused window, or -1 if none."""
    return _gui.active_window()

# ── Responsive layout helpers ─────────────────────────────────────────────────

def responsive_width():
    """Usable content width based on current screen size."""
    return _gui.responsive_width()

def responsive_height():
    """Usable content height based on current screen size."""
    return _gui.responsive_height()

def content_padding():
    """Recommended content padding in pixels for current screen DPI."""
    return _gui.content_padding()

def grid_layout():
    """Return (columns, gap, padding) for a responsive grid on current screen."""
    return _gui.grid_layout()

# ── Frame-rate / input-debounce helpers ───────────────────────────────────────

def advance_frame():
    """Tick the internal frame counter (call once per render loop iteration)."""
    _gui.advance_frame()

def is_input_responsive():
    """Return True when enough frames have passed since the last user action."""
    return bool(_gui.is_input_responsive())

def record_user_action():
    """Notify the debounce system that a user action just occurred."""
    _gui.record_user_action()

# ── Animation API ─────────────────────────────────────────────────────────────
# kind constants:
ANIM_FADE_IN     = 0
ANIM_FADE_OUT    = 1
ANIM_SLIDE_LEFT  = 2
ANIM_SLIDE_RIGHT = 3
ANIM_SLIDE_DOWN  = 4

def anim_start(win_idx, kind=ANIM_FADE_IN, speed=16):
    """Start an animation on window *win_idx*.

    kind  – one of ANIM_FADE_IN / ANIM_FADE_OUT / ANIM_SLIDE_* constants.
    speed – increment per frame (1–256); 16 ≈ 16 frames to complete.
    """
    _gui.anim_start(win_idx, kind, speed)

def anim_tick():
    """Advance all animations by one frame. Returns count still running."""
    return _gui.anim_tick()

def anim_offsets(win_idx):
    """Return (tx, ty, alpha) for window *win_idx* at current animation frame.

    tx, ty  – pixel translation offsets (0 when idle).
    alpha   – opacity 0–256 (256 = fully opaque).
    """
    return _gui.anim_offsets(win_idx)

# ── Smooth-scroll API ─────────────────────────────────────────────────────────

def scroll_set_max(view, max_offset):
    """Set the maximum scroll offset for scroll view *view* (0-based index)."""
    _gui.scroll_set_max(view, max_offset)

def scroll_push(view, delta):
    """Apply a velocity impulse *delta* to scroll view *view* (positive = down)."""
    _gui.scroll_push(view, delta)

def scroll_tick():
    """Advance scroll physics by one frame. Returns True while still animating."""
    return bool(_gui.scroll_tick())

def scroll_offset(view):
    """Return current pixel scroll offset for view *view*."""
    return _gui.scroll_offset(view)

# ── Touch / Gesture API ───────────────────────────────────────────────────────
# Gesture constants returned by touch_up():
GESTURE_NONE        = 0
GESTURE_TAP         = 1
GESTURE_HOLD        = 2
GESTURE_SWIPE_LEFT  = 3
GESTURE_SWIPE_RIGHT = 4
GESTURE_SWIPE_UP    = 5
GESTURE_SWIPE_DOWN  = 6

def touch_down(x, y):
    """Notify the gesture engine of a finger/stylus press at (x, y)."""
    _gui.touch_down(x, y)

def touch_move(x, y):
    """Update the gesture engine with the current pointer position."""
    _gui.touch_move(x, y)

def touch_up():
    """Notify the gesture engine of finger/stylus release.
    Returns one of the GESTURE_* constants.
    """
    return _gui.touch_up()

def is_holding():
    """Return True if the current touch is classified as a long-press hold."""
    return bool(_gui.is_holding())

def drag_delta():
    """Return (dx, dy) pixel delta since touch_down() was last called."""
    return _gui.drag_delta()

# ── VOP2 overlay progress bar (boot/splash only) ─────────────────────────────
# These wrap the `_gui.hwbar*` FFI, which drives a dedicated VOP2 ESMART
# overlay plane on RK3588 — the bar is scanned out by hardware and costs the
# CPU nothing per frame. The overlay setup re-routes the VP2 pipeline and must
# only run while the display is QUIESCENT (boot splash / shutdown screen);
# once an App event loop is presenting frames, use the ProgressBar widget
# (CPU/native-draw path) instead. On non-RK3588 builds the FFI returns 0 and
# these functions return False.

def hwbar_setup(x, y, w, h):
    """Prepare the VOP2 overlay window at (x, y, w, h). Returns True on success.

    RK3588 only; call before any GUI frame presentation (boot/splash)."""
    if not hasattr(_gui, 'hwbar_setup'):
        return False
    return bool(_gui.hwbar_setup(x, y, w, h))

def hwbar_paint(pct, track=0x202020, fill=0x00C853):
    """Repaint the hardware overlay bar: *pct* (0-100) of the window in *fill*
    colour, the remainder in *track* colour. Returns True on success."""
    if not hasattr(_gui, 'hwbar_paint'):
        return False
    return bool(_gui.hwbar_paint(pct, track, fill))

def hwbar(x, y, w, h, pct, track=0x202020, fill=0x00C853):
    """One-shot: setup (if needed) + paint a hardware progress bar.
    Returns True on success (RK3588, quiescent display only)."""
    if not hasattr(_gui, 'hwbar'):
        return False
    return bool(_gui.hwbar(x, y, w, h, pct, track, fill))

def hwbar_off():
    """Disable the hardware overlay plane and return the display to normal."""
    if not hasattr(_gui, 'hwbar_off'):
        return
    _gui.hwbar_off()


class DesktopController:
    """Convenience API for scripted desktop and theme customization."""

    def set_theme(self, index):
        set_theme(index)

    def cycle_theme(self):
        return cycle_theme()

    def use_custom_theme(self, base_index=0):
        init_custom_theme(base_index)
        apply_custom_theme()

    def disable_custom_theme(self):
        deactivate_custom_theme()

    def set_color(self, field, color, refresh=True):
        set_custom_theme_color(field, color, refresh=refresh)

    def color(self, field):
        return get_theme_color(field)

    def set_wallpaper(self, top_color, bottom_color=None, grid_color=None, refresh=True):
        set_wallpaper(top_color, bottom_color, grid_color, refresh=refresh)

    def add_icon(self, x, y, label, kind=ICON_COMPUTER):
        return add_icon(x, y, label, kind)

    def remove_icon(self, index):
        return remove_icon(index)

    def icon_count(self):
        return icon_count()

    def add_window(self, x, y, w, h, title="Window"):
        return add_window(x, y, w, h, title)

    def close_window(self, index):
        return close_window(index)

    def move_window(self, index, x, y):
        return move_window(index, x, y)

    def resize_window(self, index, w, h):
        return resize_window(index, w, h)

    def set_window_title(self, index, title):
        return set_window_title(index, title)

    def window_count(self):
        return window_count()

    def window_geom(self, index):
        return get_window_geom(index)

    def screen_size(self):
        return gui_screen_size()

    def refresh(self):
        mark_dirty()

    def focus_window(self, index):
        """Activate and raise a desktop window by index. Returns True on success."""
        return focus_window(index)

    def active_window(self):
        """Return index of the currently focused window, or -1 if none."""
        return active_window()

# ── Low-level drawing wrappers ────────────────────────────────────────────────

def fill_rect(x, y, w, h, color):            _gui.fill_rect(x, y, w, h, color)
# Font library (2026-11-28): `font=` draws an app's OWN text in a font-pack
# family (console `font list`; e.g. 'inter').  The toolkit widgets do not use
# it — their layout is 8-px cell arithmetic and stays on the builtin font.
# A family that is not installed, or an older kernel, draws builtin text.
_NATIVE_DRAW_TEXT_FONT = getattr(_native_gui, 'draw_text_font', None)
_NATIVE_TEXT_WIDTH_FONT = getattr(_native_gui, 'text_width_font', None)
_NATIVE_FONTS = getattr(_native_gui, 'fonts', None)

def fonts():
    """Font families text can be drawn with; the first is always 'builtin'."""
    if _NATIVE_FONTS is None:
        return ['builtin']
    return list(_NATIVE_FONTS())

def draw_text(x, y, text, fg=BLACK, bg=0, scale=0, font=None, bold=False):
    """Draw `text` at (x, y); returns the x after the last glyph.

    `font`: a family from fonts() for anti-aliased proportional text
    (`bold=True` for its bold weight).  Pack text is not capped to the
    bitmap font's maximum scale: scale n is a 16*n pixel row (1..4, 6).
    """
    if font and font != 'builtin' and _NATIVE_DRAW_TEXT_FONT is not None:
        sc = scale if scale > 0 else text_scale()
        return _NATIVE_DRAW_TEXT_FONT(x, y, str(text), fg, bg, sc, font, bold)
    return _gui.draw_text(x, y, str(text), fg, bg, scale)

def screenshot(path=None):
    """Save the screen as a PNG and return its path (2026-11-30).

    Default: the next free /rec/shot-screen-<n>.png.  Same rules as the
    console `shot screen`: the operator FS ACL decides where (OSError
    EACCES), and every capture is an audit row.  Raises OSError(ENODEV)
    with no display.
    """
    return _gui.screenshot(path)


def text_width(text, scale=0, font=None, bold=False):
    """Pixel width draw_text(text, scale=scale, font=font, bold=bold) advances."""
    if font and font != 'builtin' and _NATIVE_TEXT_WIDTH_FONT is not None:
        sc = scale if scale > 0 else text_scale()
        return int(_NATIVE_TEXT_WIDTH_FONT(str(text), sc, font, bold))
    return _text_width(text, _resolve_text_scale(scale))
def draw_button(x, y, w, h, label, pressed=False): _gui.draw_button(x, y, w, h, label, pressed)
def draw_raised(x, y, w, h):                 _gui.draw_raised(x, y, w, h)
def draw_sunken(x, y, w, h):                 _gui.draw_sunken(x, y, w, h)
def draw_rgb(x, y, w, h, data):              _gui.draw_rgb(x, y, w, h, data)
def fill_rounded_rect(x, y, w, h, r, color): _gui.fill_rounded_rect(x, y, w, h, r, color)
def fill_gradient_v(x, y, w, h, top, bot):  _gui.fill_gradient_v(x, y, w, h, top, bot)
def draw_shadow(x, y, w, h, offset, layers): _gui.draw_shadow(x, y, w, h, offset, layers)

# ── Native widget renderers ("Rust complete draw") ──────────────────────────
# A whole widget draw() in one native call — collapses the MicroPython
# per-primitive interpreter cost. Presence-probed so older kernels still run
# the Python draw() fallback.
HAS_NATIVE_METRIC_CARD = hasattr(_native_gui, 'draw_metric_card')
HAS_NATIVE_ROWS_CARD = hasattr(_native_gui, 'draw_rows_card')
HAS_NATIVE_LOG_CARD = hasattr(_native_gui, 'draw_log_card')
HAS_NATIVE_HITTEST = hasattr(_native_gui, 'hittest_query')
HAS_WIDGET_CACHE = hasattr(_native_gui, 'widget_cache_blit')
# Composite patching: heal ancestor container caches after a leaf partial so
# full redraws blit containers instead of re-rendering them interpreted.
HAS_CACHE_UPDATE = hasattr(_native_gui, 'widget_cache_update_rect')
# Native WFE doze for provably-idle loop steps (100% CPU spin otherwise).
HAS_IDLE_WAIT = hasattr(_native_gui, 'idle_wait')
# Exact-rect presents: partial frames flush only the painted rects instead
# of full-width dirty row bands (the whole-screen-stripe refresh symptom).
HAS_FRAME_RECT = hasattr(_native_gui, 'frame_rect')
HAS_HOVER_BLIT = hasattr(_native_gui, 'widget_cache_hover')
# Visual hover feedback (native accent tint / .hovered repaint). Off by
# operator preference — hover tracking and tooltips work regardless; a
# crossing does zero drawing when this is False.
HOVER_HIGHLIGHT = False
HAS_NATIVE_BUTTON = hasattr(_native_gui, 'draw_button2')
HAS_NATIVE_PROGRESS = hasattr(_native_gui, 'draw_progress')
HAS_NATIVE_CHECK = hasattr(_native_gui, 'draw_check')

# Framework theme colour slots (mirror python.rs th() slots 8..17; slot 0 =
# window_bg shared with the card slots). Pushed by _sync_framework_theme().
THEME_FW_ACCENT        = 8
THEME_FW_BORDER        = 9
THEME_FW_BORDER_ACTIVE = 10
THEME_FW_INPUT_BG      = 11
THEME_FW_DISABLED_BG   = 12
THEME_FW_DISABLED      = 13
THEME_FW_TEXT          = 14
THEME_FW_WHITE         = 15
THEME_FW_SEP           = 16
THEME_FW_TEXT_INV      = 17

# Theme colour slot indices — MUST match GUI_THEME in python.rs.
THEME_WINDOW_BG        = 0
THEME_BORDER           = 1
THEME_TEXT_SECONDARY   = 2
THEME_TITLE_TEXT_ACTIVE = 3
THEME_TEXT             = 4
THEME_SEPARATOR        = 5
THEME_TEXT_TERTIARY    = 6
THEME_CLIENT_BG        = 7

def theme_set(idx, color):
    if hasattr(_native_gui, 'theme_set'):
        _native_gui.theme_set(idx, color)

def draw_metric_card(x, y, w, h, scale, desktop, active, progress, accent, title, value, subtitle):
    _native_gui.draw_metric_card(x, y, w, h, scale, desktop, active, progress, accent,
                                 str(title), str(value), str(subtitle))

def draw_rows_card(x, y, w, h, scale, desktop, accent, active_row, title, badge, footer, rows):
    # rows: list of (label, status, color) — pre-resolved colours.
    _native_gui.draw_rows_card(x, y, w, h, scale, desktop, accent, active_row,
                               str(title), str(badge), str(footer), rows)

def draw_log_card(x, y, w, h, scale, desktop, accent, active_row, title, badge, lines):
    # lines: list of (text, color) — pre-resolved colours.
    _native_gui.draw_log_card(x, y, w, h, scale, desktop, accent, active_row,
                              str(title), str(badge), lines)
def draw_hline(x, y, length, color):         _gui.draw_hline(x, y, length, color)
def draw_vline(x, y, length, color):         _gui.draw_vline(x, y, length, color)
def begin_frame():                            _gui.begin_frame()
def end_frame():                              _gui.end_frame()

def draw_rect(x, y, w, h, color):
    if w <= 0 or h <= 0:
        return
    _gui.draw_hline(x, y, w, color)
    if h > 1:
        _gui.draw_hline(x, y + h - 1, w, color)
    if h > 2:
        _gui.draw_vline(x, y + 1, h - 2, color)
        if w > 1:
            _gui.draw_vline(x + w - 1, y + 1, h - 2, color)
    elif w > 1:
        _gui.draw_vline(x + w - 1, y, h, color)


def fill_top_rounded_rect(x, y, w, h, r, color):
    if w <= 0 or h <= 0:
        return
    radius = min(max(0, r), w // 2, h)
    if radius <= 0:
        _gui.fill_rect(x, y, w, h, color)
        return
    _gui.fill_rounded_rect(x, y, w, h, radius, color)
    if h > radius:
        _gui.fill_rect(x, y + h - radius, w, radius, color)


def _shift_widget_children(widget, dx, dy):
    children = getattr(widget, 'children', None)
    if not children or (dx == 0 and dy == 0):
        return
    for child in children:
        child.move(child.x + dx, child.y + dy)
        if getattr(child, 'children', None) and not hasattr(child, '_move_children_by'):
            _shift_widget_children(child, dx, dy)

# ── Widget base class ─────────────────────────────────────────────────────────

class Widget:
    """Base widget.  Subclass and override draw() and event handlers."""

    # Class-level defaults for framework-internal flags that hot paths read
    # via getattr(w, name, default). Without these, a widget that never set
    # the attribute forced mp_obj_instance_attr to fall through to the Python
    # __getattr__ (which raises AttributeError) — and that raise-through-
    # __getattr__ path leaks an mp_load_method_protected nlr frame on this
    # port (board: NLR_SKEW .../attr=_was_overlay/_inline_restored/_tabs).
    # Providing the value in the class dict makes the lookup succeed BEFORE
    # __getattr__ is consulted: no exception raised, no frame leaked, and the
    # invalidate/redraw hot paths stop paying an exception per miss. Every
    # getattr site for these uses exactly this default (verified), so the
    # class value can't override a divergent call-site default. Instances that
    # set the attribute (TabView._tabs, push_overlay's _was_overlay) shadow
    # the class value normally.
    _was_overlay     = False
    _inline_restored = False
    _overlay_inline  = False
    _composite_flip  = False
    no_click_repaint = False
    _tabs            = None
    # Non-container widgets have no children; class default keeps the hot
    # getattr(w, 'children', None) lookups off the __getattr__/AttributeError
    # path (board leak: NLR_SKEW .../attr=children). Every site now uses the
    # None default (the one `[]`-defaulted site was reconciled).
    children         = None
    # Widget-cache id (0 = not yet assigned). Read via getattr(w,'_cache_id',0)
    # all over the redraw/ancestor-heal hot paths; class default keeps those
    # off the leaking __getattr__ path (board leak: attr=_cache_id).
    _cache_id        = 0

    def __init__(self, x, y, w, h):
        self.x          = x
        self.y          = y
        self.w          = w
        self.h          = h
        # State flags
        self.visible    = True
        self.enabled    = True    # False → greyed out, no events
        self.focusable  = False   # True → participates in Tab cycling
        self.focused    = False
        self.hovered    = False
        self.pressed    = False
        # Metadata
        self.name       = ''      # for App.find(name)
        self.tooltip    = ''      # shown after hover delay
        # Generic user data
        self.tag        = None
        self.hit_slop   = 0
        # Container back-references (stamped by Panel/GroupBox/HBox/VBox/
        # Window/TabView add methods) — used for the O(depth) visibility
        # check in partial redraws.
        self._parent     = None
        self._parent_tab = None

    # ── Geometry helpers ─────────────────────────────────────────────────────

    # Union damage for geometry changes: a partial redraw restores only the
    # widget's CURRENT rect, so shrinking/moving a widget (e.g. a handler
    # retexting a Button to a shorter label, which recomputes self.w) left a
    # ghost of the vacated pixels — the framework's only fix was escalating
    # to a ~500 ms full-scene redraw. Stashing the pre-change rect here lets
    # redraw_widgets restore the UNION (old ∪ new), erasing the ghost with a
    # cheap partial. Class default None = no pending geometry damage.
    _damage_prev = None

    def _invalidate_geom(self, ox, oy, ow, oh):
        """Invalidate after a geometry change, remembering the old rect so the
        partial pass erases the vacated area instead of forcing a full redraw."""
        prev = self._damage_prev
        if prev is None:
            self._damage_prev = (ox, oy, ow, oh)
        else:
            # Coalesce multiple geometry changes before the next paint into
            # one bounding box.
            px, py, pw, ph = prev
            nx = min(px, ox); ny = min(py, oy)
            self._damage_prev = (nx, ny,
                                 max(px + pw, ox + ow) - nx,
                                 max(py + ph, oy + oh) - ny)
        self.invalidate()

    def move(self, x, y):
        """Move the widget and trigger a redraw."""
        ox, oy, ow, oh = self.x, self.y, self.w, self.h
        self.x = x
        self.y = y
        if x != ox or y != oy:
            self._invalidate_geom(ox, oy, ow, oh)
        else:
            self.invalidate()

    def resize(self, w, h):
        """Resize the widget and trigger a redraw."""
        ox, oy, ow, oh = self.x, self.y, self.w, self.h
        self.w = w
        self.h = h
        if w != ow or h != oh:
            self._invalidate_geom(ox, oy, ow, oh)
        else:
            self.invalidate()

    def bounds(self):
        """Return (x, y, w, h) tuple."""
        return (self.x, self.y, self.w, self.h)

    def contains(self, mx, my):
        """Return True if point (mx, my) is inside the widget bounds."""
        s = self.hit_slop if self.hit_slop > 0 else 0
        if TOUCH_MODE and self.focusable:
            s = max(s, touch_px(TOUCH_HIT_SLOP))
        return (self.x - s) <= mx < (self.x + self.w + s) and (self.y - s) <= my < (self.y + self.h + s)

    def hit_test(self, mx, my):
        return self.visible and self.contains(mx, my)

    # ── Invalidation ─────────────────────────────────────────────────────────

    def invalidate(self):
        """Request a redraw via the current App. Routes through the per-widget
        damage queue so opaque widgets repaint in place instead of forcing the
        full-scene redraw."""
        if _current_app:
            _current_app.invalidate_widget(self)

    # ── Drawing ──────────────────────────────────────────────────────────────

    def draw(self):
        pass

    def _draw_focus_ring(self):
        if self.focused and self.enabled:
            gap = sc(2)
            rx  = self.x - gap
            ry  = self.y - gap
            rw  = self.w + gap * 2
            rh  = self.h + gap * 2
            _gui.draw_hline(rx,          ry,          rw, COL_FOCUS)
            _gui.draw_hline(rx,          ry + rh - 1, rw, COL_FOCUS)
            _gui.draw_vline(rx,          ry,          rh, COL_FOCUS)
            _gui.draw_vline(rx + rw - 1, ry,          rh, COL_FOCUS)

    def _draw_disabled_overlay(self):
        """Draw a stipple-style washout when disabled."""
        if not self.enabled:
            _gui.fill_rect(self.x, self.y, self.w, self.h, 0xAAF0F0F0)

    # ── Mouse event handlers ─────────────────────────────────────────────────

    def on_press(self, mx, my):
        """Fires when the left mouse button is pressed over this widget."""
        self.pressed = True

    def on_release(self, mx, my):
        """Fires when the left mouse button is released (after on_press)."""
        self.pressed = False

    def on_click(self, mx, my):
        """Fires on left-button press (same frame as on_press)."""
        pass

    def on_right_click(self, mx, my):
        """Fires on right-button press."""
        pass

    def on_double_click(self, mx, my):
        """Fires when this widget is clicked twice within 400 ms."""
        pass

    def on_drag(self, mx, my, ox, oy):
        """Fires each frame the left button is held after a press here.
        ox/oy = click offset from widget origin."""
        pass

    def on_long_press(self, mx, my):
        """Fires after a sustained press without significant movement."""
        pass

    # ── Hover handlers ───────────────────────────────────────────────────────

    def on_hover_enter(self, mx, my):
        """Fires when the cursor moves into widget bounds."""
        self.hovered = True
        self.invalidate()

    def on_hover_leave(self):
        """Fires when the cursor moves out of widget bounds."""
        self.hovered = False
        self.invalidate()

    # ── Keyboard / focus handlers ────────────────────────────────────────────

    def on_key(self, code, pressed):
        """Called for every key event while this widget has focus."""
        pass

    def takes_tab(self, reverse):
        """Asked when Tab is pressed while this widget has the focus: True =
        it moved on inside itself, and the focus stays."""
        return False

    def on_focus(self):
        self.focused = True
        self.invalidate()

    def on_blur(self):
        self.focused = False
        self.pressed = False
        self.invalidate()

    # ── Container protocol (override in containers) ──────────────────────────

    def focusable_children(self):
        """Return list of focusable children (containers override this)."""
        return []

# ── Label ─────────────────────────────────────────────────────────────────────

class Label(Widget):
    """Static text label.  Supports left / center / right alignment."""

    ALIGN_LEFT   = 0
    ALIGN_CENTER = 1
    ALIGN_RIGHT  = 2
    hover_visual = False  # draw() ignores .hovered — no redraw on hover
    _fixed_w = False

    def __init__(self, x, y, text, fg=COL_TEXT, bg=0, scale=0,
                 align=0, w=0):
        self._text = str(text)
        self.fg    = fg
        self.bg    = bg
        self.scale = _resolve_text_scale(scale)
        self.align = align
        auto_w = _text_width(self._text, self.scale)
        super().__init__(x, y, w if w > 0 else auto_w, 16 * self.scale)
        # Only a width the caller GAVE holds the text; a label sized by its
        # first text goes on drawing a longer one whole.
        self._fixed_w = w > 0

    @property
    def text(self):
        return self._text

    @text.setter
    def text(self, value):
        v = str(value)
        # No-op guard: refresh_* handlers re-set every field's text on each
        # interaction; without this an unchanged value still queued a partial
        # redraw, so one click fanned out to a dozen redundant repaints. Only
        # a real content change costs a redraw.
        if v == self._text:
            return
        self._text = v
        self.invalidate()

    def set_text(self, value):
        self.text = value

    # Alias: LLM-generated code often uses .value instead of .text.
    # Use attribute aliasing instead of property() for MicroPython compatibility.
    def __getattr__(self, name):
        if name == 'value':
            return self._text
        raise AttributeError(name)

    def __setattr__(self, name, value):
        if name == 'value':
            name = 'text'
        super().__setattr__(name, value)

    def draw(self):
        if not self.visible:
            return
        t  = self._text
        tw = _text_width(t, self.scale)
        if self._fixed_w and tw > self.w and self.scale == text_scale():
            # A fixed width holds the text (it ran over the next widget).
            t  = _fit_text_width(t, self.w)
            tw = _text_width(t, self.scale)
        if self.align == Label.ALIGN_CENTER:
            tx = self.x + (self.w - tw) // 2
        elif self.align == Label.ALIGN_RIGHT:
            tx = self.x + self.w - tw
        else:
            tx = self.x
        fg = COL_DISABLED if not self.enabled else self.fg
        _gui.draw_text(tx, self.y, t, fg, self.bg, self.scale)

# ── Separator ────────────────────────────────────────────────────────────────

class Separator(Widget):
    """Thin horizontal or vertical divider line."""
    def __init__(self, x, y, length, vertical=False, color=COL_SEP):
        w = 2 if vertical else length
        h = length if vertical else 2
        super().__init__(x, y, w, h)
        self.vertical = vertical
        self.color    = color

    def draw(self):
        if not self.visible:
            return
        if self.vertical:
            _gui.draw_vline(self.x, self.y, self.h, self.color)
        else:
            _gui.draw_hline(self.x, self.y, self.w, self.color)

# ── Button ────────────────────────────────────────────────────────────────────

class Button(Widget):
    """Clickable button with hover, press, and disabled visual states."""

    def __init__(self, x, y, w, h, label, callback=None,
                 bg=ACCENT, fg=COL_TEXT_INV, tooltip=''):
        if TOUCH_MODE:
            w = max(w, touch_px(96))
            h = max(h, touch_px(TOUCH_MIN_TARGET))
        super().__init__(x, y, w, h)
        self.label      = label
        self.callback   = callback
        self.bg         = bg
        self.fg         = fg
        self.tooltip    = tooltip
        self.focusable  = True

    def draw(self):
        if not self.visible:
            return
        if HAS_NATIVE_BUTTON:
            flags = ((1 if self.enabled else 0) | (2 if self.pressed else 0)
                     | (4 if self.hovered else 0) | (8 if self.focused else 0))
            _native_gui.draw_button2(self.x, self.y, self.w, self.h, _ui_scale, text_scale(),
                                     flags, self.bg, self.fg, str(self.label) if self.label else "")
            self._draw_focus_ring()
            return
        text_s = text_scale()
        if not self.enabled:
            bg = COL_DISABLED_BG
            fg = COL_DISABLED
        elif self.pressed:
            bg = color_blend(self.bg, WINDOW_BG, 40)
            fg = self.fg
        elif self.hovered:
            bg = color_blend(self.bg, WINDOW_BG, 18)
            fg = self.fg
        else:
            bg = self.bg
            fg = self.fg
        radius = min(self.h // 2, sc(12))
        border = color_blend(COL_BORDER, bg, 182 if self.enabled else 132)
        if self.focused:
            border = color_blend(border, COL_BORDER_ACTIVE, 72)
        elif self.hovered and not self.pressed:
            border = color_blend(border, ACCENT, 18)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, border)
        if self.w > 2 and self.h > 2:
            inner_x = self.x + 1
            inner_y = self.y + 1
            inner_w = self.w - 2
            inner_h = self.h - 2
            inner_r = max(1, radius - 1)
            _gui.fill_rounded_rect(inner_x, inner_y, inner_w, inner_h, inner_r, bg)
        if self.label:
            lw = _text_width(self.label, text_s)
            lx = self.x + (self.w - lw) // 2
            ly = self.y + (self.h - 16 * text_s) // 2
            _gui.draw_text(lx, ly, self.label, fg, 0, text_s)
        self._draw_focus_ring()

    def on_release(self, mx, my):
        fired = self.pressed and self.hit_test(mx, my)
        self.pressed = False
        if fired and self.callback:
            _safe_invoke_callback(self, self.callback, 'button callback', self)

    def on_key(self, code, pressed):
        if pressed and self.enabled and code in (KEY_ENTER, KEY_SPACE):
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'button callback', self)

# ── CheckBox ──────────────────────────────────────────────────────────────────

class CheckBox(Widget):
    """Toggle checkbox with label.  Supports disabled and hover states."""
    BOX = 22

    def __init__(self, x, y, label, checked=False, callback=None, tooltip=''):
        box = self.BOX
        h = max(touch_px(TOUCH_MIN_TARGET) if TOUCH_MODE else sc(20), box)
        super().__init__(x, y, len(label) * _char_w() + box + sc(12), h)
        self.label    = label
        self.checked  = checked
        self.callback = callback
        self.tooltip  = tooltip
        self.focusable = True
        self.hit_slop = max(sc(4), touch_px(6) if TOUCH_MODE else sc(4))

    def draw(self):
        if not self.visible:
            return
        if HAS_NATIVE_CHECK:
            flags = ((1 if self.enabled else 0) | (2 if self.checked else 0)
                     | (4 if self.hovered else 0))
            _native_gui.draw_check(self.x, self.y, self.h, self.BOX, _ui_scale, _ui_scale,
                                   flags, str(self.label) if self.label else "")
            self._draw_focus_ring()
            return
        box = self.BOX
        bx = self.x + sc(2)
        by = self.y + (self.h - box) // 2
        radius = max(sc(2), box // 5)
        if self.checked and self.enabled:
            box_bg   = color_blend(ACCENT, WINDOW_BG, 22)
            border_c = color_blend(COL_BORDER, ACCENT, 178)
        elif not self.enabled:
            box_bg   = COL_DISABLED_BG
            border_c = color_blend(COL_BORDER, box_bg, 78)
        elif self.hovered:
            box_bg   = color_blend(COL_INPUT_BG, ACCENT, 24)
            border_c = color_blend(COL_BORDER, ACCENT, 88)
        else:
            box_bg   = color_blend(COL_INPUT_BG, WINDOW_BG, 24)
            border_c = color_blend(COL_BORDER, box_bg, 172)
        _gui.fill_rounded_rect(bx, by, box, box, radius, border_c)
        if box > 2:
            _gui.fill_rounded_rect(bx + 1, by + 1, box - 2, box - 2, max(1, radius - 1), box_bg)
        if self.checked:
            tick_col = COL_DISABLED if not self.enabled else WHITE
            # Checkmark: short descending left arm then ascending right arm
            th = max(sc(2), 2)
            arm1 = max(1, box // 4)
            arm2 = max(1, box // 2)
            cx0  = bx + box // 5
            cy0  = by + box // 2
            for i in range(arm1):
                _gui.fill_rect(cx0 + i, cy0 + i, th, th, tick_col)
            for i in range(arm2):
                _gui.fill_rect(cx0 + arm1 + i, cy0 + arm1 - 1 - i, th, th, tick_col)
        lbl_col = COL_DISABLED if not self.enabled else COL_TEXT
        label_x = self.x + box + sc(8)
        label_w = max(0, self.w - (label_x - self.x) - sc(4))
        _gui.draw_text(label_x,
                       self.y + (self.h - _char_h()) // 2,
                       _fit_text_width(self.label, label_w), lbl_col, 0, _ui_scale)
        self._draw_focus_ring()

    def _toggle(self):
        if not self.enabled:
            return
        self.checked = not self.checked
        if self.callback:
            _safe_invoke_callback(self, self.callback, 'checkbox callback', self)

    def on_click(self, mx, my):   self._toggle()
    def on_key(self, code, pressed):
        if pressed and code == KEY_SPACE:
            self._toggle()

# ── RadioGroup / RadioButton ──────────────────────────────────────────────────

class RadioGroup:
    """Manages mutual exclusion among RadioButton widgets."""
    def __init__(self):
        self._buttons  = []
        self.selected  = None   # the currently selected RadioButton
        self.on_change = None   # callback(group)

    def add(self, btn):
        btn._group = self
        self._buttons.append(btn)

    def select(self, btn):
        if self.selected is btn:
            return
        if self.selected:
            self.selected.checked = False
            self.selected.invalidate()
        self.selected = btn
        if btn:
            btn.checked = True
            btn.invalidate()
        if self.on_change:
            _safe_invoke_callback(btn or self, self.on_change, 'radio change callback', self)


class RadioButton(Widget):
    """A radio-button that belongs to a RadioGroup."""
    DOT = 22

    def __init__(self, x, y, label, group=None, tooltip=''):
        dot = self.DOT
        h = max(touch_px(TOUCH_MIN_TARGET) if TOUCH_MODE else sc(20), dot)
        super().__init__(x, y, len(label) * _char_w() + dot + sc(12), h)
        self.label    = label
        self.checked  = False
        self._group   = None
        self.tooltip  = tooltip
        self.focusable = True
        self.hit_slop = max(sc(4), touch_px(6) if TOUCH_MODE else sc(4))
        if group is not None:
            group.add(self)

    def draw(self):
        if not self.visible:
            return
        if HAS_NATIVE_CHECK:
            flags = ((1 if self.enabled else 0) | (2 if self.checked else 0)
                     | (4 if self.hovered else 0) | 8)  # bit3 = radio
            _native_gui.draw_check(self.x, self.y, self.h, self.DOT, _ui_scale, _ui_scale,
                                   flags, str(self.label) if self.label else "")
            self._draw_focus_ring()
            return
        dot = self.DOT
        bx = self.x + sc(2)
        by = self.y + (self.h - dot) // 2
        r = dot // 2
        if self.checked and self.enabled:
            ring_col = color_blend(COL_BORDER, ACCENT, 178)
            fill_col = color_blend(ACCENT, WINDOW_BG, 22)
        elif not self.enabled:
            ring_col = COL_BORDER
            fill_col = COL_DISABLED_BG
        elif self.hovered:
            ring_col = color_blend(COL_BORDER, ACCENT, 88)
            fill_col = color_blend(COL_INPUT_BG, ACCENT, 24)
        else:
            ring_col = color_blend(COL_BORDER, COL_INPUT_BG, 172)
            fill_col = color_blend(COL_INPUT_BG, WINDOW_BG, 24)
        _gui.fill_rounded_rect(bx, by, dot, dot, r, ring_col)
        if dot > 2:
            _gui.fill_rounded_rect(bx + 1, by + 1, dot - 2, dot - 2, max(1, r - 1), fill_col)
        if self.checked:
            inner = max(sc(4), dot - sc(12))
            off   = (dot - inner) // 2
            inner_col = COL_DISABLED if not self.enabled else WHITE
            _gui.fill_rounded_rect(bx + off, by + off, inner, inner, inner // 2, inner_col)
        lbl_col = COL_DISABLED if not self.enabled else COL_TEXT
        label_x = self.x + dot + sc(8)
        label_w = max(0, self.w - (label_x - self.x) - sc(4))
        _gui.draw_text(label_x,
                       self.y + (self.h - _char_h()) // 2,
                       _fit_text_width(self.label, label_w), lbl_col, 0, _ui_scale)
        self._draw_focus_ring()

    def _select(self):
        if not self.enabled:
            return
        if self._group:
            self._group.select(self)
        else:
            self.checked = True
            self.invalidate()

    def on_click(self, mx, my):   self._select()
    def on_key(self, code, pressed):
        if pressed and code == KEY_SPACE:
            self._select()

# ── Panel (container) ─────────────────────────────────────────────────────────

class Panel(Widget):
    """Rectangular container with optional raised/sunken/flat/none border.
    Supports child widgets drawn within it."""

    hover_visual = False  # draw() ignores .hovered — no redraw on hover
    _fixed_w = False
    # draw() fills the whole rect: safe target for hidden-child parent
    # partials (repainting it genuinely covers a vacated child area).
    opaque_rect = True

    def __init__(self, x, y, w, h, style='raised', bg=WINDOW_BG):
        super().__init__(x, y, w, h)
        self.style    = style   # 'raised' | 'sunken' | 'flat' | 'none'
        self.bg       = bg
        self.children = []
        self.padding  = 4       # inner padding for auto-layout hint

    def add(self, widget):
        widget._parent = self
        self.children.append(widget)

    def remove(self, widget):
        if widget in self.children:
            self.children.remove(widget)

    def focusable_children(self):
        children = []
        for child in self.children:
            if child.focusable and child.visible and child.enabled:
                children.append(child)
        return children

    def draw(self):
        if not self.visible:
            return
        r = min(sc(8), max(1, self.h // 4), max(1, self.w // 4))
        if self.style == 'none':
            _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, r, self.bg)
        else:
            if self.style == 'sunken':
                fill   = color_blend(self.bg, WINDOW_BG, 18)
                border = color_blend(COL_BORDER, fill, 176)
            elif self.style == 'raised':
                fill   = color_blend(self.bg, WINDOW_BG, 12)
                border = color_blend(COL_BORDER, fill, 168)
            else:  # 'flat'
                fill   = self.bg
                border = color_blend(COL_BORDER, fill, 188)
            _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, r, border)
            if self.w > 2 and self.h > 2:
                _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2, max(1, r - 1), fill)
        # Cache-routed: a dirty container re-renders its OWN chrome above, but
        # unchanged children blit their cached pixels — only the changed leaf
        # re-runs interpreted. Drawing children directly (c.draw()) forced the
        # whole subtree interpreted whenever one leaf (e.g. an animated bar)
        # dirtied the ancestor chain — the TabView tab-switch 200 ms.
        for c in self.children:
            _draw_child(c)

    def hit_test(self, mx, my):
        if not self.visible or not self.contains(mx, my):
            return False
        return True

    def on_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click', reverse=True)

    def on_right_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_right_click', 'right click', reverse=True)

# ── Card ──────────────────────────────────────────────────────────────────────

class Card(Widget):
    """Elevated surface with optional accent bar, title, and child widgets.

    accent_color  — left-edge accent bar color (None = no bar).
    title         — optional title string rendered at the top of the card.
    padding       — inner content padding in logical pixels.
    """

    opaque_rect = True  # rounded body fills the whole rect

    def __init__(self, x, y, w, h, title='', accent_color=None,
                 bg=None, padding=12):
        super().__init__(x, y, w, h)
        self.title        = title
        self.accent_color = accent_color
        self.bg           = bg if bg is not None else COL_WIN_BG
        self.padding      = padding
        self.children     = []

    def add(self, widget):
        widget._parent = self
        self.children.append(widget)

    def remove(self, widget):
        if widget in self.children:
            self.children.remove(widget)

    def focusable_children(self):
        children = []
        for child in self.children:
            if child.focusable and child.visible and child.enabled:
                children.append(child)
        return children

    def draw(self):
        if not self.visible:
            return
        r = sc(8)
        # Drop shadow
        _gui.draw_shadow(self.x + sc(2), self.y + sc(3), self.w, self.h, sc(2), 3)
        # Border (1px) + fill
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, r, COL_BORDER)
        _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                               max(1, r - 1), self.bg)
        # Left-edge accent bar
        if self.accent_color is not None:
            bar_w = sc(4)
            bar_r = min(bar_w // 2, r - 1)
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, bar_w, self.h - 2,
                                   bar_r, self.accent_color)
        # Title
        pad = sc(self.padding)
        ty  = self.y + pad
        if self.title:
            _gui.draw_text(self.x + pad, ty, _fit_text_width(self.title, self.w - pad * 2),
                           COL_TEXT, 0, _ui_scale)
            ty += _char_h() + sc(6)
            _gui.fill_rect(self.x + pad, ty, self.w - pad * 2, 1, COL_SEP)
            ty += sc(4)
        for child in self.children:
            _draw_child(child)  # cached: only changed leaves re-render

    def on_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click', reverse=True)

    def on_right_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_right_click', 'right click', reverse=True)


# ── Switch ─────────────────────────────────────────────────────────────────────

class Switch(Widget):
    """iOS/Material-style pill toggle.

    Replaces CheckBox for settings screens where a prominent on/off state is
    needed.  The pill slides right when on and left when off.
    """

    PILL_W = 44
    PILL_H = 24

    def __init__(self, x, y, label='', checked=False, callback=None, tooltip=''):
        pw   = sc(self.PILL_W)
        ph   = sc(self.PILL_H)
        h    = max(ph, touch_px(TOUCH_MIN_TARGET) if TOUCH_MODE else sc(20))
        lw   = len(label) * _char_w() + sc(10) if label else 0
        super().__init__(x, y, pw + lw, h)
        self.label     = label
        self.checked   = checked
        self.callback  = callback
        self.tooltip   = tooltip
        self.focusable = True
        self._pill_w   = pw
        self._pill_h   = ph

    def draw(self):
        if not self.visible:
            return
        pw  = self._pill_w
        ph  = self._pill_h
        py  = self.y + (self.h - ph) // 2
        r   = ph // 2
        if not self.enabled:
            track = COL_DISABLED_BG
            knob  = COL_DISABLED
        elif self.checked:
            track = ACCENT
            knob  = WHITE
        else:
            track = COL_SEP
            knob  = COL_TEXT_SEC
        # Track
        _gui.fill_rounded_rect(self.x, py, pw, ph, r, track)
        # Knob
        ks  = ph - sc(4)
        off = sc(2)
        if self.checked:
            kx = self.x + pw - ks - off
        else:
            kx = self.x + off
        _gui.fill_rounded_rect(kx, py + off, ks, ks, ks // 2, knob)
        if self.label:
            lx = self.x + pw + sc(10)
            ly = self.y + (self.h - _char_h()) // 2
            fg = COL_DISABLED if not self.enabled else COL_TEXT
            _gui.draw_text(lx, ly, self.label, fg, 0, _ui_scale)
        self._draw_focus_ring()

    def _toggle(self):
        if not self.enabled:
            return
        self.checked = not self.checked
        self.invalidate()
        if self.callback:
            _safe_invoke_callback(self, self.callback, 'toggle callback', self)

    def on_click(self, mx, my):   self._toggle()
    def on_key(self, code, pressed):
        if pressed and code == KEY_SPACE:
            self._toggle()


# ── Badge ──────────────────────────────────────────────────────────────────────

class Badge(Widget):
    """Small colored pill label.

    Useful for status indicators, notification counts, and tags.
    bg defaults to ACCENT; fg defaults to white.
    """

    def __init__(self, x, y, text, bg=None, fg=WHITE):
        pad  = sc(6)
        tw   = len(str(text)) * _char_w()
        w    = tw + pad * 2
        h    = _char_h() + sc(4)
        super().__init__(x, y, w, h)
        self._text = str(text)
        self.bg    = bg if bg is not None else ACCENT
        self.fg    = fg
        self._pad  = pad

    @property
    def text(self):
        return self._text

    @text.setter
    def text(self, value):
        v = str(value)
        if v == self._text:
            return
        ox, oy, ow, oh = self.x, self.y, self.w, self.h
        self._text = v
        pad  = self._pad
        self.w = len(self._text) * _char_w() + pad * 2
        if self.w != ow:
            # Retext changed the button width: erase the vacated tail via a
            # union partial instead of leaving a ghost / forcing a full.
            self._invalidate_geom(ox, oy, ow, oh)
        else:
            self.invalidate()

    def draw(self):
        if not self.visible:
            return
        r = self.h // 2
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, r, self.bg)
        tx = self.x + self._pad
        ty = self.y + (self.h - _char_h()) // 2
        _gui.draw_text(tx, ty, self._text, self.fg, 0, _ui_scale)


# ── TextBox (read-only display field) ────────────────────────────────────────

class TextBox(Widget):
    """Sunken display-only text field."""
    def __init__(self, x, y, w, h=20, text='', fg=COL_TEXT, bg=COL_INPUT_BG):
        super().__init__(x, y, w, h)
        self._text = str(text)
        self.fg    = fg
        self.bg    = bg

    @property
    def text(self):
        return self._text

    @text.setter
    def text(self, value):
        v = str(value)
        if v == self._text:
            return
        self._text = v
        self.invalidate()

    def set_text(self, value):
        self.text = value

    def draw(self):
        if not self.visible:
            return
        radius = min(self.h // 2, sc(6))
        border = color_blend(COL_BORDER, self.bg, 168)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, border)
        if self.w > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                                   max(1, radius - 1), self.bg)
        # Render text lines within the box
        lines = self._text.split('\n') if '\n' in self._text else [self._text]
        text_h = _char_h()
        line_step = text_h + sc(4)
        max_lines = max(1, self.h // max(1, line_step))
        visible = min(len(lines), max_lines)
        if visible <= 0:
            return
        ty = self.y + sc(8)
        text_w = max(1, self.w - sc(12))
        for i in range(visible):
            _gui.draw_text(self.x + sc(6), ty, _fit_text_width(lines[i], text_w), self.fg, 0, _ui_scale)
            ty += line_step

# ── InputField (editable) ─────────────────────────────────────────────────────

class InputField(Widget):
    focus_visual_on_click = True  # caret/border feedback needed for typing
    """Single-line editable text field with cursor, selection, password mode."""

    def __init__(self, x, y, w, h=40, text='', placeholder='',
                 fg=COL_TEXT, bg=COL_INPUT_BG, max_len=255, read_only=False,
                 password_char='', tooltip=''):
        if TOUCH_MODE:
            h = max(h, touch_px(TOUCH_MIN_TARGET))
        super().__init__(x, y, w, h)
        self._text        = str(text)
        self.placeholder  = placeholder
        self.fg           = fg
        self.bg           = bg
        self.max_len      = max_len
        self.read_only    = read_only
        self.password_char = password_char   # e.g. '*' for masked input
        self.cursor       = len(self._text)
        self.focusable    = True
        self.tooltip      = tooltip
        self._view_off    = 0
        self.on_change    = None   # callback(field)
        self.on_enter     = None   # callback(field)
        self.on_escape    = None   # callback(field)

    @property
    def text(self):
        return self._text

    @text.setter
    def text(self, value):
        v = str(value)
        if v == self._text:
            return
        self._text  = v
        self.cursor = len(self._text)
        self._view_off = 0
        self.invalidate()

    def set_text(self, value):
        self.text = value

    # Alias so LLM-generated code using .value works.
    def __getattr__(self, name):
        if name == 'value':
            return self._text
        raise AttributeError(name)

    def __setattr__(self, name, value):
        if name == 'value':
            name = 'text'
        super().__setattr__(name, value)

    def _display_text(self):
        if self.password_char:
            return self.password_char * len(self._text)
        return self._text

    def _visible_chars(self):
        return max(1, (self.w - sc(8)) // _char_w())

    def _clamp_view(self):
        vc = self._visible_chars()
        if self.cursor - self._view_off >= vc:
            self._view_off = self.cursor - vc + 1
        if self.cursor < self._view_off:
            self._view_off = self.cursor
        # Ensure view offset is never negative (can happen when vc > cursor).
        if self._view_off < 0:
            self._view_off = 0
        # Never inside a character (the text is bytes on the device).
        while self._view_off > 0 and not _cp_start(self._text, self._view_off):
            self._view_off -= 1

    def draw(self):
        if not self.visible:
            return
        text_s = text_scale()
        bg = COL_DISABLED_BG if not self.enabled else (COL_HOVER if self.hovered and not self.focused else self.bg)
        border_c = COL_FOCUS if (self.focused and self.enabled) else COL_BORDER
        radius = min(self.h // 2, sc(6))
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, border_c)
        if self.w > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                                   max(1, radius - 1), bg)
        if self.focused and self.enabled:
            # Accent underline when focused
            _gui.fill_rect(self.x + radius, self.y + self.h - 2, self.w - radius * 2, 2, COL_FOCUS)

        ty = self.y + (self.h - 16 * text_s) // 2
        self._clamp_view()
        vc   = self._visible_chars()
        disp = self._display_text()
        end  = min(len(disp), self._view_off + vc)
        while end > self._view_off and not _cp_start(disp, end):
            end -= 1
        vis  = disp[self._view_off: end]
        fg   = COL_DISABLED if not self.enabled else self.fg

        if vis:
            _gui.draw_text(self.x + sc(4), ty, vis, fg, 0, text_s)
        elif self.placeholder and not self.focused:
            _gui.draw_text(self.x + sc(4), ty, _fit_text_width(self.placeholder, self.w - sc(8)),
                           COL_TEXT_SEC, 0, text_s)

        if self.focused and self.enabled and not self.read_only:
            # Measured, not counted: a character of two bytes is one cell.
            cx = self.x + sc(4) + _text_width(disp[self._view_off:self.cursor], text_s)
            if self.x + sc(4) <= cx <= self.x + self.w - sc(6):
                _gui.draw_vline(cx, self.y + sc(3), self.h - sc(6), COL_FOCUS)

        if self.read_only:
            _gui.draw_hline(self.x, self.y + self.h - 2, self.w, COL_DISABLED)

    def on_click(self, mx, my):
        if not self.enabled:
            return
        self.cursor = _index_at_x(self._display_text(), self._view_off,
                                  max(0, mx - self.x - sc(4)))
        self.cursor = min(self.cursor, len(self._text))

    def on_double_click(self, mx, my):
        """Select all text (positions cursor at end, view reset)."""
        self.cursor = len(self._text)
        self._view_off = 0
        self.invalidate()

    def on_key(self, code, pressed):
        if not pressed or not self.enabled:
            return
        app   = _current_app
        shift = _shift_now()
        caps  = app.caps_lock if app else False

        # Ctrl shortcuts (Ctrl+A/C/X/V)
        if _ctrl_now():
            global _clipboard
            if code == KEY_A:
                self.cursor = len(self._text)
                self._view_off = 0
                self.invalidate()
                return
            elif code == KEY_C:
                _clipboard = self._text
                return
            elif code == KEY_X and not self.read_only:
                _clipboard = self._text
                self._text = ''
                self.cursor = 0
                self._view_off = 0
                if self.on_change:
                    _safe_invoke_callback(self, self.on_change, 'input change callback', self)
                return
            elif code == KEY_V and not self.read_only:
                paste = _clipboard
                room  = self.max_len - len(self._text)
                if paste and room > 0:
                    chunk = paste[:room]
                    self._text = self._text[:self.cursor] + chunk + self._text[self.cursor:]
                    self.cursor = min(self.cursor + len(chunk), len(self._text))
                    if self.on_change:
                        _safe_invoke_callback(self, self.on_change, 'input change callback', self)
                return

        if self.read_only:
            if code in (KEY_HOME, KEY_END, KEY_LEFT, KEY_RIGHT):
                pass  # allow navigation in read-only
            else:
                return

        if code == KEY_BACKSPACE:
            if self.cursor > 0 and not self.read_only:
                # One whole character (one BYTE left half a character).
                at = _cp_prev(self._text, self.cursor)
                self._text  = self._text[:at] + self._text[self.cursor:]
                self.cursor = at
                if self.on_change:
                    _safe_invoke_callback(self, self.on_change, 'input change callback', self)
        elif code == KEY_DELETE:
            if self.cursor < len(self._text) and not self.read_only:
                self._text = self._text[:self.cursor] + self._text[_cp_next(self._text, self.cursor):]
                if self.on_change:
                    _safe_invoke_callback(self, self.on_change, 'input change callback', self)
        elif code == KEY_LEFT:
            if self.cursor > 0: self.cursor = _cp_prev(self._text, self.cursor)
        elif code == KEY_RIGHT:
            if self.cursor < len(self._text): self.cursor = _cp_next(self._text, self.cursor)
        elif code == KEY_HOME:
            self.cursor = 0
        elif code == KEY_END:
            self.cursor = len(self._text)
        elif code == KEY_ENTER:
            if self.on_enter:
                _safe_invoke_callback(self, self.on_enter, 'input enter callback', self)
        elif code == KEY_ESC:
            if self.on_escape:
                _safe_invoke_callback(self, self.on_escape, 'input escape callback', self)
        else:
            ch = key_to_char(code, shift, caps)
            if ch and len(self._text) < self.max_len and not self.read_only:
                self._text  = self._text[:self.cursor] + ch + self._text[self.cursor:]
                self.cursor += 1
                if self.on_change:
                    _safe_invoke_callback(self, self.on_change, 'input change callback', self)

# ── ProgressBar ───────────────────────────────────────────────────────────────

class ProgressBar(Widget):
    """Horizontal progress bar (0–100) with optional percentage label."""

    def __init__(self, x, y, w, h=20, value=0, fg=ACCENT, bg=COL_SEP,
                 show_text=False, indeterminate=False):
        super().__init__(x, y, w, h)
        self.value         = value
        self.fg            = fg
        self.bg            = bg
        self.show_text     = show_text
        self.indeterminate = indeterminate
        self._ind_pos      = 0   # for animation

    def step(self, delta=5):
        """Increase value by delta (useful in timer callbacks)."""
        self.value = min(100, self.value + delta)
        self.invalidate()

    def tick(self):
        """Advance the indeterminate animation by one step."""
        bar_w = max(sc(20), self.w // 5)
        self._ind_pos = (self._ind_pos + sc(4)) % max(1, self.w - sc(4) - bar_w)
        self.invalidate()

    def draw(self):
        if not self.visible:
            return
        if HAS_NATIVE_PROGRESS and not self.indeterminate:
            flags = (1 if self.enabled else 0) | (2 if self.show_text else 0)
            _native_gui.draw_progress(self.x, self.y, self.w, self.h, _ui_scale, flags,
                                      int(self.value), self.bg, self.fg)
            return
        bg = COL_DISABLED_BG if not self.enabled else self.bg
        radius = min(self.h // 2, sc(8))
        border = color_blend(COL_BORDER, bg, 184 if self.enabled else 148)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, border)
        if self.w > 2 and self.h > 2:
            track_bg = color_blend(bg, WINDOW_BG, 28 if self.enabled else 18)
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2, max(1, radius - 1), track_bg)
        fg = COL_DISABLED if not self.enabled else self.fg

        if self.indeterminate:
            bar_w = max(sc(20), self.w // 5)
            bx    = self.x + sc(2) + self._ind_pos % max(1, self.w - sc(4) - bar_w)
            _gui.fill_rounded_rect(bx, self.y + sc(2), bar_w, self.h - sc(4), max(1, radius - 2), fg)
        else:
            inner_w = self.w - sc(4)
            fill_w  = (inner_w * min(max(int(self.value), 0), 100)) // 100
            if fill_w > 0:
                _gui.fill_rounded_rect(self.x + sc(2), self.y + sc(2), fill_w, self.h - sc(4), max(1, radius - 2), fg)
            if self.show_text:
                label = '%d%%' % min(max(int(self.value), 0), 100)
                lw    = len(label) * _char_w()
                tx    = self.x + (self.w - lw) // 2
                ty    = self.y + (self.h - _char_h()) // 2
                if tx < self.x + 2 + fill_w:
                    _gui.draw_text(tx, ty, label, WHITE, 0, _ui_scale)
                else:
                    _gui.draw_text(tx, ty, label, COL_TEXT, 0, _ui_scale)

# ── Slider ────────────────────────────────────────────────────────────────────

class Slider(Widget):
    """Horizontal/vertical slider.  Drag or click track.  Keyboard arrows."""
    THUMB = 20  # overridden by _apply_touch_metrics (already scaled)

    def __init__(self, x, y, w, h=32, min_val=0.0, max_val=100.0, value=0.0,
                 vertical=False, callback=None, show_value=False, tooltip=''):
        if TOUCH_MODE:
            h = max(h, touch_px(TOUCH_MIN_TARGET))
        super().__init__(x, y, w, h)
        self.min_val   = float(min_val)
        self.max_val   = float(max_val)
        self.value     = float(value)
        self.vertical  = vertical
        self.callback  = callback
        self.show_value= show_value
        self.tooltip   = tooltip
        self.focusable = True
        # Optional opaque background for partial (damage-tracked) redraws. The
        # round thumb (tsz tall) overhangs the thin track, so a partial redraw
        # that only repaints track + new-position thumb leaves the OLD thumb's
        # top/bottom arcs as a ghost trail. A container that partial-redraws this
        # slider sets clear_bg to its (effectively flat) panel colour so draw()
        # erases the whole widget rect first — no hangover. None = rely on the
        # full-scene background clear (default; safe for non-animated sliders).
        self.clear_bg  = None

    def _value_label(self):
        return str(int(self.value))

    def _value_label_w(self):
        labels = [self._value_label(), str(int(self.min_val)), str(int(self.max_val))]
        max_chars = 1
        for label in labels:
            if len(label) > max_chars:
                max_chars = len(label)
        return max_chars * _char_w()

    def _horizontal_metrics(self):
        tsz = self.THUMB
        reserve = 0
        if self.show_value and not self.vertical:
            ideal_reserve = self._value_label_w() + sc(10)
            min_track = max(sc(28), tsz + sc(4))
            reserve = min(ideal_reserve, max(0, self.w - tsz - min_track))
        return max(1, self.w - tsz - reserve), reserve

    def preferred_width(self, min_track=None):
        if self.vertical:
            return max(self.w, self.THUMB)
        track = max(sc(28), int(min_track) if min_track is not None else max(sc(96), self.THUMB + sc(12)))
        reserve = (self._value_label_w() + sc(10)) if self.show_value else 0
        return self.THUMB + track + reserve

    def _frac(self):
        rng = self.max_val - self.min_val
        return 0.0 if rng == 0 else min(1.0, max(0.0, (self.value - self.min_val) / rng))

    def _thumb_pos(self):
        tsz = self.THUMB
        if self.vertical:
            return self.y + tsz // 2 + int((1.0 - self._frac()) * (self.h - tsz))
        track, _reserve = self._horizontal_metrics()
        return self.x + tsz // 2 + int(self._frac() * track)

    def _set_from_pos(self, pos):
        tsz = self.THUMB
        if self.vertical:
            track = self.h - tsz
            frac  = 1.0 - ((pos - self.y - tsz // 2) / track if track else 0)
        else:
            track, _reserve = self._horizontal_metrics()
            frac  = (pos - self.x - tsz // 2) / track if track else 0
        self.value = self.min_val + max(0.0, min(1.0, frac)) * (self.max_val - self.min_val)
        if self.callback:
            _safe_invoke_callback(self, self.callback, 'slider callback', self)

    def draw(self):
        if not self.visible:
            return
        # Erase the previous thumb before repainting (see clear_bg docs above):
        # the thumb overhangs the thin track, so without a full-rect clear a
        # partial redraw leaves the old thumb's arcs ghosting. Only when a
        # container has supplied an opaque background (clear_bg) — otherwise the
        # full-scene clear already handled it.
        if self.clear_bg is not None:
            _gui.fill_rect(self.x, self.y, self.w, self.h, self.clear_bg)
        track_col = COL_DISABLED_BG if not self.enabled else color_blend(COL_SEP, WINDOW_BG, 86)
        fill_col = COL_DISABLED if not self.enabled else color_blend(ACCENT, WINDOW_BG, 54)
        thumb_border = color_blend(COL_BORDER, ACCENT, 128 if (self.focused or self.hovered or self.pressed) else 172)
        thumb_fill = COL_DISABLED_BG if not self.enabled else (color_blend(ACCENT, WINDOW_BG, 84) if self.pressed else color_blend(ACCENT, WINDOW_BG, 104 if (self.focused or self.hovered) else 124))
        tsz = self.THUMB
        tp = self._thumb_pos()
        if self.vertical:
            cx = self.x + self.w // 2
            tw = sc(4)
            _gui.fill_rounded_rect(cx - tw // 2, self.y + tsz // 2,
                                   tw, self.h - tsz, tw // 2, track_col)
            tr = tsz // 2
            thumb_x = self.x + sc(2)
            thumb_w = self.w - sc(4)
            thumb_r = min(tr, thumb_w // 2)
            _gui.fill_rounded_rect(thumb_x, tp - tr, thumb_w, tsz, thumb_r, thumb_border)
            if thumb_w > 2 and tsz > 2:
                _gui.fill_rounded_rect(thumb_x + 1, tp - tr + 1, thumb_w - 2, tsz - 2, max(1, thumb_r - 1), thumb_fill)
        else:
            cy = self.y + self.h // 2
            th = sc(4)
            track_w, reserve = self._horizontal_metrics()
            track_x = self.x + tsz // 2
            _gui.fill_rounded_rect(track_x, cy - th // 2,
                                   track_w, th, th // 2, track_col)
            # Filled portion up to thumb
            if self.enabled:
                fill_w = tp - track_x
                if fill_w > 0:
                    _gui.fill_rounded_rect(track_x, cy - th // 2,
                                           fill_w, th, th // 2, fill_col)
            # Round thumb
            tr = tsz // 2
            thumb_y = self.y + (self.h - tsz) // 2
            _gui.fill_rounded_rect(tp - tr, thumb_y, tsz, tsz, tr, thumb_border)
            if tsz > 2:
                _gui.fill_rounded_rect(tp - tr + 1, thumb_y + 1, tsz - 2, tsz - 2, max(1, tr - 1), thumb_fill)
        if self.show_value:
            if self.vertical:
                label = self._value_label()
                _gui.draw_text(self.x + self.w + sc(4), self.y + (self.h - _char_h()) // 2,
                               label, COL_TEXT_SEC, 0, _ui_scale)
            else:
                _track_w, reserve = self._horizontal_metrics()
                if reserve > 0:
                    label = self._value_label()
                    label_w = len(label) * _char_w()
                    label_x = self.x + self.w - reserve + max(0, (reserve - label_w) // 2)
                    _gui.draw_text(label_x, self.y + (self.h - _char_h()) // 2,
                                   label, COL_TEXT_SEC, 0, _ui_scale)
        self._draw_focus_ring()

    def on_press(self, mx, my):
        self.pressed = True
        self._set_from_pos(my if self.vertical else mx)

    def on_release(self, mx, my):
        self.pressed = False

    def on_drag(self, mx, my, ox, oy):
        if self.enabled:
            self._set_from_pos(my if self.vertical else mx)

    def on_click(self, mx, my):
        pass  # handled by on_press

    def on_key(self, code, pressed):
        if not pressed or not self.enabled:
            return
        step = (self.max_val - self.min_val) / 20.0
        inc  = KEY_UP   if self.vertical else KEY_RIGHT
        dec  = KEY_DOWN if self.vertical else KEY_LEFT
        if code == inc:
            self.value = min(self.max_val, self.value + step)
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'slider callback', self)
        elif code == dec:
            self.value = max(self.min_val, self.value - step)
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'slider callback', self)
        elif code == KEY_HOME:
            self.value = self.min_val
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'slider callback', self)
        elif code == KEY_END:
            self.value = self.max_val
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'slider callback', self)

# ── SpinBox ────────────────────────────────────────────────────────────────────

class SpinBox(Widget):
    focus_visual_on_click = True  # editable field: keep focus feedback
    """Integer spin box with +/- buttons.  Keyboard arrows and Page Up/Down."""
    BTN_W = 28  # overridden by _apply_touch_metrics (already scaled)

    def __init__(self, x, y, w=96, h=40, min_val=0, max_val=100,
                 value=0, step=1, callback=None, tooltip=''):
        if TOUCH_MODE:
            h = max(h, touch_px(TOUCH_MIN_TARGET))
        super().__init__(x, y, w, h)
        self.min_val   = min_val
        self.max_val   = max_val
        self.value     = value
        self.step      = step
        self.callback  = callback
        self.tooltip   = tooltip
        self.focusable = True

    def _inc(self, delta):
        if not self.enabled:
            return
        self.value = max(self.min_val, min(self.max_val, self.value + delta))
        if self.callback:
            _safe_invoke_callback(self, self.callback, 'spinbox callback', self)
        self.invalidate()

    def draw(self):
        if not self.visible:
            return
        bw  = self.BTN_W
        fw  = self.w - bw
        bg  = COL_DISABLED_BG if not self.enabled else color_blend(COL_INPUT_BG, WINDOW_BG, 34)
        fg  = COL_DISABLED if not self.enabled else COL_TEXT
        radius = min(self.h // 2, sc(6))
        field_border = color_blend(COL_BORDER, ACCENT, 36 if self.focused else 18)
        _gui.fill_rounded_rect(self.x, self.y, fw, self.h, radius, field_border)
        if fw > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, fw - 2, self.h - 2,
                                   max(1, radius - 1), bg)
        _gui.draw_text(self.x + sc(4), self.y + (self.h - _char_h()) // 2,
                       _fit_text_width(str(self.value), fw - sc(8)), fg, 0, _ui_scale)
        bh = self.h // 2
        bx = self.x + fw
        # Modern flat +/- buttons
        btn_border = color_blend(COL_BORDER, ACCENT, 52 if self.enabled else 18)
        btn_bg = color_blend(ACCENT_LIGHT, WINDOW_BG, 32) if self.enabled else COL_DISABLED_BG
        br = min(sc(4), max(1, bw // 2), max(1, self.h // 2))
        # Draw as one rounded shell so right-side corners stay smooth and consistent.
        _gui.fill_rounded_rect(bx, self.y, bw, self.h, br, btn_border)
        if bw > 2 and self.h > 2:
            _gui.fill_rounded_rect(bx + 1, self.y + 1, bw - 2, self.h - 2, max(1, br - 1), btn_bg)
        _gui.draw_hline(bx + 1, self.y + bh - 1, max(1, bw - 2), color_blend(COL_BORDER, btn_bg, 98))
        _gui.draw_text(bx + (bw - _char_w()) // 2, self.y + (bh - _char_h()) // 2, '+', COL_TEXT, 0, _ui_scale)
        _gui.draw_text(bx + (bw - _char_w()) // 2, self.y + bh + (self.h - bh - _char_h()) // 2, '-', COL_TEXT, 0, _ui_scale)
        self._draw_focus_ring()

    def on_click(self, mx, my):
        bx = self.x + self.w - self.BTN_W
        if mx >= bx:
            self._inc(self.step if my < self.y + self.h // 2 else -self.step)

    def on_key(self, code, pressed):
        if not pressed: return
        if code == KEY_UP:            self._inc(self.step)
        elif code == KEY_DOWN:        self._inc(-self.step)
        elif code == KEY_PGUP:        self._inc(self.step * 10)
        elif code == KEY_PGDN:        self._inc(-self.step * 10)
        elif code == KEY_HOME:        self._inc(self.min_val - self.value)
        elif code == KEY_END:         self._inc(self.max_val - self.value)

# ── ScrollBar ─────────────────────────────────────────────────────────────────

class ScrollBar(Widget):
    """Standalone vertical or horizontal scroll bar."""
    BTN = 24

    def __init__(self, x, y, w, h, total=100, visible_count=10,
                 vertical=True, callback=None):
        super().__init__(x, y, w, h)
        self.total         = max(1, total)
        self.visible_count = max(1, visible_count)
        self.pos           = 0
        self.vertical      = vertical
        self.callback      = callback
        self.hit_slop      = max(sc(4), touch_px(6) if TOUCH_MODE else sc(4))
        self._drag_offset  = 0
        self._press_in_thumb = False

    def _track_len(self):
        return self.h if self.vertical else self.w

    def _compute_thumb(self):
        """Return (thumb_start, thumb_length) relative to widget origin."""
        track  = self.h if self.vertical else self.w
        length = max(max(sc(18), touch_px(32) if TOUCH_MODE else sc(18)), int(track * min(1.0, self.visible_count / self.total)))
        if length > track:
            length = track
        room   = track - length
        m      = max(1, self.total - self.visible_count)
        start  = int(room * (self.pos / m))
        return start, length

    def _thumb_len(self):
        return self._compute_thumb()[1]

    def _thumb_start(self):
        return self._compute_thumb()[0]

    def _scroll_to_frac(self, frac):
        m = self.total - self.visible_count
        if m > 0:
            self.pos = max(0, min(m, int(frac * m)))
        if self.callback:
            _safe_invoke_callback(self, self.callback, 'scrollbar callback', self)

    def _axis_value(self, mx, my):
        return my - self.y if self.vertical else mx - self.x

    def _thumb_hit(self, mx, my):
        axis = self._axis_value(mx, my)
        ts, tl = self._compute_thumb()
        return ts <= axis < ts + tl

    def _scroll_from_axis(self, axis, preserve_offset):
        track = self._track_len()
        ts, tl = self._compute_thumb()
        room = max(0, track - tl)
        if preserve_offset:
            thumb_start = axis - self._drag_offset
        else:
            thumb_start = axis - tl // 2
        if room <= 0:
            frac = 0.0
        else:
            if thumb_start < 0:
                thumb_start = 0
            elif thumb_start > room:
                thumb_start = room
            frac = thumb_start / float(room)
        self._scroll_to_frac(frac)

    def draw(self):
        if not self.visible:
            return
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h,
                               min(self.w, self.h) // 2, COL_SCROLLBAR_TRACK)
        ts, tl = self._compute_thumb()
        col = ACCENT if (self.hovered or self.pressed) else COL_SCROLLBAR_THUMB
        if self.vertical:
            pad = max(sc(3), self.w // 4)
            tw  = self.w - pad * 2
            tr  = min(tw // 2, tl // 2, sc(6))
            _gui.fill_rounded_rect(self.x + pad, self.y + ts, tw, tl, tr, col)
        else:
            pad = max(sc(3), self.h // 4)
            th  = self.h - pad * 2
            tr  = min(th // 2, tl // 2, sc(6))
            _gui.fill_rounded_rect(self.x + ts, self.y + pad, tl, th, tr, col)

    def on_press(self, mx, my):
        self.pressed = True
        axis = self._axis_value(mx, my)
        ts, tl = self._compute_thumb()
        self._press_in_thumb = ts <= axis < ts + tl
        self._drag_offset = axis - ts if self._press_in_thumb else tl // 2

    def on_click(self, mx, my):
        self._scroll_from_axis(self._axis_value(mx, my), self._press_in_thumb)

    def on_drag(self, mx, my, ox, oy):
        self._scroll_from_axis(self._axis_value(mx, my), True)

    def on_release(self, mx, my):
        self.pressed = False
        self._press_in_thumb = False

# ── ListBox ───────────────────────────────────────────────────────────────────

class ListBox(Widget):
    """Scrollable single-selection list with hover row highlight."""
    ROW_H = 30

    def __init__(self, x, y, w, h, items=None, callback=None,
                 on_double_click=None, tooltip=''):
        super().__init__(x, y, w, h)
        # draw() fills the whole rect (border + WINDOW_BG interior) opaquely,
        # so row hovers partial-redraw — critical for the DropDown popup,
        # which is an overlay: full redraws made open dropdowns crawl.
        self.bg = WINDOW_BG
        self.items             = list(items) if items else []
        self.selected          = -1
        self.hover_row         = -1
        self.scroll            = 0
        self.callback          = callback
        self.on_double_click_cb = on_double_click
        self.tooltip           = tooltip
        self.focusable         = True
        self._scrollbar        = None
        self._scroll_f         = 0.0
        self._touch_dragging   = False
        self._touch_last_y     = 0
        self._touch_last_t     = 0
        self._touch_velocity   = 0.0  # rows/sec
        self._inertia_timer    = None
        self._inertia_last_t   = 0
        self._rebuild_scrollbar()

    def _visible_rows(self):
        return max(1, self.h // self.ROW_H)

    def _rebuild_scrollbar(self):
        vr = self._visible_rows()
        sbw = ScrollBar.BTN
        if len(self.items) > vr:
            self._scrollbar = ScrollBar(
                self.x + self.w - sbw, self.y, sbw, self.h,
                total=len(self.items), visible_count=vr,
                vertical=True, callback=self._on_scroll)
        else:
            self._scrollbar = None

    def move(self, x, y):
        super().move(x, y)
        self._rebuild_scrollbar()
        if self._scrollbar:
            self._scrollbar.pos = self.scroll

    def resize(self, w, h):
        super().resize(w, h)
        if self.scroll > self._max_scroll():
            self.scroll = self._max_scroll()
            self._scroll_f = float(self.scroll)
        self._rebuild_scrollbar()
        if self._scrollbar:
            self._scrollbar.pos = self.scroll

    def _on_scroll(self, sb):
        self.scroll = sb.pos
        self._scroll_f = float(self.scroll)
        self.invalidate()

    def _max_scroll(self):
        return max(0, len(self.items) - self._visible_rows())

    def _set_scroll(self, value_f):
        m = self._max_scroll()
        if value_f < 0:
            value_f = 0.0
        elif value_f > m:
            value_f = float(m)
        self._scroll_f = value_f
        s = int(value_f + 0.0001)
        if s != self.scroll:
            self.scroll = s
            if self._scrollbar:
                self._scrollbar.pos = s
            self.invalidate()

    def _stop_inertia(self):
        if self._inertia_timer is not None:
            # Only mark the timer inactive — do not call remove_timer() here.
            # The App event loop's deferred removal handles cleanup, which avoids
            # mutating _timers while the loop is iterating over it.
            self._inertia_timer.stop()
            self._inertia_timer = None

    def dispose(self):
        """Called by App._dispose_widget_tree when this widget is removed."""
        self._stop_inertia()

    def _inertia_step(self, timer):
        # Returned None on every path → the timer harness read that as
        # "redraw" and forced a FULL scene redraw per inertia frame (flick-
        # scrolling any list ran the ~0.5 s interpreter repaint 30x/s).
        # _set_scroll already queues a targeted partial whenever the scroll
        # ROW actually changes; return False so the loop never escalates to a
        # full (and no-change sub-row frames cost nothing).
        now = ticks_ms()
        dt = ticks_diff(now, self._inertia_last_t)
        if dt <= 0:
            return False
        self._inertia_last_t = now

        self._set_scroll(self._scroll_f + self._touch_velocity * (dt / 1000.0))
        self._touch_velocity *= TOUCH_INERTIA_DECAY

        at_edge = (self.scroll <= 0 and self._touch_velocity < 0) or (self.scroll >= self._max_scroll() and self._touch_velocity > 0)
        if abs(self._touch_velocity) < 0.05 or at_edge:
            self._stop_inertia()
        return False

    def set_items(self, items):
        new = list(items)
        # No-op guard: refresh handlers re-set the same list every interaction.
        # Identical contents → preserve selection/scroll and skip the rebuild
        # + redraw entirely (an unchanged list has nothing to repaint).
        if new == self.items:
            return
        self.items    = new
        self.selected = -1
        self.scroll   = 0
        self._scroll_f = 0.0
        self.hover_row = -1
        self._rebuild_scrollbar()
        self.invalidate()

    def draw(self):
        if not self.visible:
            return
        radius = min(sc(6), self.h // 4)
        border = color_blend(COL_BORDER, WINDOW_BG, 118)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, border)
        if self.w > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                                   max(1, radius - 1), WINDOW_BG)
            _gui.fill_rect(self.x + sc(6), self.y + sc(5), max(1, self.w - sc(12)), sc(1), color_blend(WHITE, WINDOW_BG, 96))
        vr     = self._visible_rows()
        list_w = self.w - (ScrollBar.BTN if self._scrollbar else 0) - 2
        text_w = max(1, list_w - sc(12))
        rh     = self.ROW_H
        # Loop-invariant: color_blend returns a boxed (heap) int on
        # MicroPython — computing it per row allocated once per zebra row
        # per draw. Hoisted above the row loop.
        zebra_bg = color_blend(WINDOW_BG, COL_BORDER, 32)  # Subtle zebra stripe
        for i in range(vr):
            idx = self.scroll + i
            if idx >= len(self.items):
                break
            ry = self.y + i * rh
            if idx == self.selected:
                row_bg = COL_SELECT
            elif idx == self.hover_row and self.enabled:
                row_bg = COL_HOVER
            elif idx % 2 == 1:
                row_bg = zebra_bg
            else:
                row_bg = None
            if row_bg:
                _gui.fill_rect(self.x + 1, ry, list_w, rh, row_bg)
            fg = COL_DISABLED if not self.enabled else COL_TEXT
            _gui.draw_text(self.x + sc(6), ry + (rh - _char_h()) // 2,
                           _fit_text_width(self.items[idx], text_w), fg, 0, _ui_scale)
        if self._scrollbar:
            self._scrollbar.draw()
        self._draw_focus_ring()

    def _row_at(self, my):
        row = (my - self.y) // self.ROW_H
        idx = self.scroll + row
        return idx if 0 <= idx < len(self.items) else -1

    def on_hover_enter(self, mx, my):
        self.hovered   = True
        self.hover_row = self._row_at(my)
        self.invalidate()

    def on_hover_leave(self):
        self.hovered   = False
        self.hover_row = -1
        self.invalidate()

    # A press that is still down (the app calls on_press, then on_click,
    # later on_release): 0 = none, 1 = on a row, 2 = on the scroll bar.
    _grab = 0
    _grab_y = 0
    _grab_moved = False

    def _choose(self, idx):
        if idx >= 0:
            self.selected = idx
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)

    def on_click(self, mx, my):
        # Under a press of the app the row is chosen when the finger LIFTS
        # without having moved (on_release): a touch that starts a scroll
        # chose the row under it before, and a dropdown's list closed at
        # once.  A direct call (no press) still chooses here.
        if self._grab:
            return
        if self._scrollbar and _safe_hit_test(self._scrollbar, mx, my):
            _safe_widget_event(self._scrollbar, 'scrollbar click', 'on_click', mx, my)
            return
        if not self.enabled:
            return
        self._choose(self._row_at(my))

    def on_press(self, mx, my):
        self._stop_inertia()
        self._touch_last_y = my
        self._touch_last_t = ticks_ms()
        self._touch_velocity = 0.0
        self._grab_y = my
        self._grab_moved = False
        if self._scrollbar and _safe_hit_test(self._scrollbar, mx, my):
            # The bar owns this press to its end, wherever the pointer goes
            # (it lost the drag a few pixels beside the bar, and the list
            # then scrolled the other way).
            self._grab = 2
            self._touch_dragging = False
            _safe_widget_event(self._scrollbar, 'scrollbar press', 'on_press', mx, my)
            _safe_widget_event(self._scrollbar, 'scrollbar click', 'on_click', mx, my)
        else:
            self._grab = 1
            self._touch_dragging = True

    def on_drag(self, mx, my, ox, oy):
        if not self.enabled:
            return
        if self._grab == 2:
            if self._scrollbar:
                _safe_widget_event(self._scrollbar, 'scrollbar drag', 'on_drag', mx, my, ox, oy)
            return
        if not self._touch_dragging:
            return
        if abs(my - self._grab_y) > sc(6):
            self._grab_moved = True

        now = ticks_ms()
        dy = my - self._touch_last_y
        dt = ticks_diff(now, self._touch_last_t)
        if dy != 0:
            self._set_scroll(self._scroll_f - (dy / float(self.ROW_H)))
        if dt > 0:
            inst_v = -(dy / float(self.ROW_H)) / (dt / 1000.0)
            blend = TOUCH_SCROLL_VELOCITY_BLEND
            self._touch_velocity = (self._touch_velocity * (1.0 - blend)) + (inst_v * blend)

        self._touch_last_y = my
        self._touch_last_t = now

    def on_release(self, mx, my):
        grab = self._grab
        self._grab = 0
        self._touch_dragging = False
        if grab == 2:
            if self._scrollbar:
                _safe_widget_event(self._scrollbar, 'scrollbar release', 'on_release', mx, my)
            return
        if grab == 1 and not self._grab_moved and self.enabled:
            idx = self._row_at(my)
            if idx >= 0 and idx == self._row_at(self._grab_y) and self.hit_test(mx, my):
                self._choose(idx)
                self.invalidate()
            return
        if abs(self._touch_velocity) > TOUCH_FLICK_MIN_ROWS_PER_SEC and self._max_scroll() > 0 and _current_app:
            self._inertia_last_t = ticks_ms()
            self._inertia_timer = Timer(TOUCH_INERTIA_TIMER_MS, lambda t: self._inertia_step(t), repeat=True)
            _current_app.add_timer(self._inertia_timer)

    def on_long_press(self, mx, my):
        if self._grab == 2 or self._grab_moved:
            return
        idx = self._row_at(my)
        if idx >= 0:
            self._grab = 0          # the release chooses nothing more
            self.selected = idx
            if self.on_double_click_cb:
                _safe_invoke_callback(self, self.on_double_click_cb, 'list activate callback', self)

    def on_double_click(self, mx, my):
        if self._scrollbar and self._scrollbar.hit_test(mx, my):
            return
        idx = self._row_at(my)
        if self._grab == 1:
            self._grab = 0          # the release chooses nothing more
        if idx >= 0:
            self.selected = idx
            if self.on_double_click_cb:
                _safe_invoke_callback(self, self.on_double_click_cb, 'list activate callback', self)

    def on_key(self, code, pressed):
        if not pressed or not self.items or not self.enabled:
            return
        vr = self._visible_rows()
        if code == KEY_UP:
            self.selected = max(0, max(0, self.selected) - 1)
            if self.selected < self.scroll:
                self.scroll = self.selected
                if self._scrollbar: self._scrollbar.pos = self.scroll
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)
        elif code == KEY_DOWN:
            self.selected = min(len(self.items) - 1, max(-1, self.selected) + 1)
            if self.selected >= self.scroll + vr:
                self.scroll = self.selected - vr + 1
                if self._scrollbar: self._scrollbar.pos = self.scroll
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)
        elif code == KEY_HOME:
            self.selected = 0; self.scroll = 0
            if self._scrollbar: self._scrollbar.pos = 0
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)
        elif code == KEY_END:
            self.selected = len(self.items) - 1
            self.scroll   = max(0, self.selected - vr + 1)
            if self._scrollbar: self._scrollbar.pos = self.scroll
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)
        elif code == KEY_PGUP:
            self.selected = max(0, self.selected - vr)
            self.scroll   = max(0, self.scroll - vr)
            if self._scrollbar: self._scrollbar.pos = self.scroll
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)
        elif code == KEY_PGDN:
            self.selected = min(len(self.items) - 1, self.selected + vr)
            self.scroll   = min(max(0, len(self.items) - vr), self.scroll + vr)
            if self._scrollbar: self._scrollbar.pos = self.scroll
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'list selection callback', self)
        elif code == KEY_ENTER:
            if self.on_double_click_cb and self.selected >= 0:
                _safe_invoke_callback(self, self.on_double_click_cb, 'list activate callback', self)
        self._scroll_f = float(self.scroll)

# ── Dropdown ──────────────────────────────────────────────────────────────────

class Dropdown(Widget):
    """Combo-box: closed view + arrow; clicking opens an overlay ListBox popup."""
    ARROW_W = 28
    POP_ROWS = 5

    def __init__(self, x, y, w, h=40, items=None, callback=None, tooltip=''):
        if TOUCH_MODE:
            h = max(h, touch_px(TOUCH_MIN_TARGET))
        super().__init__(x, y, w, h)
        self.items     = list(items) if items else []
        self.selected  = 0 if self.items else -1
        self.callback  = callback
        self.tooltip   = tooltip
        self.focusable = True
        self.hit_slop  = max(sc(4), touch_px(6) if TOUCH_MODE else sc(4))
        self._open     = False
        pop_h = min(self.POP_ROWS, max(1, len(self.items))) * ListBox.ROW_H + sc(4)
        self._popup = ListBox(x, y + h, w, pop_h,
                              items=self.items, callback=self._pop_select)
        self._popup._overlay_owner = self
        # Light overlay: no modal dim, no full-scene redraw on open/close —
        # push/pop draw and erase it incrementally and animations keep
        # running everywhere the popup doesn't cover.
        self._popup.modal = False
        self._popup.dismiss_outside = True

    def _pop_select(self, lb):
        self.selected = lb.selected
        self._close_popup()
        if self.callback:
            _safe_invoke_callback(self, self.callback, 'dropdown callback', self)

    def _sync_popup(self):
        pop_h = min(self.POP_ROWS, max(1, len(self.items))) * ListBox.ROW_H + sc(4)
        pop_x = self.x
        pop_y = self.y + self.h
        sw, sh = screen_size()
        if sw > 0:
            pop_x = max(0, min(pop_x, max(0, sw - self.w)))
        if sh > 0:
            if pop_y + pop_h > sh:
                pop_y = self.y - pop_h
            pop_y = max(0, min(pop_y, max(0, sh - pop_h)))
        self._popup.move(pop_x, pop_y)
        self._popup.resize(self.w, pop_h)

    def move(self, x, y):
        super().move(x, y)
        self._sync_popup()

    def resize(self, w, h):
        super().resize(w, h)
        self._sync_popup()

    def _open_popup(self):
        self._open = True
        self._popup.set_items(self.items)
        self._sync_popup()
        if self.selected >= 0:
            self._popup.selected = self.selected
        if _current_app:
            _current_app.push_overlay(self._popup)
        # The closed control's border/arrow reflect _open — repaint it.
        # (With the light-overlay path there is no full redraw to do it.)
        self.invalidate()

    def _close_popup(self):
        self._open = False
        if _current_app:
            _current_app.pop_overlay(self._popup)
        # Repaint the closed control: border returns to normal AND the
        # displayed selection text may have changed (_pop_select) — the old
        # code relied on pop_overlay's full-scene redraw for both.
        self.invalidate()

    def _overlay_removed(self, overlay):
        if overlay is self._popup and self._open:
            self._open = False
            self.invalidate()

    def draw(self):
        if not self.visible:
            return
        bg = COL_DISABLED_BG if not self.enabled else color_blend(COL_INPUT_BG, WINDOW_BG, 20 if self.hovered else 10)
        border_c = color_blend(COL_BORDER, bg, 120 if not self._open else 104)
        if self.focused:
            border_c = color_blend(border_c, COL_FOCUS, 118)
        elif self._open:
            border_c = color_blend(border_c, ACCENT, 48)
        radius = min(self.h // 2, sc(6))
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, border_c)
        if self.w > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                                   max(1, radius - 1), bg)
            _gui.fill_rect(self.x + sc(6), self.y + sc(4), max(1, self.w - sc(12)), sc(1), color_blend(WHITE, bg, 104))
        if self.focused:
            _gui.fill_rect(self.x + radius, self.y + self.h - 2, self.w - radius * 2, 2, color_blend(COL_FOCUS, bg, 48))
        lbl = self.items[self.selected] if 0 <= self.selected < len(self.items) else ''
        fg  = COL_DISABLED if not self.enabled else COL_TEXT
        _gui.draw_text(self.x + sc(8), self.y + (self.h - _char_h()) // 2,
                       _fit_text_width(lbl, self.w - self.ARROW_W - sc(14)), fg, 0, _ui_scale)
        # Geometric chevron (▾) drawn as pixel rows
        aw  = self.ARROW_W
        acx = self.x + self.w - aw // 2
        acy = self.y + self.h // 2
        chev_col = COL_TEXT_SEC if self.enabled else COL_DISABLED
        _gui.draw_vline(self.x + self.w - aw, self.y + sc(6), max(1, self.h - sc(12)), color_blend(COL_BORDER, bg, 126))
        if self._open:
            # Pointing up
            for i in range(sc(4)):
                hw = sc(4) - i
                _gui.fill_rect(acx - hw, acy - sc(2) + i, hw * 2, sc(1), chev_col)
        else:
            # Pointing down
            for i in range(sc(4)):
                hw = i + 1
                _gui.fill_rect(acx - hw, acy - sc(2) + i, hw * 2, sc(1), chev_col)
        self._draw_focus_ring()

    def on_click(self, mx, my):
        if not self.enabled:
            return
        if self._open:
            self._close_popup()
        else:
            self._open_popup()

    def on_key(self, code, pressed):
        if not pressed or not self.enabled or not self.items:
            return
        if code in (KEY_ENTER, KEY_SPACE):
            if self._open: self._close_popup()
            else:          self._open_popup()
        elif code == KEY_UP and not self._open:
            self.selected = max(0, self.selected - 1)
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'dropdown callback', self)
            self.invalidate()
        elif code == KEY_DOWN and not self._open:
            self.selected = min(len(self.items) - 1, self.selected + 1)
            if self.callback:
                _safe_invoke_callback(self, self.callback, 'dropdown callback', self)
            self.invalidate()
        elif code == KEY_ESC and self._open:
            self._close_popup()

# ── Table ───────────────────────────────────────────────────────────────────

class Table(Widget):
    """Simple data grid with header, selection, and optional scrollbar."""

    HEADER_H = 28
    ROW_H = 26

    def __init__(self, x, y, w, h, columns=None, rows=None, callback=None,
                 on_double_click=None, tooltip=''):
        super().__init__(x, y, w, h)
        self.columns = []
        self.rows = []
        self.selected = -1
        self.hover_row = -1
        self.scroll = 0
        self.callback = callback
        self.on_double_click_cb = on_double_click
        self.tooltip = tooltip
        self.focusable = True
        # draw() fills the whole rect (border + WINDOW_BG interior) opaquely,
        # so row-hover changes can partial-redraw instead of full-scene.
        self.bg = WINDOW_BG
        self._scrollbar = None
        self.set_columns(columns if columns else [])
        self.set_rows(rows if rows else [])

    def _normalize_columns(self, columns):
        cols = []
        for col in columns:
            label = ''
            weight = 1
            align = Label.ALIGN_LEFT
            if isinstance(col, (tuple, list)):
                if len(col) > 0:
                    label = col[0]
                if len(col) > 1:
                    try:
                        weight = int(col[1])
                    except Exception:
                        weight = 1
                if len(col) > 2:
                    align = col[2]
            else:
                label = col
            if weight < 1:
                weight = 1
            cols.append((str(label), weight, align))
        return cols

    def set_columns(self, columns):
        cols = self._normalize_columns(columns)
        if cols == self.columns:
            return
        self.columns = cols
        self._rebuild_scrollbar()
        self.invalidate()

    def set_rows(self, rows, preserve_selection=False):
        # No-op guard: refresh_table_rows re-sets the same rows on any
        # interaction that doesn't change the filter. Build the normalized
        # tuple list first and bail if it matches what's already displayed
        # (selection/scroll unchanged → nothing to repaint).
        _new_rows = []
        for row in rows:
            if isinstance(row, (tuple, list)):
                _new_rows.append(tuple(row))
            else:
                _new_rows.append((row,))
        if _new_rows == self.rows:
            return
        selected = self.selected if preserve_selection else -1
        self.rows = _new_rows
        if not self.rows:
            self.selected = -1
            self.scroll = 0
        else:
            if 0 <= selected < len(self.rows):
                self.selected = selected
            else:
                self.selected = -1
            if self.scroll > self._max_scroll():
                self.scroll = self._max_scroll()
        self.hover_row = -1
        self._rebuild_scrollbar()
        self.invalidate()

    def selected_row(self):
        if 0 <= self.selected < len(self.rows):
            return self.rows[self.selected]
        return None

    def select(self, index, notify=True):
        if 0 <= index < len(self.rows):
            # Idempotent guard: re-selecting the already-selected row must not
            # re-fire the callback (that re-triggers the whole refresh cascade
            # — a dominant source of handler lag) nor queue a redundant redraw.
            if index == self.selected:
                return
            self.selected = index
            if self.selected < self.scroll:
                self.scroll = self.selected
            vr = self._visible_rows()
            if self.selected >= self.scroll + vr:
                self.scroll = self.selected - vr + 1
            if self._scrollbar:
                self._scrollbar.pos = self.scroll
            if notify and self.callback:
                _safe_invoke_callback(self, self.callback, 'table selection callback', self)
            self.invalidate()

    def _visible_rows(self):
        return max(1, (self.h - self.HEADER_H) // self.ROW_H)

    def _max_scroll(self):
        return max(0, len(self.rows) - self._visible_rows())

    def _rebuild_scrollbar(self):
        vr = self._visible_rows()
        sbw = ScrollBar.BTN
        body_h = max(0, self.h - self.HEADER_H)
        if len(self.rows) > vr and body_h > 0:
            self._scrollbar = ScrollBar(
                self.x + self.w - sbw,
                self.y + self.HEADER_H,
                sbw,
                body_h,
                total=len(self.rows),
                visible_count=vr,
                vertical=True,
                callback=self._on_scroll,
            )
            self._scrollbar.pos = self.scroll
        else:
            self._scrollbar = None

    def _on_scroll(self, sb):
        self.scroll = sb.pos
        self.invalidate()

    def move(self, x, y):
        super().move(x, y)
        self._rebuild_scrollbar()

    def resize(self, w, h):
        super().resize(w, h)
        self._rebuild_scrollbar()

    def _column_rects(self):
        sbw = ScrollBar.BTN if self._scrollbar else 0
        inner_w = max(1, self.w - sbw - 2)
        total_weight = 1
        if self.columns:
            total_weight = 0
            for col in self.columns:
                total_weight += col[1]
        rects = []
        cx = self.x + 1
        for i, (label, weight, align) in enumerate(self.columns):
            if i == len(self.columns) - 1:
                cw = self.x + inner_w + 1 - cx
            else:
                cw = max(sc(56), (inner_w * weight) // total_weight)
            rects.append((cx, cw, label, align))
            cx += cw
        return rects

    def _fit_text(self, text, width):
        value = str(text)
        max_chars = max(1, (width - sc(10)) // max(1, _char_w()))
        if len(value) <= max_chars:
            return value
        if max_chars <= 3:
            return value[:max_chars]
        return value[:max_chars - 3] + '...'

    def _draw_cell(self, x, y, w, h, text, fg, align):
        label = self._fit_text(text, w)
        tw = len(label) * _char_w()
        if align == Label.ALIGN_RIGHT or align == 'right':
            tx = x + w - tw - sc(6)
        elif align == Label.ALIGN_CENTER or align == 'center':
            tx = x + (w - tw) // 2
        else:
            tx = x + sc(6)
        ty = y + (h - _char_h()) // 2
        _gui.draw_text(tx, ty, label, fg, 0, _ui_scale)

    def _row_at(self, my):
        if my < self.y + self.HEADER_H:
            return -1
        row = (my - self.y - self.HEADER_H) // self.ROW_H
        idx = self.scroll + row
        return idx if 0 <= idx < len(self.rows) else -1

    def draw(self):
        if not self.visible:
            return
        radius = min(sc(6), max(1, self.h // 6))
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, radius, COL_BORDER)
        if self.w > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                                   max(1, radius - 1), WINDOW_BG)

        rects = self._column_rects()
        sbw = ScrollBar.BTN if self._scrollbar else 0
        list_w = self.w - sbw
        header_bg = color_blend(WINDOW_BG, ACCENT, 28)
        _gui.fill_rect(self.x + 1, self.y + 1, max(1, list_w - 2), self.HEADER_H, header_bg)
        # Subtle accent underline separating header from body
        _gui.fill_rect(self.x + 1, self.y + self.HEADER_H - sc(2),
                       max(1, list_w - 2), sc(2), color_blend(ACCENT, WINDOW_BG, 160))
        _gui.draw_hline(self.x + 1, self.y + self.HEADER_H, max(1, list_w - 2), COL_BORDER)

        for i in range(len(rects)):
            cx, cw, label, align = rects[i]
            self._draw_cell(cx, self.y + 1, cw, self.HEADER_H, label, COL_TEXT, align)
            if i < len(rects) - 1:
                _gui.draw_vline(cx + cw - 1, self.y + 1, self.h - 2, COL_BORDER)

        visible = self._visible_rows()
        body_x = self.x + 1
        body_y = self.y + self.HEADER_H
        body_w = max(1, list_w - 2)
        # Loop-invariant blends hoisted: color_blend allocates a boxed int
        # per call on MicroPython, so per-row computation churned the GC
        # heap on every table draw.
        sel_bg = color_blend(COL_SELECT, ACCENT_LIGHT, 54)
        zebra_bg = color_blend(WINDOW_BG, COL_SEP, 26)
        for i in range(visible):
            idx = self.scroll + i
            if idx >= len(self.rows):
                break
            ry = body_y + i * self.ROW_H
            if idx == self.selected:
                row_bg = sel_bg
            elif idx == self.hover_row and self.enabled:
                row_bg = COL_HOVER
            elif idx % 2 == 1:
                row_bg = zebra_bg
            else:
                row_bg = WINDOW_BG
            _gui.fill_rect(body_x, ry, body_w, self.ROW_H, row_bg)
            if idx == self.selected:
                _gui.fill_rect(body_x, ry, sc(4), self.ROW_H, ACCENT)
            row = self.rows[idx]
            for col_i in range(len(rects)):
                cx, cw, _label, align = rects[col_i]
                value = row[col_i] if col_i < len(row) else ''
                fg = COL_TEXT if idx != self.selected else COL_TEXT
                self._draw_cell(cx, ry, cw, self.ROW_H, value, fg, align)
            _gui.draw_hline(body_x, ry + self.ROW_H - 1, body_w, COL_SEP)

        if self._scrollbar:
            self._scrollbar.draw()
        self._draw_focus_ring()

    def on_hover_enter(self, mx, my):
        self.hovered = True
        self.hover_row = self._row_at(my)
        self.invalidate()

    def on_hover_leave(self):
        self.hovered = False
        self.hover_row = -1
        self.invalidate()

    def on_click(self, mx, my):
        if self._scrollbar and _safe_hit_test(self._scrollbar, mx, my):
            _safe_widget_event(self._scrollbar, 'scrollbar click', 'on_click', mx, my)
            return
        if not self.enabled:
            return
        idx = self._row_at(my)
        if idx >= 0:
            self.select(idx)

    _bar_grab = False

    def on_press(self, mx, my):
        self.pressed = True
        self._bar_grab = bool(self._scrollbar and _safe_hit_test(self._scrollbar, mx, my))
        if self._bar_grab:
            # The bar owns this press to its end (see ListBox.on_press).
            _safe_widget_event(self._scrollbar, 'scrollbar press', 'on_press', mx, my)
            _safe_widget_event(self._scrollbar, 'scrollbar click', 'on_click', mx, my)

    def on_release(self, mx, my):
        self.pressed = False
        if self._bar_grab:
            self._bar_grab = False
            if self._scrollbar:
                _safe_widget_event(self._scrollbar, 'scrollbar release', 'on_release', mx, my)

    def on_drag(self, mx, my, ox, oy):
        if self._bar_grab and self._scrollbar:
            _safe_widget_event(self._scrollbar, 'scrollbar drag', 'on_drag', mx, my, ox, oy)

    def on_double_click(self, mx, my):
        idx = self._row_at(my)
        if idx >= 0:
            self.select(idx, notify=False)
            if self.on_double_click_cb:
                _safe_invoke_callback(self, self.on_double_click_cb, 'table activate callback', self)

    def on_key(self, code, pressed):
        if not pressed or not self.rows or not self.enabled:
            return
        vr = self._visible_rows()
        if self.selected < 0:
            self.selected = 0
        if code == KEY_UP:
            self.select(max(0, self.selected - 1))
        elif code == KEY_DOWN:
            self.select(min(len(self.rows) - 1, self.selected + 1))
        elif code == KEY_HOME:
            self.select(0)
        elif code == KEY_END:
            self.select(len(self.rows) - 1)
        elif code == KEY_PGUP:
            self.select(max(0, self.selected - vr))
        elif code == KEY_PGDN:
            self.select(min(len(self.rows) - 1, self.selected + vr))
        elif code == KEY_ENTER and self.on_double_click_cb:
            _safe_invoke_callback(self, self.on_double_click_cb, 'table activate callback', self)

# ── Canvas ────────────────────────────────────────────────────────────────────

class Canvas(Widget):
    """Custom-drawn widget.  Assign on_paint(canvas) to render freely."""

    def __init__(self, x, y, w, h, bg=WHITE, on_paint=None,
                 on_click_cb=None, on_right_click_cb=None, tooltip=''):
        super().__init__(x, y, w, h)
        self.bg               = bg
        self.on_paint         = on_paint
        self.on_click_cb      = on_click_cb
        self.on_right_click_cb= on_right_click_cb
        self.tooltip          = tooltip

    def draw(self):
        if not self.visible:
            return
        _gui.fill_rect(self.x, self.y, self.w, self.h, self.bg)
        if self.on_paint:
            _safe_invoke_callback(self, self.on_paint, 'canvas paint callback', self)

    def on_click(self, mx, my):
        if self.on_click_cb:
            _safe_invoke_callback(self, self.on_click_cb, 'canvas click callback', self, mx, my)

    def on_right_click(self, mx, my):
        if self.on_right_click_cb:
            _safe_invoke_callback(self, self.on_right_click_cb, 'canvas right click callback', self, mx, my)

# ── Image ─────────────────────────────────────────────────────────────────────

class Image(Widget):
    """Display an RGB888 byte buffer on screen."""
    def __init__(self, x, y, w, h, data=None):
        super().__init__(x, y, w, h)
        self.data = data

    def draw(self):
        if self.visible and self.data:
            _gui.draw_rgb(self.x, self.y, self.w, self.h, self.data)


def _mark_live_video():
    """Stamp the kernel's live-content `Video` marker (no-op on an older
    kernel without `_gui.mark_live_video`)."""
    mark = getattr(_gui, 'mark_live_video', None)
    if mark is not None:
        try:
            mark()
        except Exception:
            pass


class VideoPlayer(Widget):
    """Play video or camera frames inside the GUI compositor."""

    def __init__(self, x, y, w, h, source, autoplay=True, loop=False,
                 bg=BLACK, fps=None, tooltip='', toggle_on_input=True):
        super().__init__(x, y, w, h)
        self.source = source
        self.bg = bg
        self.loop = loop
        self.tooltip = tooltip
        self.focusable = True
        self._target_fps = fps
        self._capture = None
        self._timer = None
        self._frame = None
        self._frame_w = 0
        self._frame_h = 0
        self._error = ''
        self._playing = False
        self._auto_size_w = w <= 0
        self._auto_size_h = h <= 0
        self._opened = False
        self._last_frame_tick = 0
        self._native_blit_fails = 0
        self._toggle_on_input = bool(toggle_on_input)

        if autoplay:
            self.play()

    def _is_demo_source(self):
        return isinstance(self.source, str) and self.source.startswith('demo:')

    def resize(self, w, h):
        was_playing = self._playing
        super().resize(w, h)
        if self._is_demo_source() and self._capture is not None:
            if self._frame_w != w or self._frame_h != h:
                self.close()
                self._frame = None
                self._frame_w = 0
                self._frame_h = 0
                if was_playing:
                    self.play()

    @property
    def playing(self):
        return self._playing

    @property
    def error(self):
        return self._error

    def _import_cv2(self):
        try:
            return __import__('cv2')
        except ImportError:
            self._error = 'cv2 module not available'
            return None

    def _capture_fps(self):
        if self._target_fps and self._target_fps > 0:
            return self._target_fps
        if self._capture is None:
            return 30
        cv2 = self._import_cv2()
        if cv2 is None:
            return 30
        fps = int(self._capture.get(cv2.CAP_PROP_FPS))
        return fps if fps > 0 else 30

    def _sync_geometry_from_capture(self):
        if self._capture is None:
            return
        cv2 = self._import_cv2()
        if cv2 is None:
            return
        frame_w = int(self._capture.get(cv2.CAP_PROP_FRAME_WIDTH))
        frame_h = int(self._capture.get(cv2.CAP_PROP_FRAME_HEIGHT))
        if frame_w > 0:
            self._frame_w = frame_w
        if frame_h > 0:
            self._frame_h = frame_h
        if self._auto_size_w and self._frame_w > 0:
            self.w = self._frame_w
        if self._auto_size_h and self._frame_h > 0:
            self.h = self._frame_h

    def _timer_interval_ms(self):
        fps = self._capture_fps()
        if fps <= 0:
            fps = 30
        interval = int(1000 / fps)
        return interval if interval > 0 else 1

    def _attach_timer(self):
        if _current_app is None or self._timer is not None:
            return
        self._timer = Timer(self._timer_interval_ms(), self._on_timer, repeat=True)
        _current_app.add_timer(self._timer)

    def _detach_timer(self):
        if self._timer is None:
            return
        self._timer.stop()
        if _current_app is not None:
            _current_app.remove_timer(self._timer)
        self._timer = None

    def open(self):
        if self._opened and self._capture is not None and self._capture.isOpened():
            return True
        cv2 = self._import_cv2()
        if cv2 is None:
            self.invalidate()
            return False
        try:
            self._capture = cv2.VideoCapture(
                self.source,
                width=self.w if self.w > 0 else 640,
                height=self.h if self.h > 0 else 480,
                fps=self._target_fps if self._target_fps else 30,
            )
        except Exception as exc:
            self._capture = None
            self._opened = False
            self._error = str(exc)
            self.invalidate()
            return False

        if self._capture is None or not self._capture.isOpened():
            err = ''
            if self._capture is not None and hasattr(self._capture, 'error'):
                try:
                    err = self._capture.error()
                except Exception:
                    err = ''
            self._capture = None
            self._opened = False
            self._error = err if err else 'failed to open video source'
            self.invalidate()
            return False

        self._opened = True
        self._error = ''
        self._sync_geometry_from_capture()
        self.invalidate()
        return True

    def close(self):
        self.pause()
        if self._capture is not None:
            self._capture.release()
        self._capture = None
        self._opened = False

    def play(self):
        if not self.open():
            return False
        self._playing = True
        self._last_frame_tick = 0
        self._attach_timer()
        # Keep startup non-blocking and let the app loop drive the first decode.
        self.invalidate()
        return True

    def pause(self):
        self._playing = False
        self._last_frame_tick = 0
        self._detach_timer()
        self.invalidate()

    def on_hover_enter(self, mx, my):
        self.hovered = True
        if self.tooltip:
            self.invalidate()

    def on_hover_leave(self):
        self.hovered = False
        if self.tooltip:
            self.invalidate()

    def stop(self):
        cv2 = self._import_cv2()
        self.pause()
        if self._capture is not None and cv2 is not None:
            self._capture.set(cv2.CAP_PROP_POS_FRAMES, 0)
        self._frame = None
        self.invalidate()

    def _advance_frame(self):
        if self._capture is None:
            return False
        if hasattr(self._capture, 'uses_native_blit') and self._capture.uses_native_blit():
            self._sync_geometry_from_capture()
            return True
        # A decoded frame is a multi-MB GC allocation. Under conservative-GC
        # false-pin fragmentation the heap can have >100 MB free but no
        # contiguous block that large — read() then raises MemoryError EVERY
        # tick, and that repeated raise/unwind is what fed the pystack
        # frame-corruption trap (FUN_BC_CORRUPT exc=MemoryError,
        # gc_free=127MB, max_free_blk=4MB). Drop the previous frame FIRST so
        # its block is free for reuse (same-size alloc slots straight back
        # in), and on failure collect + skip this tick instead of raising.
        self._frame = None
        try:
            ret, frame = self._capture.read()
        except MemoryError:
            if _gc is not None:
                try:
                    _gc.collect()
                except BaseException:
                    pass
            return False
        if not ret:
            cv2 = self._import_cv2()
            if self.loop and self._capture is not None and cv2 is not None:
                if self._capture.set(cv2.CAP_PROP_POS_FRAMES, 0):
                    try:
                        ret, frame = self._capture.read()
                    except MemoryError:
                        if _gc is not None:
                            try:
                                _gc.collect()
                            except BaseException:
                                pass
                        return False
            if not ret:
                self.pause()
                return False
        self._frame = frame
        self._sync_geometry_from_capture()
        self.invalidate()
        return True

    def _uses_native_blit(self):
        return (self._capture is not None and
                hasattr(self._capture, 'uses_native_blit') and
                self._capture.uses_native_blit())

    def _draw_contents(self):
        _gui.fill_rect(self.x, self.y, self.w, self.h, self.bg)

        if self._playing and self._uses_native_blit() and self._frame_w > 0 and self._frame_h > 0:
            if self._frame_w <= self.w and self._frame_h <= self.h:
                dx = self.x + (self.w - self._frame_w) // 2
                dy = self.y + (self.h - self._frame_h) // 2
                if self._capture.blit(dx, dy):
                    self._native_blit_fails = 0
                else:
                    self._native_blit_fails += 1
                    # After a short warm-up window, fall back to software decode
                    # so users do not get stuck on a black screen when native blit
                    # is available but frames are not becoming visible.
                    # ~3 s at 4 calls/sec (used by gui_video_player demo).
                    if self._native_blit_fails > 12:
                        self._native_blit_fails = 0
                        if hasattr(self._capture, 'fallback_from_native_blit'):
                            try:
                                self._capture.fallback_from_native_blit()
                            except Exception:
                                pass
                    self._draw_centered_text('Loading video...', COL_TEXT_SEC)
            else:
                self._draw_centered_text('Video frame exceeds widget bounds', COL_TEXT_SEC)
        elif self._frame and self._frame_w > 0 and self._frame_h > 0:
            if self._frame_w <= self.w and self._frame_h <= self.h:
                dx = self.x + (self.w - self._frame_w) // 2
                dy = self.y + (self.h - self._frame_h) // 2
                _gui.draw_rgb(dx, dy, self._frame_w, self._frame_h, self._frame)
            else:
                self._draw_centered_text('Video frame exceeds widget bounds', COL_TEXT_SEC)
        elif self._error:
            self._draw_centered_text(self._error, ORANGE)
        elif self._playing:
            self._draw_centered_text('Loading video...', COL_TEXT_SEC)
        else:
            self._draw_centered_text('Paused', COL_TEXT_SEC)

        _gui.draw_hline(self.x, self.y, self.w, COL_BORDER)
        _gui.draw_hline(self.x, self.y + self.h - 1, self.w, COL_BORDER)
        _gui.draw_vline(self.x, self.y, self.h, COL_BORDER)
        _gui.draw_vline(self.x + self.w - 1, self.y, self.h, COL_BORDER)
        self._draw_focus_ring()

    def _on_timer(self, timer):
        if not self._playing or not self.visible or not self.enabled:
            return False
        now = ticks_ms()
        min_delta = self._timer_interval_ms()
        if self._last_frame_tick and ticks_diff(now, self._last_frame_tick) < min_delta:
            return False
        self._last_frame_tick = now
        adv = self._advance_frame()
        if not adv:
            return False
        # A frame was just served: live content (2026-11-26, Plan D fix3
        # m-7), so a scheduled background check-in never freezes playback.
        _mark_live_video()
        # Queue a partial repaint of just the player rect. Returning True with
        # no queued partials made the timer harness escalate to a FULL scene
        # redraw per frame (8 fulls/s in Media mode), and — because the widget
        # cache was never marked dirty — the native blit showed a stale first
        # frame forever. invalidate() marks the cache dirty AND queues the
        # partial, so the video actually animates.
        self.invalidate()
        return False

    def _draw_centered_text(self, text, color):
        if not text:
            return
        max_chars = max(1, self.w // max(1, _char_w()))
        if len(text) > max_chars:
            if max_chars > 3:
                text = text[:max_chars - 3] + '...'
            else:
                text = text[:max_chars]
        text_w = len(text) * _char_w()
        tx = self.x + max(0, (self.w - text_w) // 2)
        ty = self.y + max(0, (self.h - _char_h()) // 2)
        _gui.draw_text(tx, ty, text, color, 0, _ui_scale)

    def draw(self):
        if not self.visible:
            return

        if self._playing and self._timer is None and _current_app is not None:
            self._attach_timer()
        self._draw_contents()

    def on_click(self, mx, my):
        if not self._toggle_on_input:
            return
        if self._playing:
            self.pause()
        else:
            self.play()

    def on_key(self, code, pressed):
        if not self._toggle_on_input:
            return
        if not pressed:
            return
        if code in (KEY_ENTER, KEY_SPACE):
            if self._playing:
                self.pause()
            else:
                self.play()

    def dispose(self):
        self.close()

class LiveView(Widget):
    """The open camera, live, with a drawing over it (2026-12-18).

    The kernel fits the newest frame of the OPEN camera (the HDMI input, a
    USB or CSI camera) into the widget and paints the overlay into the same
    pixels, so picture and drawing reach the screen together.  The script
    opens the camera (`camera.open_hdmi()`); this widget only shows it.

        cap = camera.open_hdmi()
        view = gui.LiveView()                 # no size = the whole screen
        view.overlay([('rect', 400, 300, 200, 250, '#ff8800', 4),
                      ('text', 410, 250, 'box', '#ff8800', 2)])
        app.add(view)

    Shapes are the tuples of `ui.App.overlay`: positions in THOUSANDTHS of
    the picture.  `fit='contain'` shows the whole picture with black bars,
    `'cover'` fills the box and crops.  The same painter as the NXUI
    `camera src=live` widget."""

    # The app loop skips its per-widget copies for it (redraw_widgets).
    _live_surface = True

    def __init__(self, x=0, y=0, w=0, h=0, fit='contain', mirror=False,
                 fps=60):
        if w <= 0 or h <= 0:
            sw, sh = _gui.screen_info()
            if w <= 0:
                w = sw - x
            if h <= 0:
                h = sh - y
        super().__init__(x, y, w, h)
        self._flags = (1 if fit == 'cover' else 0) | (2 if mirror else 0)
        self._shapes = ''
        self._fps = fps if fps and fps > 0 else 60
        self._timer = None
        self._stream = False
        self.has_picture = False

    def overlay(self, shapes=()):
        """Replace the drawing; `overlay()` removes it.  Raises
        ValueError('bad-value') at the next draw for a shape the kernel
        does not know."""
        from ui import overlay_text
        self._shapes = overlay_text(shapes)
        # While the kernel runs the frames (`_run`), the next frame takes
        # the new drawing by itself: no redraw of the scene.
        if not self._stream:
            self.invalidate()

    def _whole_screen(self):
        if getattr(_gui, 'live_run', None) is None:
            return False
        sw, sh = _gui.screen_info()
        return self.x == 0 and self.y == 0 and self.w == sw and self.h == sh

    def _run(self, budget, mx, my, btns):
        """Frames shown by the kernel's own frame loop until `budget` ms
        passed or the user pressed something (the app loop calls this in
        place of its idle wait).  0 = no picture."""
        _mark_live_video()
        n = _gui.live_run(self.x, self.y, self.w, self.h, self._shapes,
                          self._flags, budget, mx, my, btns)
        has = n > 0
        if has != self.has_picture:
            self.has_picture = has
            if not has:
                # Back to the app loop's own drawing ("No camera picture").
                self._stream = False
                if _current_app is not None:
                    _current_app._live_stream = None
                self.invalidate()
        return n

    def _on_timer(self, timer):
        if not self.visible:
            return False
        _mark_live_video()
        self.invalidate()
        return True

    def draw(self):
        if not self.visible:
            return
        draw = getattr(_gui, 'draw_live', None)
        if draw is None:
            _gui.fill_rect(self.x, self.y, self.w, self.h, BLACK)
            return
        self.has_picture = draw(self.x, self.y, self.w, self.h,
                                self._shapes, self._flags)
        # A whole-screen picture that is there: from here the kernel shows
        # the frames (App._step -> _run), at the source's own rate, and
        # this widget is not redrawn per frame.  Anything else (a box in a
        # window, no picture yet) keeps the timer.
        stream = (self.has_picture and _current_app is not None
                  and self._whole_screen())
        if stream:
            self._stream = True
            _current_app._live_stream = self
            if self._timer is not None:
                self._timer.stop()
                _current_app.remove_timer(self._timer)
                self._timer = None
        elif self._timer is None and _current_app is not None:
            self._stream = False
            self._timer = Timer(max(1, 1000 // self._fps), self._on_timer,
                                repeat=True)
            _current_app.add_timer(self._timer)
        if not self.has_picture:
            _gui.draw_text(self.x + 8, self.y + 8, 'No camera picture',
                           COL_TEXT_SEC, 0, _ui_scale)

    def dispose(self):
        if self._timer is not None:
            self._timer.stop()
            if _current_app is not None:
                _current_app.remove_timer(self._timer)
            self._timer = None
        self._stream = False
        if (_current_app is not None
                and getattr(_current_app, '_live_stream', None) is self):
            _current_app._live_stream = None
        # An empty box tells the kernel the picture is gone, so the next
        # present repaints the screen at once.
        draw = getattr(_gui, 'draw_live', None)
        if draw is not None:
            try:
                draw(0, 0, 0, 0, '', 0)
            except Exception:
                pass


# ── Browser ──────────────────────────────────────────────────────────────────

class _Load:
    """One move of a Browser that is under way."""

    def __init__(self, url, base, html=None, at=None, scroll=0):
        self.url    = url
        self.base   = base      # what links of the page are relative to
        self.html   = html      # the page itself, when the app gave it
        self.at     = at        # its place in the history; None = a new entry
        self.scroll = scroll
        self.page   = 0         # number of the page in the kernel
        self.shown  = False
        self.stop   = False
        self.sheets = []
        self.pics   = []
        self.bad    = []        # servers that did not answer
        self.came   = 0
        self.missed = 0


class Browser(Widget):
    """An HTML page, drawn with its formatting (2026-12-29).

        b = gui.Browser(0, 0, 1000, 700, url='https://intranet.example/help')
        app.add(b)

    The page is laid out and drawn by the kernel: text, links, lists, tables,
    pictures (PNG, JPEG) and simple CSS.  There is no JavaScript, and forms
    cannot be filled in.  `url` is an `https://` address of a server on the
    device's allow-list, or the path of a file; `show(html)` takes a page the
    app has.  Pages load once the widget is on the screen; the window stands
    still during one request.

    `on_navigate(url)` is asked before each move of the user (link, address
    bar, back, forward, reload); False keeps the page.  `on_load(browser)`
    comes after a page is shown or has failed (`error` holds the reason).
    `scale`: pixels of the screen for one of the page, 0 = by screen size."""

    # The address bar needs its caret after a click.
    focus_visual_on_click = True
    hover_visual = False
    opaque_rect  = True

    HISTORY    = 32
    PICTURE_MS = 60000          # no new picture is asked for after this

    # What Tab has reached: the page, the address bar, or a link from 0.
    _PAGE = -2
    _BAR  = -1

    def __init__(self, x, y, w, h, url=None, bar=True, on_navigate=None,
                 on_load=None, scale=0):
        if _html is None:
            raise RuntimeError('this image has no HTML renderer')
        super().__init__(x, y, w, h)
        self.focusable   = True
        self.bar         = bar
        self.on_navigate = on_navigate
        self.on_load     = on_load
        self.scale       = scale
        self._url    = ''
        self._title  = ''
        self._error  = ''
        self._note   = ''       # answer to the last thing the user did
        self._status = ''       # what is wrong with the page
        self._hist   = []       # [url, scroll, page, base]
        self._at     = -1
        self._page   = 0
        self._links  = 0
        self._height = 0
        self._cut    = False
        self._wide   = 0        # width and zoom the page is laid out for
        self._scroll = 0
        self._place  = 0        # where the page should stand: y or '#section'
        self._sel    = self._PAGE
        self._job    = None
        self._timer  = None
        self._said   = False    # "Loading" is on the screen
        self._since  = 0
        self._held   = None     # what the mouse went down on
        self._gone   = 0        # how often its pages were given up
        self._area   = (x, y, w, h)
        self._buttons = ()
        self._field = InputField(x, y, 10, placeholder='https://', max_len=2000)
        self._field.on_enter = self._typed
        self._sb = ScrollBar(x, y, ScrollBar.BTN, 10, callback=self._on_sb)
        # They are drawn by this widget only.
        self._field.invalidate = self.invalidate
        self._sb.invalidate = self.invalidate
        if url:
            self.open(url)

    # ── For the app ──────────────────────────────────────────────────────────

    @property
    def url(self):
        """Address or path of the page; '' for one given with show()."""
        return self._url

    @property
    def title(self):
        return self._title

    @property
    def error(self):
        """Why the page could not be shown; '' when it is there."""
        return self._error

    def open(self, source):
        """Load an https:// address or a file (full path)."""
        source = str(source).strip()
        self._start(_Load(source, source))

    def show(self, html, base=None):
        """Show a page the app has, as str or bytes.  Its links are relative
        to `base` (an address or the path of a file)."""
        if isinstance(html, str):
            # Marked as UTF-8, whatever set the page itself names.
            html = b'\xef\xbb\xbf' + html.encode()
        self._start(_Load('', base or '', html=html))

    def back(self):
        self._move(-1)

    def forward(self):
        self._move(1)

    def reload(self):
        """Load the page again; one given with show() stays as it is."""
        if self._url:
            self._start(_Load(self._url, self._url, at=self._at,
                              scroll=self._scroll))

    def stop(self):
        """Ask for nothing more: what is there of a new page is shown."""
        job = self._job
        if job is None:
            return
        if job.page:
            job.stop = True
        else:
            self._job = None
            self._field.text = self._url
        self.invalidate()

    # ── Moves ────────────────────────────────────────────────────────────────

    def _ask(self, url):
        if self.on_navigate is None:
            return True
        gone = self._gone
        try:
            # It may close this widget too: then there is nowhere to go.
            return (self.on_navigate(url) is not False
                    and gone == self._gone)
        except Exception as exc:
            # An app that limits its users must not let them out by a mistake.
            _report_event_fault('browser on_navigate', exc, widget=self)
            return False

    def _move(self, step, ask=False):
        i = self._at + step
        if not 0 <= i < len(self._hist):
            return
        url, scroll, page, base = self._hist[i]
        if ask and not self._ask(url):
            return
        job = _Load(url, base, at=i, scroll=scroll)
        if page:
            try:
                _html.call(1, page, b'', '')
                job.page = page
            except ValueError:
                pass
        if job.page or url:
            self._start(job)
            if job.page:
                # on_load may start the next load.
                self._job = None
                self._commit(job)
        else:
            self._start(job)
            self._fail(job, 'This page is no longer kept.')

    def _again(self):
        if self._url and self._ask(self._url):
            self.reload()

    def _typed(self, field):
        text = field.text.strip()
        if not text:
            return
        if text == self._url:
            self._again()
            return
        if '://' not in text and not text.startswith('/'):
            text = 'https://' + text
        there, url = _html.call(10, 0, b'', '\x1f' + text)
        if not there:
            self._note = 'Only https:// addresses can be opened here.'
        elif self._ask(url):
            self._sel = self._PAGE
            self._start(_Load(url, url))

    def _follow(self, link):
        if self._error:
            # The page with the reason has one link: try again.
            self._again()
            return
        there, row = _html.call(8, self._page, b'', '', link)
        url = row.split('\x1f')[2]
        if not there:
            self._note = 'This link cannot be opened here.'
            return
        if not self._ask(url):
            return
        base = self._hist[self._at][3]
        if '#' in url and url.split('#')[0] == base.split('#')[0]:
            # A section of this page: nothing to load, and a page that was to
            # take its place does not come any more.
            job = self._job
            if job is not None and not job.shown:
                self._job = None
                self._drop(job.page)
            self._leave()
            self._push([url if self._url else '', 0, self._page, base])
            self._url = self._hist[self._at][0]
            self._field.text = self._url
            self._place = url[url.find('#'):]
            self._settle()
        else:
            self._start(_Load(url, url))

    def _start(self, job):
        old = self._job
        if old is not None and old.page:
            if old.shown:
                # Should the user come back: words for what was not loaded.
                try:
                    for number, _ in old.pics:
                        _html.call(4, old.page, b'', '', number)
                except ValueError:
                    pass
            else:
                self._drop(old.page)
        self._job = job
        self._note = ''
        self._said = False
        self._since = ticks_ms()
        if job.url:
            self._field.text = job.url
        self.invalidate()

    def _drop(self, page):
        if page and not any(e[2] == page for e in self._hist):
            _html.call(11, page, b'', '')

    def _leave(self):
        if 0 <= self._at < len(self._hist):
            self._hist[self._at][1] = self._scroll

    def _push(self, entry):
        old = self._hist[self._at + 1:]
        del self._hist[self._at + 1:]
        self._hist.append(entry)
        if len(self._hist) > self.HISTORY:
            old.append(self._hist.pop(0))
        self._at = len(self._hist) - 1
        for e in old:
            self._drop(e[2])

    # ── Loading: one step for each call of the timer ─────────────────────────

    def _tick(self, timer):
        job = self._job
        if job is None:
            timer.stop()
            self._timer = None
            return False
        # A request holds up the window: "Loading" has to be on it first.
        if not self._said and ticks_diff(ticks_ms(), self._since) < 250:
            return False
        try:
            self._step(job)
        except (OSError, ValueError, MemoryError, RuntimeError) as exc:
            if job is self._job:
                if job.shown:
                    self._job = None
                else:
                    self._fail(job, str(exc) or 'not enough free memory')
        self._said = False
        self._since = ticks_ms()
        self.invalidate()
        return False

    def _step(self, job):
        if not job.page:
            data = job.html
            if data is None:
                data = self._read(job, job.url.split('#')[0], 0)
            job.html = None
            job.page = _html.call(0, 0, data, job.base.split('#')[0])[0]
            job.came = ticks_ms()
            for row in _html.call(2, job.page, b'', '')[1].split('\x1e'):
                if row:
                    kind, number, url = row.split('\x1f')
                    want = job.sheets if kind == '3' else job.pics
                    want.append((int(number), url))
        elif job.sheets:
            number, url = job.sheets.pop(0)
            try:
                _html.call(3, job.page, self._part(job, url, 3), '', number)
            except OSError:
                job.missed += 1
        elif not job.shown:
            self._commit(job)
        elif job.pics:
            number, url = job.pics.pop(0)
            if ticks_diff(ticks_ms(), job.came) > self.PICTURE_MS:
                job.stop = True
            try:
                data = self._part(job, url, 4)
            except OSError:
                data = b''
            if not _html.call(4, job.page, data, '', number)[0]:
                job.missed += 1
            self._lay()
        else:
            if job.missed:
                self._status = ('Pictures or stylesheets not loaded: %d'
                                % job.missed)
            self._job = None

    def _part(self, job, url, kind):
        if job.stop or not url:
            raise OSError('stopped')
        return self._read(job, url, kind)

    def _read(self, job, url, kind):
        if url[:8].lower() != 'https://':
            if not url.startswith('/'):
                raise OSError('only https:// addresses and full paths of files '
                              'can be opened')
            try:
                with open(url, 'rb') as f:
                    # As much as the kernel takes: a picture 8 MiB.
                    return f.read((8 if kind == 4 else 4) * 1024 * 1024 + 1)
            except OSError as exc:
                raise OSError('there is no such file' if exc.args[:1] == (2,)
                              else 'the file cannot be read')
        server = url[8:].split('/')[0].lower()
        if server in job.bad:
            raise OSError('this server did not answer')
        try:
            return _html.fetch(url, kind)
        except OSError as exc:
            # One that did answer (404, too large, cut short) is asked for the
            # other parts; one that is silent or refused is not waited for again.
            why = str(exc)
            if not ('the server answered' in why or 'the answer' in why
                    or 'memory' in why):
                job.bad.append(server)
            raise

    def _commit(self, job):
        """The new page takes the place of the old one."""
        title = _html.call(1, job.page, b'', '')[1]
        wide, zoom = self._size()
        height = _html.call(5, job.page, b'', '', wide, zoom)[0]
        self._leave()
        entry = [job.url, job.scroll, job.page, job.base]
        if job.at is None:
            self._push(entry)
        else:
            old = self._hist[job.at][2]
            self._at = job.at
            if old and old != job.page:
                # Other places in the same page, now in its new copy.
                for e in self._hist:
                    if e[2] == old:
                        e[2] = job.page
            self._hist[job.at] = entry
            if old != job.page:
                self._drop(old)
        job.shown = True
        if self._error:
            self._drop(self._page)
        self._page   = job.page
        links, self._title = title.split('\x1f', 1)
        self._links  = int(links)
        self._wide   = (wide, zoom)
        self._height = height
        self._url    = job.url
        self._error  = ''
        self._status = ''
        self._cut    = self._is_cut()
        self._scroll = 0
        self._field.text = job.url
        if self._sel >= 0:
            self._sel = self._PAGE
        self._place = job.scroll
        if not job.scroll and '#' in job.url:
            self._place = job.url[job.url.find('#'):]
        self._settle()
        self.invalidate()
        self._loaded()

    def _fail(self, job, why):
        """A plain page with the reason, in the place of the page."""
        if job.page:
            _html.call(11, job.page, b'', '')
            job.page = 0
        def plain(s):
            return (s.replace('&', '&amp;').replace('<', '&lt;')
                    .replace('>', '&gt;'))
        page = ('<title>Not loaded</title><h2>This page cannot be shown</h2>'
                '<p>%s<p>%s' % (plain(job.url), plain(why)))
        if job.url:
            page += '<p><a href="#">Try again</a>'
        self._job = None
        self._leave()
        try:
            shown = _html.call(0, 0, page.encode(), '')[0]
            wide, zoom = self._size()
            self._height = _html.call(5, shown, b'', '', wide, zoom)[0]
            self._wide = (wide, zoom)
        except (OSError, ValueError, MemoryError, RuntimeError):
            shown = 0
        # The history does not keep it: going back to it loads again.
        entry = [job.url, job.scroll, 0, job.base]
        if self._error:
            self._drop(self._page)
        if job.at is None:
            self._push(entry)
        else:
            old = self._hist[job.at][2]
            self._at = job.at
            self._hist[job.at] = entry
            self._drop(old)
        self._page   = shown
        self._links  = 1 if job.url and shown else 0
        self._url    = job.url
        self._title  = ''
        self._error  = why
        self._status = ''
        self._scroll = 0
        self._place  = 0
        self._field.text = job.url
        if self._sel >= 0:
            self._sel = self._PAGE
        self.invalidate()
        self._loaded()

    def _loaded(self):
        _safe_invoke_callback(self, self.on_load, 'browser on_load', self)

    # ── Place and size ───────────────────────────────────────────────────────

    def _size(self):
        """Width of the page in pixels, and pixels for one of its own."""
        zoom = self.scale or (_ui_scale + 1) // 2
        return max(16, self.w - ScrollBar.BTN), max(1, min(4, zoom))

    def _lay(self):
        self._wide = self._size()
        self._height = _html.call(5, self._page, b'', '', *self._wide)[0]
        self._cut = self._is_cut()
        self._settle()

    def _is_cut(self):
        return bool(_html.call(1, self._page, b'', '')[0])

    def _settle(self):
        """Pictures move what is under them: until the user scrolls, the page
        stands where it was opened."""
        y = self._place
        if y is None:
            y = self._scroll
        elif isinstance(y, str):
            y = _html.call(9, self._page, b'', y[1:])[0] - 1
            if y < 0:
                y = self._scroll
        self._scroll = max(0, min(y, self._most()))

    def _most(self):
        return max(0, self._height - self._area[3])

    def _scroll_to(self, y):
        self._place = None
        self._scroll = max(0, min(int(y), self._most()))
        self.invalidate()

    def _on_sb(self, sb):
        self._scroll_to(sb.pos)

    def _line(self):
        """The line under the page: what is going on, or where a link goes."""
        job = self._job
        if job is not None:
            return 'Loading pictures' if job.shown else 'Loading'
        if self._note:
            return self._note
        if self._sel >= 0 and self._page and not self._error:
            row = _html.call(8, self._page, b'', '', self._sel)[1]
            return row.split('\x1f')[2]
        if self._cut and not self._error:
            return 'This page is too large: a part of it is missing.'
        return self._status

    # ── Drawing ──────────────────────────────────────────────────────────────

    def _draw_bar(self):
        f, pad = self._field, sc(4)
        cw, th = _char_w(), _char_h()
        names = ('<', '>', 'Stop' if self._job is not None else 'Reload')
        able = (self._at > 0, self._at + 1 < len(self._hist),
                self._job is not None or bool(self._url))
        _gui.fill_rect(self.x, self.y, self.w, f.h + 2 * pad, COL_WIN_BG)
        x, y = self.x + pad, self.y + pad
        spots = []
        for i in range(3):
            w = (3 if i < 2 else 8) * cw
            _gui.fill_rounded_rect(x, y, w, f.h, sc(4),
                                   COL_BORDER if able[i] else COL_DISABLED_BG)
            _gui.draw_text(x + (w - len(names[i]) * cw) // 2,
                           y + (f.h - th) // 2, names[i],
                           COL_TEXT if able[i] else COL_DISABLED, 0,
                           text_scale())
            spots.append((x, x + w))
            x += w + pad
        self._buttons = spots
        f.x, f.y, f.w = x, y, max(cw * 4, self.x + self.w - pad - x)
        f.focused = self.focused and self._sel == self._BAR
        f.draw()

    def draw(self):
        if not self.visible:
            return
        top = 0
        if self.bar:
            top = self._field.h + 2 * sc(4)
            self._draw_bar()
        try:
            line = self._line()
        except ValueError:
            line = ''
        th = _char_h()
        low = th + sc(4) if line else 0
        x, y = self.x, self.y + top
        w, h = max(1, self.w - ScrollBar.BTN), max(1, self.h - top - low)
        self._area = (x, y, w, h)
        why = ''
        if self._page:
            try:
                if self._wide != self._size():
                    self._lay()
                self._scroll = min(self._scroll, self._most())
                cut = _html.call(6, self._page, b'', '', x, y, w, h,
                                 self._scroll,
                                 self._sel if self.focused else -1)[0]
                if cut and not self._cut:
                    # Found out while drawing: once more, with the line for it.
                    self._cut = True
                    return self.draw()
            except (OSError, ValueError, MemoryError, RuntimeError) as exc:
                why = str(exc) or 'not enough free memory'
        else:
            why = self._error or ' '
        if why:
            # Not loaded again by itself: with many browsers in one window
            # each would push out the pages of the others for ever.
            _gui.fill_rect(x, y, w, h, WHITE)
            _gui.draw_text(x + sc(8), y + sc(8),
                           _fit_text_width(why, w - sc(16)), COL_TEXT, 0,
                           text_scale())
        sb = self._sb
        sb.x, sb.y, sb.w, sb.h = x + w, y, ScrollBar.BTN, h
        sb.total, sb.visible_count = max(1, self._height), h
        sb.pos = self._scroll
        _gui.fill_rect(sb.x, sb.y, sb.w, sb.h, COL_WIN_BG)
        if self._height > h:
            sb.draw()
        if line:
            _gui.fill_rect(self.x, y + h, self.w, low, COL_WIN_BG)
            _gui.draw_text(self.x + sc(4), y + h + sc(2),
                           _fit_text_width(line, self.w - sc(8)),
                           COL_TEXT_SEC, 0, text_scale())
        if self.focused and self._sel == self._PAGE:
            _gui.draw_hline(x, y, w, COL_FOCUS)
            _gui.draw_hline(x, y + h - 1, w, COL_FOCUS)
            _gui.draw_vline(x, y, h, COL_FOCUS)
            _gui.draw_vline(x + w - 1, y, h, COL_FOCUS)
        self._said = True
        if (self._job is not None and self._timer is None
                and _current_app is not None):
            self._timer = Timer(1, self._tick, repeat=True)
            _current_app.add_timer(self._timer)

    # ── Mouse and touch ──────────────────────────────────────────────────────

    def _part_at(self, mx, my):
        x, y, w, h = self._area
        if self.bar and my < y:
            for i in range(len(self._buttons)):
                if self._buttons[i][0] <= mx < self._buttons[i][1]:
                    return i
            return 'field' if mx >= self._field.x else None
        if y <= my < y + h:
            return 'page' if mx < x + w else 'scroll'
        return None

    def on_press(self, mx, my):
        self._note = ''
        self._held = self._part_at(mx, my)
        self._from = (my, self._scroll)
        self._dragged = False
        if self._held == 'scroll':
            self._sb.on_press(mx, my)

    def on_click(self, mx, my):
        on = self._held
        if on == 'field':
            self._sel = self._BAR
            self._field.on_click(mx, my)
            return
        self._sel = self._PAGE
        if on == 'scroll':
            self._sb.on_click(mx, my)
        elif on == 0:
            self._move(-1, ask=True)
        elif on == 1:
            self._move(1, ask=True)
        elif on == 2:
            if self._job is not None:
                self.stop()
            else:
                self._again()

    def on_double_click(self, mx, my):
        self.on_click(mx, my)

    def on_drag(self, mx, my, ox, oy):
        if self._held == 'scroll':
            self._sb.on_drag(mx, my, ox, oy)
        elif self._held == 'page':
            by = my - self._from[0]
            if self._dragged or abs(by) > sc(6):
                self._dragged = True
                self._scroll_to(self._from[1] - by)

    def on_release(self, mx, my):
        on, self._held = self._held, None
        if on == 'scroll':
            self._sb.on_release(mx, my)
        # A link is followed when the finger leaves it, so that a page can be
        # moved by a link too.
        elif on == 'page' and not self._dragged and self._page:
            x, y, w, h = self._area
            if x <= mx < x + w and y <= my < y + h:
                link = _html.call(7, self._page, b'', '', mx - x,
                                  my - y + self._scroll)[0]
                if link:
                    self._follow(link - 1)

    # ── Keyboard ─────────────────────────────────────────────────────────────

    def takes_tab(self, reverse):
        """Page, address bar, then link by link; past the last one the next
        widget has its turn."""
        self._note = ''
        n = self._sel
        while True:
            if reverse:
                n -= 1
                if n == self._BAR and not self.bar:
                    n -= 1
                if n < self._PAGE:
                    break
            else:
                n += 1
                if n == self._BAR and not self.bar:
                    n += 1
                if n >= (self._links if self._page else 0):
                    break
            if n < 0:
                self._sel = n
                return True
            try:
                there, row = _html.call(8, self._page, b'', '', n)
            except ValueError:
                break
            y, h, _ = row.split('\x1f', 2)
            y, h = int(y), int(h)
            # Not those that lead nowhere or are not shown.
            if there and y >= 0:
                self._sel = n
                high = self._area[3]
                if y < self._scroll or y + h > self._scroll + high:
                    self._scroll_to(y - high // 3)
                return True
        self._sel = self._PAGE
        return False

    def on_blur(self):
        self._sel = self._PAGE
        super().on_blur()

    def on_key(self, code, pressed):
        if not pressed:
            return
        self._note = ''
        if self._sel == self._BAR:
            self._field.on_key(code, pressed)
            return
        high = self._area[3]
        if code == KEY_DOWN:
            self._scroll_to(self._scroll + sc(24))
        elif code == KEY_UP:
            self._scroll_to(self._scroll - sc(24))
        elif code == KEY_PGDN:
            self._scroll_to(self._scroll + high * 7 // 8)
        elif code == KEY_PGUP:
            self._scroll_to(self._scroll - high * 7 // 8)
        elif code == KEY_HOME:
            self._scroll_to(0)
        elif code == KEY_END:
            self._scroll_to(self._height)
        elif code == KEY_ENTER and self._sel >= 0:
            self._follow(self._sel)
        elif code == KEY_BACKSPACE:
            self._move(-1, ask=True)

    def dispose(self):
        """Called when the widget is removed: its pages are overwritten."""
        self._gone += 1
        if self._timer is not None:
            self._timer.stop()
            self._timer = None
        pages = [e[2] for e in self._hist] + [self._page]
        if self._job is not None:
            pages.append(self._job.page)
        self._job, self._hist, self._page, self._at = None, [], 0, -1
        for p in pages:
            if p:
                _html.call(11, p, b'', '')


# ── HBox / VBox layout containers ────────────────────────────────────────────

class HBox(Widget):
    """Horizontal auto-layout container.  Children are placed left-to-right."""
    def __init__(self, x, y, gap=8, children=None):
        super().__init__(x, y, 0, 0)
        self.gap      = gap
        self.children = []
        if children:
            for c in children:
                self.add(c)

    def add(self, widget):
        if self.children:
            widget.x = self.children[-1].x + self.children[-1].w + self.gap
        else:
            widget.x = self.x
        widget.y = self.y
        widget._parent = self
        self.children.append(widget)
        total_w = 0
        max_h = 0
        for child in self.children:
            total_w += child.w
            if child.h > max_h:
                max_h = child.h
        self.w = total_w + self.gap * (len(self.children) - 1)
        self.h = max_h

    def focusable_children(self):
        children = []
        for child in self.children:
            if child.focusable and child.visible and child.enabled:
                children.append(child)
        return children

    def draw(self):
        if self.visible:
            for c in self.children: _draw_child(c)

    def hit_test(self, mx, my):
        if not self.visible: return False
        for c in self.children:
            if c.hit_test(mx, my):
                return True
        return False

    def on_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click')

    def on_right_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_right_click', 'right click')


class VBox(Widget):
    """Vertical auto-layout container.  Children are placed top-to-bottom."""
    def __init__(self, x, y, gap=6, children=None):
        super().__init__(x, y, 0, 0)
        self.gap      = gap
        self.children = []
        if children:
            for c in children:
                self.add(c)

    def add(self, widget):
        if self.children:
            widget.y = self.children[-1].y + self.children[-1].h + self.gap
        else:
            widget.y = self.y
        widget.x = self.x
        widget._parent = self
        self.children.append(widget)
        max_w = 0
        total_h = 0
        for child in self.children:
            if child.w > max_w:
                max_w = child.w
            total_h += child.h
        self.w = max_w
        self.h = total_h + self.gap * (len(self.children) - 1)

    def focusable_children(self):
        children = []
        for child in self.children:
            if child.focusable and child.visible and child.enabled:
                children.append(child)
        return children

    def draw(self):
        if self.visible:
            for c in self.children: _draw_child(c)

    def hit_test(self, mx, my):
        if not self.visible: return False
        for c in self.children:
            if c.hit_test(mx, my):
                return True
        return False

    def on_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click')

    def on_right_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_right_click', 'right click')

# ── TabView ───────────────────────────────────────────────────────────────────

class TabView(Widget):
    """Tabbed container.  Each tab has a name and a list of child widgets."""
    TAB_H = 28
    opaque_rect = True  # chrome + body fill the whole rect
    # No pressed visual: body clicks route to children; the dispatcher's
    # courtesy repaint of the hit widget would cost a 200-330 ms interpreted
    # redraw of the whole active tab. Strip clicks invalidate() explicitly.
    no_click_repaint = True
    # Set by hover handlers so draw() takes the chrome-only fast path (re-blit
    # tab buttons, skip the shell + all children). Cleared on any content-
    # affecting redraw (tab switch, full).
    _chrome_only = False

    def __init__(self, x, y, w, h, content_bg=None):
        super().__init__(x, y, w, h)
        self._tabs     = []   # (label, [widgets])
        self.active    = 0
        self.focusable = True
        self.hover_tab = -1
        self.on_tab_change = None  # callback(tabview, new_index)
        self.content_bg = content_bg  # None = WHITE (default)
        # draw() fills the strip + content pane opaquely over the whole rect,
        # so tab-strip hover changes can partial-redraw instead of full-scene.
        self.bg = content_bg if content_bg is not None else COL_WIN_BG
        self.hit_slop  = max(sc(4), touch_px(6) if TOUCH_MODE else sc(4))
        # Per-tab composite surfaces (standard compositor practice: each
        # page keeps an offscreen surface; switching blits the target
        # surface — RGA2-accelerated on RK3588 — instead of re-rendering
        # the whole container interpreted, which repainted ~the whole
        # screen over 200-350 ms per tab click).
        self._tab_cache_ids = {}   # tab index -> native cache id
        self._tab_clean     = {}   # tab index -> composite believed current
        self._composite_flip = False

    def _set_active(self, new):
        """Switch tabs via the per-tab composite flip."""
        old = self.active
        if new == old or not (0 <= new < len(self._tabs)):
            return
        # Tab switch changes the visible CONTENT — never take the chrome-only
        # (buttons-only) draw path for the redraw this triggers.
        self._chrome_only = False
        if HAS_WIDGET_CACHE:
            # Staleness is tracked per tab by _mark_cache_dirty (it poisons
            # exactly the owning tab via child._parent_tab), so the flip
            # decision reads _tab_clean directly — the shared _cache_dirty
            # flag is NOT consulted (it is set by almost any activity and
            # previously killed every flip).
            ids = self._tab_cache_ids
            cur = getattr(self, '_cache_id', 0)
            if cur:
                ids[old] = cur
            tid = ids.get(new, 0)
            if not tid:
                app = _current_app
                if app is not None:
                    app._cache_seq = getattr(app, '_cache_seq', 0) + 1
                    tid = app._cache_seq
                    ids[new] = tid
            if tid:
                self._cache_id = tid
            # One-shot: redraw_widgets consumes this and blits the target
            # composite instead of drawing; a failed blit (no capture yet,
            # geometry changed) falls back to the interpreted draw.
            self._composite_flip = bool(tid) and self._tab_clean.get(new, False)
            if self._composite_flip:
                # The stored composite IS the target content — after the
                # blit the widget cache matches the screen.
                self._cache_dirty = False
        self.active = new
        if self.on_tab_change:
            _safe_invoke_callback(self, self.on_tab_change, 'tab change callback', self, new)

    def add_tab(self, label, widgets=None):
        wl = list(widgets) if widgets else []
        idx = len(self._tabs)
        for w in wl:
            w._parent = self
            w._parent_tab = idx
        self._tabs.append((label, wl))
        return idx

    def add_to_tab(self, tab_index, widget):
        if 0 <= tab_index < len(self._tabs):
            widget._parent = self
            widget._parent_tab = tab_index
            self._tabs[tab_index][1].append(widget)

    def _tab_strip_h(self):
        return self._tab_base_h() + (touch_px(16) if TOUCH_MODE else sc(12))

    def _tab_base_h(self):
        return max(sc(24), sc(self.TAB_H), touch_px(56) if TOUCH_MODE else sc(22))

    def _tab_width(self, label):
        return max(sc(104), len(label) * _char_w() + sc(36), touch_px(136) if TOUCH_MODE else sc(104))

    def _tab_widths(self):
        """Width of every tab.  When they do not fit the strip they share
        it equally (a tab past the right edge could not be pressed) and the
        labels are cut to fit."""
        ws = [self._tab_width(lbl) for lbl, _ in self._tabs]
        n = len(ws)
        room = self.w - sc(24) - sc(4) * max(0, n - 1)
        if n and sum(ws) > room:
            each = max(sc(24), room // n)
            ws = [each] * n
        return ws

    def _tab_rect(self, i):
        gap = sc(4)
        x = self.x + sc(12)
        th = self._tab_base_h()
        ty = self.y + sc(8)
        ws = self._tab_widths()
        for j, (lbl, _) in enumerate(self._tabs):
            tw = ws[j]
            if j == i:
                return x, ty, tw, th
            x += tw + gap
        return self.x + sc(12), ty, sc(88), th

    def focusable_children(self):
        if 0 <= self.active < len(self._tabs):
            children = []
            for child in self._tabs[self.active][1]:
                if child.focusable and child.visible and child.enabled:
                    children.append(child)
            return children
        return []

    def draw(self):
        if not self.visible:
            return
        cbg = self.content_bg if self.content_bg is not None else COL_WIN_BG
        # Chrome split into a hover/active-INDEPENDENT shell (strip bg +
        # pane) plus one small cached region per tab button. The old single
        # whole-rect cache was keyed on (active, hover_tab), so every strip
        # click/hover re-ran the entire ~60-statement interpreted chrome
        # render (board GUIPERF: slow=<TabView>/200-355 ms). Now a strip
        # change re-renders only the 1-2 tab buttons whose state changed;
        # everything else is native blits.
        # Chrome-only fast path: a hover change (on_hover_enter/leave) only
        # affects the tab buttons — the shell and the tab CONTENT are
        # unchanged. In a partial pass the scene restore already put the
        # correct unhovered pixels back, so re-blitting just the tab buttons
        # (cached) applies the hover in ~2 native blits instead of redrawing
        # all active-tab children (board: slow=<TabView>/200-335 ms per hover).
        chrome_only = self._chrome_only and in_partial_redraw()
        self._chrome_only = False
        if chrome_only:
            self._draw_tab_buttons(cbg)
            return
        _labels = tuple(t[0] for t in self._tabs)
        _base = (self.enabled, self.x, self.y, self.w, self.h,
                 _ui_scale, cbg, _labels, ACCENT, COL_TEXT)
        _draw_cached_region(self, '_shell_cache', _base,
                            self.x, self.y, self.w, self.h,
                            lambda: self._draw_shell(cbg))
        self._draw_tab_buttons(cbg)
        if 0 <= self.active < len(self._tabs):
            for w in self._tabs[self.active][1]:
                _draw_child(w)
        self._draw_focus_ring()
        # A complete draw leaves this tab fully rendered on screen; the
        # caller (partial/full machinery) captures it right after, making
        # the active tab's composite current for the next flip.
        self._tab_clean[self.active] = True

    def _draw_tab_buttons(self, cbg):
        # Tab buttons draw over the shell; each capture rect spans both state
        # variants (active tabs start higher and reach the pane bridge), so
        # re-blits are pixel-identical over the shell.
        _labels = tuple(t[0] for t in self._tabs)
        _base = (self.enabled, self.x, self.y, self.w, self.h,
                 _ui_scale, cbg, _labels, ACCENT, COL_TEXT)
        _cy = self.y + self._tab_strip_h() - sc(1)
        _ry = self.y + sc(8)
        _rh = _cy + sc(2) - _ry
        for _i in range(len(self._tabs)):
            _tx, _ty, _tw, _th = self._tab_rect(_i)
            _tk = (_i == self.active, _i == self.hover_tab) + _base
            _draw_cached_region(self, '_tabbtn%d' % _i, _tk,
                                _tx, _ry, _tw, _rh,
                                lambda _i=_i: self._draw_tab(_i, cbg))

    def _chrome_metrics(self, cbg):
        """Shared geometry/palette for the shell and tab-button renders."""
        roomy_shell = self.w >= sc(720) and self.h >= sc(360)
        strip_h = self._tab_strip_h()
        cy = self.y + strip_h - sc(1)
        radius = sc(14 if roomy_shell else 10)
        strip_r = max(sc(6 if roomy_shell else 5), radius - sc(2 if roomy_shell else 3))
        pane_fill = color_blend(cbg, WINDOW_BG, 12)
        strip_bg = color_blend(cbg, COL_TEXT_SEC, 18)
        return roomy_shell, strip_h, cy, radius, strip_r, pane_fill, strip_bg

    def _draw_shell(self, cbg):
        roomy_shell, strip_h, cy, radius, strip_r, pane_fill, strip_bg = self._chrome_metrics(cbg)
        strip_y = self.y + sc(6)
        strip_x = self.x + sc(2)
        strip_w = max(1, self.w - sc(4))
        ch = self.h - strip_h + sc(1)
        frame_border = color_blend(COL_TEXT_SEC, cbg, 170)

        fill_top_rounded_rect(strip_x, strip_y, strip_w, max(sc(18), strip_h - sc(8)), strip_r, frame_border)
        if strip_w > 2 and strip_h > 10:
            fill_top_rounded_rect(strip_x + 1, strip_y + 1, strip_w - 2, max(sc(16), strip_h - sc(10)), max(sc(4), strip_r - 1), strip_bg)

        _gui.fill_rounded_rect(self.x, cy, self.w, ch, radius, frame_border)
        if self.w > 2 and ch > 2:
            _gui.fill_rounded_rect(self.x + 1, cy + 1, self.w - 2, ch - 2, max(1, radius - 1), pane_fill)

    def _draw_tab(self, i, cbg):
        roomy_shell, strip_h, cy, radius, strip_r, pane_fill, strip_bg = self._chrome_metrics(cbg)
        inactive_bg = color_blend(strip_bg, pane_fill, 74)
        inactive_border = color_blend(COL_TEXT_SEC, inactive_bg, 212)
        active_fill = pane_fill
        active_border = color_blend(COL_TEXT_SEC, active_fill, 186)
        indicator = color_blend(COL_TEXT, ACCENT, 18)
        lbl = self._tabs[i][0]
        tx, ty, tw, th = self._tab_rect(i)
        tab_r = max(sc(6 if roomy_shell else 5), min(sc(12 if roomy_shell else 10), th // 2))
        text_x = tx + (touch_px(14) if TOUCH_MODE else sc(10))
        if i == self.active:
            tab_y = ty
            tab_h = cy - tab_y + sc(1)
            fill_top_rounded_rect(tx, tab_y, tw, tab_h, tab_r, active_border)
            if tw > 2 and tab_h > 2:
                fill_top_rounded_rect(tx + 1, tab_y + 1, tw - 2, tab_h - 2, max(1, tab_r - 1), active_fill)
            line_inset = sc(8)
            _gui.fill_rect(tx + line_inset, tab_y + sc(3), max(1, tw - line_inset * 2), max(1, sc(2)), indicator)
            bridge_inset = max(1, sc(2))
            _gui.fill_rect(tx + bridge_inset, cy - sc(1), max(1, tw - bridge_inset * 2), sc(3), active_fill)
            text_y = tab_y + (tab_h - _char_h()) // 2
            fg = COL_TEXT if self.enabled else COL_DISABLED
        else:
            tab_y = ty + (touch_px(2) if TOUCH_MODE else sc(4))
            tab_h = cy - tab_y + (sc(1) if TOUCH_MODE else 0)
            hovered = i == self.hover_tab
            bg = color_blend(inactive_bg, pane_fill, 48 if hovered else 24)
            border = color_blend(inactive_border, bg, 218 if hovered else 202)
            fill_top_rounded_rect(tx, tab_y, tw, tab_h, max(sc(3), tab_r - sc(1)), border)
            if tw > 2 and tab_h > 2:
                fill_top_rounded_rect(tx + 1, tab_y + 1, tw - 2, tab_h - 2, max(1, tab_r - 2), bg)
            text_y = tab_y + (tab_h - _char_h()) // 2
            fg = color_blend(COL_TEXT_SEC, COL_TEXT, 132 if hovered else 96)
        _gui.draw_text(text_x, text_y, _fit_text_width(lbl, tw - 2 * (text_x - tx)),
                       fg, 0, _ui_scale)

    def on_click(self, mx, my):
        if my < self.y + self._tab_strip_h():
            for i in range(len(self._tabs)):
                tx, ty, tw, th = self._tab_rect(i)
                if tx <= mx < tx + tw:
                    self._set_active(i)
                    # Strip changed (active tab / pressed state): repaint
                    # ourselves — with no_click_repaint the dispatcher no
                    # longer does it, and the composite flip set up by
                    # _set_active is consumed by this queued partial.
                    self.invalidate()
                    return
            return
        if 0 <= self.active < len(self._tabs):
            _dispatch_child_pointer_event(self._tabs[self.active][1], mx, my, 'on_click', 'click')

    def on_right_click(self, mx, my):
        if 0 <= self.active < len(self._tabs):
            if my >= self.y + self._tab_strip_h():
                _dispatch_child_pointer_event(self._tabs[self.active][1], mx, my, 'on_right_click', 'right click')

    def on_key(self, code, pressed):
        if not pressed: return
        if code == KEY_LEFT and self._tabs:
            self._set_active((self.active - 1) % len(self._tabs))
        elif code == KEY_RIGHT and self._tabs:
            self._set_active((self.active + 1) % len(self._tabs))

    def on_hover_enter(self, mx, my):
        self.hovered = True
        _prev = self.hover_tab
        if my < self.y + self._tab_strip_h():
            for i in range(len(self._tabs)):
                tx, _ty, tw, _th = self._tab_rect(i)
                if tx <= mx < tx + tw:
                    self.hover_tab = i
                    break
            else:
                self.hover_tab = -1
        else:
            self.hover_tab = -1
        if self.hover_tab == _prev:
            return  # no visual change — don't queue a redraw at all
        # Only the tab buttons change on hover — take the chrome-only path.
        self._chrome_only = True
        self.invalidate()

    def on_hover_leave(self):
        self.hovered   = False
        if self.hover_tab == -1:
            return
        self.hover_tab = -1
        self._chrome_only = True
        self.invalidate()

# ── MenuBar ───────────────────────────────────────────────────────────────────

class MenuBar(Widget):
    """Horizontal menu bar.  Menus open as overlay ListBox dropdowns."""
    HEIGHT = 24

    def __init__(self, x, y, w):
        super().__init__(x, y, w, self.HEIGHT)
        self._menus      = []   # (label, [items], callback)
        self._open_menu  = -1
        self._hover_menu = -1
        self._popup      = None
        self.bg          = WINDOW_BG
        self.fg          = COL_TEXT

    def add_menu(self, label, items, callback=None):
        """items: list of strings (use '-' for separator)."""
        self._menus.append((label, items, callback))
        return len(self._menus) - 1

    def _menu_x(self, i):
        x = self.x + sc(4)
        for j, (lbl, _, _) in enumerate(self._menus):
            w = len(lbl) * _char_w() + sc(16)
            if j == i:
                return x, w
            x += w
        return self.x + sc(4), sc(60)

    def _open(self, i):
        self._close()
        self._open_menu = i
        _, items, cb = self._menus[i]
        mx, mw = self._menu_x(i)
        pop_h  = len(items) * ListBox.ROW_H + sc(4)
        self._popup = ListBox(mx, self.y + self.h,
                              max(mw, sc(120)), pop_h,
                              items=items, callback=self._item_select)
        # A light popup like the dropdown's list: a press outside or ESC
        # closes it (it took every click before and could only be left by
        # choosing an item).
        self._popup.modal = False
        self._popup.dismiss_outside = True
        self._popup._overlay_owner = self
        if _current_app:
            _current_app.push_overlay(self._popup)

    def _close(self):
        popup = self._popup
        self._popup     = None
        self._open_menu = -1
        if popup and _current_app:
            _current_app.pop_overlay(popup)
        self.invalidate()

    def _overlay_removed(self, overlay):
        # The app closed the list (press outside, ESC).
        if overlay is self._popup:
            self._popup     = None
            self._open_menu = -1
            self.invalidate()

    def _item_select(self, lb):
        menu_i = self._open_menu
        item_i = lb.selected
        self._close()
        if 0 <= menu_i < len(self._menus):
            _, items, cb = self._menus[menu_i]
            if cb and 0 <= item_i < len(items) and items[item_i] != '-':
                cb(menu_i, item_i, items[item_i])

    def _menu_at(self, mx):
        for i in range(len(self._menus)):
            bx, bw = self._menu_x(i)
            if bx <= mx < bx + bw:
                return i
        return -1

    def draw(self):
        if not self.visible:
            return
        _gui.fill_rect(self.x, self.y, self.w, self.h, self.bg)
        _gui.draw_hline(self.x, self.y + self.h - 1, self.w, COL_BORDER)
        for i, (lbl, _, _) in enumerate(self._menus):
            mx2, mw = self._menu_x(i)
            if i == self._open_menu:
                _gui.fill_rounded_rect(mx2, self.y, mw, self.h, sc(3), ACCENT)
                _gui.draw_text(mx2 + sc(8), self.y + (self.h - _char_h()) // 2,
                               lbl, WHITE, 0, _ui_scale)
            elif i == self._hover_menu:
                _gui.fill_rounded_rect(mx2, self.y, mw, self.h, sc(3), COL_HOVER)
                _gui.draw_text(mx2 + sc(8), self.y + (self.h - _char_h()) // 2,
                               lbl, COL_TEXT, 0, _ui_scale)
            else:
                _gui.draw_text(mx2 + sc(8), self.y + (self.h - _char_h()) // 2,
                               lbl, self.fg, 0, _ui_scale)

    def on_hover_enter(self, mx, my):
        self.hovered     = True
        self._hover_menu = self._menu_at(mx)
        self.invalidate()

    def on_hover_leave(self):
        self.hovered     = False
        self._hover_menu = -1
        self.invalidate()

    def on_mouse_move(self, mx, my):
        old = self._hover_menu
        self._hover_menu = self._menu_at(mx)
        if self._hover_menu != old:
            self.invalidate()
        # If a menu is open, follow hover to open next menu
        if self._open_menu >= 0 and self._hover_menu >= 0 and self._hover_menu != self._open_menu:
            self._open(self._hover_menu)

    def on_click(self, mx, my):
        i = self._menu_at(mx)
        if i >= 0:
            if self._open_menu == i:
                self._close()
            else:
                self._open(i)
        else:
            self._close()

# ── StatusBar ─────────────────────────────────────────────────────────────────

# degraded-review I-2 (2026-11-27): the persistence indicator.  The texts
# are the kernel's `persistence_policy::indicator` / `session_notice`
# strings (a host test pins them).  The saves themselves are refused in the
# kernel (fs_acl), this only makes the state visible on the display: in
# every window title bar (system chrome, never over the client area) and
# as ONE non-modal toast when a GUI session starts.
_PERSIST_INDICATOR = {1: "STORAGE OFF - NOT SAVED", 2: "REBOOT REQUIRED"}
_PERSIST_NOTICE = {
    1: "Storage OFF: recordings and saves are refused",
    2: "Volume formatted: reboot required",
}
_persist_notice_shown = False


def _persistence_state():
    try:
        return int(_gui.persistence_state())
    except Exception:
        return 0


def _persistence_notice_once(app):
    global _persist_notice_shown
    if _persist_notice_shown:
        return
    msg = _PERSIST_NOTICE.get(_persistence_state())
    if not msg:
        return
    _persist_notice_shown = True
    try:
        Toast(msg, duration_ms=8000, kind="error").show(app)
    except Exception:
        pass


class StatusBar(Widget):
    """Thin status bar with optional panes."""
    HEIGHT = 28

    def __init__(self, x, y, w, text='', bg=None, fg=COL_TEXT_SEC):
        bg = bg if bg is not None else SHELL_THEME["taskbar_bg"]
        super().__init__(x, y, w, self.HEIGHT)
        self._text  = text
        self.bg     = bg
        self.fg     = fg
        self._panes = []   # [text, width]

    @property
    def text(self):
        return self._text

    @text.setter
    def text(self, v):
        s = str(v)
        if s == self._text:
            return
        self._text = s
        self.invalidate()

    def add_pane(self, text, width):
        self._panes.append([str(text), width])

    def set_pane(self, index, text):
        if 0 <= index < len(self._panes):
            s = str(text)
            # sync_status() re-sets every pane on each interaction — skip the
            # redraw when the pane text is unchanged.
            if self._panes[index][0] == s:
                return
            self._panes[index][0] = s
            self.invalidate()

    def draw(self):
        if not self.visible:
            return
        _gui.fill_rect(self.x, self.y, self.w, self.h, self.bg)
        _gui.draw_hline(self.x, self.y, self.w, COL_BORDER)
        ty = self.y + (self.h - _char_h()) // 2
        if self._panes:
            px = self.x + sc(4)
            for txt, pw in self._panes:
                _gui.draw_text(px, ty, _fit_text_width(txt, pw - sc(6)), self.fg, 0, _ui_scale)
                px += pw
                _gui.draw_vline(px - 1, self.y + 2, self.h - 4, COL_BORDER)
        else:
            _gui.draw_text(self.x + sc(4), ty, _fit_text_width(self._text, self.w - sc(8)),
                           self.fg, 0, _ui_scale)

# ── Window ────────────────────────────────────────────────────────────────────

class Window(Widget):
    """Draggable window with title bar, close button, and child widget list."""
    TITLE_H = 40
    BORDER  = 1
    opaque_rect = True  # border fill + title bar + client area cover the rect

    def __init__(self, x, y, w, h, title='Window',
                 resizable=False, on_close=None):
        super().__init__(x, y, w, h)
        # draw() covers the whole rect opaquely (border fill + title bar +
        # client), so dialog/window content can partial-redraw in place.
        self.bg         = WINDOW_BG
        self.title      = title
        self.children   = []
        self.active     = True
        self.resizable  = resizable
        self.on_close   = on_close
        self._min_w     = 120
        self._min_h     = 60
        self._saved_geom = None  # (x, y, w, h) before maximize

    def add(self, widget):
        widget._parent = self
        self.children.append(widget)

    def remove(self, widget):
        if widget in self.children:
            self.children.remove(widget)

    def _move_children_by(self, dx, dy):
        _shift_widget_children(self, dx, dy)

    def move(self, x, y):
        dx = x - self.x
        dy = y - self.y
        if dx == 0 and dy == 0:
            return
        super().move(x, y)
        self._move_children_by(dx, dy)

    def client_origin(self):
        return (self.x + sc(self.BORDER),
                self.y + sc(self.BORDER) + self.TITLE_H)

    def client_size(self):
        return (self.w - sc(self.BORDER) * 2,
                self.h - sc(self.BORDER) * 2 - self.TITLE_H)

    def focusable_children(self):
        children = []
        for child in self.children:
            if child.focusable and child.visible and child.enabled:
                children.append(child)
        return children

    def _close_btn_rect(self):
        btn_s = sc(30)
        tb_x  = self.x + sc(self.BORDER)
        tb_y  = self.y + sc(self.BORDER)
        tb_w  = self.w - sc(self.BORDER) * 2
        bx    = tb_x + tb_w - btn_s - sc(4)
        by    = tb_y + (self.TITLE_H - btn_s) // 2
        return bx, by, btn_s, btn_s

    def _close_hit(self, mx, my):
        """The close button as a finger hits it: at least TOUCH_MIN_PX
        wide and the whole height of the title bar."""
        bx, by, bs, _ = self._close_btn_rect()
        tb_x, tb_y, tb_w, tb_h = self._titlebar_rect()
        if not TOUCH_MODE:
            return bx <= mx < bx + bs and by <= my < by + bs
        hw = max(bs, TOUCH_MIN_PX)
        x1 = tb_x + tb_w
        return x1 - hw - sc(4) <= mx < x1 and tb_y <= my < tb_y + tb_h

    def _titlebar_rect(self):
        return (self.x + sc(self.BORDER), self.y + sc(self.BORDER),
                self.w - sc(self.BORDER) * 2, self.TITLE_H)

    def draw(self):
        if not self.visible:
            return
        # Layered shadow for depth. Skipped during partial passes: the
        # shadow blends OVER pixels outside the rect and would accumulate
        # darkening on repeated in-place redraws (geometry unchanged).
        if not in_partial_redraw():
            _gui.draw_shadow(self.x + 4, self.y + 6, self.w, self.h, 4, 6)
            _gui.draw_shadow(self.x + 2, self.y + 2, self.w, self.h, 2, 3)
        # Window border
        bc = COL_BORDER_ACTIVE if self.active else COL_BORDER
        _gui.fill_rect(self.x, self.y, self.w, self.h, bc)
        # Title bar with gradient
        tb_x, tb_y, tb_w, tb_h = self._titlebar_rect()
        if self.active:
            _gui.fill_gradient_v(tb_x, tb_y, tb_w, tb_h, COL_TITLE_ACTIVE_TOP, COL_TITLE_ACTIVE_BOT)
            # Accent highlight line along top edge
            _gui.fill_rect(tb_x, tb_y, tb_w, sc(2), ACCENT)
            title_fg = COL_TITLE_TEXT_ACTIVE
        else:
            _gui.fill_gradient_v(tb_x, tb_y, tb_w, tb_h, COL_TITLE_INACTIVE_TOP, COL_TITLE_INACTIVE_BOT)
            title_fg = COL_TITLE_TEXT_INACTIVE
        # Rounded close button
        bx, by, bs, _ = self._close_btn_rect()
        _gui.draw_text(tb_x + sc(12), tb_y + (tb_h - _char_h()) // 2,
                       _fit_text_width(self.title, bx - sc(8) - (tb_x + sc(12))),
                       title_fg, 0, _ui_scale)
        # Persistence indicator (2026-11-27): right of the title, left of
        # the close button, only when it fits without touching the title.
        _plabel = _PERSIST_INDICATOR.get(_persistence_state())
        if _plabel:
            # Display widths (degraded final review m-6, 2026-11-27): a CJK or
            # emoji title advances two cells per glyph; len() under-measured
            # it and the chip could overlap the title.
            _pw = _text_width(_plabel, _ui_scale) + sc(16)
            _px = bx - _pw - sc(8)
            if _px > tb_x + sc(12) + _text_width(self.title, _ui_scale) + sc(12):
                _ph = tb_h - sc(12)
                _gui.fill_rounded_rect(_px, tb_y + sc(6), _pw, _ph, sc(5), 0xFFD32F2F)
                _gui.draw_text(_px + sc(8), tb_y + (tb_h - _char_h()) // 2, _plabel, 0xFFFFFFFF, 0, _ui_scale)
        app  = _current_app
        cmx  = app._mx if app else 0
        cmy  = app._my if app else 0
        close_hover = (bx <= cmx < bx + bs and by <= cmy < by + bs)
        close_bg = COL_CLOSE_HOVER if close_hover else COL_CLOSE_BG
        cr = bs // 4
        _gui.fill_rounded_rect(bx, by, bs, bs, cr, close_bg)
        # Draw × glyph (2px thick cross)
        m = sc(8)
        for d in range(bs - m * 2):
            _gui.fill_rect(bx + m + d, by + m + d, 2, 2, COL_TITLE_TEXT_ACTIVE)
            _gui.fill_rect(bx + bs - m - d - 2, by + m + d, 2, 2, COL_TITLE_TEXT_ACTIVE)
        # Client area
        cx, cy = self.client_origin()
        cw, ch = self.client_size()
        _gui.fill_rect(cx, cy, cw, ch, COL_WIN_BG)
        for child in self.children:
            _draw_child(child)  # cached: only changed leaves re-render
        if self.resizable:
            rx = self.x + self.w - sc(12)
            ry = self.y + self.h - sc(12)
            for i in range(3):
                _gui.draw_hline(rx + i * sc(3), ry + i * sc(3), sc(3), COL_BORDER)

    def on_click(self, mx, my):
        if self._close_hit(mx, my):
            self.visible = False
            if self.on_close:
                _safe_invoke_callback(self, self.on_close, 'window close callback', self)
            return
        _dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click', reverse=True)

    def on_right_click(self, mx, my):
        _dispatch_child_pointer_event(self.children, mx, my, 'on_right_click', 'right click', reverse=True)

    def on_drag(self, mx, my, ox, oy):
        if oy < sc(self.BORDER) + self.TITLE_H:
            # Drag title bar → move window
            self.move(mx - ox, my - oy)
        elif self.resizable:
            grip_x = self.w - sc(16)
            grip_y = self.h - sc(16)
            if ox >= grip_x and oy >= grip_y:
                # Drag resize grip
                self.resize(max(self._min_w, mx - self.x),
                            max(self._min_h, my - self.y))

    def on_double_click(self, mx, my):
        """Double-click title bar → toggle maximize."""
        _, tb_y, _, tb_h = self._titlebar_rect()
        if tb_y <= my < tb_y + tb_h:
            app = _current_app
            if app:
                self.toggle_maximize(app._screen_w, app._screen_h)

    def toggle_maximize(self, screen_w, screen_h):
        if self._saved_geom:
            x, y, w, h = self._saved_geom
            self._saved_geom = None
            self.move(x, y)
            self.resize(w, h)
        else:
            self._saved_geom = (self.x, self.y, self.w, self.h)
            self.move(0, 0)
            self.resize(screen_w, screen_h)

# ── Dialog ────────────────────────────────────────────────────────────────────

class Dialog(Window):
    """Modal dialog.  Push/pop from the overlay stack.  Grabs keyboard focus."""

    def __init__(self, x, y, w, h, title, app=None, on_close=None):
        super().__init__(x, y, w, h, title, on_close=on_close)
        self._app = app or _current_app

    def show(self):
        self.visible = True
        if self._app:
            self._app.push_overlay(self)

    def draw(self):
        if not self.visible:
            return
        if self._app:
            sw = self._app._screen_w
            sh = self._app._screen_h
            overlays = getattr(self._app, '_overlays', None)
            # Backdrop dims the WHOLE screen by blending — draw it only on
            # full passes; a partial re-dim would accumulate every redraw.
            if (not overlays or overlays[-1] is self) and not in_partial_redraw():
                draw_modal_backdrop(0, 0, sw, sh, focus_rect=(self.x, self.y, self.w, self.h), accent=ACCENT)
        super().draw()

    def close(self):
        self.visible = False
        if self._app:
            self._app.pop_overlay(self)
        if self.on_close:
            _safe_invoke_callback(self, self.on_close, 'dialog close callback', self)

    def on_click(self, mx, my):
        if self._close_hit(mx, my):
            self.close()
            return
        _dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click', reverse=True)

    def on_key(self, code, pressed):
        if pressed and code == KEY_ESC:
            self.close()


class MessageBox(Dialog):
    """Simple modal message box with a message label and an OK button."""

    def __init__(self, title='Message', message='', app=None, on_close=None,
                 ok_label='OK', w=360, h=176):
        app = app or _current_app
        sw = app._screen_w if app else 800
        sh = app._screen_h if app else 600
        w = min(max(sc(220), w), max(sc(220), sw - sc(24)))
        h = max(sc(132), h)
        # The box grows with its message, up to the screen: the message was
        # one line cut with '...' before (about 23 characters at 1080p).
        pad = sc(16)
        btn_h = max(sc(40), touch_px(TOUCH_MIN_TARGET))
        line_h = _char_h() + sc(4)
        chrome = sc(self.BORDER) * 2 + self.TITLE_H + sc(16) + sc(12) + btn_h + sc(16)
        label_w = max(sc(120), w - sc(self.BORDER) * 2 - pad * 2)
        want = len(_wrap_text(message, label_w))
        h = min(max(h, chrome + want * line_h), max(sc(132), sh - sc(24)))
        x = max(sc(12), (sw - w) // 2)
        y = max(sc(12), (sh - h) // 2)
        super().__init__(x, y, w, h, title, app=app, on_close=on_close)
        self._message = ''
        self._line_labels = []

        cx, cy = self.client_origin()
        cw, ch = self.client_size()
        self._line_h = line_h
        self._max_lines = max(1, (ch - sc(16) - sc(12) - btn_h - sc(16)) // line_h)
        self._message_label = Label(cx + pad, cy + sc(16), '', w=label_w)
        self.add(self._message_label)

        btn_w = max(sc(96), min(sc(140), cw - pad * 2))
        btn_x = cx + (cw - btn_w) // 2
        btn_y = cy + ch - btn_h - sc(16)
        self._ok_button = Button(btn_x, btn_y, btn_w, btn_h, ok_label,
                                 callback=lambda _b: self.close())
        self.add(self._ok_button)
        self.set_message(message)

    def set_message(self, message):
        self._message = str(message)
        first = self._message_label
        lines = _wrap_text(self._message, first.w, self._max_lines)
        for lb in self._line_labels:
            self.remove(lb)
        self._line_labels = []
        first.text = lines[0] if lines else ''
        for i in range(1, len(lines)):
            lb = Label(first.x, first.y + i * self._line_h, lines[i], w=first.w)
            self._line_labels.append(lb)
            self.add(lb)
        self.invalidate()

    def lines(self):
        """The message as it is shown, line by line."""
        return [self._message_label.text] + [lb.text for lb in self._line_labels]

    def show_message(self, message=None):
        if message is not None:
            self.set_message(message)
        self.show()

    def __getattr__(self, name):
        if name == 'message' or name == 'text' or name == 'value':
            return self._message
        raise AttributeError(name)

    def __setattr__(self, name, value):
        if name == 'message' or name == 'text' or name == 'value':
            if hasattr(self, '_message_label'):
                self.set_message(value)
                return
            name = '_message'
        super().__setattr__(name, value)

# ── ContextMenu ───────────────────────────────────────────────────────────────

class ContextMenu:
    """Popup menu that opens at a specific position and closes when an item
    is selected or the user clicks outside."""

    ITEM_H = 28
    ROW_PX = 28   # a row in pixels; set by _apply_touch_metrics
    # draw() paints a shadow outside the rect (see Toast.overlay_pad).
    overlay_pad = 6
    PAD    = 6
    MIN_W  = 140

    def __init__(self, items, on_select=None):
        """*items* is a list of strings (or ``"-"`` for a separator).
        *on_select(index, label)* is called when a non-separator item is picked.
        """
        self.items     = list(items)
        self.on_select = on_select
        self.x = 0
        self.y = 0
        self.w = 0
        self.h = 0
        self.hover_idx = -1
        self.visible   = False
        self._app      = None
        # A light popup: a press outside or ESC closes it.
        self.modal     = False
        self.dismiss_outside = True

    def open(self, x, y, app):
        """Show the context menu at (*x*, *y*)."""
        self._app = app
        cw = sc(self.MIN_W)
        for it in self.items:
            tw = len(it) * _char_w() + sc(24)
            if tw > cw:
                cw = tw
        count = len(self.items)
        self.w = cw
        self.h = count * self.ROW_PX + sc(self.PAD) * 2
        sw = getattr(app, '_screen_w', None) or getattr(app, 'w', 800)
        sh = getattr(app, '_screen_h', None) or getattr(app, 'h', 600)
        self.x = min(x, max(0, sw - self.w))
        self.y = min(y, max(0, sh - self.h))
        self.visible = True
        self.hover_idx = -1
        app.push_overlay(self)

    def close(self):
        self.visible = False
        if self._app:
            self._app.pop_overlay(self)

    def draw(self):
        if not self.visible:
            return
        _gui.draw_shadow(self.x + 2, self.y + 2, self.w, self.h, 2, 3)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, sc(6), COL_WIN_BG)
        draw_rect(self.x, self.y, self.w, self.h, COL_BORDER)
        item_h = self.ROW_PX
        pad    = sc(self.PAD)
        for i, item in enumerate(self.items):
            iy = self.y + pad + i * item_h
            if item == "-":
                _gui.fill_rect(self.x + sc(8), iy + item_h // 2,
                               self.w - sc(16), 1, COL_BORDER)
                continue
            if i == self.hover_idx:
                _gui.fill_rounded_rect(self.x + sc(4), iy,
                                       self.w - sc(8), item_h, sc(4), ACCENT)
                _gui.draw_text(self.x + sc(12),
                               iy + (item_h - _char_h()) // 2, item, WHITE, 0, _ui_scale)
            else:
                _gui.draw_text(self.x + sc(12),
                               iy + (item_h - _char_h()) // 2, item, COL_TEXT, 0, _ui_scale)

    def on_mouse_move(self, mx, my):
        if not self.visible:
            return
        old = self.hover_idx
        self.hover_idx = -1
        item_h = self.ROW_PX
        pad    = sc(self.PAD)
        for i, item in enumerate(self.items):
            if item == "-":
                continue
            iy = self.y + pad + i * item_h
            if (self.x <= mx < self.x + self.w and
                    iy <= my < iy + item_h):
                self.hover_idx = i
                break
        if self.hover_idx != old and self._app:
            self._app.invalidate()

    def on_click(self, mx, my):
        if not self.visible:
            return
        item_h = self.ROW_PX
        pad    = sc(self.PAD)
        for i, item in enumerate(self.items):
            if item == "-":
                continue
            iy = self.y + pad + i * item_h
            if (self.x <= mx < self.x + self.w and
                    iy <= my < iy + item_h):
                self.close()
                if self.on_select:
                    self.on_select(i, item)
                return
        self.close()

    def hit_test(self, mx, my):
        return (self.visible and self.x <= mx < self.x + self.w
                and self.y <= my < self.y + self.h)

# ── MultiLineText ─────────────────────────────────────────────────────────────

class MultiLineText(Widget):
    focus_visual_on_click = True  # caret/border feedback needed for typing
    """A basic multi-line text editor with cursor, scrolling, and selection."""

    LINE_H = 18

    def __init__(self, x, y, w, h, text="", **kw):
        super().__init__(x, y, w, h)
        # Without this no key ever reached it: keys go to the focused widget.
        self.focusable   = True
        self.lines       = text.split("\n") if text else [""]
        self.cursor_row  = 0
        self.cursor_col  = 0
        self.scroll_row  = 0
        self.on_change   = kw.get("on_change", None)
        self._focused    = False
        self._pad        = sc(6)
        self._line_num_w = sc(32)
        # Declare bg/fg so hasattr/getattr(editor,'bg') succeeds instead of
        # falling through to the AttributeError path that leaked an
        # mp_load_method_protected nlr frame (board: NLR_SKEW .../attr=bg|fg
        # from refresh_header's hasattr(notes_editor,"bg")). Present as real
        # attributes; themers can set them.
        self.bg          = COL_INPUT_BG
        self.fg          = COL_TEXT

    @property
    def text(self):
        return "\n".join(self.lines)

    @text.setter
    def text(self, value):
        s = str(value)
        self.lines = s.split("\n") if s else [""]
        self.cursor_row = min(self.cursor_row, len(self.lines) - 1)
        self.cursor_col = min(self.cursor_col, len(self.lines[self.cursor_row]))
        self._clamp_scroll()
        self.invalidate()

    def set_text(self, value):
        self.text = value

    # Alias so LLM-generated code using .value works.
    def __getattr__(self, name):
        if name == 'value':
            return self.text
        raise AttributeError(name)

    def __setattr__(self, name, value):
        if name == 'value':
            name = 'text'
        super().__setattr__(name, value)

    def _visible_lines(self):
        return max(1, (self.h - self._pad * 2) // sc(self.LINE_H))

    def _clamp_scroll(self):
        vis = self._visible_lines()
        if self.cursor_row < self.scroll_row:
            self.scroll_row = self.cursor_row
        elif self.cursor_row >= self.scroll_row + vis:
            self.scroll_row = self.cursor_row - vis + 1
        if self.scroll_row < 0:
            self.scroll_row = 0

    def draw(self):
        if not self.visible:
            return
        bg       = COL_WIN_BG if self._focused else COL_INPUT_BG
        border_c = ACCENT if self._focused else COL_BORDER
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, sc(4), border_c)
        if self.w > 2 and self.h > 2:
            _gui.fill_rounded_rect(self.x + 1, self.y + 1, self.w - 2, self.h - 2,
                                   max(1, sc(4) - 1), bg)

        vis = self._visible_lines()
        tx = self.x + self._pad + self._line_num_w
        ty = self.y + self._pad
        line_h = sc(self.LINE_H)
        for vi in range(vis):
            row = self.scroll_row + vi
            if row >= len(self.lines):
                break
            ly = ty + vi * line_h
            # Line number
            num_str = str(row + 1)
            _gui.draw_text(self.x + self._pad, ly, num_str, COL_TEXT_SEC, 0, _ui_scale)
            # Separator
            _gui.fill_rect(self.x + self._pad + self._line_num_w - sc(4),
                           self.y + self._pad, 1,
                           self.h - self._pad * 2, COL_BORDER)
            # Text
            room = self.x + self.w - sc(10) - tx
            _gui.draw_text(tx, ly, _fit_text_width(self.lines[row], room), COL_TEXT, 0, _ui_scale)
            # Cursor
            if self._focused and row == self.cursor_row:
                cx = tx + _text_width(self.lines[row][:self.cursor_col], text_scale())
                if cx < tx + room:
                    _gui.fill_rect(cx, ly, 2, line_h, ACCENT)

        # Scroll indicator
        if len(self.lines) > vis:
            bar_h = max(sc(8), self.h * vis // len(self.lines))
            bar_y = self.y + self.scroll_row * (self.h - bar_h) // max(1, len(self.lines) - vis)
            _gui.fill_rounded_rect(self.x + self.w - sc(6), bar_y, sc(4), bar_h, sc(2), COL_BORDER)

    def on_click(self, mx, my):
        self._focused = True
        tx = self.x + self._pad + self._line_num_w
        row = self.scroll_row + (my - self.y - self._pad) // sc(self.LINE_H)
        row = max(0, min(row, len(self.lines) - 1))
        col = _index_at_x(self.lines[row], 0, max(0, mx - tx))
        self.cursor_row = row
        self.cursor_col = col

    def on_focus(self):
        self._focused = True
        super().on_focus()

    def on_blur(self):
        # The caret and the accent border go with the focus (they stayed
        # for good: nothing called on_focus_lost).
        self._focused = False
        super().on_blur()

    def on_focus_lost(self):
        self.on_blur()

    def on_key(self, code, pressed):
        if not pressed or not self._focused or not self.enabled:
            return
        line = self.lines[self.cursor_row]

        # Ctrl shortcuts (Ctrl+A/C/V)
        if _ctrl_now():
            global _clipboard
            if code == KEY_A:
                self.cursor_row = len(self.lines) - 1
                self.cursor_col = len(self.lines[self.cursor_row])
                self._clamp_scroll()
                return
            elif code == KEY_C:
                _clipboard = self.text
                return
            elif code == KEY_V:
                paste = _clipboard
                for ch in paste:
                    if ch == '\n':
                        before = self.lines[self.cursor_row][:self.cursor_col]
                        after  = self.lines[self.cursor_row][self.cursor_col:]
                        self.lines[self.cursor_row] = before
                        self.lines.insert(self.cursor_row + 1, after)
                        self.cursor_row += 1
                        self.cursor_col = 0
                    else:
                        cur = self.lines[self.cursor_row]
                        self.lines[self.cursor_row] = cur[:self.cursor_col] + ch + cur[self.cursor_col:]
                        self.cursor_col += 1
                self._clamp_scroll()
                if self.on_change:
                    _safe_invoke_callback(self, self.on_change, 'text area change callback', self)
                return

        if code == KEY_BACKSPACE:
            if self.cursor_col > 0:
                at = _cp_prev(line, self.cursor_col)
                self.lines[self.cursor_row] = line[:at] + line[self.cursor_col:]
                self.cursor_col = at
            elif self.cursor_row > 0:
                prev = self.lines[self.cursor_row - 1]
                self.cursor_col = len(prev)
                self.lines[self.cursor_row - 1] = prev + line
                self.lines.pop(self.cursor_row)
                self.cursor_row -= 1
        elif code == KEY_ENTER:
            before = line[:self.cursor_col]
            after  = line[self.cursor_col:]
            self.lines[self.cursor_row] = before
            self.lines.insert(self.cursor_row + 1, after)
            self.cursor_row += 1
            self.cursor_col = 0
        elif code == KEY_LEFT:
            if self.cursor_col > 0:
                self.cursor_col = _cp_prev(line, self.cursor_col)
            elif self.cursor_row > 0:
                self.cursor_row -= 1
                self.cursor_col = len(self.lines[self.cursor_row])
        elif code == KEY_RIGHT:
            if self.cursor_col < len(line):
                self.cursor_col = _cp_next(line, self.cursor_col)
            elif self.cursor_row < len(self.lines) - 1:
                self.cursor_row += 1
                self.cursor_col = 0
        elif code == KEY_UP:
            if self.cursor_row > 0:
                self.cursor_row -= 1
                self.cursor_col = min(self.cursor_col, len(self.lines[self.cursor_row]))
        elif code == KEY_DOWN:
            if self.cursor_row < len(self.lines) - 1:
                self.cursor_row += 1
                self.cursor_col = min(self.cursor_col, len(self.lines[self.cursor_row]))
        elif code == KEY_HOME:
            self.cursor_col = 0
        elif code == KEY_END:
            self.cursor_col = len(line)
        else:
            shift = _shift_now()
            caps  = (_current_app.caps_lock if _current_app else False)
            ch = key_to_char(code, shift, caps)
            if ch:
                self.lines[self.cursor_row] = line[:self.cursor_col] + ch + line[self.cursor_col:]
                self.cursor_col += 1
        # Up / Down may land inside a character of the other line.
        now = self.lines[self.cursor_row]
        while self.cursor_col > 0 and not _cp_start(now, self.cursor_col):
            self.cursor_col -= 1
        self._clamp_scroll()
        if self.on_change:
            _safe_invoke_callback(self, self.on_change, 'text area change callback', self)

# ── Toast ─────────────────────────────────────────────────────────────────────

class Toast:
    """Auto-dismissing notification that slides in from the bottom-right."""
    focusable = False
    enabled   = True
    # Inline (light) overlay: push draws it over the live scene, pop restores
    # the covered rect from the scene snapshot — no ~500 ms full-scene redraw
    # per notification (was the board's dominant ovl-push cost per action).
    modal     = False
    # draw() paints a drop shadow at +2 px offset with blur 3 — beyond the
    # standard sc(3) inline-restore margin at scale 1. Extra logical margin
    # for pop_overlay's restore rect so no shadow sliver survives.
    overlay_pad = 6
    # Empty tooltip so _check_tooltip's `self._hovered.tooltip` access is
    # safe when the cursor hovers a Toast overlay.  Without this, hovering
    # over a Toast raised AttributeError that propagated through ~7
    # mp_execute_bytecode frames and crashed the VM (EC=0x25).
    tooltip   = ''

    def __init__(self, message, duration_ms=3000, kind="info"):
        self.message     = message
        self.duration_ms = duration_ms
        self.kind        = kind  # "info", "success", "warning", "error"
        self.visible     = False
        self._start_tick = 0
        self._app        = None
        self.w           = max(sc(200), len(message) * _char_w() + sc(40))
        self.h           = sc(40)
        self.x           = 0
        self.y           = 0

    def show(self, app, x=None, y=None):
        # Callers needing a custom position MUST pass it here (not adjust
        # x/y after show): the inline overlay path draws at push time and
        # restores exactly the pushed rect on pop.
        self._app = app
        sw = getattr(app, '_screen_w', None) or getattr(app, 'w', 800)
        sh = getattr(app, '_screen_h', None) or getattr(app, 'h', 600)
        # Never wider than the screen: the start of a long message was off
        # the left edge.  draw() cuts the text to the width.
        self.w = min(max(sc(200), _text_width(self.message, text_scale()) + sc(40)),
                     max(sc(120), sw - sc(32)))
        self.x = (sw - self.w - sc(16)) if x is None else int(x)
        self.y = (sh - self.h - sc(60)) if y is None else int(y)
        # Single-active policy: dismiss any other Toast already in the
        # overlay stack so successive notifications don't pile up.  Done
        # before push_overlay so the new toast lands in a clean slot.
        try:
            existing_toasts = []
            for ov in app._overlays:
                if isinstance(ov, Toast) and ov is not self:
                    existing_toasts.append(ov)
            for ov in existing_toasts:
                try:
                    ov.visible = False
                    app.pop_overlay(ov)
                except Exception:
                    pass
        except Exception:
            pass
        self.visible = True
        self._start_tick = ticks_ms()
        app.push_overlay(self)
        # One-shot expiry timer: the draw()-time expiry below only runs on
        # FULL redraws, and interaction no longer forces those — without a
        # timer an expired toast lingered on screen indefinitely (and its
        # deadline was invisible to the idle doze budget, which scans
        # timers). pop_overlay is idempotent, so timer + draw-time expiry
        # coexisting is safe.
        try:
            app.add_timer(Timer(self.duration_ms, self._expire, repeat=False))
        except Exception:
            pass

    def _expire(self, _timer):
        if self.visible and self._app is not None:
            self.visible = False
            self._app.pop_overlay(self)
        return False

    def draw(self):
        if not self.visible:
            return
        elapsed = ticks_ms() - self._start_tick
        if elapsed > self.duration_ms:
            self.visible = False
            if self._app:
                self._app.pop_overlay(self)
            return
        bg_map = {
            "info":    ACCENT,
            "success": SHELL_THEME["success"],
            "warning": SHELL_THEME["warning"],
            "error":   SHELL_THEME["error"],
        }
        bg = bg_map.get(self.kind, ACCENT)
        _gui.draw_shadow(self.x + 2, self.y + 2, self.w, self.h, 2, 3)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, sc(8), bg)
        # White on the warning and error colours was 1.7:1 and 3.1:1.
        fg = BLACK if self.kind in ("warning", "error") else WHITE
        _gui.draw_text(self.x + sc(16), self.y + (self.h - _char_h()) // 2,
                       _fit_text_width(self.message, self.w - sc(32)), fg, 0, _ui_scale)

    def hit_test(self, mx, my):
        return (self.visible and self.x <= mx < self.x + self.w
                and self.y <= my < self.y + self.h)

    def on_click(self, mx, my):
        self.visible = False
        if self._app:
            self._app.pop_overlay(self)

# ── Timer ─────────────────────────────────────────────────────────────────────

class Timer:
    """Periodic or one-shot callback timer.

    Usage:
        t = gui.Timer(500, lambda t: app.invalidate(), repeat=True)
        app.add_timer(t)
    """
    def __init__(self, interval_ms, callback, repeat=True):
        self.interval_ms = interval_ms
        self.callback    = callback
        self.repeat      = repeat
        self._next       = ticks_ms() + interval_ms
        self.active      = True

    def _check(self, now):
        """Fire if due; returns True when the app should redraw."""
        if not self.active:
            return False
        if ticks_diff(now, self._next) >= 0:
            redraw = _safe_invoke_callback(self, self.callback, 'timer callback', self)
            if self.repeat:
                self._next = now + self.interval_ms
            else:
                self.active = False
            return redraw is not False
        return False

    def stop(self):
        self.active = False

    def restart(self):
        self.active = True
        self._next = ticks_ms() + self.interval_ms

    def reset(self):
        self._next = ticks_ms() + self.interval_ms


def _apply_touch_metrics():
    """Update widget class metrics after touch/scale profile changes."""
    s = _ui_scale
    if TOUCH_MODE:
        CheckBox.BOX      = touch_px(16) * s
        RadioButton.DOT   = touch_px(16) * s
        Slider.THUMB      = touch_px(14) * s
        SpinBox.BTN_W     = touch_px(20) * s
        # Nothing a finger must hit is under TOUCH_MIN_PX on any screen
        # (at 640x480 a list row was 20 px, the scroll bar 18, the title
        # bar with its close button 26).  The scroll bar stays narrower:
        # a list is scrolled by dragging its rows.
        m = TOUCH_MIN_PX
        ScrollBar.BTN     = max(touch_px(18) * s, 32)
        ListBox.ROW_H     = max(touch_px(20) * s, m)
        Table.HEADER_H    = touch_px(20) * s
        Table.ROW_H       = max(touch_px(20) * s, m)
        Dropdown.ARROW_W  = touch_px(18) * s
        StatusBar.HEIGHT  = touch_px(20) * s
        Window.TITLE_H    = max(touch_px(26) * s, m)
        MenuBar.HEIGHT    = max(touch_px(24) * s, m, _char_h() + sc(8))
        ContextMenu.ROW_PX = max(sc(ContextMenu.ITEM_H), m)
    else:
        CheckBox.BOX      = 16 * s
        RadioButton.DOT   = 16 * s
        Slider.THUMB      = 12 * s
        SpinBox.BTN_W     = 20 * s
        ScrollBar.BTN     = 16 * s
        ListBox.ROW_H     = 20 * s
        Table.HEADER_H    = 24 * s
        Table.ROW_H       = 22 * s
        Dropdown.ARROW_W  = 20 * s
        StatusBar.HEIGHT  = 22 * s
        Window.TITLE_H    = 30 * s
        # 24 px at every scale cut the 32 px text from 720p up.
        MenuBar.HEIGHT    = max(24 * s, _char_h() + sc(8))
        ContextMenu.ROW_PX = sc(ContextMenu.ITEM_H)


# Module-level (was mis-indented inside _apply_touch_metrics, so a fresh
# import had no global and App.run_background() hit NameError; 2026-11-05).
_background_apps = []

# ── App ───────────────────────────────────────────────────────────────────────

# ── Mouse cursor bitmap (12×18, matches native wm.rs) ───────────────────────
# 0=transparent, 1=outline, 2=fill, 3=accent edge
_CURSOR_W = 12
_CURSOR_H = 18
_CURSOR = [
    [1,0,0,0,0,0,0,0,0,0,0,0],
    [1,1,0,0,0,0,0,0,0,0,0,0],
    [1,2,1,0,0,0,0,0,0,0,0,0],
    [1,2,3,1,0,0,0,0,0,0,0,0],
    [1,2,2,3,1,0,0,0,0,0,0,0],
    [1,2,2,2,3,1,0,0,0,0,0,0],
    [1,2,2,2,2,3,1,0,0,0,0,0],
    [1,2,2,2,2,2,3,1,0,0,0,0],
    [1,2,2,2,2,2,2,3,1,0,0,0],
    [1,2,2,2,2,2,2,2,3,1,0,0],
    [1,2,2,2,2,2,2,2,2,3,1,0],
    [1,2,2,2,2,2,2,2,2,2,1,0],
    [1,2,2,2,2,2,1,1,1,1,1,0],
    [1,2,2,2,1,2,1,0,0,0,0,0],
    [1,2,2,1,0,1,2,1,0,0,0,0],
    [1,2,1,0,0,1,2,1,0,0,0,0],
    [1,1,0,0,0,0,1,2,1,0,0,0],
    [0,0,0,0,0,0,0,1,0,0,0,0],
]
_CUR_OUTLINE = 0xFF121824
_CUR_FILL    = 0xFFF3F8FF
_CUR_ACCENT  = ACCENT
_CUR_SHADOW  = 0x40000000


class App:
    """Top-level application container.

    Event loop features:
    ─────────────────────────────────────────────────────────────────────────
    Mouse     on_press, on_release, on_click, on_right_click,
              on_double_click (400 ms window), on_drag, on_release,
              on_hover_enter, on_hover_leave
    Keyboard  on_key forwarded to focused widget; Tab/Shift-Tab cycles focus;
              Caps Lock tracked; global shortcuts via add_shortcut()
    Timers    Periodic/one-shot; screen auto-dirties when any timer fires
    Overlays  push_overlay / pop_overlay for popups & dialogs
    Focus     set_focus(), _cycle_focus() with container children support
    Z-order   bring_to_front(), send_to_back()
    Lookup    find(name)
    ─────────────────────────────────────────────────────────────────────────
    """

    def __init__(self, title='NexusAI OS App', bg=DESKTOP, display=0):
        global _current_app
        _current_app   = self
        self.title     = title
        self.bg        = bg
        self._display  = display
        self.widgets   = []
        self._overlays = []
        self._focus    = None
        self._caps     = False
        self._running  = False
        self._dirty    = True
        # Per-widget damage queue: widgets that can repaint their own rect
        # opaquely are redrawn in place via redraw_widgets() (~ms) instead of
        # triggering the full-scene redraw (~0.5 s of interpreter time).
        self._dirty_widgets = []
        self._partial_pass = False
        self._scene_cached = False
        self._timers   = []
        # Drag tracking
        self._drag_wid = None
        self._drag_ox  = 0
        self._drag_oy  = 0
        # Hover tracking
        self._hovered  = None
        # Double-click tracking
        self._dbl_wid  = None
        self._dbl_time = 0
        # Right-click
        self._prev_rbtn = False
        # Long-press tracking
        self._press_time = 0
        self._press_x = 0
        self._press_y = 0
        self._longpress_fired = False
        # Keyboard shortcuts: [(code, ctrl, shift, alt, callback)]
        self._shortcuts = []
        # Tooltip
        self._tip_start = 0
        self._tip_show  = False
        # Last-known mouse coords (updated in redraw, used by Window.draw)
        self._mx = 0
        self._my = 0
        # Screen dimensions (cached once per display to avoid per-frame screen_info calls)
        _gui.set_display(display)
        self._screen_w, self._screen_h = _gui.screen_info()
        set_ui_scale(self._screen_h)
        set_touch_profile(self._screen_w, self._screen_h)
        _apply_touch_metrics()
        # Off by default (owner 2026-12-18): the badge sat over every app's
        # top-right corner.  Set True for the status badge and its panel.
        self.show_gpu_3d_badge = False
        self._gpu_3d_diag_visible = False
        self._gpu_3d_badge_rect = (0, 0, 0, 0)
        self._fault_count = 0
        self._fault_banner_title = ''
        self._fault_banner_detail = ''
        self._fault_banner_tick = 0
        self._fault_banner_ms = 4200
        self._on_screen_resize = None
        self._loop_prepared = False
        self._prev_mx = 0
        self._prev_my = 0
        self._prev_btn = 0
        self._last_frame = 0
        self._last_input_tick = 0

    def _native_cursor_overlay_enabled(self):
        return _NATIVE_CURSOR_OVERLAY

    def _move_native_cursor_overlay(self, mx, my):
        if not _NATIVE_CURSOR_OVERLAY:
            return False
        if _NATIVE_CURSOR_MOVE is not None:
            _NATIVE_CURSOR_MOVE(mx, my, _ui_scale)
        else:
            _gui.cursor_overlay_move(mx, my, _ui_scale)
        return True

    def _reset_native_cursor_overlay(self):
        if not _NATIVE_CURSOR_OVERLAY:
            return False
        _gui.cursor_overlay_reset()
        return True

    def _clear_native_cursor_overlay(self):
        if not _NATIVE_CURSOR_OVERLAY:
            return False
        _gui.cursor_overlay_clear()
        return True

    def set_screen_resize_handler(self, callback):
        """Register callback(sw, sh, old_sw, old_sh) for runtime resolution changes."""
        self._on_screen_resize = callback

    def _sync_display_metrics(self):
        """Refresh cached display metrics; return True when resolution changed."""
        global _SCREEN_BOUNDS_CACHE
        _gui.set_display(self._display)
        sw, sh = _gui.screen_info()
        if sw < 1 or sh < 1:
            return False
        # Keep the module-level mouse-clamp cache in step (same 250 ms cadence).
        _SCREEN_BOUNDS_CACHE = (sw, sh)
        if sw == self._screen_w and sh == self._screen_h:
            return False

        old_sw = self._screen_w
        old_sh = self._screen_h
        self._screen_w = sw
        self._screen_h = sh

        set_ui_scale(sh)
        set_touch_profile(sw, sh)
        _apply_touch_metrics()
        self._dirty = True

        cb = self._on_screen_resize
        if cb:
            try:
                cb(sw, sh, old_sw, old_sh)
            except Exception as exc:
                self._report_fault('screen resize', exc)
        return True

    def _widget_label(self, widget):
        if widget is None:
            return 'app'
        try:
            name = getattr(widget, 'name', '')
            if name:
                return str(name)
        except Exception:
            pass
        try:
            return widget.__class__.__name__
        except Exception:
            return 'widget'

    def _fault_text(self, exc):
        try:
            text = str(exc)
        except Exception:
            text = ''
        return text if text else 'runtime error'

    def _log_fault(self, prefix, exc):
        detail = self._fault_text(exc)
        try:
            print(prefix + ': ' + detail)
        except Exception:
            pass
        try:
            import sys as _sys
            try:
                _sys.print_exception(exc, _sys.stdout)
            except Exception:
                try:
                    _sys.print_exception(exc)
                except Exception:
                    pass
        except Exception:
            pass
        return detail

    def _show_fault_banner(self, title, detail=''):
        self._fault_banner_title = str(title)
        self._fault_banner_detail = str(detail) if detail else ''
        self._fault_banner_tick = ticks_ms()
        self._dirty = True

    def _quarantine_widget(self, widget, hide=False):
        if widget is None:
            return
        if widget is self._drag_wid:
            self._drag_wid = None
            self._longpress_fired = False
        if widget is self._hovered:
            self._hovered = None
            self._tip_show = False
        if widget is self._dbl_wid:
            self._dbl_wid = None
        if widget is self._focus:
            try:
                widget.on_blur()
            except Exception:
                pass
            self._focus = None
        try:
            widget.enabled = False
        except Exception:
            pass
        if hide:
            try:
                widget.visible = False
            except Exception:
                pass
        if widget in self._overlays:
            try:
                self._dispose_widget_tree(widget)
            except Exception:
                pass
            try:
                self._overlays.remove(widget)
            except Exception:
                pass

    def _memerr_recover(self):
        """MemoryError containment: collect NOW and report with a constant
        string. The normal fault path ('%'-formatting, banner, quarantine)
        allocates — under MemoryError it raises MemoryError AGAIN, and each
        re-raise unwinds through the VM exception handler, hammering the
        known pystack frame-corruption (FUN_BC_CORRUPT exc=MemoryError → wild
        branch into the gc heap). No formatting, no new objects."""
        try:
            if _gc is not None:
                _gc.collect()
        except BaseException:
            pass
        try:
            self._fault_count += 1
            print('gui MemoryError: collected')
        except BaseException:
            pass

    def _report_fault(self, context, exc, widget=None, hide=False):
        if isinstance(exc, MemoryError):
            self._memerr_recover()
            return None
        label = self._widget_label(widget)
        detail = self._log_fault('gui %s fault in %s' % (context, label), exc)
        self._fault_count += 1
        self._show_fault_banner('Recovered from %s fault in %s' % (context, label), detail)
        if widget is not None:
            self._quarantine_widget(widget, hide=hide)
        return None

    def _safe_widget_call(self, widget, context, method_name, *args):
        if widget is None:
            return None
        try:
            method = getattr(widget, method_name)
        except AttributeError:
            # Some hit targets in mixed widget trees do not implement every
            # callback. Treat missing handlers as optional no-ops.
            return None
        try:
            return method(*args)
        except AttributeError as exc:
            # Some widgets provide partial/aliased attribute surfaces during
            # hover updates. Do not quarantine or spam logs for missing
            # optional hover attributes.
            if context == 'hover enter' or context == 'hover leave':
                return None
            # Defend against _report_fault itself raising — banner/log/
            # quarantine helpers allocate and call FFI; a raise from inside
            # this except handler would propagate into the bytecode VM's
            # exception unwinder (the EC=0x25 / ip=-1 class of fault).
            try:
                self._report_fault(context, exc, widget=widget, hide=(method_name == 'draw'))
            except BaseException:
                pass
            return None
        except KeyboardInterrupt:
            # 2026-09-29 (SVC): operator Ctrl-C (VM hook) — let _step stop the
            # app instead of quarantining the widget that happened to be running.
            raise
        except BaseException as exc:
            # BaseException catches MemoryError, RecursionError, KeyboardInterrupt
            # — none of which should escape the GUI event loop into the VM.
            try:
                self._report_fault(context, exc, widget=widget, hide=(method_name == 'draw'))
            except BaseException:
                pass
            # Keep faults contained to the widget path that failed. Re-raising
            # here crosses into the native bridge and can turn recoverable
            # widget faults into fatal interpreter traps.
            return None

    def _draw_fault_banner(self):
        if not self._fault_banner_title:
            return
        if ticks_diff(ticks_ms(), self._fault_banner_tick) > self._fault_banner_ms:
            self._fault_banner_title = ''
            self._fault_banner_detail = ''
            return
        pad_x = sc(8)
        pad_y = sc(6)
        max_chars = max(20, (self._screen_w - sc(48)) // max(1, _char_w()))
        title = self._fault_banner_title
        detail = self._fault_banner_detail
        if len(title) > max_chars:
            title = title[:max_chars - 3] + '...'
        if detail and len(detail) > max_chars:
            detail = detail[:max_chars - 3] + '...'
        lines = [title]
        if detail:
            lines.append(detail)
        line_h = _char_h() + sc(2)
        text_w = 0
        for line in lines:
            lw = len(line) * _char_w()
            if lw > text_w:
                text_w = lw
        banner_w = min(self._screen_w - sc(16), text_w + pad_x * 2)
        banner_h = line_h * len(lines) + pad_y * 2
        x = sc(8)
        y = self._screen_h - banner_h - sc(34)
        border = color_blend(SHELL_THEME['error'], WINDOW_BG, 72)
        bg = color_blend(WINDOW_BG, SHELL_THEME['error'], 48)
        _gui.fill_rounded_rect(x, y, banner_w, banner_h, sc(6), border)
        if banner_w > 2 and banner_h > 2:
            _gui.fill_rounded_rect(x + 1, y + 1, banner_w - 2, banner_h - 2, sc(5), bg)
        ty = y + pad_y
        for index in range(len(lines)):
            fg = COL_TEXT if index == 0 else COL_TEXT_SEC
            _gui.draw_text(x + pad_x, ty, lines[index], fg, 0, _ui_scale)
            ty += line_h

    def _draw_gpu_3d_badge(self):
        if not self.show_gpu_3d_badge:
            self._gpu_3d_badge_rect = (0, 0, 0, 0)
            return

        text = _GPU_3D_BADGE_TEXT
        pad_x = sc(6)
        pad_y = sc(3)
        badge_w = len(text) * _char_w() + pad_x * 2
        badge_h = _char_h() + pad_y * 2
        x = self._screen_w - badge_w - sc(8)
        y = sc(8)
        self._gpu_3d_badge_rect = (x, y, badge_w, badge_h)

        if _GPU_3D_STATUS_CACHE['feature'] == 'unavailable':
            bg = COL_SEP
            border = COL_BORDER
            fg = COL_TEXT_SEC
        elif _GPU_3D_BADGE_READY:
            bg = rgb(18, 84, 52)
            border = rgb(32, 166, 92)
            fg = WHITE
        else:
            bg = rgb(102, 38, 38)
            border = rgb(208, 74, 74)
            fg = WHITE

        _gui.fill_rounded_rect(x, y, badge_w, badge_h, sc(4), bg)
        _gui.draw_hline(x, y, badge_w, border)
        _gui.draw_hline(x, y + badge_h - 1, badge_w, border)
        _gui.draw_vline(x, y, badge_h, border)
        _gui.draw_vline(x + badge_w - 1, y, badge_h, border)
        _gui.draw_text(x + pad_x, y + pad_y, text, fg, 0, _ui_scale)

    def _draw_gpu_3d_diag_panel(self):
        if not self.show_gpu_3d_badge or not self._gpu_3d_diag_visible:
            return

        lines = [
            'GPU 3D Diagnostics',
            'feature: %s' % _GPU_3D_STATUS_CACHE['feature'],
            'capsets: %d' % _GPU_3D_STATUS_CACHE['capsets'],
            'guest_submit: %s' % ('1' if _GPU_3D_STATUS_CACHE['guest_submit'] else '0'),
            'resource_path: %s' % ('1' if _GPU_3D_STATUS_CACHE['resource_path'] else '0'),
            'virgl_capset: %d' % _GPU_3D_STATUS_CACHE['virgl_capset'],
            'virgl_version: %d' % _GPU_3D_STATUS_CACHE['virgl_version'],
            'virgl_size: %d' % _GPU_3D_STATUS_CACHE['virgl_size'],
            'hint: click badge to close',
        ]

        pad_x = sc(8)
        pad_y = sc(6)
        line_h = _char_h() + sc(2)
        text_w = 0
        for line in lines:
            line_w = len(line) * _char_w()
            if line_w > text_w:
                text_w = line_w

        panel_w = text_w + pad_x * 2
        panel_h = line_h * len(lines) + pad_y * 2
        badge_x, badge_y, badge_w, badge_h = self._gpu_3d_badge_rect
        x = badge_x + badge_w - panel_w
        if x < sc(8):
            x = sc(8)
        y = badge_y + badge_h + sc(6)
        if y + panel_h > self._screen_h - sc(8):
            y = self._screen_h - panel_h - sc(8)

        _gui.fill_rounded_rect(x, y, panel_w, panel_h, sc(5), WINDOW_BG)
        _gui.draw_hline(x, y, panel_w, COL_BORDER)
        _gui.draw_hline(x, y + panel_h - 1, panel_w, COL_BORDER)
        _gui.draw_vline(x, y, panel_h, COL_BORDER)
        _gui.draw_vline(x + panel_w - 1, y, panel_h, COL_BORDER)

        ty = y + pad_y
        for i, line in enumerate(lines):
            fg = COL_TEXT if i == 0 else COL_TEXT_SEC
            _gui.draw_text(x + pad_x, ty, line, fg, 0, _ui_scale)
            ty += line_h

    def _point_in_gpu_3d_badge(self, mx, my):
        if not self.show_gpu_3d_badge:
            return False
        x, y, w, h = self._gpu_3d_badge_rect
        if w <= 0 or h <= 0:
            return False
        return x <= mx < x + w and y <= my < y + h

    # ── Widget management ─────────────────────────────────────────────────────

    def add(self, widget):
        """Add a widget to the scene."""
        self.widgets.append(widget)
        return widget   # allow chaining: app.add(Button(...))

    def remove(self, widget):
        if widget in self.widgets:
            self._dispose_widget_tree(widget)
            self.widgets.remove(widget)
            if self._focus is widget:
                self._focus = None
            if self._hovered is widget:
                self._hovered = None
            self._dirty = True

    def clear(self):
        """Remove all widgets."""
        for widget in self.widgets:
            self._dispose_widget_tree(widget)
        self.widgets.clear()
        self._focus   = None
        self._hovered = None
        self._dirty   = True

    # ── Z-order ───────────────────────────────────────────────────────────────

    def bring_to_front(self, widget):
        if widget in self.widgets:
            self.widgets.remove(widget)
            self.widgets.append(widget)
            self._dirty = True

    def send_to_back(self, widget):
        if widget in self.widgets:
            self.widgets.remove(widget)
            self.widgets.insert(0, widget)
            self._dirty = True

    # ── Lookup ────────────────────────────────────────────────────────────────

    def find(self, name):
        """Return the first widget with widget.name == name, or None."""
        for w in self.widgets:
            if w.name == name:
                return w
        return None

    # ── Overlay management ────────────────────────────────────────────────────

    def push_overlay(self, widget):
        if widget not in self._overlays:
            self._overlays.append(widget)
        # Permanent marker: once a widget has been an overlay, it must never
        # be painted by the partial machinery while NOT in _overlays — see
        # invalidate_widget/redraw_widgets. (Popups keep visible=True after
        # close, so visibility can't gate this.)
        widget._was_overlay = True
        # Light (non-modal) overlays draw incrementally over the live scene:
        # no ~500 ms full redraw on open. The scene snapshot keeps the
        # pre-popup pixels (nothing here syncs them in), so close is a
        # single restore of the popup rect.
        if (getattr(widget, 'modal', True) is False and self._loop_prepared
                and getattr(self, '_scene_cached', False)
                and self._native_cursor_overlay_enabled()):
            try:
                _gui.set_display(self._display)
                _gui.begin_frame()
                self._safe_widget_call(widget, 'draw', 'draw')
                if HAS_FRAME_RECT:
                    # Exact-rect present (incl. shadow pad): without this
                    # the popup flush was a full-width row band — a visible
                    # screen-wide stripe per toast/popup.
                    _pm = sc(3 + getattr(widget, 'overlay_pad', 0))
                    _native_gui.frame_rect(max(0, int(widget.x) - _pm),
                                           max(0, int(widget.y) - _pm),
                                           int(widget.w) + 2 * _pm,
                                           int(widget.h) + 2 * _pm)
                _gui.end_frame()
                widget._overlay_inline = True
                widget._inline_restored = False
                return
            except Exception:
                pass
        # Modal overlay (Dialog): full redraw. (A fast path that drew the
        # dialog over the live framebuffer + re-snapshotted was reverted — it
        # let under-modal widgets bleed through the dialog, because a partial
        # restoring the composited snapshot then repainting a widget under the
        # dim showed it bright over the dialog. Correct render beats the show-
        # latency win here; the full redraw draws widgets then overlays, so the
        # dialog is always cleanly on top.)
        self._dirty = True
        self._dirty_why = 'ovl-push'

    def pop_overlay(self, widget):
        inline = getattr(widget, '_overlay_inline', False)
        if widget in self._overlays:
            # Focus never stays on a widget of a window that is gone: the
            # next Enter pressed its invisible button again.
            f = self._focus
            if f is not None and self._overlay_root_of(f) is widget:
                try:
                    f.focused = False
                except Exception:
                    pass
                self._focus = None
            self._dispose_widget_tree(widget)
            self._overlays.remove(widget)
            owner = getattr(widget, '_overlay_owner', None)
            if owner is not None and hasattr(owner, '_overlay_removed'):
                owner._overlay_removed(widget)
        if inline:
            widget._overlay_inline = False
            ok = False
            # Focus-ring margin plus any widget-declared extra (overlay_pad:
            # shadows drawn outside the rect, e.g. Toast).
            _m = sc(3 + getattr(widget, 'overlay_pad', 0))
            _rx = max(0, int(widget.x) - _m)
            _ry = max(0, int(widget.y) - _m)
            _rw = min(self._screen_w - _rx, int(widget.x) + int(widget.w) + _m - _rx)
            _rh = min(self._screen_h - _ry, int(widget.y) + int(widget.h) + _m - _ry)
            try:
                _gui.set_display(self._display)
                _gui.begin_frame()
                ok = _rw > 0 and _rh > 0 and _gui.scene_restore_rect(_rx, _ry, _rw, _rh)
                if ok and HAS_FRAME_RECT:
                    _native_gui.frame_rect(_rx, _ry, _rw, _rh)
                _gui.end_frame()
            except Exception:
                ok = False
            if ok:
                # Repaint anything beneath that changed while the popup
                # deferred its partials (their cache-dirty flags survive).
                for w in self.widgets:
                    try:
                        if (w.x < _rx + _rw and _rx < w.x + w.w
                                and w.y < _ry + _rh and _ry < w.y + w.h
                                and getattr(w, '_cache_dirty', False)):
                            self.invalidate_widget(w)
                    except Exception:
                        pass
                self._hover_retint()
                # One-shot: the click dispatcher unconditionally calls
                # invalidate_widget(hit) after on_click; for a just-popped
                # inline overlay (now hidden) that escalated to a full-scene
                # redraw even though its rect was already scene-restored.
                # invalidate_widget's hidden branch consumes this flag.
                widget._inline_restored = True
                return
        self._dirty = True
        self._dirty_why = 'ovl-pop'

    # ── Timer management ──────────────────────────────────────────────────────

    def add_timer(self, timer):
        self._timers.append(timer)
        return timer

    def remove_timer(self, timer):
        if timer in self._timers:
            self._timers.remove(timer)

    # ── Keyboard shortcuts ────────────────────────────────────────────────────

    def add_shortcut(self, code, callback, ctrl=False, shift=False, alt=False):
        """Register a global keyboard shortcut.
        callback() is invoked when the key combo is pressed.

        Example:
            app.add_shortcut(gui.KEY_Q, app.stop, ctrl=True)   # Ctrl+Q to quit
        """
        self._shortcuts.append((code, ctrl, shift, alt, callback))

    # ── Focus management ──────────────────────────────────────────────────────

    def set_focus(self, widget, show=False):
        """Move logical focus (keyboard routing). `show=False` (pointer
        clicks) keeps the focus VISUALS off — no gray focused state / ring
        over the clicked component — unless the widget needs them to
        function (text entry: caret). `show=True` (Tab navigation) displays
        them. Repaints are per-widget partials, not the full-scene redraw
        that froze animations for ~200-330 ms on every click."""
        if widget is not None and not show:
            show = bool(getattr(widget, 'focus_visual_on_click', False))
        old = self._focus
        if old is widget:
            if widget is not None and show and not getattr(widget, 'focused', False):
                self._safe_widget_call(widget, 'focus', 'on_focus')
                self.invalidate_widget(widget)
            return
        old_vis = bool(old is not None and getattr(old, 'focused', False))
        if old:
            self._safe_widget_call(old, 'blur', 'on_blur')
        self._focus = widget
        if widget:
            self._safe_widget_call(widget, 'focus', 'on_focus')
            if not show:
                # Logical focus only: undo the visual flag on_focus set.
                try:
                    widget.focused = False
                except Exception:
                    pass
        if old_vis:
            self.invalidate_widget(old)
        if widget is not None and getattr(widget, 'focused', False):
            self.invalidate_widget(widget)

    def _flat_focusable(self):
        """Return a flat list of all focusable widgets.
        When overlays are open, focus is scoped to the top-most overlay."""
        if self._overlays:
            top   = self._overlays[-1]
            result = []
            try:
                self._collect_focusable(top, result, 0)
            except Exception as exc:
                self._report_fault('focus scan', exc, widget=top)
            return result
        result = []
        for w in self.widgets:
            try:
                self._collect_focusable(w, result, 0)
            except Exception as exc:
                self._report_fault('focus scan', exc, widget=w)
        return result

    def _collect_focusable(self, w, out, depth):
        """Tab order of `w` and everything in it, at every depth (it was
        one level: a button in a row inside a window never got the focus).
        A tab view comes before the widgets of its open tab, so its strip
        is reached by Tab and Left / Right change the tab; any other
        container is listed itself only when nothing in it takes focus."""
        if depth > 8:
            return
        if not getattr(w, 'visible', True) or not getattr(w, 'enabled', True):
            return
        kids = []
        children = getattr(w, 'children', None)
        if children:
            kids.extend(children)
        tabs = getattr(w, '_tabs', None)
        if tabs:
            active = getattr(w, 'active', -1)
            if 0 <= active < len(tabs):
                kids.extend(tabs[active][1])
        own = getattr(w, 'focusable', False)
        before = len(out)
        if own and tabs:
            out.append(w)
        for child in kids:
            self._collect_focusable(child, out, depth + 1)
        if own and len(out) == before:
            out.append(w)

    def _cycle_focus(self, reverse=False):
        focusable = self._flat_focusable()
        if not focusable:
            return
        if self._focus not in focusable:
            self.set_focus(focusable[-1 if reverse else 0], show=True)
            return
        idx = focusable.index(self._focus)
        idx = (idx - 1 if reverse else idx + 1) % len(focusable)
        self.set_focus(focusable[idx], show=True)

    def _iter_child_widgets(self, widget):
        """Return child widgets (top-most first) for known container types.

        Returns a list, NOT a generator.  Earlier this was a generator with
        ``yield``, which created a long-lived ``mp_code_state_t`` on the GC
        heap that persisted across ``next()`` calls.  The recursive hover
        hit-test walks this generator 7+ levels deep on every mouse move,
        and the upstream MicroPython GC can mis-trace generator-owned
        code_state — resulting in a freed-then-reallocated slot that holds
        leftover pixel data from the first GUI redraw.  When the VM next
        fetches an opcode through ``code_state->ip``, that pixel pattern
        (typically ``0x0080008000800080`` for four RGB565 dark-green pixels)
        is dereferenced as an instruction pointer and the kernel takes an
        EC=0x25 data abort in ``mp_execute_bytecode``.

        Returning a plain list eliminates the generator entirely.  One list
        allocation per call is dramatically cheaper than a code_state plus
        the GC race that came with it.

        Hot path on every mouse move — must not raise.  Uses ``getattr``
        for every attribute access so a missing field is a no-op rather
        than an exception that would also unwind into the bytecode VM.
        """
        out = []
        children = getattr(widget, 'children', None)
        if children:
            try:
                for child in reversed(children):
                    if getattr(child, 'visible', False):
                        out.append(child)
            except Exception:
                pass

        tabs = getattr(widget, '_tabs', None)
        if not tabs:
            return out

        active = getattr(widget, 'active', -1)
        try:
            n_tabs = len(tabs)
        except Exception:
            return out
        if not (0 <= active < n_tabs):
            return out
        try:
            tab_children = tabs[active][1]
        except Exception:
            return out
        try:
            for child in reversed(tab_children):
                if getattr(child, 'visible', False):
                    out.append(child)
        except Exception:
            pass
        return out

    def _dispose_widget_tree(self, widget, _seen=None):
        if widget is None:
            return
        if _seen is None:
            _seen = set()
        if widget in _seen:
            return
        _seen.add(widget)

        dispose = getattr(widget, 'dispose', None)
        if dispose:
            try:
                dispose()
            except Exception as exc:
                self._report_fault('dispose', exc, widget=widget)

        children = getattr(widget, 'children', None)
        if children:
            for child in children[:]:
                self._dispose_widget_tree(child, _seen)

        tabs = getattr(widget, '_tabs', None)
        if tabs:
            for _, tab_children in tabs:
                for child in tab_children[:]:
                    self._dispose_widget_tree(child, _seen)

    def _deep_hit_widget(self, widget, mx, my, require_enabled=True, hover_mode=False):
        """Return the deepest interactive widget under cursor for event routing.

        Iterative (worklist) implementation — NOT recursive.  The earlier
        recursive descent generated 7+ ``mp_execute_bytecode`` frames per
        mouse event, and the NLR unwinding through that depth produced
        stack-frame overlaps where one frame's saved LR was being restored
        as another frame's X28 (= code_state) by ``nlr_jump`` — observable
        as EC=0x25 data aborts in the VM with X28 pointing at
        ``fun_bc_call+N`` (a return-address-after-NORETURN value, not a
        valid code_state pointer).

        Replacing recursion with a worklist keeps the C stack flat: every
        descent step is just a list-append + pop in the same Python frame,
        so no new ``mp_code_state_t`` / ``nlr_buf`` is pushed per level.
        """
        if not getattr(widget, 'visible', False):
            return None
        try:
            hit_test = getattr(widget, 'hit_test', None)
            if hit_test is None:
                return None
            if not hit_test(mx, my):
                return None
        except Exception:
            return None
        if require_enabled and not getattr(widget, 'enabled', True):
            return None

        # Worklist DFS: (widget, hit_already_verified).  We always descend
        # into children top-most-first; the first descendant that passes
        # the hit-test is the answer.  Hard depth cap of 32 in case of
        # accidental cycles.
        stack = [widget]
        depth = 0
        deepest_hit = widget
        while stack and depth < 32:
            depth += 1
            current = stack.pop()
            try:
                children = self._iter_child_widgets(current)
            except Exception:
                children = []
            found_child = None
            for child in children:
                try:
                    if not getattr(child, 'visible', False):
                        continue
                    ht = getattr(child, 'hit_test', None)
                    if ht is None:
                        continue
                    if not ht(mx, my):
                        continue
                    if require_enabled and not getattr(child, 'enabled', True):
                        continue
                except Exception:
                    continue
                found_child = child
                break
            if found_child is None:
                break
            deepest_hit = found_child
            stack.append(found_child)

        if hover_mode and isinstance(deepest_hit, Widget):
            wt = type(deepest_hit)
            try:
                has_custom_hover = (
                    wt.on_hover_enter is not Widget.on_hover_enter
                    or wt.on_hover_leave is not Widget.on_hover_leave
                )
            except Exception:
                has_custom_hover = False
            focusable = getattr(deepest_hit, 'focusable', False)
            tooltip = getattr(deepest_hit, 'tooltip', '')
            if (not focusable) and (not tooltip) and (not has_custom_hover):
                return None
        return deepest_hit

    # ── Hover tracking ────────────────────────────────────────────────────────

    def _update_hover(self, mx, my, now):
        new_hov = None
        # Native fast path: the per-move query is one Rust call against the
        # registry rebuilt at the last full redraw (vs the interpreted tree
        # walk below — GUIPERF curhov 60-118 ms). Toasts aren't registered, so
        # they don't block the widget beneath (same as the Python path).
        if HAS_NATIVE_HITTEST and getattr(self, '_hittest_ready', False):
            try:
                hid = _native_gui.hittest_query(int(mx), int(my))
                if 0 <= hid < len(self._hit_map):
                    cand = self._hit_map[hid]
                    # Apply the same hover-eligibility filter _deep_hit_widget
                    # uses: a non-focusable, tooltip-less, plain-hover widget
                    # isn't a hover target.
                    wt = type(cand)
                    try:
                        has_custom_hover = (
                            wt.on_hover_enter is not Widget.on_hover_enter
                            or wt.on_hover_leave is not Widget.on_hover_leave)
                    except Exception:
                        has_custom_hover = False
                    if (getattr(cand, 'focusable', False)
                            or getattr(cand, 'tooltip', '')
                            or has_custom_hover):
                        new_hov = cand
            except Exception:
                new_hov = None
        else:
            try:
                for w in reversed(self._overlays):
                    # Skip passive notification overlays in hover-mode so the
                    # tooltip mechanism can see the real widget underneath
                    # them.  Toasts last ~2 s after each click; without this
                    # skip, hovering anywhere covered by a Toast suppresses
                    # all tooltips on the widgets beneath.  Click-mode still
                    # routes to Toast so click-to-dismiss continues to work.
                    if isinstance(w, Toast):
                        continue
                    hit = self._deep_hit_widget(w, mx, my, require_enabled=True, hover_mode=True)
                    if hit is not None:
                        new_hov = hit
                        break
                if new_hov is None:
                    for w in reversed(self.widgets):
                        hit = self._deep_hit_widget(w, mx, my, require_enabled=True, hover_mode=True)
                        if hit is not None:
                            new_hov = hit
                            break
            except Exception:
                new_hov = None
        if new_hov is not self._hovered:
            # Apply the hover-state change INLINE rather than via
            # `_safe_widget_call(...)`.  The base Widget.on_hover_enter /
            # on_hover_leave just set `self.hovered = True/False` and
            # invalidate — we do those steps directly here.  The reason
            # not to call the method: every method call adds a Python
            # frame which compounds with the ~6 already on the stack from
            # _step → _step_inner → _update_hover → _deep_hit_widget; at
            # that depth our bare-metal AArch64 NLR machinery exposes a
            # frame overlap (fun_bc_call's saved LR being restored as
            # another frame's X28), observed as EC=0x25 in
            # mp_execute_bytecode's opcode-fetch.
            #
            # Widgets with custom on_hover_enter (e.g. ListBox tracking
            # `hover_row`) lose their per-row state, but every widget's
            # draw() reads `self.hovered` so the universal highlight
            # works.  Tooltips remain disabled separately below until
            # the underlying NLR overlap is fixed kernel-side.
            prev_hov = self._hovered
            self._hovered = new_hov
            # Reset tooltip timer on hover change; erase a visible tooltip
            # now — with the native hover path no redraw follows to clean
            # up its pixels.
            self._tip_start = now
            if self._tip_show:
                self._tip_show = False
                if not self._tooltip_hide_native():
                    self._dirty = True
                    self._dirty_why = 'tip'
            # Native hover fast path FIRST: repaint the widget's rect from
            # its top-level ancestor's cached composite (tinted on enter,
            # clean on leave) in one Rust call. No interpreted draw() runs at
            # all — the per-crossing partial redraw (scene restore + Python
            # w.draw(), tens of ms on cards/lists) was the residual hover
            # lag. Widgets handled natively do NOT get .hovered set, so a
            # later full redraw captures clean (unhovered) pixels into the
            # cache and the leave-blit restore stays correct; redraw()/
            # redraw_widgets() re-apply the tint after repainting.
            # INLINE native paint — frame-flat, same rule as the hover-state
            # comment above: routing this through the _hover_paint_native
            # METHOD added a Python frame per crossing at exactly the depth
            # where the NLR frame overlap corrupts code_state->fun_bc
            # (board: FUN_BC_CORRUPT exc=MemoryError with 66 MB free →
            # EC=0x21 wild branch into the gc heap). A for-loop stays in
            # THIS frame; getattr / FFI calls are C-level (no
            # mp_code_state). Only rare paths (overlays present, fallback
            # invalidate) may call methods.
            #
            # HOVER_HIGHLIGHT off (operator preference): no visual change on
            # hover at all — no tint blit, no .hovered repaint. Hover
            # TRACKING stays live (self._hovered drives tooltips), and the
            # crossing costs nothing. Flip the module flag to restore the
            # accent-tint highlight.
            for _hw, _hon in (((prev_hov, False), (new_hov, True))
                              if HOVER_HIGHLIGHT else ()):
                if _hw is None:
                    continue
                _was_native = getattr(_hw, '_hover_native', False)
                if (not _hon) and (not _was_native):
                    # Plain leave for a widget the old path handled.
                    try:
                        _hw.hovered = False
                    except Exception:
                        pass
                    if getattr(_hw, 'hover_visual', True):
                        self.invalidate_widget(_hw)
                    continue
                if not _hon:
                    _hw._hover_native = False
                _ok = False
                if HAS_HOVER_BLIT and HAS_WIDGET_CACHE and _NATIVE_CURSOR_OVERLAY:
                    if not getattr(_hw, 'hover_visual', True):
                        _ok = True   # nothing visual changes
                    else:
                        _big = False
                        try:
                            _big = _hw.w * _hw.h * 3 >= self._screen_w * self._screen_h
                        except Exception:
                            pass
                        _blocked = bool(self._overlays) and self._overlay_blocks_partial(_hw)
                        if _big:
                            _ok = True   # giant container: tint is noise
                        elif not _blocked:
                            # Nearest clean cached ancestor (flat walk).
                            _cid = 0
                            _node = _hw
                            _d = 0
                            while _node is not None and _d < 16:
                                _c = getattr(_node, '_cache_id', 0)
                                if _c and not getattr(_node, '_cache_dirty', True):
                                    _cid = _c
                                    break
                                _node = getattr(_node, '_parent', None)
                                _d += 1
                            if _cid:
                                # _widget_shown, inlined flat.
                                _shown = True
                                _node = _hw
                                _d = 0
                                while _node is not None and _d < 16:
                                    if not getattr(_node, 'visible', True):
                                        _shown = False
                                        break
                                    _par = getattr(_node, '_parent', None)
                                    if _par is not None and getattr(_par, '_tabs', None) is not None:
                                        _ti = getattr(_node, '_parent_tab', None)
                                        if _ti is not None and _ti != _par.active:
                                            _shown = False
                                            break
                                    _node = _par
                                    _d += 1
                                if not _shown:
                                    _ok = True
                                else:
                                    _tint = ((0x3C << 24) | (ACCENT_HOVER & 0xFFFFFF)) if _hon else 0
                                    try:
                                        _ok = bool(_native_gui.widget_cache_hover(
                                            _cid, int(_hw.x), int(_hw.y),
                                            int(_hw.w), int(_hw.h), _tint))
                                    except Exception:
                                        _ok = False
                            else:
                                self._hov_r = 'nocache'
                if _hon:
                    if _ok:
                        _hw._hover_native = True
                        self._perf_hovna = getattr(self, '_perf_hovna', 0) + 1
                    else:
                        self._perf_hovfb = getattr(self, '_perf_hovfb', 0) + 1
                        try:
                            _hw.hovered = True
                        except Exception:
                            pass
                        if getattr(_hw, 'hover_visual', True):
                            self.invalidate_widget(_hw)
                elif not _ok:
                    # Leave-restore failed (stale cache) — real repaint.
                    self.invalidate_widget(_hw)

    def _hover_paint_native(self, w, on):
        """Repaint `w`'s rect straight from its top-level ancestor's cached
        composite — alpha-tinted on hover-enter, clean pixels on leave — in a
        single Rust call (no Python draw, no scene restore, no cache-dirty
        marking of the ancestor chain). Returns False when the fast path
        doesn't apply and the caller must use the invalidate/partial path:
        custom on_hover_enter/leave visuals, overlays in the way, software
        cursor in the framebuffer, or a missing/stale composite cache."""
        if not (HAS_HOVER_BLIT and HAS_WIDGET_CACHE):
            self._hov_r = 'ffi'
            return False
        if not self._native_cursor_overlay_enabled():
            # Software cursor lives in the framebuffer — a direct blit could
            # erase it (same rule as partial redraws).
            self._hov_r = 'swc'
            return False
        if not getattr(w, 'hover_visual', True):
            return True   # nothing visual changes for this widget
        # NOTE: widgets with custom on_hover_enter/leave (ListBox hover_row,
        # TabView hover_tab, …) are NOT excluded here: _update_hover applies
        # hover state inline and never calls those handlers (NLR depth crash
        # — see the comment there), so per-row/per-tab tracking is already
        # inert and the generic tint is a strict upgrade over paying a
        # 40-200 ms partial for a draw() that reads the same .hovered flag.
        # Giant containers (TabView spans most of the screen) get no tint at
        # all — a near-fullscreen accent wash is visual noise, and the old
        # path produced no visible change for them either (draw() ignores
        # .hovered), just a huge repaint.
        try:
            if w.w * w.h * 3 >= self._screen_w * self._screen_h:
                return True
        except Exception:
            pass
        if self._overlays and self._overlay_blocks_partial(w):
            self._hov_r = 'ovl'
            return False
        # Blit from the widget's OWN cached bitmap (the recursive child cache
        # gives every widget one, with a per-widget dirty flag). Using the
        # top-level composite instead disabled the fast path whenever ANY
        # sibling animated — a 16 ms canvas timer keeps the showcase TabView
        # composite perpetually dirty, so hover fell back to ~35 ms card
        # partials on that whole tab.
        # Not every container routes children through the cache (some call
        # child.draw() directly), so the hovered leaf may have no bitmap of
        # its own — the NEAREST clean cached ancestor (typically its card)
        # holds its pixels just as well.
        cid = 0
        node = w
        depth = 0
        while node is not None and depth < 16:
            c = getattr(node, '_cache_id', 0)
            if c and not getattr(node, '_cache_dirty', True):
                cid = c
                break
            node = getattr(node, '_parent', None)
            depth += 1
        if not cid:
            self._hov_r = 'nocache'
            return False
        if not self._widget_shown(w):
            return True
        tint = ((0x3C << 24) | (ACCENT_HOVER & 0xFFFFFF)) if on else 0
        try:
            # The FFI validates the rect against the cache (stale geometry
            # → 0 → caller falls back to the partial path).
            if _native_gui.widget_cache_hover(
                    cid, int(w.x), int(w.y), int(w.w), int(w.h), tint):
                return True
            self._hov_r = 'ffi0'
            return False
        except Exception:
            self._hov_r = 'exc2'
            return False

    def _hover_retint(self):
        """Re-apply the native hover tint after a repaint painted clean
        pixels over it (full redraw recapture, or a partial that included
        the hovered widget). Idempotent — the tint always re-blends from
        cached clean pixels."""
        if not HOVER_HIGHLIGHT:
            return
        hov = self._hovered
        if hov is not None and getattr(hov, '_hover_native', False):
            if not self._hover_paint_native(hov, True):
                hov._hover_native = False

    # ── Tooltip ───────────────────────────────────────────────────────────────

    def _check_tooltip(self, now, btns=0, mx=0, my=0):
        # Do not render hover tooltips while a mouse button is held. This
        # avoids tooltip redraw/routing churn during click transitions.
        if btns & 0x7:
            if self._tip_show:
                self._tip_show = False
                if not self._tooltip_hide_native():
                    self._dirty = True
                    self._dirty_why = 'tip'
            return

        # getattr with default — _hovered may be any object on _overlays
        # (Toast, MessageBox, custom overlays) that does not define a
        # `tooltip` attribute.  Raw `.tooltip` access raises AttributeError
        # that propagates through the bytecode VM and triggers EC=0x25.
        has_tip = bool(self._hovered and getattr(self._hovered, 'tooltip', None))
        if has_tip:
            if not self._tip_show:
                if ticks_diff(now, self._tip_start) >= 600:
                    self._tip_show = True
                    # Incremental show: scene cache holds the clean pixels
                    # underneath, so hide can restore them later. Only fall
                    # back to the full-scene redraw when the cache/native
                    # cursor preconditions don't hold.
                    if not self._tooltip_show_native(mx, my):
                        self._dirty    = True
                        self._dirty_why = 'tip'
            # Once shown, keep showing — no toggle back until hover changes.
        else:
            if self._tip_show:
                self._tip_show = False
                if not self._tooltip_hide_native():
                    self._dirty    = True
                    self._dirty_why = 'tip'

    def _tooltip_show_native(self, mx, my):
        """Draw the tooltip incrementally over the current scene (no full
        redraw). Requires the scene cache (for the later erase) and the
        native cursor (framebuffer untouched by pointer)."""
        if not (getattr(self, '_scene_cached', False)
                and self._native_cursor_overlay_enabled()):
            return False
        try:
            _gui.set_display(self._display)
            _gui.begin_frame()
            self._draw_tooltip(mx, my)
            _gui.end_frame()
            return True
        except Exception:
            return False

    def _tooltip_hide_native(self):
        """Erase the tooltip by restoring its rect from the scene cache."""
        rect = getattr(self, '_tip_rect', None)
        if rect is None or not (getattr(self, '_scene_cached', False)
                                and self._native_cursor_overlay_enabled()):
            return False
        try:
            _gui.set_display(self._display)
            _gui.begin_frame()
            ok = bool(_gui.scene_restore_rect(int(rect[0]), int(rect[1]),
                                              int(rect[2]), int(rect[3])))
            _gui.end_frame()
        except Exception:
            return False
        if ok:
            # The restore may have wiped an overlapping native hover tint.
            self._hover_retint()
        return ok

    def _draw_tooltip(self, mx, my):
        tip = self._hovered.tooltip if self._hovered else ''
        if not tip:
            return
        try:
            tip = str(tip)
        except Exception:
            return
        if not tip:
            return
        pad = sc(6)
        margin = sc(4)
        max_w = max(sc(40), self._screen_w - margin * 2)
        max_h = max(sc(16), self._screen_h - margin * 2)
        char_w = _char_w()
        if char_w <= 0 or max_w <= pad * 2:
            return

        # Clip text to fit the available tooltip width so coordinates never go negative.
        max_chars = max(1, (max_w - pad * 2) // char_w)
        if len(tip) > max_chars:
            if max_chars > 3:
                tip = tip[:max_chars - 3] + '...'
            else:
                tip = tip[:max_chars]

        tw  = min(len(tip) * char_w + pad * 2, max_w)
        th  = min(_char_h() + pad * 2, max_h)
        tx  = mx + sc(14)
        ty  = my + sc(20)
        if tx + tw > self._screen_w:
            tx = self._screen_w - tw - margin
        if ty + th > self._screen_h:
            ty = my - th - sc(6)
        if tx < margin:
            tx = margin
        if ty < margin:
            ty = margin
        r   = sc(5)
        # Remember where we drew (incl. shadow extent) so the native hide
        # path can erase exactly this rect from the scene cache, and partial
        # redraws can re-stamp the tooltip at the same spot.
        self._tip_pos  = (mx, my)
        self._tip_rect = (tx, ty, tw + sc(2), th + sc(2))
        # shadow
        _gui.fill_rounded_rect(tx + sc(2), ty + sc(2), tw, th, r, 0x66000000)
        # background + border
        _gui.fill_rounded_rect(tx, ty, tw, th, r, COL_BORDER)
        if tw > 2 and th > 2:
            _gui.fill_rounded_rect(tx + 1, ty + 1, tw - 2, th - 2, max(1, r - 1), TOOLTIP_BG)
        _gui.draw_text(tx + pad, ty + pad, tip, TOOLTIP_FG, 0, _ui_scale)

    # ── Rendering ─────────────────────────────────────────────────────────────

    def _draw_cursor(self, mx, my):
        """Draw the mouse pointer at (mx, my)."""
        s = _ui_scale
        sw = self._screen_w
        sh = self._screen_h
        # Shadow pass
        for row in range(_CURSOR_H):
            crow = _CURSOR[row]
            for col in range(_CURSOR_W):
                if crow[col] == 1:
                    px = mx + col * s + s
                    py = my + row * s + s
                    if px + s <= sw and py + s <= sh:
                        _gui.fill_rect(px, py, s, s, _CUR_SHADOW)
        # Main cursor
        for row in range(_CURSOR_H):
            crow = _CURSOR[row]
            for col in range(_CURSOR_W):
                v = crow[col]
                if v:
                    if v == 1:
                        c = _CUR_OUTLINE
                    elif v == 2:
                        c = _CUR_FILL
                    else:
                        c = _CUR_ACCENT
                    px = mx + col * s
                    py = my + row * s
                    if px + s <= sw and py + s <= sh:
                        _gui.fill_rect(px, py, s, s, c)

    def redraw(self, mx=0, my=0):
        _gui.set_display(self._display)
        self._mx = mx
        self._my = my
        native_cursor = self._native_cursor_overlay_enabled()
        _gui.begin_frame()
        _gui.clear(self.bg)
        for w in self.widgets[:]:
            self._cached_widget_draw(w)
        for w in self._overlays[:]:
            # Overlays are transient (menus/dialogs/toasts) — not cached.
            self._safe_widget_call(w, 'draw', 'draw')
        try:
            self._draw_gpu_3d_badge()
        except Exception as exc:
            self.show_gpu_3d_badge = False
            self._report_fault('badge draw', exc)
        try:
            self._draw_gpu_3d_diag_panel()
        except Exception as exc:
            self._gpu_3d_diag_visible = False
            self._report_fault('diagnostic panel draw', exc)
        self._draw_fault_banner()
        # Rebuild the native hover hit-test registry now that layout is
        # settled (it only changes on full redraws; between them the per-move
        # query runs natively instead of walking the tree in bytecode).
        self._rebuild_hittest()
        # Snapshot the composed scene (BEFORE the cursor/overlay pixels) so
        # partial redraws can restore any widget's clean background from it.
        # Widgets that draw outside their rect (shadows) skip that part on
        # partial passes — see gui.in_partial_redraw() — because the cache
        # already holds it.
        try:
            _gui.scene_snapshot()
            self._scene_cached = True
        except Exception:
            self._scene_cached = False
        # Tooltip goes on AFTER the snapshot so the scene cache holds clean
        # pixels underneath it — hide is then a scene_restore_rect of just
        # the tooltip rect instead of a ~60 ms full-scene redraw.
        if self._tip_show:
            try:
                self._draw_tooltip(mx, my)
            except Exception as exc:
                self._tip_show = False
                self._report_fault('tooltip draw', exc)
        # Cursor position for THIS repaint: the native idle-wait moves the HW
        # cursor per input report WITHOUT waking Python, so the mx/my passed in
        # (from the last Python step) can be stale by the time a refresh runs —
        # repositioning to it made the cursor visibly JUMP BACK to where Python
        # last saw it. Read the live hardware position so the cursor lands where
        # it actually is. Falls back to the passed coords if the read fails.
        _cx, _cy = mx, my
        if _NATIVE_MOUSE is not None:
            try:
                _live = _NATIVE_MOUSE()
                if _live is not None:
                    _cx, _cy = int(_live[0]), int(_live[1])
            except Exception:
                _cx, _cy = mx, my
        if native_cursor:
            native_cursor = self._reset_native_cursor_overlay()
        if not native_cursor:
            try:
                self._draw_cursor(_cx, _cy)
            except Exception as exc:
                self._report_fault('cursor draw', exc)
        _gui.end_frame()
        if native_cursor:
            self._move_native_cursor_overlay(_cx, _cy)
        # The recapture above holds clean (unhovered) pixels — put the native
        # hover tint back on top for the currently hovered widget.
        self._hover_retint()
        self._dirty = False

    def invalidate(self):
        self._dirty = True
        self._dirty_why = 'app'

    def _cached_widget_draw(self, w):
        """Draw a top-level widget through the Rust per-widget bitmap cache:
        an unchanged widget blits its cached pixels (native, fast, any widget
        type); a changed one runs its Python draw() once and captures the
        result. Makes a full redraw O(changed top-level widgets) — Rust owns
        the compositing, Python only re-renders content that changed."""
        if not getattr(w, 'visible', True):
            return
        if not HAS_WIDGET_CACHE or getattr(w, '_live_surface', False):
            self._safe_widget_call(w, 'draw', 'draw')
            w._painted = True
            return
        cid = getattr(w, '_cache_id', 0)
        if not cid:
            self._cache_seq = getattr(self, '_cache_seq', 0) + 1
            cid = self._cache_seq
            w._cache_id = cid
        w._painted = True
        if not getattr(w, '_cache_dirty', True):
            try:
                if _native_gui.widget_cache_blit(cid, int(w.x), int(w.y), int(w.w), int(w.h)):
                    return
            except Exception:
                pass
        # Miss / dirty / stale geometry: draw normally, then capture the rect.
        _wt0 = ticks_ms()
        self._safe_widget_call(w, 'draw', 'draw')
        _wdt = ticks_diff(ticks_ms(), _wt0)
        # Track the single most expensive widget redraw this window so we can
        # port exactly the hot types (GUIPERF slow= field) instead of guessing.
        if _wdt > getattr(self, '_perf_slow_ms', 0):
            self._perf_slow_ms = _wdt
            try:
                self._perf_slow_name = repr(w)[:18]
            except Exception:
                self._perf_slow_name = '?'
        try:
            _native_gui.widget_cache_capture(cid, int(w.x), int(w.y), int(w.w), int(w.h))
            w._cache_dirty = False
        except Exception:
            pass

    def _mark_cache_dirty(self, w):
        """A widget changed — invalidate the bitmap cache of the widget AND
        every ancestor, because each container's cached composite includes it.
        On the next redraw each dirty container re-renders, but its unchanged
        children still blit from their own caches (recursive), so only the
        changed leaf actually re-runs its Python draw()."""
        node = w
        depth = 0
        while node is not None and depth < 16:
            try:
                node._cache_dirty = True
            except Exception:
                pass
            parent = getattr(node, '_parent', None)
            # Precise per-tab staleness: when the dirtied node lives inside
            # a TabView, poison exactly the OWNING tab's composite. The
            # shared _cache_dirty flag can't tell tabs apart — relying on
            # it forced the tab-switch flip to discard every stored
            # composite whenever anything anywhere changed.
            if parent is not None and getattr(parent, '_tabs', None) is not None:
                ti = getattr(node, '_parent_tab', None)
                if ti is not None:
                    try:
                        parent._tab_clean[ti] = False
                    except Exception:
                        pass
            node = parent
            depth += 1
        # Direct invalidate OF a TabView: only the ACTIVE tab's on-screen
        # content is suspect (the click dispatcher invalidates the TabView
        # after every strip click — poisoning ALL stored composites here
        # would kill the tab-flip permanently). Geometry changes are caught
        # by the blit's exact-rect check; theme swaps clear native caches.
        if getattr(w, '_tabs', None) is not None:
            try:
                w._tab_clean[w.active] = False
            except Exception:
                pass

    def _rebuild_hittest(self):
        """Rebuild the native hover hit-test registry from the visible widget
        tree (active tab only, overlays on top). Called once per full redraw;
        the per-move query then runs in Rust. Falls back gracefully — if the
        FFI is absent, _update_hover uses the Python tree walk."""
        if not HAS_NATIVE_HITTEST:
            return
        try:
            _native_gui.hittest_begin()
            hit_map = []

            def add(w, z):
                if not getattr(w, 'visible', True):
                    return
                if isinstance(w, Toast):
                    return  # passive overlay — never a hover target
                if not getattr(w, 'enabled', True):
                    # disabled widgets aren't hover targets, but their
                    # children still are — keep descending.
                    pass
                else:
                    idx = len(hit_map)
                    hit_map.append(w)
                    try:
                        _native_gui.hittest_add(idx, int(w.x), int(w.y), int(w.w), int(w.h), z)
                    except Exception:
                        hit_map.pop()
                tabs = getattr(w, '_tabs', None)
                if tabs is not None:
                    ai = getattr(w, 'active', 0)
                    if isinstance(ai, int) and 0 <= ai < len(tabs):
                        for c in tabs[ai][1]:
                            add(c, z + 1)
                    return
                ch = getattr(w, 'children', None)
                if ch:
                    for c in ch:
                        add(c, z + 1)

            for w in self.widgets:
                add(w, 0)
            # Overlays composite on top — give them a high base z so they win.
            for w in self._overlays:
                add(w, 1000)
            self._hit_map = hit_map
            self._hittest_ready = True
        except Exception:
            self._hittest_ready = False

    def invalidate_widget(self, w, front=False):
        """Queue `w` for a scene-cache-backed partial redraw: redraw_widgets()
        restores w's rect from the last full-scene snapshot (clean background,
        no opacity assumptions) then redraws w. This removes the old fragile
        opacity/parent-walk machinery — every widget has a rect, so every
        widget can partial. Falls back to a full redraw only when there is no
        scene cache yet, the loop isn't ready, the widget is hidden (revealing
        content underneath), or the queue overflows."""
        # Just-popped inline overlay (toast, combobox popup, detail sheet):
        # its rect was already scene-restored by pop_overlay — consume the
        # one-shot flag and do NOTHING. Checked FIRST and regardless of
        # visibility: combobox popups keep visible=True after close, so the
        # click dispatcher's invalidate_widget(hit) was re-queueing the
        # popped popup and a partial painted it right back onto the screen
        # (the "expansion does not close" regression — previously masked by
        # the per-click full redraws that no longer happen).
        if w is not None and getattr(w, '_inline_restored', False):
            w._inline_restored = False
            return
        # Closed overlay (combobox/menu popup, toast): its pixels were
        # erased by pop_overlay (inline restore OR the ovl-pop full redraw,
        # which draws only widgets + CURRENT overlays). Painting it as a
        # partial would put the dismissed popup right back on screen — the
        # "list stays visible after selecting" bug on boards where the
        # inline overlay path is unavailable and _inline_restored never
        # arms. A re-opened popup re-enters _overlays and paints normally.
        if (w is not None and getattr(w, '_was_overlay', False)
                and w not in self._overlays):
            return
        # Any content change invalidates the widget's top-level bitmap cache
        # so the next full redraw re-renders it (unchanged siblings still blit).
        if w is not None and HAS_WIDGET_CACHE:
            self._mark_cache_dirty(w)
        if w is None or not self._loop_prepared or not getattr(self, '_scene_cached', False):
            self._dirty = True
            self._dirty_why = 'app' if w is not None else 'none'
            return
        if not getattr(w, 'visible', True):
            # Became hidden: content underneath is revealed. If a VISIBLE
            # parent container fully contains the widget's rect, repainting
            # the parent as a partial covers the vacated area (the parent's
            # draw fills its own background) — the board showed why=hidden
            # full redraws costing ~450-550 ms each on blink/visibility
            # animations. Only widgets with no such parent (top-level, or
            # overhanging their container) still need the full redraw.
            # Only for parents that PAINT their full rect (opaque_rect):
            # transparent layout containers (HBox/VBox) draw no background,
            # so "repaint the parent" would leave the hidden child's ghost
            # — and, worse, bake it into healed-clean composites.
            p = getattr(w, '_parent', None)
            if (p is not None and p is not w and
                    getattr(p, 'opaque_rect', False) and
                    getattr(p, 'visible', True) and
                    p.x <= w.x and p.y <= w.y and
                    w.x + w.w <= p.x + p.w and
                    w.y + w.h <= p.y + p.h):
                self.invalidate_widget(p)
                return
            # Never painted since it last left the screen → nothing to
            # erase; a full redraw would change zero pixels. (relayout
            # move()s the HIDDEN StatusBar on every layout pass — the
            # residual hid-StatusBar ~300-500 ms full per interaction on
            # short panels.)
            if not getattr(w, '_painted', False):
                return
            w._painted = False
            self._dirty = True
            # Name the widget in the why-tag so GUIPERF identifies WHICH
            # hidden-toggle still escalates to a full redraw. NOTE: this
            # port builds with MICROPY_CPYTHON_COMPAT=0, so type(w).__name__
            # does not exist — use repr (\"<ClassName object at ...>\").
            try:
                self._dirty_why = 'hid-' + repr(w)[1:13]
            except Exception:
                self._dirty_why = 'hidden'
            return
        if not self._widget_shown(w):
            # Inactive tab / hidden container: nothing on screen changes now.
            return
        if self._overlays and self._modal_overlay_open() and not self._in_overlay_tree(w):
            # Below a modal: dimmed and covered; pop_overlay() full-redraws on
            # close. Defer unconditionally.
            return
        dw = self._dirty_widgets
        if w not in dw:
            # 32 (was 12): click handlers that refresh several widgets plus
            # the pulse animation overflowed the queue and escalated to a
            # 300-500 ms full-scene redraw (GUIPERF why=ovf). 32 partials at
            # ~15 ms each still beat one full.
            if len(dw) >= 32:
                self._dirty = True
                self._dirty_why = 'ovf'
                return
            # front=True: paint this widget FIRST this frame. The click
            # dispatcher marks the pressed/hit widget so its visual feedback
            # leads instead of trailing behind the handler's other partials
            # (summary/status/header), which the frame budget may push to
            # later frames.
            if front:
                dw.insert(0, w)
            else:
                dw.append(w)
        elif front:
            # Already queued (e.g. handler touched it) — promote to front so
            # the press feedback still leads.
            try:
                dw.remove(w)
                dw.insert(0, w)
            except ValueError:
                pass

    def _widget_shown(self, w):
        """Whether a full redraw would paint `w`: every ancestor visible, and
        for TabView children the widget's tab is the ACTIVE one. Walks parent
        pointers upward — O(depth), no allocations (safe to call per widget
        per animation tick, unlike a full tree walk)."""
        node = w
        depth = 0
        while node is not None and depth < 16:
            if not getattr(node, 'visible', True):
                return False
            parent = getattr(node, '_parent', None)
            if parent is not None and getattr(parent, '_tabs', None) is not None:
                ti = getattr(node, '_parent_tab', None)
                if ti is not None and ti != parent.active:
                    return False
            node = parent
            depth += 1
        return True

    def _modal_overlay_open(self):
        for o in self._overlays:
            if not isinstance(o, Toast) and getattr(o, 'modal', True):
                return True
        return False

    def _popups_open(self):
        for o in self._overlays:
            if getattr(o, 'dismiss_outside', False):
                return True
        return False

    def _dismiss_popups(self, hit, topmost_only=False):
        """Close the open popups (`dismiss_outside`) that `hit` is neither
        part of nor the owner of.  True when one was closed.  With
        `topmost_only` (ESC) only the newest one goes."""
        root = self._overlay_root_of(hit) if hit is not None else None
        closed = False
        for o in reversed(list(self._overlays)):
            if not getattr(o, 'dismiss_outside', False):
                continue
            owner = getattr(o, '_overlay_owner', None)
            if hit is not None and (o is root or hit is owner):
                continue
            close = getattr(o, 'close', None)
            if close is not None:
                _safe_invoke_callback(o, close, 'popup close')
            else:
                self.pop_overlay(o)
            closed = True
            if topmost_only:
                break
        return closed

    def _in_overlay_tree(self, node):
        seen = 0
        while node is not None and seen < 8:
            if node in self._overlays:
                return True
            node = getattr(node, '_parent', None)
            seen += 1
        return False

    def _overlay_root_of(self, node):
        """The overlay-stack widget `node` belongs to, or None."""
        seen = 0
        while node is not None and seen < 8:
            if node in self._overlays:
                return node
            node = getattr(node, '_parent', None)
            seen += 1
        return None

    def _overlay_blocks_partial(self, node):
        """True when an open overlay makes an in-place partial of `node`
        unsafe: any non-Toast overlay (modal dim backdrops extend past their
        rect), or a Toast whose rect intersects the node's."""
        try:
            nx, ny, nw, nh = node.x, node.y, node.w, node.h
        except Exception:
            return True
        for o in self._overlays:
            if not isinstance(o, Toast) and getattr(o, 'modal', True):
                return True
            try:
                if nx < o.x + o.w and o.x < nx + nw and ny < o.y + o.h and o.y < ny + nh:
                    return True
            except Exception:
                return True
        return False

    def redraw_widgets(self, widgets):
        """Scene-cache-backed partial redraw: for each damaged widget, restore
        its rect from the last full-scene snapshot (clean background — no
        opacity assumptions) then redraw the widget. Costs ~tens of ms for a
        few widgets vs the ~700 ms interpreter full redraw. Falls back to a
        full redraw if the loop isn't ready or the scene cache is missing/
        stale (resolution change). Widgets that draw outside their rect
        (shadows) skip that during partial passes — gui.in_partial_redraw() —
        since the cache already contains it."""
        if not self._loop_prepared or not getattr(self, '_scene_cached', False):
            self._dirty = True
            return
        # Collect the actually-paintable widgets (visible, on the active tab,
        # and — under a modal — inside the overlay tree). Restore each rect
        # from the scene cache first; a restore failure (stale cache) forces
        # a full redraw for correctness.
        paint = []
        modal = bool(self._overlays) and self._modal_overlay_open()
        for w in widgets:
            if w is None or not self._widget_shown(w):
                continue
            # Popup closed after this entry was queued: never repaint it
            # (same rule as invalidate_widget's entry check).
            if getattr(w, '_was_overlay', False) and w not in self._overlays:
                continue
            if modal and not self._in_overlay_tree(w):
                continue
            # Under a light (non-modal) overlay: painting a widget that the
            # popup covers would erase popup pixels — skip it (cache-dirty
            # flag survives; pop_overlay requeues intersecting widgets).
            if (not modal and self._overlays and not self._in_overlay_tree(w)
                    and self._overlay_blocks_partial(w)):
                continue
            paint.append(w)
        if not paint:
            # Nothing paintable — but do NOT clear self._dirty here: a full
            # redraw queued by another path this step (tooltip hide, software
            # cursor, throttle-deferred) was being swallowed, leaving stale
            # pixels (e.g. tooltip ghosts) on screen.
            return
        # Escalate to one full redraw only when the damage covers essentially
        # the WHOLE screen. Two thresholds were retuned after board telemetry:
        #  - COUNT: the old `>= 8` escalated any handler touching many SMALL
        #    widgets (checkbox/combobox/tab dirties summary + 4 status panes +
        #    header + activity ≈ 8-12 tiny rects) to a blocking full — the
        #    click/selection lag. The 24 ms frame budget below keeps the loop
        #    responsive at any count, so the count backstop sits near the 32
        #    queue cap for pathological bursts only.
        #  - AREA: the old `>= 1/3 screen` escalated big-CARD damage to a full.
        #    But a full re-runs each ShowcaseCard's draw_shadow (~90 ms/card,
        #    board TABVIEW_DRAW: ~100 ms per dirty card) — whereas a card
        #    PARTIAL skips the shadow (in_partial_redraw) and costs a fraction.
        #    So a full is only genuinely cheaper when damage is near-total;
        #    below that, staying on shadow-free partials wins. Raised to 5/6.
        _damage_area = 0
        for _pw in paint:
            try:
                _damage_area += max(0, int(_pw.w)) * max(0, int(_pw.h))
            except Exception:
                _damage_area = self._screen_w * self._screen_h
                break
        if len(paint) >= 28 or _damage_area >= (self._screen_w * self._screen_h) * 5 // 6:
            # Full redraw repaints the vacated areas too — drop any pending
            # geometry-union damage so a later partial doesn't restore a
            # stale old rect.
            for _pw in paint:
                if getattr(_pw, '_damage_prev', None) is not None:
                    _pw._damage_prev = None
            self._dirty_widgets = []
            self.redraw(getattr(self, '_mx', 0), getattr(self, '_my', 0))
            self._dirty = False
            self._hover_retint()
            return
        _gui.set_display(self._display)
        _gui.begin_frame()
        self._partial_pass = True
        # FRAME TIME BUDGET: painting the whole damage queue in one frame
        # blocked the loop for hundreds of ms on busy clicks (queue now holds
        # up to 32 widgets), freezing animations and mouse response. Spend at
        # most ~24 ms per frame; requeue the remainder for the next frame
        # (>=16 ms later) so damage drains while the loop stays live.
        _budget_t0 = ticks_ms()
        _deferred = None
        for _pi, w in enumerate(paint):
            if _pi > 0 and ticks_diff(ticks_ms(), _budget_t0) >= 24:
                _deferred = paint[_pi:]
                break
            # Inflate the restore by the focus-ring margin (ring draws at
            # rect±sc(2)+1): a blur partial must erase the old ring, not
            # just the widget body. Extra restored pixels are identical
            # scene-cache content — harmless.
            _m = sc(3)
            _bx0 = int(w.x)
            _by0 = int(w.y)
            _bx1 = int(w.x) + int(w.w)
            _by1 = int(w.y) + int(w.h)
            # Geometry change (move/resize/retext): extend the damage to the
            # union with the vacated rect so the old pixels are restored from
            # the scene cache and erased — no full redraw, no ghost.
            _dp = getattr(w, '_damage_prev', None)
            if _dp is not None:
                w._damage_prev = None
                try:
                    _px, _py, _pw, _ph = _dp
                    if _px < _bx0: _bx0 = _px
                    if _py < _by0: _by0 = _py
                    if _px + _pw > _bx1: _bx1 = _px + _pw
                    if _py + _ph > _by1: _by1 = _py + _ph
                except Exception:
                    pass
            _rx = max(0, _bx0 - _m)
            _ry = max(0, _by0 - _m)
            _rw = min(self._screen_w - _rx, _bx1 + _m - _rx)
            _rh = min(self._screen_h - _ry, _by1 + _m - _ry)
            # A live surface (LiveView) repaints its whole rect itself every
            # frame: no scene restore before, no cache capture and no scene
            # update after - at 4K each is a 33 MB copy per frame.
            _live = getattr(w, '_live_surface', False)
            try:
                if _rw <= 0 or _rh <= 0 or not (_live or _gui.scene_restore_rect(_rx, _ry, _rw, _rh)):
                    # Stale/invalid cache: bail to a full redraw for safety.
                    self._partial_pass = False
                    _gui.end_frame()
                    self._dirty = True
                    return
            except Exception:
                self._partial_pass = False
                _gui.end_frame()
                self._dirty = True
                return
            # Composite flip (tab switch): blit the widget's stored surface
            # in one native call instead of the interpreted draw. Falls back
            # to a real draw when the blit misses (no capture yet, geometry
            # changed).
            _blitted = False
            if HAS_WIDGET_CACHE and getattr(w, '_composite_flip', False):
                w._composite_flip = False
                _fcid = getattr(w, '_cache_id', 0)
                if _fcid:
                    try:
                        _blitted = bool(_native_gui.widget_cache_blit(
                            _fcid, int(w.x), int(w.y), int(w.w), int(w.h)))
                    except Exception:
                        _blitted = False
                if _blitted:
                    w._cache_dirty = False
                    # The blit proves the stored composite matches the
                    # screen — re-certify it (the click dispatcher's
                    # invalidate poisoned it moments ago).
                    if getattr(w, '_tab_clean', None) is not None:
                        try:
                            w._tab_clean[w.active] = True
                        except Exception:
                            pass
            if not _blitted:
                self._safe_widget_call(w, 'draw', 'draw')
            # Pixels are on screen now — hidden-invalidate escalation uses
            # this to skip widgets that were never painted.
            w._painted = True
            # Recapture the widget's bitmap cache from the fresh pixels and
            # clear its dirty flag. Without this, caches only heal on FULL
            # redraws — and now that hover/tooltips no longer force fulls,
            # every partial left its widget dirty FOREVER, so the native
            # hover path decayed to 'nocache' fallbacks card by card
            # (observed as hov=3/5 → 0/10/nocache over a session).
            # Ancestors correctly stay dirty (their composites are stale);
            # the nearest-ancestor walk only needs THIS widget clean.
            if HAS_WIDGET_CACHE and not _blitted and not _live:
                cid = getattr(w, '_cache_id', 0)
                if not cid:
                    self._cache_seq = getattr(self, '_cache_seq', 0) + 1
                    cid = self._cache_seq
                    w._cache_id = cid
                try:
                    _native_gui.widget_cache_capture(cid, int(w.x), int(w.y), int(w.w), int(w.h))
                    w._cache_dirty = False
                except Exception:
                    pass
            # Sync the scene snapshot with what was just painted (same
            # inflated rect as the restore). Without this every partial made
            # the snapshot staler and later restores — especially the
            # focus-ring margins — painted stale rings of old pixels around
            # repainted widgets (the on-screen appearance inconsistency).
            # Register the painted rect for the exact-rect present: this
            # frame's end_frame flushes just these rects, not full-width
            # row bands.
            if HAS_FRAME_RECT:
                try:
                    _native_gui.frame_rect(_rx, _ry, _rw, _rh)
                except Exception:
                    pass
            if not _live:
                try:
                    _gui.scene_update_rect(_rx, _ry, _rw, _rh)
                except Exception:
                    pass
            # Heal ANCESTOR composites in place with the same inflated rect
            # (fresh screen pixels), then mark them clean. Without this,
            # every child partial left containers cache-dirty forever, so
            # the next full redraw re-rendered TabView interpreted
            # (200-360 ms) instead of blitting its composite. Safe because
            # _mark_cache_dirty re-dirties the whole chain on every new
            # invalidate: a pending-but-unpainted sibling keeps its
            # ancestors dirty until IT paints (or a full re-renders them).
            # The native call succeeds only if the cached composite matches
            # the ancestor's current geometry; on failure the ancestor
            # stays dirty and next full re-renders it — today's behavior.
            if HAS_CACHE_UPDATE:
                _anc = getattr(w, '_parent', None)
                _adepth = 0
                while _anc is not None and _adepth < 16:
                    _aid = getattr(_anc, '_cache_id', 0)
                    if _aid:
                        try:
                            if _native_gui.widget_cache_update_rect(
                                    _aid, int(_anc.x), int(_anc.y),
                                    int(_anc.w), int(_anc.h),
                                    _rx, _ry, _rw, _rh):
                                _anc._cache_dirty = False
                                # A healed TabView composite is current for
                                # its active tab; still-pending children
                                # re-poison it in the re-mark pass below.
                                if getattr(_anc, '_tab_clean', None) is not None:
                                    _anc._tab_clean[_anc.active] = True
                        except Exception:
                            pass
                    _anc = getattr(_anc, '_parent', None)
                    _adepth += 1
        self._partial_pass = False
        _gui.end_frame()
        # Drop only the widgets actually PAINTED this frame from the pending
        # damage queue (budget-deferred ones must stay queued), so a demo
        # calling redraw_widgets() directly doesn't get a second (queued)
        # repaint of the same widgets on the next loop step.
        _painted = paint if _deferred is None else paint[:len(paint) - len(_deferred)]
        if self._dirty_widgets:
            dw = self._dirty_widgets
            keep = []
            for x in dw:
                if x not in _painted:
                    keep.append(x)
            self._dirty_widgets = keep
        # Requeue the widgets that didn't fit this frame's budget.
        if _deferred:
            dw = self._dirty_widgets
            for _dw_w in _deferred:
                if _dw_w not in dw:
                    dw.append(_dw_w)
        # RE-DIRTY the ancestor chains of everything still pending. The heal
        # loop above cleared shared ancestors after patching only the PAINTED
        # leaves; a budget-deferred or filter-skipped sibling's earlier
        # invalidate-time marks were wiped by that, so a full redraw landing
        # before the sibling paints would blit a composite holding its OLD
        # pixels and the update would be lost permanently (review-confirmed:
        # deferral, light-overlay skip, and queue-discard paths). A cheap
        # parent walk per pending widget restores the invariant.
        if HAS_CACHE_UPDATE:
            for _pw in widgets:
                if _pw is not None and _pw not in _painted:
                    self._mark_cache_dirty(_pw)
            for _pw in self._dirty_widgets:
                self._mark_cache_dirty(_pw)
        # CONSUME the dirty flag: we've just redrawn the widgets that changed this
        # tick, so the event loop must NOT also do a full redraw. (Setting a
        # widget's text/value calls invalidate() -> _dirty=True; without clearing
        # it here, a full ~0.5s redraw fires on top of this partial one — the
        # double-redraw that kept fps pinned at ~1.)
        self._dirty = False
        # A partial that painted over the natively-tinted hover widget shows
        # clean pixels — re-apply the tint (idempotent, blends from cache).
        self._hover_retint()
        # Same for a visible tooltip: a partial overlapping its rect erased
        # part of it (the scene cache is tooltip-free by design) — re-stamp
        # it at its shown position.
        if self._tip_show:
            pos = getattr(self, '_tip_pos', None)
            if pos is not None:
                try:
                    _gui.begin_frame()
                    self._draw_tooltip(pos[0], pos[1])
                    _gui.end_frame()
                except Exception:
                    pass

    def stop(self):
        self._running = False

    def _prepare_loop(self):
        if self._loop_prepared:
            return
        # An ESC / ENTER still held from the window before must not close or
        # press this one (2026-12-22).
        keys_at_open = getattr(_native_gui, 'keys_at_open', None)
        if keys_at_open is not None:
            keys_at_open()
        _gpu_3d_startup_status_once()
        self._running = True
        self._sync_display_metrics()
        mx, my, btns = _mouse_state()
        # Mark prepared BEFORE the initial redraw: _draw_child only routes
        # children through the per-widget bitmap cache once _loop_prepared is
        # set, and this first full redraw is the one chance to create child
        # caches while every container actually runs its draw() (later fulls
        # blit container composites without descending). Without this, card/
        # child caches never exist and the native hover path can't engage.
        self._loop_prepared = True
        self.redraw(mx, my)
        self._queued_input_state = (mx, my, btns)
        self._prev_mx = 0
        self._prev_my = 0
        self._prev_btn = 0
        now = ticks_ms()
        self._last_frame = now
        self._last_display_sync = now
        self._last_input_tick = now
        self._loop_prepared = True
        _persistence_notice_once(self)

    def _finish_loop(self):
        global _background_apps
        # 2026-10-27: release background screen ownership UNCONDITIONALLY,
        # before the prepared-check early return. A background run that raised
        # inside _prepare_loop() leaves _loop_prepared False; the old early
        # return then skipped the flag clear, so BG_GUI_APP_ACTIVE stayed set
        # for the rest of the boot and every later script exit skipped the
        # boot-logo restore (screen stuck on the last GUI frame).
        _background_apps = []
        # No background app survives loop teardown: the screen now belongs to
        # the console again, so the kernel may restore the boot-logo screen
        # when the current script returns.
        _native_set_background_active(False)
        if not self._loop_prepared:
            return

        self._clear_native_cursor_overlay()

        # Stop timers first so teardown cannot race active callbacks.
        for timer in self._timers[:]:
            try:
                timer.stop()
            except Exception:
                pass
        self._timers.clear()

        self.widgets = []
        self._overlays = []

        _gui.mark_dirty()
        self._loop_prepared = False

    def _step(self):
        # Re-entrancy guard (hardening): an event handler that pumps the loop
        # (opens a nested modal that spins, calls app._step, or drives redraw
        # from inside a callback) must not re-enter dispatch — the shared
        # per-step mouse/dirty/drag state is not stacked, so a nested step
        # would clobber the outer one's input edges mid-flight. Bail cleanly;
        # the outer step continues. Medical-grade determinism: one dispatch at
        # a time.
        if getattr(self, '_in_step', False):
            return True
        self._in_step = True
        try:
            return self._step_guarded()
        finally:
            self._in_step = False

    def _step_guarded(self):
        # Run a GC pass at the FRAME BOUNDARY before any new allocations.
        # Crucially: do NOT disable() the collector for the dispatch body.
        # The earlier disable() approach traded one failure mode for another:
        # blocking collection let freed GC blocks accumulate with their old
        # contents.  The recursive hover hot path (_step → _step_inner →
        # _update_hover → _deep_hit_widget × N) allocates a fresh
        # mp_code_state_t per Python frame; m_new_obj_var does not zero the
        # block, so a slot that previously held graphics data (e.g. a row of
        # RGB565 pixels at 0x0080 = dark-green) bleeds the pattern
        # 0x0080008000800080 into code_state->ip and code_state->sp —
        # observed as EC=0x25 / FAR=0x0080008000800080 in the VM's main
        # opcode-fetch (LDRB W0, [X19], #1).
        #
        # Letting GC run normally clears those stale blocks.  The C-side
        # stack-top wrapper in nexusai_mp.c already covers the GC's mark
        # window correctly, so this is now safe.
        # Collect only after a step that did allocation-heavy work (input, timer,
        # hover, click, or a redraw). The run() loop spins many idle iterations
        # between redraws; collecting on each one burns ~16ms apiece and is the
        # dominant frame-time sink (FRAMETIME nondraw). Idle steps churn no
        # dangerous GC blocks — the mp_code_state allocations the crash guard
        # cares about happen only on work steps, and every work step is still
        # followed by a collect before any block reuse (see _step_inner, which
        # sets self._did_work). Automatic GC still runs under allocation pressure.
        # A collect on the 128 MiB heap costs ~172 ms (measured, GUIPERF), so it
        # must be RARE. Drive it by ALLOCATION PRESSURE, not a timer: a light
        # animation keeps _did_work true every frame but a scene-cache partial
        # allocates almost nothing, so a fixed 1/s collect was burning 172 ms/s
        # reclaiming a few KB. Collect only once ~24 MiB has been allocated
        # since the last collect (gc.mem_alloc grows monotonically between
        # collects), with a long time cap as a floor. MICROPY_GC_ALLOC_THRESHOLD
        # and heap-full pressure remain the safety backstops.
        # NOTE: do NOT probe gc.mem_alloc()/mem_free() here — gc_info() walks
        # the entire 128 MiB block table (~8M entries) per call (~18 ms),
        # which cost more than the collect it was meant to schedule. The cheap
        # MICROPY_GC_ALLOC_THRESHOLD auto-collect already drives collection by
        # allocation (a counter, no scan); this explicit collect is just a
        # low-frequency frame-boundary safety net. 4 s interval keeps its
        # amortised cost (~172 ms / 4 s ≈ 4%) low without the scan.
        self._perf_gc_ms = 0
        if _gc is not None and getattr(self, '_did_work', True):
            _now_gc = ticks_ms()
            _last_gc = getattr(self, '_last_gc_collect', None)
            _last_input = getattr(self, '_last_input_tick', _now_gc)
            _since_input = ticks_diff(_now_gc, _last_input)
            _gc_due = (_last_gc is None) or (ticks_diff(_now_gc, _last_gc) >= 4000)
            _gc_force_due = (_last_gc is not None) and (ticks_diff(_now_gc, _last_gc) >= 15000)
            _buttons_down = bool(getattr(self, '_prev_btn', 0))
            _idle_frame = (not self._dirty and not self._dirty_widgets and not _buttons_down)
            # Avoid GC hitching during active interaction/animation bursts.
            # Run the explicit collect once input has been quiet briefly, with
            # a long safety cap to avoid starving collection indefinitely.
            _should_collect = (_gc_due and _idle_frame and _since_input >= 700) or (
                _gc_force_due and not _buttons_down
            )
            if _should_collect:
                self._last_gc_collect = _now_gc
                try:
                    _t_gc0 = ticks_ms()
                    _gc.collect()
                    self._perf_gc_ms = ticks_diff(ticks_ms(), _t_gc0)
                except Exception:
                    pass
        try:
            return self._step_inner()
        except BaseException as exc:
            # 2026-09-29 (SVC): KeyboardInterrupt is the operator's Ctrl-C from
            # the MicroPython VM hook (src/kernel/svc.rs).  Treat it as a stop
            # request so _finish_loop() restores the display, rather than a
            # fault to log and carry on from.
            if isinstance(exc, KeyboardInterrupt):
                self._running = False
                return False
            # Last-resort containment: catch ANYTHING that escapes the
            # event-dispatch body, including MemoryError / RecursionError.
            # An exception that crosses this boundary unwinds through
            # ~7 mp_execute_bytecode frames and can re-trigger the VM
            # exception-walker fault (mp_execute_bytecode+0xE0).
            if isinstance(exc, MemoryError):
                self._memerr_recover()
                return True
            try:
                self._fault_count += 1
                self._log_fault('gui step fault', exc)
            except BaseException:
                pass
            return True


    def _step_inner(self):
        if not self._loop_prepared:
            self._prepare_loop()
        if not self._running:
            self._finish_loop()
            return False

        now = ticks_ms()
        last_display_sync = getattr(self, '_last_display_sync', 0)
        if ticks_diff(now, last_display_sync) >= 250:
            self._sync_display_metrics()
            self._last_display_sync = now
        queued_input_state = getattr(self, '_queued_input_state', None)
        if queued_input_state is not None:
            mx, my, btns = queued_input_state
            self._queued_input_state = None
        else:
            mx, my, btns = _mouse_state()
        moved = (mx != self._prev_mx or my != self._prev_my)

        lb  = bool(btns & 1)
        rb  = bool(btns & 2)
        plb = bool(self._prev_btn & 1)
        prb = bool(self._prev_btn & 2)
        left_press = lb and not plb
        left_release = plb and not lb
        right_press = rb and not prb

        if moved or left_press or left_release or right_press:
            self._last_input_tick = now

        hover_tested = False
        _t_cur = 0
        if moved:
            _t0 = ticks_ms()
            if not self._move_native_cursor_overlay(mx, my):
                self._dirty = True
                self._dirty_why = 'swcur'
            _t_cur = ticks_diff(ticks_ms(), _t0)
            # Throttle the hover hit-test: it's a full interpreted walk of the
            # widget tree (allocation-heavy — the reason work steps collect),
            # and running it on EVERY motion step made mouse movement gate the
            # whole loop on ~16 ms gc.collect() passes. 30 ms hover latency is
            # imperceptible; pure-motion steps between tests allocate nothing
            # (the native cursor overlay move is C-side) and skip the collect.
            _lht = getattr(self, '_last_hover_test', None)
            if _lht is None or ticks_diff(now, _lht) >= 30:
                self._last_hover_test = now
                hover_tested = True
                _t0 = ticks_ms()
                self._update_hover(mx, my, now)
                _t_cur += ticks_diff(ticks_ms(), _t0)

        # Re-enabled after fixing the underlying AttributeError: hovering
        # over a Toast (which had no .tooltip attribute) was raising
        # AttributeError through ~7 mp_execute_bytecode frames →
        # EC=0x25.  Toast now declares `tooltip = ''` and _check_tooltip
        # uses `getattr(..., 'tooltip', None)` so the access path is
        # AttributeError-free regardless of what's in _overlays.
        self._check_tooltip(now, btns, mx, my)

        to_remove = None
        # Skip the defensive list copy on idle steps (no timers): the copy
        # allocated a list on EVERY loop iteration even when empty.
        for t in (self._timers[:] if self._timers else ()):
            try:
                dw_before = len(self._dirty_widgets)
                if t._check(now):
                    # A timer callback that invalidated specific widgets gets a
                    # partial redraw (animation ticks: progress bars, sliders);
                    # only callbacks that queued nothing keep the legacy
                    # full-scene dirty (they may have mutated state directly).
                    #
                    # Not while a whole-screen live picture is the app's only
                    # widget and the kernel shows its frames (LiveView._run):
                    # there is nothing of the scene to repaint, and the full
                    # redraw (a screen clear and a scene copy under a running
                    # picture, at the timer's rate) showed as flicker on the
                    # board 2026-12-19.  A callback that wants one calls
                    # app.invalidate().
                    if len(self._dirty_widgets) == dw_before:
                        _ls = getattr(self, '_live_stream', None)
                        if not (_ls is not None and _ls.visible
                                and not self._overlays
                                and len(self.widgets) == 1
                                and self.widgets[0] is _ls):
                            self._dirty = True
                            self._dirty_why = 'timer'
            except Exception as exc:
                t.stop()
                self._report_fault('timer', exc)
            if not t.active:
                if to_remove is None:
                    to_remove = []
                to_remove.append(t)
        if to_remove:
            for t in to_remove:
                self._timers.remove(t)

        key_events_processed = 0
        while True:
            if key_events_processed >= _MAX_KEY_EVENTS_PER_STEP:
                break
            ev = pop_key()
            if ev is None:
                break
            key_events_processed += 1
            self._last_input_tick = now
            code, pk = ev
            pressed = bool(pk)
            # No unconditional full-scene dirty here: typing in a focused
            # widget repaints via invalidate_widget() below, and Tab/focus
            # moves invalidate through set_focus(). Only paths whose effects
            # aren't captured by a queued partial (shortcut callbacks that
            # mutate state directly, overlay key handling) escalate to a
            # full redraw. Previously every keystroke forced the ~full
            # interpreter redraw, pinning held-key repeat at ~1 fps.
            _dw_before_key = len(self._dirty_widgets)

            if code == KEY_CAPS and pressed:
                self._caps = not self._caps
                continue

            if pressed and self._shortcuts:
                handled = False
                c_now = _ctrl_now()
                s_now = _shift_now()
                a_now = _alt_now()
                for sc_code, sc_ctrl, sc_shift, sc_alt, sc_cb in self._shortcuts:
                    if (code == sc_code and
                            c_now == sc_ctrl and s_now == sc_shift and a_now == sc_alt):
                        try:
                            sc_cb()
                        except Exception as exc:
                            self._report_fault('shortcut', exc)
                        handled = True
                        break
                if handled:
                    # Shortcut callbacks may mutate arbitrary state; if the
                    # callback queued partials, honor them — otherwise fall
                    # back to a full redraw (same heuristic as timers).
                    if len(self._dirty_widgets) == _dw_before_key:
                        self._dirty = True
                        self._dirty_why = 'key'
                    continue
            else:
                s_now = None

            if code == KEY_ESC and pressed:
                # A toast takes no key: ESC is for what lies under it (ESC
                # with a toast over a dialog ended the app before).
                top = None
                for o in reversed(self._overlays):
                    if not isinstance(o, Toast):
                        top = o
                        break
                if top is not None:
                    overlays_before = len(self._overlays)
                    if hasattr(top, 'on_key'):
                        self._safe_widget_call(top, 'overlay key', 'on_key', code, pressed)
                        # Overlay key handling can change overlay visuals or
                        # dismiss it — overlays aren't in the scene cache, so
                        # a full redraw is required.
                        self._dirty = True
                        self._dirty_why = 'key'
                    # ESC that did not dismiss the overlay: an open popup
                    # (dropdown list, menu, context menu) is closed - the
                    # operator cancels a list, the app stays (before, ESC
                    # over an open dropdown ended the whole app).  A toast
                    # is passed over.  Only with none of them is it the
                    # global exit request, so users can always leave.
                    if self._running and len(self._overlays) >= overlays_before:
                        if not self._dismiss_popups(None, topmost_only=True):
                            self._running = False
                else:
                    self._running = False
                continue

            if code == KEY_TAB and pressed:
                rev = s_now if s_now is not None else _shift_now()
                f = self._focus
                if (f is not None
                        and (not self._overlays or self._in_overlay_tree(f))
                        and _safe_invoke_callback(f, f.takes_tab, 'tab', rev)):
                    self.invalidate_widget(f)
                    continue
                self._cycle_focus(reverse=rev)
                continue

            f = self._focus
            # A key never reaches a widget UNDER a modal window (Enter on the
            # button that opened a confirmation pressed it again), nor one
            # that is hidden or switched off.
            if (f is not None
                    and getattr(f, 'enabled', True) and getattr(f, 'visible', True)
                    and (not self._modal_overlay_open() or self._in_overlay_tree(f))):
                self._safe_widget_call(self._focus, 'key input', 'on_key', code, pressed)
                if pressed:
                    # Text/value widgets mutate state in on_key without
                    # invalidating themselves — repaint just the focused
                    # widget (scene-cache partial), not the whole scene.
                    self.invalidate_widget(self._focus)

        if not self._running:
            self._finish_loop()
            return False

        badge_toggle_handled = False
        if left_press:
            if self._point_in_gpu_3d_badge(mx, my):
                self._gpu_3d_diag_visible = not self._gpu_3d_diag_visible
                self._dirty = True
                badge_toggle_handled = True
            else:
                if self._gpu_3d_diag_visible:
                    self._gpu_3d_diag_visible = False

                self._drag_wid = None
                hit = self._hit_widget(mx, my)
                # A press outside an open menu / dropdown list closes it and
                # does nothing else: it must not also press what lies under
                # the pointer.  The popup's owner (the dropdown, the menu
                # bar) still gets the press and closes or switches itself.
                if self._popups_open() and self._dismiss_popups(hit):
                    hit = None
                    self._dbl_wid = None

                if hit is not None:
                    if getattr(hit, 'focusable', False):
                        self.set_focus(hit)
                    self._drag_wid = hit
                    self._drag_ox = mx - hit.x
                    self._drag_oy = my - hit.y
                    self._press_time = now
                    self._press_x = mx
                    self._press_y = my
                    self._longpress_fired = False
                    self._safe_widget_call(hit, 'press', 'on_press', mx, my)
                    if (hit is self._dbl_wid and
                            getattr(hit, 'enabled', True) and getattr(hit, 'visible', True) and
                            ticks_diff(now, self._dbl_time) < 500):
                        if type(hit).on_double_click is Widget.on_double_click:
                            # No double-click action of its own (check box,
                            # +/- of a number field, tab): the second quick
                            # tap is a tap, it was lost before.
                            self._safe_widget_call(hit, 'click', 'on_click', mx, my)
                        else:
                            self._safe_widget_call(hit, 'double click', 'on_double_click', mx, my)
                        self._dbl_wid = None
                    else:
                        if getattr(hit, 'enabled', True) and getattr(hit, 'visible', True):
                            self._safe_widget_call(hit, 'click', 'on_click', mx, my)
                            self._dbl_wid = hit
                            self._dbl_time = now
                    # Partial repaint of the clicked widget (pressed visual)
                    # instead of the unconditional full-scene redraw that
                    # froze animations ~200-330 ms per click. Handlers that
                    # changed other widgets invalidate() them (queued
                    # partials), and app-level changes call app.invalidate()
                    # (full) themselves — both still honored.
                    # no_click_repaint: containers with no pressed visual
                    # (TabView body) opt out — repainting a TabView costs
                    # 200-330 ms of interpreted child redraw per click and
                    # was the dominant click-lag source. Widgets that DO
                    # change on click (tab strip) invalidate() themselves.
                    if not getattr(hit, 'no_click_repaint', False):
                        # front=True: the pressed widget paints first this
                        # frame — immediate press feedback ahead of the
                        # handler's summary/status/header partials.
                        self.invalidate_widget(hit, front=True)
                else:
                    self.set_focus(None)

        if not badge_toggle_handled:
            if lb and self._drag_wid and not self._longpress_fired:
                if ticks_diff(now, self._press_time) >= TOUCH_LONG_PRESS_MS:
                    dx = mx - self._press_x
                    dy = my - self._press_y
                    max_move = touch_px(TOUCH_LONG_PRESS_MOVE_PX)
                    if (-max_move <= dx <= max_move and
                            -max_move <= dy <= max_move):
                        _dw_before_lp = len(self._dirty_widgets)
                        self._safe_widget_call(self._drag_wid, 'long press', 'on_long_press', mx, my)
                        self._longpress_fired = True
                        # Long-press handlers often open menus/overlays or
                        # mutate app state — full redraw unless the handler
                        # queued its own partials.
                        if len(self._dirty_widgets) == _dw_before_lp:
                            self._dirty = True
                            self._dirty_why = 'longpress'

            if lb and moved and self._drag_wid:
                _dw2 = self._drag_wid
                _pre_rect = (_dw2.x, _dw2.y, _dw2.w, _dw2.h)
                self._safe_widget_call(_dw2, 'drag', 'on_drag', mx, my, self._drag_ox, self._drag_oy)
                # In-place drags (Slider/ScrollBar value changes) repaint as
                # a per-widget partial — the previous unconditional full-scene
                # redraw ran the ~0.5 s interpreter repaint on EVERY drag
                # frame. A drag that moved/resized the widget (Window title
                # drag, resize grip) still needs the full redraw: the partial
                # path can't restore the vacated old rect.
                if (_dw2.x, _dw2.y, _dw2.w, _dw2.h) == _pre_rect:
                    # Dragged widget (slider thumb/scrollbar) paints first so
                    # it tracks the cursor without trailing sibling partials.
                    self.invalidate_widget(_dw2, front=True)
                else:
                    self._dirty = True
                    self._dirty_why = 'drag-move'

            if left_release and self._drag_wid:
                _rw = self._drag_wid
                self._safe_widget_call(_rw, 'release', 'on_release', mx, my)
                self._drag_wid = None
                self._longpress_fired = False
                if not getattr(_rw, 'no_click_repaint', False):
                    self.invalidate_widget(_rw, front=True)

            if right_press:
                hit = self._hit_widget(mx, my)
                if hit is not None:
                    self._safe_widget_call(hit, 'right click', 'on_right_click', mx, my)
                    self.invalidate_widget(hit, front=True)

        self._prev_mx = mx
        self._prev_my = my
        self._prev_btn = btns

        # Did this step do allocation-heavy work? Drives the conditional GC in
        # _step so idle spin iterations skip the per-step collect. self._dirty
        # captures timers/keys/clicks; `moved` captures the hover hit-test path;
        # key_events_processed captures key input.
        # Pure-motion steps (native cursor overlay move, hover test skipped)
        # do no Python-side allocation — they must NOT count as work, or every
        # mouse move pays the ~16 ms frame-boundary gc.collect().
        self._did_work = bool(
            hover_tested or left_press or left_release or right_press
            or self._dirty or self._dirty_widgets or key_events_processed
        )

        _red_full = 0
        _red_part = 0
        if self._dirty:
            if (not _HAS_REAL_TICKS) or ticks_diff(now, self._last_frame) >= 16:
                # Discarding queued partials in favor of the full: re-dirty
                # their ancestor chains first, or a previously healed-clean
                # container would blit a composite missing these widgets'
                # pending changes (the full only re-renders dirty caches).
                if HAS_CACHE_UPDATE and self._dirty_widgets:
                    for _pw in self._dirty_widgets:
                        self._mark_cache_dirty(_pw)
                self._dirty_widgets = []
                _t0 = ticks_ms()
                self.redraw(mx, my)
                _red_full = ticks_diff(ticks_ms(), _t0)
                self._last_frame = now
        elif self._dirty_widgets:
            if (not _HAS_REAL_TICKS) or ticks_diff(now, self._last_frame) >= 16:
                wl = self._dirty_widgets
                self._dirty_widgets = []
                _t0 = ticks_ms()
                if self._native_cursor_overlay_enabled():
                    self.redraw_widgets(wl)
                else:
                    # Software cursor lives in the framebuffer: a partial
                    # widget repaint could erase it. Full redraw restores it.
                    self.redraw(mx, my)
                _red_part = ticks_diff(ticks_ms(), _t0)
                self._last_frame = now

        # ── GUIPERF telemetry: per-segment step costs over serial, one line
        # per ~2 s, so slowness is attributed (gc / cursor+hover / redraws)
        # instead of guessed. Negligible cost: a few ints per step.
        p = getattr(self, '_perf', None)
        if p is None:
            p = self._perf = [0, 0, 0, 0, 0, 0, 0, 0, now]  # n,gc,cur,fulln,fullms,partn,partms,step_ms,last
        p[0] += 1
        p[1] += getattr(self, '_perf_gc_ms', 0)
        p[2] += _t_cur
        if _red_full:
            p[3] += 1
            p[4] += _red_full
            # Attribute EVERY full redraw, not just the last one per window:
            # why= showed a single label while 4-14 fulls/2s fired, which
            # hides the actual trigger mix (timer vs app.invalidate vs hover
            # fallback vs overflow).
            _wc = getattr(self, '_perf_why', None)
            if _wc is None:
                _wc = self._perf_why = {}
            _k = getattr(self, '_dirty_why', '-') or '-'
            _wc[_k] = _wc.get(_k, 0) + 1
        if _red_part:
            p[5] += 1
            p[6] += _red_part
        p[7] += ticks_diff(ticks_ms(), now)
        if ticks_diff(now, p[8]) >= 2000:
            if _GUIPERF_LOG:
                try:
                    _wc = getattr(self, '_perf_why', None) or {}
                    _why = ','.join('%s:%d' % (k, _wc[k]) for k in _wc) or '-'
                    print("GUIPERF steps=%d gc_ms=%d curhov_ms=%d full=%dx/%dms part=%dx/%dms step_ms=%d rt=%d why=%s slow=%s/%dms hov=%d/%d/%s" % (
                        p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7],
                        1 if _HAS_REAL_TICKS else 0, _why,
                        getattr(self, '_perf_slow_name', '-'), getattr(self, '_perf_slow_ms', 0),
                        getattr(self, '_perf_hovna', 0), getattr(self, '_perf_hovfb', 0),
                        getattr(self, '_hov_r', '-')))
                except Exception:
                    pass
            self._perf_why = {}
            self._perf_hovna = 0
            self._perf_hovfb = 0
            self._hov_r = '-'
            self._perf = [0, 0, 0, 0, 0, 0, 0, 0, now]
            self._perf_slow_ms = 0
            self._perf_slow_name = '-'

        if not self._running:
            self._finish_loop()
            return False

        # ── Idle doze ────────────────────────────────────────────────────
        # A provably-idle step hands the core back via a native WFE wait
        # (woken every ~2 ms by the timer tick, which re-polls USB HID —
        # the sole input source). Without this the loop spins at ~2500
        # steps/s at 100% CPU while drawing nothing. Placed AFTER the perf
        # accounting so doze time never pollutes step_ms. Gate:
        #   - real clock only (soft-ticker timings would go bogus),
        #   - no button held/edge this step (long-press timing at 650 ms
        #     is detected in Python and must keep stepping),
        #   - no key activity, no motion,
        #   - nothing queued to draw (a throttle-deferred redraw lives in
        #     _dirty/_dirty_widgets and must not be dozed past).
        # Budget: time to the nearest active timer, capped at 50 ms — the
        # 600 ms tooltip and 250 ms metrics cadences sit above the cap.
        # `moved` no longer blocks the doze: pure motion is tracked INSIDE
        # idle_wait (the native loop moves the HW cursor per report and only
        # wakes Python at the deadline), so continuous mouse movement costs
        # ~2 register writes per report instead of a full ~0.5 ms Python
        # step — the confirmed cause of "mouse movement slows the
        # animation". Hover follows on each wake (<=30 ms cadence below).
        if (HAS_IDLE_WAIT and _HAS_REAL_TICKS
                and not btns
                and not left_press and not left_release and not right_press
                and key_events_processed == 0
                and not self._dirty and not self._dirty_widgets):
            _budget = 30 if moved else 50
            for t in self._timers:
                if t.active:
                    _due = ticks_diff(t._next, now)
                    if _due < _budget:
                        _budget = _due
            # A whole-screen live picture: the kernel shows frames for the
            # same time instead of sleeping (LiveView._run), unless
            # something is open on top of it.
            _ls = getattr(self, '_live_stream', None)
            if (_budget > 0 and _ls is not None and _ls.visible
                    and not self._overlays):
                # The picture runs until the next timer is due (at most
                # 100 ms), not the 50 ms doze cap: every return to this
                # loop is a gap between two frames (board 2026-12-19, the
                # live view less smooth than `camera stream`).  Keys and
                # buttons end the kernel's loop at once.
                _lb = 100
                for t in self._timers:
                    if t.active:
                        _due = ticks_diff(t._next, now)
                        if _due < _lb:
                            _lb = _due
                if _lb < 1:
                    _lb = 1
                try:
                    if _ls._run(_lb, mx, my, btns) > 0:
                        return True
                except ValueError:
                    raise
                except Exception:
                    pass
            if _budget > 0:
                try:
                    # Pass the step-start mouse state as the doze baseline:
                    # motion that arrived mid-step then aborts the doze
                    # immediately instead of waiting out the budget (the
                    # cursor-stutter symptom on continuous movement).
                    _native_gui.idle_wait(_budget, mx, my, btns)
                except Exception:
                    pass
        return True

    @property
    def caps_lock(self):
        """True if Caps Lock is currently active."""
        return self._caps

    @property
    def mouse_pos(self):
        """Current (x, y) mouse position."""
        mx, my, _ = _mouse_state()
        return (mx, my)

    @property
    def mouse_buttons(self):
        """Current mouse button bitmask (bit0=left, bit1=right, bit2=middle)."""
        _, _, btns = _mouse_state()
        return btns

    # ── Event loop ────────────────────────────────────────────────────────────

    def run_background(self):
        global _background_apps
        for other in _background_apps[:]:
            if other is self:
                continue
            other.stop()
            other._finish_loop()
        _background_apps = [self]
        # This app keeps painting after the launching script returns — the
        # kernel's exec-epilogue logo restore must leave the screen alone
        # while the keep-alive poll drives this app.
        _native_set_background_active(True)
        try:
            self._prepare_loop()
        except Exception:
            # 2026-10-27: a prepare failure must not leak background screen
            # ownership — the flag would stay set for the rest of the boot
            # (nothing calls _finish_loop on this path) and every later
            # script exit would skip the boot-logo restore.
            _background_apps = []
            _native_set_background_active(False)
            raise
        return self

    def run(self):
        """Enter the interactive event loop.

        Returns when stop() is called or ESC is pressed (with no open overlays).
        When the launching script returns to the console, the kernel restores
        the NexusAI boot-logo screen (unless a background app is installed via
        run_background()).
        """
        self._prepare_loop()
        while self._running:
            self._step()
        self._finish_loop()

    def _hit_widget(self, mx, my):
        """Return the top-most visible+enabled widget under (mx, my)."""
        try:
            for w in reversed(self._overlays):
                hit = self._deep_hit_widget(w, mx, my, require_enabled=True)
                if hit is not None:
                    return hit
            # Modal input grab: a modal overlay (Dialog) captures ALL input —
            # a click that missed every overlay must NOT fall through to the
            # widgets beneath it. Without this, clicking outside a dialog hit
            # background buttons (their handlers ran and repainted them over
            # the modal — the "background becomes visible / buttons engage"
            # bug). Swallow the click; the dialog's own close button dismisses.
            if self._modal_overlay_open():
                return None
            for w in reversed(self.widgets):
                hit = self._deep_hit_widget(w, mx, my, require_enabled=True)
                if hit is not None:
                    return hit
        except Exception:
            pass
        return None


def _poll_background_apps():
    if not _background_apps:
        return False
    app = _background_apps[-1]
    try:
        return app._step()
    except Exception as exc:
        app._report_fault('background app', exc)
        app.stop()
        app._finish_loop()
        return False
