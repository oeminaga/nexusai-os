"""Interactive customization lab for NexusAI OS MicroPython.

Tabs:
  Theme   – live palette / built-in theme switching with accent swatches
  Desktop – programmatic window / icon management with live counters
  Help    – key bindings and safe-exit button
"""

import gui

# ---------------------------------------------------------------------------
# Palette definitions
# ---------------------------------------------------------------------------
_PALETTES = [
    {
        "name": "Ocean",
        "top": 0xFF0A1424,
        "bot": 0xFF162A42,
        "grid": 0xFF1E3652,
        "accent": 0xFF2AD4FF,
        "accent_hover": 0xFF5EE2FF,
        "text": 0xFFE6F6FF,
        "taskbar": 0xFF0A1020,
        "app_bg": 0xFF0F1A2D,
    },
    {
        "name": "Emerald",
        "top": 0xFF0E1F1B,
        "bot": 0xFF1B3B32,
        "grid": 0xFF2A5044,
        "accent": 0xFF36E29F,
        "accent_hover": 0xFF6BF1BD,
        "text": 0xFFE8FFF7,
        "taskbar": 0xFF0C1714,
        "app_bg": 0xFF122823,
    },
    {
        "name": "Sunset",
        "top": 0xFF2A1320,
        "bot": 0xFF4A1C2D,
        "grid": 0xFF5A2A3C,
        "accent": 0xFFFF8E4A,
        "accent_hover": 0xFFFFB070,
        "text": 0xFFFFF2E8,
        "taskbar": 0xFF1B0E15,
        "app_bg": 0xFF2A1722,
    },
    {
        "name": "Arctic",
        "top": 0xFF1A1A2E,
        "bot": 0xFF16213E,
        "grid": 0xFF0F3460,
        "accent": 0xFF7EC8E3,
        "accent_hover": 0xFFAADEF0,
        "text": 0xFFEEF4FF,
        "taskbar": 0xFF0D0D1A,
        "app_bg": 0xFF141424,
    },
]

_SWATCH_COLORS = [p["accent"] for p in _PALETTES]


def _apply_palette(ctl, p, refresh=True):
    ctl.use_custom_theme(base_index=0)
    ctl.set_wallpaper(p["top"], p["bot"], p["grid"], refresh=False)
    ctl.set_color(gui.THEME_FIELD_ACCENT,       p["accent"],       refresh=False)
    ctl.set_color(gui.THEME_FIELD_ACCENT_HOVER, p["accent_hover"], refresh=False)
    ctl.set_color(gui.THEME_FIELD_TEXT,         p["text"],         refresh=False)
    ctl.set_color(gui.THEME_FIELD_TASKBAR_BG,   p["taskbar"],      refresh=False)
    if refresh:
        ctl.refresh()


# ---------------------------------------------------------------------------
# Colour-swatch helper widget (thin coloured Panel used as a visual indicator)
# ---------------------------------------------------------------------------
class _Swatch(gui.Panel):
    """Small rectangle showing one accent colour per palette."""
    def __init__(self, x, y, w, h, color):
        super().__init__(x, y, w, h, style='flat', bg=color)
        self.color = color

    def set_color(self, color):
        self.color = color
        self.bg    = color
        self.invalidate()


