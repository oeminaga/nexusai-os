"""Interactive video player demo with GUI controls for NexusAI OS MicroPython.

A modern media-player interface with:
 - Frosted glass-style control overlay
 - Transport controls (play/pause, stop, step-forward)
 - Speed slider with live FPS readout
 - Progress-style timeline bar
 - Live telemetry cards (FPS, frame count, resolution, decode time)
 - Keyboard shortcuts and tooltips throughout

Run from the MicroPython environment with:
  import demo_video_interactive
  demo_video_interactive.run_demo()
"""

import gui
import _gui


# ── Modern colour tokens ────────────────────────────────────────────────────

_BG           = 0xFF06090F
_SURFACE      = 0xFF0D1320
_SURFACE_2    = 0xFF131C2C
_SURFACE_3    = 0xFF1A2540
_OVERLAY      = 0xE0101828   # semi-transparent glass
_ACCENT       = 0xFF3EADFF
_ACCENT_DIM   = 0xFF1B6EA0
_ACCENT_GLOW  = 0xFF6FC8FF
_SUCCESS      = 0xFF34D68A
_WARNING      = 0xFFFFB347
_ERROR        = 0xFFFF5F6D
_TEXT         = 0xFFEAF0FA
_TEXT_SEC     = 0xFF7E90AA
_TEXT_DIM     = 0xFF4E6080
_BORDER       = 0xFF1E3050
_BORDER_LT    = 0xFF2A3E5C
_SEP          = 0xFF1A2842


# ── Helpers ──────────────────────────────────────────────────────────────────