# ---------------------------------------------------------------------------
# Main demo
# ---------------------------------------------------------------------------
def run_demo():
    ctl  = gui.DesktopController()
    sw, sh = ctl.screen_size()

    app = gui.App("Customization Lab", bg=_PALETTES[0]["app_bg"])

    state = {
        "palette_idx": 0,
        "created_windows": [],
        "created_icons":   [],
        "counter":         0,
    }

    sc   = gui.ui_scale()
    pad  = max(int(10 * sc), 8)
    row_h = max(int(38 * sc), 36)
    # Reserve full width for the TabView
    tv_w = sw
    btn_w = max((tv_w - pad * 4) // 3, 110)

    # ── Header panel ────────────────────────────────────────────────────────
    HDR_H = max(int(58 * sc), 52)
    hdr = gui.Panel(0, 0, sw, HDR_H, style='none', bg=0xFF080E1B)
    lbl_title  = gui.Label(pad, pad // 2,
                           "NexusAI OS Customization Lab",
                           fg=0xFFE8F4FF, scale=sc)
    lbl_palette = gui.Label(pad, pad // 2 + int(18 * sc),
                            "Palette: Ocean",
                            fg=0xFF2AD4FF, scale=sc)
    lbl_status = gui.Label(sw // 2, pad // 2 + int(2 * sc),
                           "Status: ready",
                           fg=0xFF7FB7D6, scale=sc)

    # Accent-colour swatches – one per palette, drawn in the header
    swatch_h  = max(int(10 * sc), 8)
    swatch_w  = max(int(18 * sc), 14)
    swatch_y  = HDR_H - swatch_h - max(int(4 * sc), 3)
    swatch_x0 = pad
    _swatches = []
    for i, p in enumerate(_PALETTES):
        s = _Swatch(swatch_x0 + i * (swatch_w + int(3 * sc)),
                    swatch_y, swatch_w, swatch_h, p["accent"])
        _swatches.append(s)
        hdr.add(s)

    hdr.add(lbl_title)
    hdr.add(lbl_palette)
    hdr.add(lbl_status)
    app.add(hdr)

    # ── Tab view ─────────────────────────────────────────────────────────────
    TV_Y = HDR_H + 2
    TV_H = sh - TV_Y
    tv = gui.TabView(0, TV_Y, tv_w, TV_H)
    CONTENT_Y = TV_Y + gui.TabView.TAB_H + pad        # first usable row inside tab
    CONTENT_X = pad

    app.add(tv)

    # ── Helpers ──────────────────────────────────────────────────────────────

    def set_status(msg):
        lbl_status.set_text("Status: " + msg)
        app.invalidate()

    def _update_palette_ui():
        p = _PALETTES[state["palette_idx"]]
        lbl_palette.set_text("Palette: " + p["name"])
        # Swatch colours are fixed per palette — no repaint needed.

    # ── Theme tab callbacks ───────────────────────────────────────────────────

    def apply_selected_palette(_btn=None):
        p = _PALETTES[state["palette_idx"]]
        _apply_palette(ctl, p, refresh=False)   # batch all writes
        app.bg = p["app_bg"]
        _update_palette_ui()
        set_status("applied palette: " + p["name"])  # triggers app.invalidate()
        ctl.refresh()                                  # single desktop flush

    def next_palette(_btn=None):
        state["palette_idx"] = (state["palette_idx"] + 1) % len(_PALETTES)
        apply_selected_palette()

    def prev_palette(_btn=None):
        state["palette_idx"] = (state["palette_idx"] - 1) % len(_PALETTES)
        apply_selected_palette()

    def cycle_theme(_btn=None):
        idx = ctl.cycle_theme()
        ctl.refresh()
        set_status("built-in theme -> #" + str(idx))

    def reset_theme(_btn=None):
        ctl.disable_custom_theme()
        ctl.set_theme(0)
        ctl.refresh()
        state["palette_idx"] = 0
        app.bg = _PALETTES[0]["app_bg"]
        _update_palette_ui()
        set_status("reset to built-in theme 0")

    # ── Desktop tab callbacks ─────────────────────────────────────────────────

    def _update_desktop_labels():
        lbl_win_count.set_text("Windows: " + str(len(state["created_windows"])))
        lbl_icon_count.set_text("Icons:   " + str(len(state["created_icons"])))
        total = len(state["created_windows"]) + len(state["created_icons"])
        progress_bar.value = min(100, total * 10)
        # caller's set_status() calls app.invalidate() — no extra call needed

    def add_window(_btn=None):
        state["counter"] += 1
        i = state["counter"]
        w = max(sw // 3, 240)
        h = max(sh // 3, 180)
        x = 24 + (i * 37) % max(1, sw - w - 32)
        y = 80 + (i * 29) % max(1, sh - h - 64)
        idx = ctl.add_window(x, y, w, h, "Window #" + str(i))
        if idx >= 0:
            state["created_windows"].append(idx)
            _update_desktop_labels()
            set_status("window #" + str(idx) + " added")
        else:
            set_status("add_window unavailable here")

    def add_icon(_btn=None):
        state["counter"] += 1
        i = state["counter"]
        ix = 24 + (i % 4) * max(int(88 * sc), 80)
        iy = 84 + ((i // 4) % 4) * max(int(88 * sc), 80)
        idx = ctl.add_icon(ix, iy, "Item " + str(i), i % 4)
        if idx >= 0:
            state["created_icons"].append(idx)
            _update_desktop_labels()
            set_status("icon #" + str(idx) + " added")
        else:
            set_status("add_icon unavailable here")

    def clear_created(_btn=None):
        removed_w = sum(1 for idx in state["created_windows"] if ctl.close_window(idx))
        removed_i = sum(1 for idx in state["created_icons"]   if ctl.remove_icon(idx))
        state["created_windows"].clear()
        state["created_icons"].clear()
        ctl.refresh()
        _update_desktop_labels()
        set_status("cleared %dw %di" % (removed_w, removed_i))

    # ── Build Tab 0 : Theme ───────────────────────────────────────────────────
    y = CONTENT_Y
    x = CONTENT_X

    tv.add_tab("Theme")
    PAL_BTN_W = max((tv_w - pad * 5) // 4, 90)   # four palette-quick-select buttons
    for i, p in enumerate(_PALETTES):
        def _cb(btn, idx=i):
            state["palette_idx"] = idx
            apply_selected_palette()
        b = gui.Button(x + i * (PAL_BTN_W + pad), y, PAL_BTN_W, row_h,
                       p["name"], callback=_cb,
                       bg=p["accent"], fg=0xFF060C14,
                       tooltip="Switch to %s palette" % p["name"])
        tv.add_to_tab(0, b)

    y += row_h + pad
    tv.add_to_tab(0, gui.Separator(x, y, tv_w - pad * 2))
    y += int(8 * sc)

    tv.add_to_tab(0, gui.Label(x, y, "Or use navigator:", fg=0xFFB0C8E0, scale=sc))
    y += int(20 * sc)

    BIG_BTN_W = max((tv_w - pad * 4) // 3, 120)
    tv.add_to_tab(0, gui.Button(x,                   y, BIG_BTN_W, row_h,
                                "Prev Palette", callback=prev_palette,
                                tooltip="< previous palette"))
    tv.add_to_tab(0, gui.Button(x + BIG_BTN_W + pad, y, BIG_BTN_W, row_h,
                                "Next Palette", callback=next_palette,
                                tooltip="next palette >"))
    tv.add_to_tab(0, gui.Button(x + (BIG_BTN_W + pad) * 2, y, BIG_BTN_W, row_h,
                                "Cycle Theme", callback=cycle_theme,
                                tooltip="Rotate built-in themes"))

    y += row_h + pad
    tv.add_to_tab(0, gui.Button(x, y, BIG_BTN_W, row_h, "Apply Theme",
                                callback=apply_selected_palette,
                                tooltip="Write palette to desktop"))
    tv.add_to_tab(0, gui.Button(x + BIG_BTN_W + pad, y, BIG_BTN_W, row_h,
                                "Reset Default", callback=reset_theme,
                                tooltip="Restore factory theme 0"))

    # ── Build Tab 1 : Desktop ─────────────────────────────────────────────────
    tv.add_tab("Desktop")
    y = CONTENT_Y

    tv.add_to_tab(1, gui.Label(x, y,
                               "Manage desktop objects:", fg=0xFFB0C8E0, scale=sc))
    y += int(20 * sc)

    tv.add_to_tab(1, gui.Button(x,                   y, BIG_BTN_W, row_h,
                                "Add Window", callback=add_window,
                                tooltip="Spawn a new desktop window"))
    tv.add_to_tab(1, gui.Button(x + BIG_BTN_W + pad, y, BIG_BTN_W, row_h,
                                "Add Icon",   callback=add_icon,
                                tooltip="Drop a new desktop icon"))
    tv.add_to_tab(1, gui.Button(x + (BIG_BTN_W + pad) * 2, y, BIG_BTN_W, row_h,
                                "Clear All",  callback=clear_created,
                                tooltip="Remove all added items"))

    y += row_h + pad
    tv.add_to_tab(1, gui.Separator(x, y, tv_w - pad * 2))
    y += int(8 * sc)

    lbl_win_count  = gui.Label(x, y, "Windows: 0", fg=0xFF9FD8FF, scale=sc)
    lbl_icon_count = gui.Label(x + int(160 * sc), y, "Icons:   0", fg=0xFF9FD8FF, scale=sc)
    tv.add_to_tab(1, lbl_win_count)
    tv.add_to_tab(1, lbl_icon_count)
    y += int(22 * sc)

    tv.add_to_tab(1, gui.Label(x, y, "Activity:", fg=0xFF7FB7D6, scale=sc))
    y += int(18 * sc)
    progress_bar = gui.ProgressBar(x, y, tv_w - pad * 2, max(int(16 * sc), 14),
                                   value=0, show_text=True)
    tv.add_to_tab(1, progress_bar)

    # ── Build Tab 2 : Help ────────────────────────────────────────────────────
    tv.add_tab("Help")
    y = CONTENT_Y
    HELP_LINES = [
        ("Keyboard shortcuts",    0xFFE8F4FF),
        ("  Ctrl+Q    Exit app",  0xFF9FD8FF),
        ("  Tab       Cycle focus", 0xFF9FD8FF),
        ("  Space/Enter  Activate button", 0xFF9FD8FF),
        ("  Arrow keys  Navigate tabs",    0xFF9FD8FF),
        ("",                      0),
        ("Mouse",                 0xFFE8F4FF),
        ("  Hover over a button to highlight it", 0xFF9FD8FF),
        ("  Click to activate",   0xFF9FD8FF),
        ("  Right-click for context menu (where available)", 0xFF9FD8FF),
    ]
    for txt, fg in HELP_LINES:
        if not txt:
            y += int(6 * sc)
            continue
        tv.add_to_tab(2, gui.Label(x, y, txt, fg=fg, scale=sc))
        y += int(18 * sc)

    y += int(12 * sc)
    tv.add_to_tab(2, gui.Button(x, y, BIG_BTN_W, row_h, "Exit App",
                                callback=lambda _: app.stop(),
                                tooltip="Quit the demo (also: Ctrl+Q)"))

    # ── Shortcuts & initial state ─────────────────────────────────────────────
    app.add_shortcut(gui.KEY_Q, app.stop, ctrl=True)

    apply_selected_palette()
    set_status("interactive lab ready — hover a button!")
    app.run()


if __name__ == "__main__":
    run_demo()