def _pill(x, y, w, h, color):
    """Draw a pill (fully rounded rect)."""
    r = min(h // 2, w // 2, 12)
    _gui.fill_rounded_rect(x, y, w, h, r, color)


def _card(x, y, w, h, bg=_SURFACE_2, border=_BORDER):
    """Draw a rounded card with subtle border."""
    r = min(8, h // 3, w // 3)
    _gui.fill_rounded_rect(x, y, w, h, r, bg)
    _gui.draw_hline(x, y, w, border)
    _gui.draw_hline(x, y + h - 1, w, border)
    _gui.draw_vline(x, y, h, border)
    _gui.draw_vline(x + w - 1, y, h, border)


def _mini_bar(x, y, w, h, frac, fg, bg=_SURFACE):
    """Thin progress bar at a specific fraction 0.0-1.0."""
    r = min(h // 2, 4)
    _gui.fill_rounded_rect(x, y, w, h, r, bg)
    fill_w = max(0, int(w * min(1.0, max(0.0, frac))))
    if fill_w > 0:
        _gui.fill_rounded_rect(x, y, fill_w, h, r, fg)


# ── Telemetry card widget ───────────────────────────────────────────────────

class TelemetryCard(gui.Widget):
    """Small stat card: icon-dot, title, value, and a thin accent bar."""

    def __init__(self, x, y, w, h, title, value, accent=_ACCENT, bar_frac=0.0):
        super().__init__(x, y, w, h)
        self.title = title
        self.value = str(value)
        self.accent = accent
        self.bar_frac = bar_frac

    def draw(self):
        if not self.visible:
            return
        s = gui.ui_scale()
        pad = max(gui.sc(6), 4)
        _card(self.x, self.y, self.w, self.h)

        # Accent dot
        dx = self.x + pad
        dy = self.y + pad + gui.sc(2)
        dot_sz = max(gui.sc(4), 3)
        _gui.fill_rounded_rect(dx, dy, dot_sz, dot_sz, dot_sz // 2, self.accent)

        # Title
        tx = dx + dot_sz + max(gui.sc(4), 3)
        _gui.draw_text(tx, self.y + pad, self.title, _TEXT_SEC, 0, s)

        # Value (larger, brighter)
        vy = self.y + pad + gui.sc(16)
        _gui.draw_text(self.x + pad, vy, self.value, _TEXT, 0, s)

        # Bottom accent bar
        bar_y = self.y + self.h - max(gui.sc(4), 3) - 2
        bar_w = self.w - pad * 2
        _mini_bar(self.x + pad, bar_y, bar_w, max(gui.sc(3), 2),
                  self.bar_frac, self.accent, _SURFACE)


# ── Timeline bar widget ─────────────────────────────────────────────────────

class TimelineBar(gui.Widget):
    """Horizontal scrub/progress bar with glow accent."""

    def __init__(self, x, y, w, h=6):
        super().__init__(x, y, w, max(h, 4))
        self.progress = 0.0  # 0.0 – 1.0

    def draw(self):
        if not self.visible:
            return
        r = min(self.h // 2, 4)
        _gui.fill_rounded_rect(self.x, self.y, self.w, self.h, r, _SURFACE)
        fill_w = max(0, int(self.w * min(1.0, max(0.0, self.progress))))
        if fill_w > 0:
            _gui.fill_rounded_rect(self.x, self.y, fill_w, self.h, r, _ACCENT)
            # Glow head
            head_x = self.x + fill_w - max(gui.sc(3), 2)
            head_sz = self.h + max(gui.sc(2), 2)
            _gui.fill_rounded_rect(head_x, self.y - 1, head_sz, head_sz,
                                   head_sz // 2, _ACCENT_GLOW)


# ── Main demo ───────────────────────────────────────────────────────────────

# Default video source; overridden by run_demo(source=...)
_DEFAULT_SOURCE = "demo:mjpeg"

# Auto-detect best available source: uploaded file > embedded demo
# Camera (source=0) is only used when explicitly requested via CLI
# (e.g. `gui interactive 0`) because camera frame capture allocates
# large heap buffers per frame that can crash resource-constrained
# environments like QEMU.
def _detect_source():
    """Check for uploaded video files; fall back to embedded demo."""
    # 1. Check for uploaded video files on the filesystem
    try:
        import os as _os
        for candidate in ("/videos/camera_stream.mjpeg",
                          "/videos/url_video.mjpeg",
                          "/videos/video_out.mjpeg",
                          "/videos/upload_video_out.mjpeg"):
            try:
                st = _os.stat(candidate)
                if st and st[6] > 0:
                    return candidate
            except Exception:
                continue
    except Exception:
        pass

    # 2. Fall back to embedded demo
    return _DEFAULT_SOURCE


def run_demo(source=None):
    if source is None:
        source = _detect_source()
    # Normalise: "0", "1" etc. → integer camera index
    if isinstance(source, str) and source.isdigit():
        source = int(source)

    # Camera source validation: reject synthetic TestPattern backend
    # (always reports "open" in QEMU but each frame allocates w*h*3 bytes
    #  on the MicroPython heap, causing data aborts at high resolutions).
    if isinstance(source, int):
        _real_cam = False
        try:
            _cam = __import__('_camera')
            # Briefly open to populate info, then check backend
            _cam.open(160, 120, 1)
            _cinfo = _cam.info()
            _cam.close()
            _backend = _cinfo.get('cam_backend', 'none')
            if _backend not in ('none', 'test-pattern'):
                _real_cam = True
            else:
                print("camera %d backend=%s, using demo instead" % (source, _backend))
        except Exception as _e:
            print("camera %d probe failed: %s" % (source, _e))
        if not _real_cam:
            source = _DEFAULT_SOURCE

    app = gui.App("Video & GUI Demo", bg=_BG)

    sw, sh = gui.screen_size()
    if sw < 1:
        sw = 1024
    if sh < 1:
        sh = 768

    s = gui.ui_scale()
    pad = max(gui.sc(10), 8)
    pad_sm = max(gui.sc(6), 4)

    # ── Geometry ─────────────────────────────────────────────────────────
    topbar_h   = max(gui.sc(32), 26)
    timeline_h = max(gui.sc(10), 6)
    ctrl_h     = max(gui.sc(52), 42)
    tele_h     = max(gui.sc(64), 50)
    status_h   = max(gui.sc(22), 16)
    chrome_h   = topbar_h + timeline_h + ctrl_h + tele_h + status_h
    video_h    = max(120, sh - chrome_h)

    # ── Top bar ──────────────────────────────────────────────────────────
    top_bg = gui.Canvas(0, 0, sw, topbar_h, bg=_SURFACE,
                        on_paint=lambda c: None)
    app.add(top_bg)

    # Accent stripe at the very top
    accent_stripe = gui.Canvas(0, 0, sw, max(gui.sc(2), 2), bg=_ACCENT,
                                on_paint=lambda c: None)
    app.add(accent_stripe)

    title_lbl = gui.Label(pad, max(gui.sc(6), 5),
                          "NexusAI Media Player", fg=_TEXT, scale=s)
    app.add(title_lbl)

    hint_lbl = gui.Label(max(pad, sw - gui.sc(240)), max(gui.sc(6), 5),
                         "Space play | Ctrl+Q quit", fg=_TEXT_DIM, scale=s)
    app.add(hint_lbl)

    # ── Video player ─────────────────────────────────────────────────────
    player = gui.VideoPlayer(
        0, topbar_h, sw, video_h,
        source,
        autoplay=False,
        loop=True,
        bg=_BG,
        fps=60,
        tooltip="Click or Space to play / pause",
        toggle_on_input=True,
    )
    app.add(player)

    # ── Timeline ─────────────────────────────────────────────────────────
    tl_y = topbar_h + video_h
    timeline = TimelineBar(pad, tl_y + (timeline_h - max(gui.sc(6), 4)) // 2,
                           sw - pad * 2, max(gui.sc(6), 4))
    # timeline bg panel
    tl_panel = gui.Canvas(0, tl_y, sw, timeline_h, bg=_SURFACE_2,
                          on_paint=lambda c: None)
    app.add(tl_panel)
    app.add(timeline)

    # ── Transport controls ───────────────────────────────────────────────
    ctrl_y = tl_y + timeline_h
    ctrl_bg = gui.Canvas(0, ctrl_y, sw, ctrl_h, bg=_SURFACE,
                         on_paint=lambda c: None)
    app.add(ctrl_bg)

    # Separator line at top of controls
    ctrl_sep = gui.Canvas(0, ctrl_y, sw, 1, bg=_BORDER,
                          on_paint=lambda c: None)
    app.add(ctrl_sep)

    state = {"playing": False, "fps": 60, "loop": True,
             "frames": 0, "elapsed": 0, "decode_ms": 8}

    btn_h = max(gui.sc(32), 26)
    btn_y = ctrl_y + (ctrl_h - btn_h) // 2

    def _update_status():
        mode = "PLAYING" if state["playing"] else "PAUSED"
        status_lbl.text = "  %s  |  %d FPS  |  Loop %s  |  Frame %d" % (
            mode, state["fps"],
            "ON" if state["loop"] else "OFF",
            state["frames"])
        # Update telemetry cards
        card_fps.value = "%d" % state["fps"]
        card_fps.bar_frac = min(1.0, state["fps"] / 120.0)
        card_frames.value = "%d" % state["frames"]
        card_frames.bar_frac = min(1.0, (state["frames"] % 500) / 500.0)
        card_decode.value = "%d ms" % state["decode_ms"]
        card_decode.bar_frac = min(1.0, state["decode_ms"] / 33.0)
        # Timeline cycles every 200 frames
        timeline.progress = (state["frames"] % 200) / 200.0
        app.invalidate()

    def _toggle_play(_btn=None):
        if state["playing"]:
            player.pause()
            state["playing"] = False
            play_btn.label = "  Play  "
        else:
            player.play()
            state["playing"] = True
            play_btn.label = " Pause  "
        _update_status()

    col = pad

    play_btn = gui.Button(col, btn_y, gui.sc(88), btn_h,
                          "  Play  ", callback=_toggle_play,
                          tooltip="Toggle playback (Space)")
    app.add(play_btn)
    col += gui.sc(96)

    def _stop(_btn=None):
        player.pause()
        state["playing"] = False
        state["frames"] = 0
        state["elapsed"] = 0
        play_btn.label = "  Play  "
        timeline.progress = 0.0
        _update_status()

    stop_btn = gui.Button(col, btn_y, gui.sc(72), btn_h,
                          " Stop  ", callback=_stop,
                          bg=_SURFACE_3, fg=_TEXT,
                          tooltip="Stop and reset")
    app.add(stop_btn)
    col += gui.sc(82)

    def _step_fwd(_btn=None):
        if not state["playing"]:
            player.play()
            state["frames"] += 1
            _update_status()
            player.pause()

    step_btn = gui.Button(col, btn_y, gui.sc(56), btn_h,
                          " >> ", callback=_step_fwd,
                          bg=_SURFACE_3, fg=_TEXT,
                          tooltip="Step one frame forward")
    app.add(step_btn)
    col += gui.sc(66)

    # Vertical separator
    app.add(gui.Separator(col, btn_y, btn_h, vertical=True, color=_BORDER_LT))
    col += gui.sc(12)

    # Speed label
    app.add(gui.Label(col, btn_y + (btn_h - gui.sc(16)) // 2,
                      "Speed", fg=_TEXT_SEC, scale=s))
    col += gui.sc(48)

    def _on_fps(slider):
        new_fps = max(1, int(slider.value))
        state["fps"] = new_fps
        player._target_fps = new_fps
        if player._timer is not None:
            player._detach_timer()
            player._attach_timer()
        fps_val_lbl.text = "%d fps" % new_fps
        _update_status()

    fps_slider = gui.Slider(col, btn_y, gui.sc(160), btn_h,
                            min_val=1, max_val=120, value=60,
                            callback=_on_fps,
                            tooltip="Adjust playback speed (1-120 FPS)")
    app.add(fps_slider)
    col += gui.sc(168)

    fps_val_lbl = gui.Label(col, btn_y + (btn_h - gui.sc(16)) // 2,
                            "60 fps", fg=_ACCENT, scale=s)
    app.add(fps_val_lbl)
    col += gui.sc(60)

    # Separator
    app.add(gui.Separator(col, btn_y, btn_h, vertical=True, color=_BORDER_LT))
    col += gui.sc(12)

    def _on_loop(cb):
        state["loop"] = cb.checked
        player.loop = cb.checked
        _update_status()

    loop_cb = gui.CheckBox(col, btn_y + (btn_h - gui.sc(22)) // 2,
                           "Loop", checked=True, callback=_on_loop,
                           tooltip="Toggle looping")
    app.add(loop_cb)

    # ── Telemetry cards row ──────────────────────────────────────────────
    tele_y = ctrl_y + ctrl_h
    tele_bg = gui.Canvas(0, tele_y, sw, tele_h, bg=_SURFACE_2,
                         on_paint=lambda c: None)
    app.add(tele_bg)

    # Top separator
    app.add(gui.Canvas(0, tele_y, sw, 1, bg=_BORDER,
                       on_paint=lambda c: None))

    num_cards = 4
    card_gap = max(gui.sc(8), 6)
    total_gap = pad * 2 + card_gap * (num_cards - 1)
    card_w = (sw - total_gap) // num_cards
    card_inner_h = tele_h - pad_sm * 2

    cx = pad
    cy = tele_y + pad_sm

    card_fps = TelemetryCard(cx, cy, card_w, card_inner_h,
                             "FPS", "4", accent=_ACCENT, bar_frac=4.0/120.0)
    app.add(card_fps)
    cx += card_w + card_gap

    card_frames = TelemetryCard(cx, cy, card_w, card_inner_h,
                                "Frames", "0", accent=_SUCCESS, bar_frac=0.0)
    app.add(card_frames)
    cx += card_w + card_gap

    card_res = TelemetryCard(cx, cy, card_w, card_inner_h,
                             "Resolution", "%dx%d" % (sw, video_h),
                             accent=_WARNING, bar_frac=0.75)
    app.add(card_res)
    cx += card_w + card_gap

    card_decode = TelemetryCard(cx, cy, card_w, card_inner_h,
                                "Decode", "8 ms", accent=_ACCENT_GLOW,
                                bar_frac=8.0/33.0)
    app.add(card_decode)

    # ── Status bar ───────────────────────────────────────────────────────
    sbar_y = tele_y + tele_h
    sbar_bg = gui.Canvas(0, sbar_y, sw, status_h, bg=_SURFACE,
                         on_paint=lambda c: None)
    app.add(sbar_bg)
    app.add(gui.Canvas(0, sbar_y, sw, 1, bg=_BORDER,
                       on_paint=lambda c: None))

    status_lbl = gui.Label(pad, sbar_y + max(2, gui.sc(3)),
                           "  PAUSED  |  4 FPS  |  Loop ON  |  Frame 0",
                           fg=_ACCENT, scale=s)
    app.add(status_lbl)

    # Show short source name
    if isinstance(source, int):
        _src_short = "camera:%d" % source
    elif "/" in source:
        _src_short = source.rsplit("/", 1)[-1]
    else:
        _src_short = source
    src_lbl = gui.Label(max(pad, sw - gui.sc(200)),
                        sbar_y + max(2, gui.sc(3)),
                        _src_short, fg=_TEXT_DIM, scale=s)
    app.add(src_lbl)

    # ── Timers ───────────────────────────────────────────────────────────
    def _tick(_t=None):
        if state["playing"] and player.playing:
            state["frames"] += 1
            state["elapsed"] += 1
            # Simulated jitter in decode time
            state["decode_ms"] = 6 + (state["frames"] * 7) % 11
            _update_status()

    app.add_timer(gui.Timer(250, _tick, repeat=True))

    def _auto_start(_t=None):
        _toggle_play()

    app.add_timer(gui.Timer(400, _auto_start, repeat=False))

    # ── Shortcuts ────────────────────────────────────────────────────────
    app.add_shortcut(gui.KEY_Q, lambda _b=None: app.stop(), ctrl=True)
    app.add_shortcut(gui.KEY_SPACE, lambda _b=None: _toggle_play())
    app.add_shortcut(gui.KEY_RIGHT, lambda _b=None: _step_fwd())

    app.run()


if __name__ == "__main__":
    run_demo()
