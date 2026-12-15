"""NexusAI OS MicroPython dashboard — faithful replica of the native gui run dashboard.

Run from the MicroPython environment with:
  import gui_illustration
  gui_illustration.run_demo()
"""

import gui

# ── Theme: copy of SHELL_THEME as mutable fallback; synced from kernel at run time ──
T = dict(gui.SHELL_THEME)

def _sync_live_theme():
    """Update T in-place from the live kernel theme so gui widgets matches gui run exactly."""
    global _SEC_ACCENT
    g = gui.get_theme_color
    T["desktop_top"]         = g(gui.THEME_FIELD_DESKTOP_TOP)
    T["desktop_bot"]         = g(gui.THEME_FIELD_DESKTOP_BOT)
    T["desktop_grid"]        = g(gui.THEME_FIELD_DESKTOP_GRID)
    T["window_bg"]           = g(gui.THEME_FIELD_WINDOW_BG)
    T["client_bg"]           = g(gui.THEME_FIELD_CLIENT_BG)
    T["title_active_top"]    = g(gui.THEME_FIELD_TITLE_ACTIVE_TOP)
    T["title_active_bot"]    = g(gui.THEME_FIELD_TITLE_ACTIVE_BOT)
    T["title_inactive_top"]  = g(gui.THEME_FIELD_TITLE_INACTIVE_TOP)
    T["title_inactive_bot"]  = g(gui.THEME_FIELD_TITLE_INACTIVE_BOT)
    T["title_text_active"]   = g(gui.THEME_FIELD_TITLE_TEXT_ACTIVE)
    T["title_text_inactive"] = g(gui.THEME_FIELD_TITLE_TEXT_INACTIVE)
    T["accent"]              = g(gui.THEME_FIELD_ACCENT)
    T["accent_hover"]        = g(gui.THEME_FIELD_ACCENT_HOVER)
    T["success"]             = g(gui.THEME_FIELD_SUCCESS)
    T["warning"]             = g(gui.THEME_FIELD_WARNING)
    T["error"]               = g(gui.THEME_FIELD_ERROR)
    T["border"]              = g(gui.THEME_FIELD_BORDER)
    T["border_active"]       = g(gui.THEME_FIELD_BORDER_ACTIVE)
    T["separator"]           = g(gui.THEME_FIELD_SEPARATOR)
    T["text"]                = g(gui.THEME_FIELD_TEXT)
    T["text_secondary"]      = g(gui.THEME_FIELD_TEXT_SECONDARY)
    T["text_tertiary"]       = g(gui.THEME_FIELD_TEXT_TERTIARY)
    T["taskbar_bg"]          = g(gui.THEME_FIELD_TASKBAR_BG)
    T["clock_text"]          = g(gui.THEME_FIELD_CLOCK_TEXT)
    T["dock_item"]           = g(gui.THEME_FIELD_DOCK_ITEM)
    T["close_bg"]            = g(gui.THEME_FIELD_CLOSE_BG)
    T["close_hover"]         = g(gui.THEME_FIELD_CLOSE_HOVER)
    T["caption_bg"]          = g(gui.THEME_FIELD_CAPTION_BG)
    T["caption_hover"]       = g(gui.THEME_FIELD_CAPTION_HOVER)
    T["scrollbar_track"]     = g(gui.THEME_FIELD_SCROLLBAR_TRACK)
    T["scrollbar_thumb"]     = g(gui.THEME_FIELD_SCROLLBAR_THUMB)
    T["shadow"]              = g(gui.THEME_FIELD_SHADOW_COLOR)
    # Rebuild section accents from live values
    _SEC_ACCENT["Console"]  = T["accent"]
    _SEC_ACCENT["Media"]    = T["success"]
    _SEC_ACCENT["Network"]  = gui.color_blend(T["accent"], T["text_secondary"], 128)
    _SEC_ACCENT["Settings"] = T["warning"]
    gui.sync_shell_theme(T)

# Section accent colours (initial values; updated by _sync_live_theme at run time)
_SEC_ACCENT = {
    "Console":  T["accent"],
    "Media":    T["success"],
    "Network":  gui.color_blend(T["accent"], T["text_secondary"], 128),
    "Settings": T["warning"],
}

# Section tab chip labels and default selected index
_SEC_TABS = {
    "Console":  (["Shell", "Logs", "Tasks"], 0),
    "Media":    (["Capture", "Playback", "Archive"], 1),
    "Network":  (["Links", "Routes", "Telemetry"], 0),
    "Settings": (["Display", "Input", "Runtime"], 2),
}

# Section hero text
_SEC_HERO = {
    "Console":  ("Command Center", "Pinned shell and logs for fast triage."),
    "Media":    ("Media Pipeline", "Capture, playback, and archive health in one place."),
    "Network":  ("Network Fabric", "Live link status, routing, and transport quality."),
    "Settings": ("System Settings", "Display, input, and runtime policy at a glance."),
}

# Metric cards: (title, value, subtitle, tone_key, progress%)
_SEC_METRICS = {
    "Console": [
        ("GPU Path",  "59 FPS",   "Compositor headroom",       "success", 78),
        ("Queue",     "14 jobs",  "Foreground command deck",   "accent",  64),
        ("Storage",   "82% warm", "Read cache primed",         "warning", 82),
    ],
    "Media": [
        ("Decoder",  "4 streams", "MJPEG ingest live",         "success", 72),
        ("Latency",  "18 ms",     "Frame pacing stable",       "accent",  58),
        ("Archive",  "61% hot",   "Recent clips resident",     "warning", 61),
    ],
    "Network": [
        ("Uplink", "1.2 Gbps",  "Shared with telemetry",      "accent",  64),
        ("Loss",   "0.02%",      "Burst shield active",        "success", 92),
        ("Peers",  "12 nodes",   "Mesh settled",               "warning", 48),
    ],
    "Settings": [
        ("Display", "1440p",     "Touch shell tuned",          "accent",  76),
        ("Input",   "Low drift", "Gesture thresholds locked",  "success", 84),
        ("Runtime", "Balanced",  "Power and thermals aligned", "warning", 56),
    ],
}

# Primary card (rows card / feed card)
_SEC_PRIMARY = {
    "Console": {
        "title": "Live Operations", "badge": "Updated now",
        "rows": [
            ("Capture pipeline", "Ready",   "success"),
            ("Link uplink-01",   "Stable",  "accent"),
            ("Disk scrub",       "Queued",  "warning"),
            ("Model cache",      "Warm",    "net"),
        ],
        "footer": "Tap a row for details",
    },
    "Media": {
        "title": "Playback Deck", "badge": "4 active",
        "rows": [
            ("Ingress camera-01", "Streaming", "success"),
            ("Encoder lane",      "18 ms",     "accent"),
            ("Archive writer",    "Buffered",  "warning"),
            ("Preview wall",      "2 outputs", "net"),
        ],
        "footer": "Tap a stream for details",
    },
    "Network": {
        "title": "Link Matrix", "badge": "12 peers",
        "rows": [
            ("uplink-01",      "1.2 Gbps", "accent"),
            ("mesh-east",      "Stable",   "success"),
            ("mesh-west",      "Reroute",  "warning"),
            ("telemetry bus",  "Nominal",  "net"),
        ],
        "footer": "Rows prioritize link health",
    },
    "Settings": {
        "title": "Device Policies", "badge": "3 profiles",
        "rows": [
            ("Display density", "Comfort",  "accent"),
            ("Gesture lock",    "Enabled",  "success"),
            ("Thermal policy",  "Balanced", "warning"),
            ("Input debounce",  "Low",      "net"),
        ],
        "footer": "Rows summarize active policy",
    },
}

# Secondary card (log card / console card)
_SEC_SECONDARY = {
    "Console": {
        "title": "Command Strip", "badge": "Pinned",
        "lines": [
            ("root@touch:~$",                            "accent"),
            ("session focus --panel ops",                   "text"),
            ("touch layout lock active",                    "text_secondary"),
            ("root@touch:~$",                            "accent"),
            ("journalctl --since now-5m",                   "text"),
            ("compositor healthy | net nominal",            "text_secondary"),
        ],
        "footer": "Swipe down for app launcher",
    },
    "Media": {
        "title": "Media Trace", "badge": "Pinned",
        "lines": [
            ("capture: frame clock aligned",           "accent"),
            ("decoder: 4/4 channels healthy",          "text"),
            ("archive: rolling segment committed",     "text_secondary"),
            ("preview: wall sync under 1 frame",       "text_secondary"),
            ("operator: playback focus -> ingest",     "text"),
        ],
        "footer": "Swipe down for app launcher",
    },
    "Network": {
        "title": "Route Watch", "badge": "Live",
        "lines": [
            ("bgp: 2 prefixes moved to mesh-east",    "text"),
            ("qos: video class pinned priority 1",     "accent"),
            ("loss guard: burst shield enabled",       "success"),
            ("dns: cache warm / 98% hit",              "text_secondary"),
            ("uplink-02: standby ready",               "text_secondary"),
        ],
        "footer": "Route and QoS updates land here first",
    },
    "Settings": {
        "title": "Apply Queue", "badge": "Ready",
        "lines": [
            ("display: compositor scale locked",       "text"),
            ("input: drag thresholds calibrated",      "success"),
            ("runtime: thermal ceiling unchanged",     "text_secondary"),
            ("boot: autoplay disabled",                "accent"),
            ("theme: geist touch shell active",        "text_secondary"),
        ],
        "footer": "Policy summary queue",
    },
}


# Detail-sheet content: (title, badge, body_line1 … body_line4).
# The 5th body line "Tap anywhere to dismiss." is appended by the widget.
_SEC_DETAIL = {
    "Console": {
        "m0": ("Compositor Detail", "59 FPS", "Frame pacing is stable.", "Redraw spikes stay low.", "GPU path is active.", "No fallback path detected."),
        "m1": ("Queue Detail", "14 jobs", "Foreground queue is healthy.", "No starvation detected.", "Pinned focus reduces context switches.", "Current load is within budget."),
        "m2": ("Storage Detail", "82% warm", "Most assets are resident.", "Cold reads are infrequent.", "UI paths remain responsive.", "No storage pressure alert."),
        "pc": ("Live Operations", "Ready", "Recent operational state is shown here.", "Use this view for fast triage.", "Tap rows for focused detail.", "Built for touch-first scanning."),
        "p0": ("Capture Pipeline", "Ready", "Capture path is healthy.", "No ingest stalls detected.", "Use this as first-line check.", "Deep diagnostics stay separate."),
        "p1": ("Uplink Link", "Stable", "Primary uplink is stable.", "Network load is well controlled.", "Shell responsiveness is unaffected.", "Route details are in Network."),
        "p2": ("Disk Scrub", "Queued", "Maintenance work is queued.", "Foreground tasks stay prioritized.", "No urgent storage fault present.", "Queue state is expected."),
        "p3": ("Model Cache", "Warm", "Cache residency is high.", "Cold-start pressure is low.", "Inference paths stay responsive.", "Policy is managed centrally."),
        "sc": ("Command Strip", "Pinned", "Shell context remains visible.", "This is a compact control lane.", "Pinned views reduce navigation cost.", "Touch interaction stays predictable."),
        "s0": ("Prompt", "root@touch", "Prompt anchors command context.", "Focus is visible without full terminal.", "Layout stays dense and clear.", "Expand only when needed."),
        "s1": ("Session Focus", "ops", "Ops panel is currently active.", "Top-level context is explicit.", "Launcher handles section switching.", "Focus remains pinned."),
        "s2": ("Touch Lock", "enabled", "Touch behavior is locked in.", "Drag and resize affordances are hidden.", "Interaction model stays stable.", "Lock state is policy-managed."),
        "s3": ("Journal Command", "journalctl", "Diagnostics command path is visible.", "Text diagnostics stay in context.", "This is a hint, not full terminal output.", "Run deeper commands when needed."),
        "s4": ("Health Summary", "nominal", "Compositor and network look healthy.", "Designed for glanceable status.", "Use section jump on degradation.", "Summary remains intentionally compact."),
    },
    "Media": {
        "m0": ("Decoder Detail", "4 streams", "All active streams decode cleanly.", "Frame pacing is within target.", "No channel shows starvation.", "Wall status remains stable."),
        "m1": ("Latency Detail", "18 ms", "Pipeline latency is interactive.", "Most delay is capture-to-preview sync.", "Archive writes do not block playback.", "Keep this metric visible."),
        "m2": ("Archive Detail", "61% hot", "Recent clips stay near hot tier.", "Recent seeks remain fast.", "Long-tail data moves to cooler tiers.", "No archive pressure warning."),
        "pc": ("Playback Deck", "4 active", "Ingest, encode, archive, and preview at once.", "Built for fast media operations.", "Tap rows for focused detail.", "Rows are grouped by stage."),
        "p0": ("Ingress Camera", "Streaming", "Ingest feed is live.", "Preview receives source frames.", "Source vitality is healthy.", "Per-camera timing is out of scope."),
        "p1": ("Encoder Lane", "18 ms", "Encoder latency is in-range.", "Preview sync remains stable.", "No encoder pressure detected.", "Scan-friendly summary view."),
        "p2": ("Archive Writer", "Buffered", "Archive writes stay buffered.", "Preview remains responsive.", "Storage state is visible to operators.", "Retention policy is managed elsewhere."),
        "p3": ("Preview Wall", "2 outputs", "Outputs are synchronized.", "No visible drift observed.", "Confidence-first status line.", "Detailed render metrics are hidden."),
        "sc": ("Media Trace", "Pinned", "Trace captures clock and archive state.", "Diagnostics stay readable.", "Avoids multi-window context switching.", "Compressed for quick scanning."),
        "s0": ("Frame Clock", "aligned", "Capture and preview clocks are aligned.", "Wall timing is healthy.", "Good indicator of smooth playback.", "Compact touch-friendly trace."),
        "s1": ("Decoder Health", "4/4", "All decoder lanes are healthy.", "No fallback decoder active.", "Availability remains high.", "Codec internals are omitted."),
        "s2": ("Archive Commit", "rolling", "Rolling commits are succeeding.", "Persistence keeps pace with ingest.", "Playback remains priority.", "Lightweight operational detail."),
        "s3": ("Wall Sync", "<1 frame", "Wall sync is very tight.", "No visible desync across outputs.", "Readable over deep waveform detail.", "Dismiss quickly and continue."),
        "s4": ("Operator Focus", "ingest", "Current workflow is ingest-first.", "State is explicit in the dashboard.", "Reduces navigation ambiguity.", "Optimized for quick recognition."),
    },
    "Network": {
        "m0": ("Uplink Detail", "1.2 Gbps", "Primary uplink is healthy.", "Media and telemetry share safely.", "Burst protection is available.", "Routing confidence is high."),
        "m1": ("Loss Detail", "0.02%", "Loss is below concern threshold.", "Burst shielding is active.", "No sustained degradation seen.", "Use Route Watch for deeper checks."),
        "m2": ("Peer Detail", "12 nodes", "Mesh peers are stable.", "Convergence remains healthy.", "Standby paths are visible.", "Compact topology summary."),
        "pc": ("Link Matrix", "12 peers", "Primary view for active links.", "Health and throughput are prioritized.", "Cuts time to routing awareness.", "Tap rows for focused status."),
        "p0": ("Primary Uplink", "1.2 Gbps", "Current egress path is healthy.", "Capacity remains in envelope.", "Good first routing confidence check.", "Use CLI for flow-level detail."),
        "p1": ("Mesh East", "Stable", "East mesh segment is healthy.", "No reroute pressure detected.", "Topology remains visible in summary.", "Route tables stay out of view."),
        "p2": ("Mesh West", "Reroute", "West mesh uses alternate path.", "Operator attention is recommended.", "Route Watch carries context.", "Summary-first network shell."),
        "p3": ("Telemetry Bus", "Nominal", "Telemetry transport is healthy.", "No shell backpressure present.", "Observability signal remains stable.", "No active alert state."),
        "sc": ("Route Watch", "Live", "Routing and QoS updates appear first.", "Bridge between summary and deep diagnostics.", "Scan before opening CLI tools.", "Kept brief for touch readability."),
        "s0": ("BGP Change", "mesh-east", "Recent prefixes moved east.", "Highlights topology change quickly.", "Good for operator confirmation.", "Packet detail is out of scope."),
        "s1": ("QoS Class", "priority 1", "Video class remains top priority.", "Protection under shared load is active.", "Class state stays visible and compact.", "Fine tuning belongs in settings."),
        "s2": ("Loss Guard", "enabled", "Transport shielding is active.", "Protection is proactive.", "Assurance signal is visible here.", "Policy editing is not exposed."),
        "s3": ("DNS Cache", "98% hit", "Resolver cache is efficient.", "General interactions stay snappy.", "This affects operator-perceived latency.", "No DNS degradation detected."),
        "s4": ("Standby Path", "ready", "Secondary path is ready.", "Failover confidence is high.", "Status is intentionally concise.", "Activation is handled elsewhere."),
    },
    "Settings": {
        "m0": ("Display Detail", "1440p", "Display policy matches touch layout.", "Desktop chrome is reduced.", "Scale and density are stable.", "Summary-only configuration view."),
        "m1": ("Input Detail", "Low drift", "Gesture thresholds are tuned.", "Window-style resize affordances are hidden.", "Launcher is primary navigation.", "Input policy is stable."),
        "m2": ("Runtime Detail", "Balanced", "Thermals and responsiveness are aligned.", "Animation budget stays conservative.", "UI remains predictable under load.", "Power mode is policy-driven."),
        "pc": ("Device Policies", "3 profiles", "Display, input, and thermal policies together.", "Summary-first to reduce settings sprawl.", "Tap rows for focused review.", "Current state is ready to apply."),
        "p0": ("Display Density", "Comfort", "Density is tuned for large targets.", "Legibility remains high on wide screens.", "This reflects policy, not raw mode.", "Detailed tuning is separate."),
        "p1": ("Gesture Lock", "Enabled", "Touch behavior remains consistent.", "Drift into desktop behavior is blocked.", "Core shell interaction stays stable.", "Managed by policy."),
        "p2": ("Thermal Policy", "Balanced", "Thermal strategy avoids performance spikes.", "Visual smoothness stays consistent.", "This is a confidence signal.", "No thermal warning active."),
        "p3": ("Input Debounce", "Low", "Debounce is tuned for responsive taps.", "Input feels immediate and controlled.", "Global shell policy is active.", "Simple by design."),
        "sc": ("Apply Queue", "Ready", "Pending policy changes are listed.", "Queue keeps changes auditable.", "Review-first touch workflow.", "Compact and readable."),
        "s0": ("Display Lock", "active", "Compositor scale is locked.", "Layout drift is prevented.", "State is explicit for operators.", "Editing is out of scope here."),
        "s1": ("Gesture Calibration", "complete", "Calibration completed successfully.", "Touch profile is active.", "This is an audit signal.", "Advanced tuning is external."),
        "s2": ("Thermal Ceiling", "unchanged", "Thermal ceiling has not changed.", "Behavior remains stable over time.", "Queue captures config history.", "No anomaly detected."),
        "s3": ("Autoplay Policy", "disabled", "Boot autoplay is disabled.", "Dashboard remains the first surface.", "Runtime behavior is explicit.", "Policy remains intentionally strict."),
        "s4": ("Theme State", "geist", "Theme is active and consistent.", "State is for quick verification.", "Visual coherence is prioritized.", "Theme changes are available elsewhere."),
    },
}


def _tone_color(key):
    if key == "accent":  return T["accent"]
    if key == "success": return T["success"]
    if key == "warning": return T["warning"]
    if key == "net":     return 0xFF6A92C8
    if key == "text":    return T["text"]
    if key == "text_secondary": return T["text_secondary"]
    return T["text"]


def _text_w(text, scale=0):
    sc = scale if scale > 0 else gui.ui_scale()
    return len(str(text)) * 8 * sc


def _fit_text(text, max_w, scale=0):
    value = str(text)
    if max_w <= 0:
        return ""
    if _text_w(value, scale) <= max_w:
        return value
    ellipsis = "..."
    if _text_w(ellipsis, scale) > max_w:
        return ""
    clipped = value
    while clipped and _text_w(clipped + ellipsis, scale) > max_w:
        clipped = clipped[:-1]
    return clipped + ellipsis


def _wrap_text_lines(text, max_w, scale=0, max_lines=None):
    if max_w <= 0:
        return [""]

    wrapped = []
    paragraphs = str(text).split("\n")
    for paragraph in paragraphs:
        words = paragraph.split()
        if not words:
            wrapped.append("")
            continue

        line = ""
        for word in words:
            candidate = word if not line else line + " " + word
            if _text_w(candidate, scale) <= max_w:
                line = candidate
                continue
            if line:
                wrapped.append(line)
                line = word
            else:
                wrapped.append(_fit_text(word, max_w, scale))
                line = ""
            if line and _text_w(line, scale) > max_w:
                wrapped.append(_fit_text(line, max_w, scale))
                line = ""

        if line:
            wrapped.append(line)

    if max_lines is not None and len(wrapped) > max_lines:
        trimmed = wrapped[:max_lines]
        trimmed[-1] = _fit_text(trimmed[-1] + " ...", max_w, scale)
        return trimmed

    return wrapped if wrapped else [""]


class WrapLabel(gui.Widget):
    def __init__(self, x, y, w, text, fg=None, scale=0, line_gap=None, max_lines=None):
        super().__init__(x, y, w, _showcase_text_h())
        self.fg = fg if fg is not None else T["text"]
        self.scale = scale if scale > 0 else gui.ui_scale()
        self.line_gap = gui.sc(4) if line_gap is None else line_gap
        self.max_lines = max_lines
        self._text = ""
        self._lines = []
        self.set_text(text)

    def _reflow(self):
        self._lines = _wrap_text_lines(self._text, self.w, scale=self.scale, max_lines=self.max_lines)
        line_h = _showcase_text_h()
        self.h = max(line_h, line_h * len(self._lines) + self.line_gap * max(0, len(self._lines) - 1))

    def set_text(self, text):
        self._text = str(text)
        self._reflow()
        self.invalidate()

    def draw(self):
        if not self.visible:
            return
        ty = self.y
        line_h = _showcase_text_h()
        for line in self._lines:
            gui.draw_text(self.x, ty, line, self.fg, 0, self.scale)
            ty += line_h + self.line_gap


def _ui_px(base, hi_scale=None):
    """Scale demo chrome without doubling every layout threshold at ui_scale=2."""
    if hi_scale is None:
        hi_scale = max(1, (int(base) + 1) // 2)
    return gui.sc(hi_scale if gui.ui_scale() > 1 else int(base))


def _showcase_text_h():
    try:
        return gui._char_h()
    except Exception:
        return gui.sc(16)


def _showcase_header_metrics(desktop_mode, subtitle=False):
    text_h = _showcase_text_h()
    top_pad = _ui_px(16 if desktop_mode else 12, 10 if desktop_mode else 8)
    subtitle_gap = _ui_px(8 if desktop_mode else 6, 4)
    rule_gap = _ui_px(10 if desktop_mode else 8, 6)
    bottom_pad = _ui_px(12 if desktop_mode else 10, 6)
    total_h = top_pad + text_h
    if subtitle:
        total_h += subtitle_gap + text_h
    total_h += rule_gap + 1 + bottom_pad
    return top_pad, text_h, subtitle_gap, rule_gap, bottom_pad, total_h


def _showcase_card_header_metrics(desktop_mode, subtitle=False):
    # Cards need a tighter header rhythm than the full showcase header.
    # Using the raw bitmap-font line height here pushes card bodies too far
    # down at 1080p/Touch density, so keep a compact logical line step while
    # still reserving enough room for the divider to sit below the subtitle.
    text_h = _ui_px(18 if desktop_mode else 14, 10 if desktop_mode else 9)
    top_pad = _ui_px(12 if desktop_mode else 10, 8 if desktop_mode else 7)
    subtitle_gap = _ui_px(4 if desktop_mode else 3, 2)
    rule_gap = _ui_px(6 if desktop_mode else 5, 3)
    bottom_pad = _ui_px(8 if desktop_mode else 7, 4)
    content_h = top_pad + text_h
    if subtitle:
        content_h += subtitle_gap + text_h
    content_h += rule_gap + 1 + bottom_pad
    min_h = _ui_px(
        60 if desktop_mode and subtitle else 54 if subtitle else 42 if desktop_mode else 38,
        38 if desktop_mode and subtitle else 34 if subtitle else 28 if desktop_mode else 24,
    )
    return top_pad, text_h, subtitle_gap, rule_gap, bottom_pad, max(min_h, content_h)


def _showcase_summary_header_metrics(desktop_mode):
    title_h = _showcase_text_h()
    marker_gap = _ui_px(4 if desktop_mode else 3, 2)
    marker_h = max(1, gui.sc(2))
    divider_gap = _ui_px(6 if desktop_mode else 5, 4)
    divider_h = max(1, gui.sc(1))
    body_gap = _ui_px(8, 6)
    total_h = title_h + marker_gap + marker_h + divider_gap + divider_h + body_gap
    return title_h, marker_gap, marker_h, divider_gap, divider_h, body_gap, total_h


def _set_crisp_ui_scale(sh):
    """Bias toward sharper text on HiDPI displays.

    The built-in font is bitmap based; very large integer scales look chunky
    on 4K. Keep 4K at scale 2 for better perceived quality.
    """
    if sh >= 2880:
        gui.set_ui_scale(2160)  # scale 3
    elif sh >= 2160:
        gui.set_ui_scale(1080)  # scale 2
    else:
        gui.set_ui_scale(sh)


def _showcase_desktop_mode(sw=None, sh=None):
    if sw is None or sh is None:
        try:
            sw, sh = gui.screen_size()
        except Exception:
            sw, sh = 0, 0
    return sh >= 1800 or sw >= 3000


def _showcase_stage_width(sw, sh, available_w):
    if not _showcase_desktop_mode(sw, sh):
        return available_w
    target = (available_w * 90) // 100
    minimum = _ui_px(2040, 1400)
    return min(available_w, max(minimum, target))


def _showcase_stage_height(sw, sh, available_h):
    if not _showcase_desktop_mode(sw, sh):
        return available_h
    target = (available_h * 78) // 100
    minimum = _ui_px(1240, 860)
    return min(available_h, max(minimum, target))


_SHOWCASE_PREVIEW = {
    "page_top": 0xFFF3F1EB,
    "page_bot": 0xFFECE7DB,
    "sheet_border": 0xFFD8D4C9,
    "sheet_edge": 0xFFFDFBF6,
    "sheet_top": 0xFFFBFAF6,
    "sheet_bot": 0xFFF5F1E7,
    "line": 0xFFE3DED3,
    "pane_fill": 0xFFFBFAF6,
    "field_bg": 0xFFF7F4EC,
    "field_bg_soft": 0xFFF2EEE3,
    "editor_bg": 0xFFF8F5ED,
    "card_border": 0xFFD6D4CC,
    "card_edge": 0xFFFCFBF8,
    "card_top": 0xFFF8F6F0,
    "card_bot": 0xFFF3EEE2,
    "status_bg": 0xFFF0ECE2,
    "button": 0xFFE9E5DB,
    "button_soft": 0xFFF2EEE4,
    "text": 0xFF171B23,
    "text_secondary": 0xFF6E6A61,
    "text_soft": 0xFF8A857B,
    "accent": 0xFF171B23,
    "accent_soft": 0xFFE5E1D6,
}


def _card_surface(x, y, w, h, accent, active=False):
    desktop_mode = _showcase_desktop_mode()
    radius = gui.sc(10)
    bg = T["window_bg"]
    border = accent if active else T["border"]
    gui.draw_shadow(x, y, w, h, _ui_px(9 if desktop_mode else 7, 3 if desktop_mode else 2), _ui_px(6 if desktop_mode else 5, 2))
    gui.fill_rounded_rect(x, y, w, h, radius, bg)
    gui.draw_hline(x, y, w, border)
    gui.draw_hline(x, y + h - 1, w, border)
    gui.draw_vline(x, y, h, border)
    gui.draw_vline(x + w - 1, y, h, border)
    if active:
        gui.fill_rect(x + gui.sc(12), y + gui.sc(8), w - gui.sc(24), gui.sc(2), accent)


def _sync_native_theme():
    """Push the theme colours the native widget renderers use into the Rust
    GUI_THEME store. Call once at startup and after any theme change."""
    try:
        gui.theme_set(gui.THEME_WINDOW_BG, T["window_bg"])
        gui.theme_set(gui.THEME_BORDER, T["border"])
        gui.theme_set(gui.THEME_TEXT_SECONDARY, T["text_secondary"])
        gui.theme_set(gui.THEME_TITLE_TEXT_ACTIVE, T["title_text_active"])
        gui.theme_set(gui.THEME_TEXT, T["text"])
        gui.theme_set(gui.THEME_SEPARATOR, T["separator"])
        gui.theme_set(gui.THEME_TEXT_TERTIARY, T["text_tertiary"])
        gui.theme_set(gui.THEME_CLIENT_BG, T["client_bg"])
    except Exception:
        pass


def _apply_shell_theme(ctl):
    gui.apply_shell_theme(ctl)
    _sync_native_theme()


# ── Metric card widget (matches draw_dashboard_metric_card) ──────────────────
class MetricCard(gui.Widget):
    hover_visual = False  # no hover visual — don't repaint on mouse-over
    def __init__(self, x, y, w, h):
        super().__init__(x, y, w, h)
        self.title = ""
        self.value = ""
        self.subtitle = ""
        self.accent = T["accent"]
        self.progress = 0
        self.active = False
        self.metric_idx = 0
        self.detail_callback = None

    def set_content(self, title, value, subtitle, accent, progress):
        # NOTE: no no-op guard here — .active (which affects draw) is set on a
        # separate line in sync_section without its own invalidate, so this
        # set_content's invalidate() is what repaints an active-state change.
        # Skipping on unchanged content would strand a stale active highlight.
        self.title = str(title)
        self.value = str(value)
        self.subtitle = str(subtitle)
        self.accent = accent
        self.progress = max(0, min(100, int(progress)))
        self.invalidate()

    def draw(self):
        # Native Rust renderer (one FFI call vs ~10 interpreted primitive
        # lines). _sync_native_theme() must have pushed the theme colours.
        if gui.HAS_NATIVE_METRIC_CARD:
            gui.draw_metric_card(
                self.x, self.y, self.w, self.h, gui.ui_scale(),
                1 if _showcase_desktop_mode() else 0,
                1 if self.active else 0, self.progress, self.accent,
                self.title, self.value, self.subtitle)
            return
        _card_surface(self.x, self.y, self.w, self.h, self.accent, active=self.active)
        # title
        gui.draw_text(self.x + gui.sc(10), self.y + gui.sc(10), self.title, T["text_secondary"], 0, gui.ui_scale())
        # value — higher contrast when active
        val_col = T["title_text_active"] if self.active else T["text"]
        gui.draw_text(self.x + gui.sc(10), self.y + gui.sc(30), self.value, val_col, 0, gui.ui_scale())
        # pulse dot
        dot_s = gui.sc(10)
        gui.fill_rounded_rect(self.x + self.w - gui.sc(24), self.y + gui.sc(12), dot_s, dot_s, dot_s // 2, self.accent)
        # progress bar
        bar_y = self.y + self.h - gui.sc(34)
        bar_w = self.w - gui.sc(20)
        bar_h = gui.sc(8)
        gui.fill_rounded_rect(self.x + gui.sc(10), bar_y, bar_w, bar_h, bar_h // 2, T["separator"])
        fill_w = (bar_w * self.progress) // 100
        if fill_w > 0:
            gui.fill_rounded_rect(self.x + gui.sc(10), bar_y, fill_w, bar_h, bar_h // 2, self.accent)
        # subtitle
        gui.draw_text(self.x + gui.sc(10), self.y + self.h - gui.sc(20), self.subtitle, T["text_tertiary"], 0, gui.ui_scale())

    def on_click(self, mx, my):
        if self.detail_callback:
            self.detail_callback("m" + str(self.metric_idx))


# ── Rows card widget (matches draw_dashboard_rows_card / feed_card) ──────────
class RowsCard(gui.Widget):
    hover_visual = False  # no hover visual — don't repaint on mouse-over
    def __init__(self, x, y, w, h):
        super().__init__(x, y, w, h)
        self.title = ""
        self.badge = ""
        self.rows = []       # list of (label, status, tone_key)
        self.footer = ""
        self.accent = T["accent"]
        self.active_row = 0
        self.detail_callback = None

    def set_content(self, title, badge, rows, footer, accent):
        self.title = str(title)
        self.badge = str(badge)
        self.rows = list(rows)
        self.footer = str(footer)
        self.accent = accent
        self.invalidate()

    def draw(self):
        if gui.HAS_NATIVE_ROWS_CARD:
            # Clamp rows to what fits (same math as the Python path) and
            # pre-resolve tone colours, then one native call draws the card.
            row_h = gui.sc(26)
            body_y = self.y + gui.sc(34)
            footer_y = self.y + self.h - gui.sc(36)
            max_rows = max(0, (footer_y - body_y) // row_h)
            n = len(self.rows) if len(self.rows) < max_rows else max_rows
            rows = [(str(self.rows[i][0]), str(self.rows[i][1]), _tone_color(self.rows[i][2]))
                    for i in range(n)]
            gui.draw_rows_card(
                self.x, self.y, self.w, self.h, gui.ui_scale(),
                1 if _showcase_desktop_mode() else 0, self.accent, self.active_row,
                self.title, self.badge, self.footer, rows)
            return
        _card_surface(self.x, self.y, self.w, self.h, self.accent, active=True)
        # title + badge — plain text, matches Rust
        gui.draw_text(self.x + gui.sc(10), self.y + gui.sc(10), self.title, T["text"], 0, gui.ui_scale())
        gui.draw_text(self.x + self.w - _text_w(self.badge) - gui.sc(10), self.y + gui.sc(10), self.badge, T["text_tertiary"], 0, gui.ui_scale())
        # rows
        row_h = gui.sc(26)
        body_y = self.y + gui.sc(34)
        footer_y = self.y + self.h - gui.sc(36)
        max_rows = max(0, (footer_y - body_y) // row_h)
        n = len(self.rows) if len(self.rows) < max_rows else max_rows
        for i in range(n):
            label, status, tone_key = self.rows[i]
            color = _tone_color(tone_key)
            ry = body_y + i * row_h
            rh = gui.sc(22)
            active = (i == self.active_row % len(self.rows)) if self.rows else False
            bg = gui.color_blend(T["client_bg"], self.accent, 72) if active else T["client_bg"]
            gui.fill_rounded_rect(self.x + gui.sc(8), ry, self.w - gui.sc(16), rh, gui.sc(6), bg)
            if active:
                gui.draw_hline(self.x + gui.sc(8), ry, self.w - gui.sc(16), self.accent)
                gui.draw_hline(self.x + gui.sc(8), ry + rh - 1, self.w - gui.sc(16), self.accent)
                gui.draw_vline(self.x + gui.sc(8), ry, rh, self.accent)
                gui.draw_vline(self.x + self.w - gui.sc(8) - 1, ry, rh, self.accent)
            # dot
            gui.fill_rounded_rect(self.x + gui.sc(16), ry + gui.sc(7), gui.sc(8), gui.sc(8), gui.sc(4), color)
            # label + status
            fg = T["title_text_active"] if active else T["text"]
            gui.draw_text(self.x + gui.sc(32), ry + gui.sc(3), label, fg, 0, gui.ui_scale())
            sfg = self.accent if active else color
            gui.draw_text(self.x + self.w - _text_w(status) - gui.sc(14), ry + gui.sc(3), status, sfg, 0, gui.ui_scale())
        # footer pill
        pill_h = gui.sc(18)
        gui.fill_rounded_rect(self.x + gui.sc(10), footer_y, self.w - gui.sc(20), pill_h, pill_h // 2, T["client_bg"])
        gui.draw_text(self.x + gui.sc(18), footer_y + gui.sc(2), self.footer, T["text_secondary"], 0, gui.ui_scale())

    def on_click(self, mx, my):
        if not self.detail_callback:
            return
        row_h = gui.sc(26)
        body_y = self.y + gui.sc(34)
        footer_y = self.y + self.h - gui.sc(36)
        max_rows = max(0, (footer_y - body_y) // row_h)
        n = len(self.rows) if len(self.rows) < max_rows else max_rows
        for i in range(n):
            ry = body_y + i * row_h
            if ry <= my < ry + gui.sc(22):
                self.detail_callback("p" + str(i))
                return
        self.detail_callback("pc")


# ── Log card widget (matches draw_dashboard_log_card / console_card) ─────────
class LogCard(gui.Widget):
    hover_visual = False  # no hover visual — don't repaint on mouse-over
    def __init__(self, x, y, w, h):
        super().__init__(x, y, w, h)
        self.title = ""
        self.badge = ""
        self.lines = []      # list of (text, tone_key)
        self.footer = ""
        self.accent = T["accent"]
        self.active_row = 0
        self.detail_callback = None

    def set_content(self, title, badge, lines, footer, accent):
        self.title = str(title)
        self.badge = str(badge)
        self.lines = list(lines)
        self.footer = str(footer)
        self.accent = accent
        self.invalidate()

    def draw(self):
        if gui.HAS_NATIVE_LOG_CARD:
            ch_h = gui.sc(16)
            line_h = ch_h + gui.sc(5)
            body_y = self.y + gui.sc(30)
            footer_y = self.y + self.h - gui.sc(34)
            max_lines = max(0, (footer_y - body_y) // line_h)
            n = len(self.lines) if len(self.lines) < max_lines else max_lines
            lines = [(str(self.lines[i][0]), _tone_color(self.lines[i][1])) for i in range(n)]
            gui.draw_log_card(
                self.x, self.y, self.w, self.h, gui.ui_scale(),
                1 if _showcase_desktop_mode() else 0, self.accent, self.active_row,
                self.title, self.badge, lines)
            return
        _card_surface(self.x, self.y, self.w, self.h, self.accent, active=True)
        # title + badge (plain right-aligned text, no pill)
        gui.draw_text(self.x + gui.sc(10), self.y + gui.sc(10), self.title, T["text"], 0, gui.ui_scale())
        gui.draw_text(self.x + self.w - _text_w(self.badge) - gui.sc(10), self.y + gui.sc(10), self.badge, T["text_tertiary"], 0, gui.ui_scale())
        # lines
        ch_h = gui.sc(16)
        line_h = ch_h + gui.sc(5)
        body_y = self.y + gui.sc(30)
        footer_y = self.y + self.h - gui.sc(34)
        max_lines = max(0, (footer_y - body_y) // line_h)
        n = len(self.lines) if len(self.lines) < max_lines else max_lines
        for i in range(n):
            text, tone_key = self.lines[i]
            color = _tone_color(tone_key)
            ly = body_y + i * line_h
            active = (i == self.active_row % len(self.lines)) if self.lines else False
            rh = line_h
            if active:
                gui.fill_rounded_rect(self.x + gui.sc(8), ly - gui.sc(2), self.w - gui.sc(16), rh, gui.sc(6), gui.color_blend(T["client_bg"], self.accent, 68))
                gui.draw_hline(self.x + gui.sc(8), ly - gui.sc(2), self.w - gui.sc(16), self.accent)
                gui.draw_hline(self.x + gui.sc(8), ly - gui.sc(2) + rh - 1, self.w - gui.sc(16), self.accent)
                gui.draw_vline(self.x + gui.sc(8), ly - gui.sc(2), rh, self.accent)
                gui.draw_vline(self.x + self.w - gui.sc(8) - 1, ly - gui.sc(2), rh, self.accent)
            fg = T["title_text_active"] if active else color
            gui.draw_text(self.x + gui.sc(12), ly, text, fg, 0, gui.ui_scale())
        # footer pill
        pill_h = gui.sc(20)
        gui.fill_rounded_rect(self.x + gui.sc(10), footer_y, self.w - gui.sc(20), pill_h, pill_h // 2, T["client_bg"])
        gui.draw_text(self.x + gui.sc(18), footer_y + gui.sc(3), self.footer, T["text_secondary"], 0, gui.ui_scale())

    def on_click(self, mx, my):
        if not self.detail_callback:
            return
        ch_h = gui.sc(16)
        line_h = ch_h + gui.sc(5)
        body_y = self.y + gui.sc(30)
        footer_y = self.y + self.h - gui.sc(34)
        max_lines = max(0, (footer_y - body_y) // line_h)
        n = len(self.lines) if len(self.lines) < max_lines else max_lines
        for i in range(n):
            ly = body_y + i * line_h
            if ly - gui.sc(2) <= my < ly + line_h:
                self.detail_callback("s" + str(i))
                return
        self.detail_callback("sc")


# ── Detail sheet overlay (matches draw_dashboard_detail_sheet) ───────────────
class DetailSheet(gui.Widget):
    hover_visual = False  # no hover visual — don't repaint on mouse-over
    # Light (inline) overlay: push_overlay draws it over the live scene and
    # pop_overlay restores the covered rect from the scene snapshot — no
    # ~500 ms full-scene redraw on open OR close (the board showed every
    # sheet dismissal as a why=hidden full redraw).
    modal = False
    def __init__(self, x, y, w, h):
        super().__init__(x, y, w, h)
        self.bg = T["window_bg"]  # opaque own-rect painter: partial-redraw OK
        self.visible = False
        self._app = None
        self.title = ""
        self.badge = ""
        self.body = []       # list of 4-5 strings
        self.accent = T["accent"]
        self.close_callback = None

    def show(self, title, badge, body, accent):
        self.title = str(title)
        self.badge = str(badge)
        self.body = list(body)
        self.accent = accent
        self.visible = True
        app = gui._current_app
        if app is not None:
            self._app = app
            app.push_overlay(self)
        else:
            self.invalidate()

    def hide(self):
        # Idempotent: on_click calls hide() and then close_callback →
        # close_detail → hide() again; the second pop_overlay found the
        # widget already gone and escalated to a full-scene redraw.
        if not self.visible:
            return
        self.visible = False
        app = self._app or gui._current_app
        if app is not None:
            app.pop_overlay(self)
        else:
            self.invalidate()

    def draw(self):
        if not self.visible:
            return
        # Sheet geometry — bottom portion of client area
        sheet_w = self.w - gui.sc(24)
        sheet_h = min(gui.sc(260), (self.h * 55) // 100)
        sheet_x = self.x + (self.w - sheet_w) // 2
        sheet_y = self.y + self.h - sheet_h - gui.sc(12)
        gui.draw_modal_backdrop(self.x, self.y, self.w, self.h, focus_rect=(sheet_x, sheet_y, sheet_w, sheet_h), accent=self.accent)
        r = gui.sc(14)
        header_h = gui.sc(48)
        # Shadow + background
        gui.draw_shadow(sheet_x, sheet_y, sheet_w, sheet_h, _ui_px(12, 4), _ui_px(9, 3))
        gui.fill_rounded_rect(sheet_x, sheet_y, sheet_w, sheet_h, r, T["window_bg"])
        # Flat border
        gui.draw_hline(sheet_x, sheet_y, sheet_w, self.accent)
        gui.draw_hline(sheet_x, sheet_y + sheet_h - 1, sheet_w, self.accent)
        gui.draw_vline(sheet_x, sheet_y, sheet_h, self.accent)
        gui.draw_vline(sheet_x + sheet_w - 1, sheet_y, sheet_h, self.accent)
        # Header gradient
        hdr_top = gui.color_blend(T["title_active_top"], self.accent, 42)
        hdr_bot = gui.color_blend(T["title_active_bot"], T["window_bg"], 52)
        gui.fill_gradient_v(sheet_x + 1, sheet_y + 1, sheet_w - 2, header_h, hdr_top, hdr_bot)
        # Handle bar
        handle_w = min(gui.sc(56), sheet_w // 6)
        handle_x = sheet_x + (sheet_w - handle_w) // 2
        handle_col = gui.color_blend(T["title_text_active"], self.accent, 88)
        gui.fill_rounded_rect(handle_x, sheet_y + gui.sc(8), handle_w, gui.sc(6), gui.sc(3), handle_col)
        # Title
        gui.draw_text(sheet_x + gui.sc(16), sheet_y + gui.sc(22), self.title, T["title_text_active"], 0, gui.ui_scale())
        # Badge
        badge_w = len(self.badge) * gui.sc(8) + gui.sc(18)
        badge_h = gui.sc(18)
        badge_x = sheet_x + sheet_w - gui.sc(16) - badge_w
        badge_y = sheet_y + gui.sc(18)
        badge_bg = gui.color_blend(self.accent, T["window_bg"], 86)
        gui.fill_rounded_rect(badge_x, badge_y, badge_w, badge_h, gui.sc(9), badge_bg)
        gui.draw_text(badge_x + gui.sc(9), badge_y + gui.sc(4), self.badge, T["title_text_active"], 0, gui.ui_scale())
        # Body area
        body_x = sheet_x + gui.sc(16)
        body_w = sheet_w - gui.sc(32)
        footer_y = sheet_y + sheet_h - gui.sc(34)
        body_y = sheet_y + header_h + gui.sc(10)
        body_h = footer_y - body_y - gui.sc(6)
        body_bg = gui.color_blend(T["client_bg"], self.accent, 20)
        gui.fill_rounded_rect(body_x, body_y, body_w, body_h, gui.sc(10), body_bg)
        line_y = body_y + gui.sc(14)
        line_gap = gui.sc(16) + gui.sc(8)
        n = len(self.body) if len(self.body) < 5 else 5
        for i in range(n):
            gui.draw_text(body_x + gui.sc(14), line_y, self.body[i], T["text"], 0, gui.ui_scale())
            line_y += line_gap
        # 5th hard-coded line
        if n < 5:
            gui.draw_text(body_x + gui.sc(14), line_y, "Tap anywhere to dismiss.", T["text"], 0, gui.ui_scale())
        # Footer pill
        pill_w = sheet_w - gui.sc(28)
        pill_h = gui.sc(20)
        gui.fill_rounded_rect(sheet_x + gui.sc(14), footer_y, pill_w, pill_h, gui.sc(10), T["client_bg"])
        gui.draw_text(sheet_x + gui.sc(24), footer_y + gui.sc(5), "Tap anywhere to close this detail sheet", T["text_secondary"], 0, gui.ui_scale())

    def on_click(self, mx, my):
        if not self.visible:
            return
        self.hide()
        if self.close_callback:
            self.close_callback()


# ── Hero section widget ──────────────────────────────────────────────────────
class HeroSection(gui.Widget):
    def __init__(self, x, y, w, h):
        super().__init__(x, y, w, h)
        self.bg = T["client_bg"]  # opaque own-rect painter: partial-redraw OK
        self.title = ""
        self.subtitle = ""
        self.accent = T["accent"]
        self.chips = []
        self.chip_sel = 0
        self.section_callback = None
        self.focus_open = False

    def set_section(self, section):
        self.title, self.subtitle = _SEC_HERO[section]
        self.accent = _SEC_ACCENT[section]
        self.chips, self.chip_sel = _SEC_TABS[section]
        self.invalidate()

    def draw(self):
        fo = self.focus_open
        desktop_mode = _showcase_desktop_mode()
        # Shadow blends OVER neighbors outside our rect: skip it during
        # partial passes (geometry unchanged, last full pass drew it) or
        # repeated hover partials accumulate an ever-darker ring.
        if not gui.in_partial_redraw():
            gui.draw_shadow(self.x, self.y, self.w, self.h, _ui_px(12 if desktop_mode else 10, 4 if desktop_mode else 3), _ui_px(8 if desktop_mode else 6, 3 if desktop_mode else 2))
        top = gui.color_blend(T["title_active_top"], self.accent, 84 if fo else 72)
        bot = gui.color_blend(T["client_bg"], self.accent, 16) if fo else gui.color_blend(T["client_bg"], T["window_bg"], 88)
        gui.fill_gradient_v(self.x, self.y, self.w, self.h, top, bot)
        # border
        bdr = self.accent if fo else T["border"]
        gui.draw_hline(self.x, self.y, self.w, bdr)
        gui.draw_hline(self.x, self.y + self.h - 1, self.w, bdr)
        gui.draw_vline(self.x, self.y, self.h, bdr)
        gui.draw_vline(self.x + self.w - 1, self.y, self.h, bdr)
        # accent bar only when focus open
        if fo:
            gui.fill_rect(self.x + gui.sc(14), self.y + gui.sc(10), self.w - gui.sc(28), gui.sc(3), gui.color_blend(self.accent, T["title_text_active"], 72))
        # title + subtitle
        pad = gui.sc(14)
        gui.draw_text(self.x + pad, self.y + pad, self.title, T["title_text_active"], 0, gui.ui_scale())
        gui.draw_text(self.x + pad, self.y + gui.sc(34), self.subtitle, T["text_secondary"], 0, gui.ui_scale())
        # Detail Focus badge
        if fo:
            badge = "Detail Focus"
            badge_w = len(badge) * gui.sc(8) + gui.sc(18)
            badge_x = self.x + self.w - pad - gui.sc(14) - badge_w
            badge_y = self.y + pad
            badge_bg = gui.color_blend(self.accent, T["window_bg"], 84)
            gui.fill_rounded_rect(badge_x, badge_y, badge_w, gui.sc(18), gui.sc(9), badge_bg)
            gui.draw_text(badge_x + gui.sc(9), badge_y + gui.sc(4), badge, T["title_text_active"], 0, gui.ui_scale())
        # section tab chips at bottom
        chip_y = self.y + self.h - gui.sc(38)
        chip_gap = gui.sc(6)
        chip_h = gui.sc(28)
        chip_w = min(gui.sc(116), (self.w - pad * 2 - chip_gap * 2) // 3)
        cx = self.x + pad
        for i in range(len(self.chips)):
            sel = (i == self.chip_sel)
            bg = self.accent if sel else gui.color_blend(T["dock_item"], self.accent, 20)
            fg = 0xFFFFFFFF if sel else T["text"]
            gui.fill_rounded_rect(cx, chip_y, chip_w, chip_h, chip_h // 2, bg)
            tw = _text_w(self.chips[i])
            gui.draw_text(cx + (chip_w - tw) // 2, chip_y + (chip_h - gui.sc(16)) // 2, self.chips[i], fg, 0, gui.ui_scale())
            cx += chip_w + chip_gap


# ── Section tab bar (top-level Console/Media/Network/Settings) ───────────────
class SectionTabs(gui.Widget):
    def __init__(self, x, y, w, h, callback=None):
        super().__init__(x, y, w, h)
        self.labels = ["Console", "Media", "Network", "Settings"]
        self.active = "Console"
        self.callback = callback

    def set_active(self, s):
        self.active = str(s)
        self.invalidate()

    def draw(self):
        n = len(self.labels)
        chip_gap = gui.sc(6)
        desktop_mode = _showcase_desktop_mode()
        gui.draw_shadow(self.x, self.y, self.w, self.h, _ui_px(8 if desktop_mode else 6, 2), _ui_px(5 if desktop_mode else 4, 2))
        gui.fill_rounded_rect(self.x, self.y, self.w, self.h, self.h // 2, gui.color_blend(T["dock_item"], T["window_bg"], 48))
        chip_w = (self.w - chip_gap * (n - 1)) // n
        for i in range(n):
            label = self.labels[i]
            cx = self.x + i * (chip_w + chip_gap)
            sel = (label == self.active)
            accent = _SEC_ACCENT[label]
            bg = accent if sel else gui.color_blend(T["dock_item"], accent, 18)
            fg = 0xFFFFFFFF if sel else T["text"]
            gui.fill_rounded_rect(cx, self.y, chip_w, self.h, self.h // 2, bg)
            tw = _text_w(label)
            gui.draw_text(cx + (chip_w - tw) // 2, self.y + (self.h - gui.sc(16)) // 2, label, fg, 0, gui.ui_scale())

    def on_click(self, mx, my):
        n = len(self.labels)
        chip_gap = gui.sc(6)
        chip_w = (self.w - chip_gap * (n - 1)) // n
        for i in range(n):
            cx = self.x + i * (chip_w + chip_gap)
            if cx <= mx < cx + chip_w:
                self.active = self.labels[i]
                if self.callback:
                    self.callback(self.labels[i])
                self.invalidate()
                return


# ── Main entry ────────────────────────────────────────────────────────────────
def _probe_player_progress(app, player, timeout_ms=1800, min_frames=2):
    cv2 = __import__('cv2')
    if not player.playing and not player.play():
        return {
            "ok": False,
            "error": player.error if player.error else "failed to start player",
            "start_frame": 0,
            "end_frame": 0,
            "timer_attached": player._timer is not None,
            "width": player._frame_w,
            "height": player._frame_h,
            "playing": player.playing,
            "visible": player.visible,
        }

    if player._capture is None:
        return {
            "ok": False,
            "error": player.error if player.error else "failed to open player",
            "start_frame": 0,
            "end_frame": 0,
            "timer_attached": player._timer is not None,
            "width": player._frame_w,
            "height": player._frame_h,
            "playing": player.playing,
            "visible": player.visible,
        }

    max_iters = (timeout_ms if timeout_ms > 0 else 1800) * 40
    if max_iters < 2000:
        max_iters = 2000

    start_frame = int(player._capture.get(cv2.CAP_PROP_POS_FRAMES))
    end_frame = start_frame

    for _ in range(max_iters):
        end_frame = int(player._capture.get(cv2.CAP_PROP_POS_FRAMES))
        if end_frame >= start_frame + min_frames:
            return {
                "ok": True,
                "error": "",
                "start_frame": start_frame,
                "end_frame": end_frame,
                "timer_attached": player._timer is not None,
                "width": player._frame_w,
                "height": player._frame_h,
                "playing": player.playing,
                "visible": player.visible,
            }

    return {
        "ok": False,
        "error": player.error if player.error else "frame counter did not advance",
        "start_frame": start_frame,
        "end_frame": end_frame,
        "timer_attached": player._timer is not None,
        "width": player._frame_w,
        "height": player._frame_h,
        "playing": player.playing,
        "visible": player.visible,
    }


def _format_probe_result(label, result):
    return "%s ok=%d start=%d end=%d timer=%d width=%d height=%d visible=%d playing=%d err=%s" % (
        label,
        1 if result["ok"] else 0,
        result["start_frame"],
        result["end_frame"],
        1 if result["timer_attached"] else 0,
        result["width"],
        result["height"],
        1 if result["visible"] else 0,
        1 if result["playing"] else 0,
        result["error"],
    )


def run_video_player(test_hook=None):
    app = gui.App("Video Player", bg=T["client_bg"])
    title_text = "Media Playback"
    hint_text = "Space/Enter play-pause | Ctrl+Q quit"
    bar_h = max(gui.sc(30), 24)
    pad = max(gui.sc(8), 6)

    def screen():
        sw, sh = gui.screen_size()
        if sw < 1:
            sw = 1024
        if sh < 1:
            sh = 768
        return sw, sh

    sw, sh = screen()

    top = gui.Panel(0, 0, sw, bar_h, style='flat', bg=T["taskbar_bg"])
    title = gui.Label(pad, max(2, gui.sc(4)), title_text, fg=T["text"], scale=gui.ui_scale())
    hint = gui.Label(max(pad, sw - gui.sc(320)), max(2, gui.sc(4)), hint_text, fg=T["text_secondary"], scale=gui.ui_scale())
    top.add(title)
    top.add(hint)

    player = gui.VideoPlayer(
        0,
        bar_h,
        sw,
        max(gui.sc(120), sh - bar_h),
        "demo:mjpeg",
        autoplay=False,
        loop=True,
        bg=T["client_bg"],
        fps=4,
        tooltip="MJPEG playback preview",
    )

    app.add(top)
    app.add(player)

    state = {"sw": sw, "sh": sh}

    def relayout():
        try:
            nonlocal bar_h, pad
            sw, sh = screen()
            _set_crisp_ui_scale(sh)
            gui.set_touch_profile(sw, sh)
            bar_h = max(gui.sc(30), 24)
            pad = max(gui.sc(8), 6)
            state["sw"] = sw
            state["sh"] = sh
            top.move(0, 0)
            top.resize(sw, bar_h)
            title.move(pad, max(2, gui.sc(4)))
            hint.move(max(pad, sw - gui.sc(320)), max(2, gui.sc(4)))
            player.move(0, bar_h)
            player.resize(sw, max(gui.sc(120), sh - bar_h))
            app.invalidate()
        except Exception:
            # Fall back to initial geometry on minimal runtimes.
            return

    try:
        app.set_screen_resize_handler(lambda _sw, _sh, _old_sw, _old_sh: relayout())
    except Exception:
        pass

    relayout()
    # One-shot: repeat=True re-ran play() every ~1 ms loop step, and play()
    # invalidates the near-fullscreen player rect each time.
    app.add_timer(gui.Timer(1, lambda _t: player.play(), repeat=False))
    app.add_shortcut(gui.KEY_Q, lambda _btn=None: app.stop(), ctrl=True)

    if test_hook is not None:
        try:
            return test_hook(app, player, relayout)
        finally:
            player.close()

    app.run()


def probe_video_player(timeout_ms=1800):
    def _run_probe(app, player, _relayout):
        return _probe_player_progress(app, player, timeout_ms=timeout_ms)

    return run_video_player(test_hook=_run_probe)


def probe_video_player_summary(timeout_ms=1800):
    return _format_probe_result("GUI_VIDEO", probe_video_player(timeout_ms=timeout_ms))


def pv():
    return probe_video_player_summary()


def run_demo(test_hook=None):
    ctl = gui.DesktopController()
    _sync_live_theme()

    app = gui.App("Operations Hub", bg=T["client_bg"])

    # ── Create widgets with placeholder geometry (relayout positions them) ───
    hero = HeroSection(0, 0, 10, 10)
    metrics = [MetricCard(0, 0, 10, 10) for _ in range(3)]
    tabs = SectionTabs(0, 0, 10, 10)
    primary = RowsCard(0, 0, 10, 10)
    secondary = LogCard(0, 0, 10, 10)
    media_preview = gui.VideoPlayer(
        0, 0, 320, 240,
        "demo:mjpeg",
        autoplay=False,
        loop=True,
        bg=T["client_bg"],
        fps=8,
        tooltip="Playback preview: click to pause or resume",
    )
    media_preview.visible = False
    detail = DetailSheet(0, 0, 10, 10)

    app.add(hero)
    for m in metrics:
        app.add(m)
    app.add(tabs)
    app.add(primary)
    app.add(secondary)
    app.add(media_preview)
    # NOTE: `detail` is NOT app.add()ed — it enters/leaves the scene via
    # push_overlay/pop_overlay (inline overlay path) so open and close are
    # a draw-over / rect-restore instead of full-scene redraws.

    # ── State ────────────────────────────────────────────────────────────────
    state = {
        "section": "Console", "ticks": 0, "row_focus": 0, "log_focus": 0,
        "win_count": 0, "icon_count": 0,
        "sw": 0, "sh": 0,           # last known screen size
        "win_idx": -1,               # main window compositor index
        "icon_ids": [],              # desktop icon indices for relayout
        "buttons": [],               # button widget refs
        "detail_open": False,        # True while a detail sheet is showing
    }

    # Assign metric indices
    for i in range(3):
        metrics[i].metric_idx = i

    icon_names = ["Console", "Media", "Network", "Settings"]
    icon_kinds = [gui.ICON_COMPUTER, gui.ICON_FOLDER, gui.ICON_DOCUMENT, gui.ICON_RECYCLE]

    # ── Responsive relayout ──────────────────────────────────────────────────
    def relayout():
        sw, sh = gui.screen_size()
        if sw < 1 or sh < 1:
            return
        state["sw"] = sw
        state["sh"] = sh

        # Update ui scale and touch profile for new resolution
        try:
            _set_crisp_ui_scale(sh)
        except Exception:
            pass
        try:
            gui.set_touch_profile(sw, sh)
        except Exception:
            pass
        try:
            app._screen_w = sw
            app._screen_h = sh
        except Exception:
            pass

        # ── Desktop icons ────────────────────────────────────────────────────
        # Remove old icons then re-add at positions computed for new resolution
        ids = state["icon_ids"]
        i = len(ids) - 1
        while i >= 0:
            ctl.remove_icon(ids[i])
            i -= 1
        state["icon_ids"] = []

        bar_h = gui.sc(36)
        tile_y = bar_h + gui.sc(18) if sh >= 720 else bar_h + gui.sc(10)
        icon_w = gui.sc(104)
        icon_gap = gui.sc(10)
        total_icons_w = icon_w * 4 + icon_gap * 3
        tile_x = max(gui.sc(12), (sw - total_icons_w) // 2)
        for i in range(4):
            idx = ctl.add_icon(tile_x + i * (icon_w + icon_gap), tile_y,
                               icon_names[i], icon_kinds[i])
            state["icon_ids"].append(idx)

        # ── Window geometry (full screen width) ──────────────────────────────
        win_border = gui.sc(1)
        title_h = gui.sc(32)
        icon_area_h = gui.sc(84) + gui.sc(24) + gui.sc(24)
        win_y = tile_y + icon_area_h + gui.sc(8)
        win_x = 0
        win_w = sw
        win_h = sh - win_y - gui.sc(12)
        if win_h < gui.sc(200):
            win_y = bar_h + gui.sc(8)
            win_h = sh - win_y - gui.sc(8)

        if state["win_idx"] < 0:
            state["win_idx"] = ctl.add_window(win_x, win_y, win_w, win_h, "Operations Hub")
            if state["win_idx"] >= 0:
                gui.anim_start(state["win_idx"], gui.ANIM_SLIDE_DOWN, 22)
        else:
            gui.move_window(state["win_idx"], win_x, win_y)
            gui.resize_window(state["win_idx"], win_w, win_h)


        # ── Client area ─────────────────────────────────────────────────────
        cl_w = win_w - win_border * 2
        cl_h = win_h - win_border * 2 - title_h

        # ── Dashboard layout (matches compute_dashboard_layout) ──────────────
        is_media = (state["section"] == "Media")
        compact_h = cl_h < gui.sc(360)
        compact_w = cl_w < gui.sc(560)
        pad = gui.sc(8) if compact_w else gui.sc(12)
        gap = gui.sc(4) if (compact_w or compact_h) else (gui.sc(8) if cl_h < gui.sc(420) else gui.sc(10))

        # Hero height — adaptive based on total available space
        if cl_h >= gui.sc(520):
            hero_h = gui.sc(100)
        elif cl_h >= gui.sc(420):
            hero_h = gui.sc(88)
        elif cl_h >= gui.sc(380):
            hero_h = gui.sc(72)
        elif cl_h >= gui.sc(300):
            hero_h = gui.sc(60)
        else:
            hero_h = gui.sc(48)
        hero_h = min(hero_h, max(gui.sc(40), cl_h // 5))  # Cap at 20% of height

        # Hero
        hero.move(pad, pad)
        hero.resize(cl_w - pad * 2, hero_h)

        # Metric cards row — adjust column count based on aspect ratio
        metric_y = pad + hero_h + gap
        aspect_wide = (cl_w * 9 > cl_h * 16)  # wider than 16:9
        if aspect_wide and cl_w >= gui.sc(600):
            metric_cols = 3
        elif cl_w >= gui.sc(560):
            metric_cols = 3
        elif cl_w >= gui.sc(360):
            metric_cols = 2
        else:
            metric_cols = 1

        if compact_h:
            metrics_h = gui.sc(56) if metric_cols == 1 else gui.sc(64)
        elif aspect_wide and cl_h < gui.sc(400):
            metrics_h = gui.sc(72)  # Shallower on wide screens
        else:
            metrics_h = gui.sc(84)

        metric_w = (cl_w - pad * 2 - gap * (metric_cols - 1)) // metric_cols
        for i in range(3):
            row = i // metric_cols
            col = i % metric_cols
            mx = pad + col * (metric_w + gap)
            my = metric_y + row * (metrics_h + gap)
            metrics[i].move(mx, my)
            metrics[i].resize(metric_w, metrics_h)
        metric_rows = (3 + metric_cols - 1) // metric_cols
        metric_bottom = metric_y + metric_rows * metrics_h + (metric_rows - 1) * gap

        # Section tabs below metrics
        tab_h = gui.sc(28)
        tabs_y = metric_bottom + gap
        if is_media:
            tabs_y = pad
        tabs.move(pad, tabs_y)
        tabs.resize(cl_w - pad * 2, tab_h)

        # Button area at bottom
        btn_h = gui.sc(32)
        btn_count = len(state["buttons"])
        if btn_count > 0:
            if cl_w >= gui.sc(640):
                btn_cols = min(btn_count, 5)
            elif cl_w >= gui.sc(420):
                btn_cols = min(btn_count, 3)
            elif cl_w >= gui.sc(280):
                btn_cols = min(btn_count, 2)
            else:
                btn_cols = 1
            btn_rows = (btn_count + btn_cols - 1) // btn_cols
        else:
            btn_cols = 0
            btn_rows = 0
        btn_area_h = btn_rows * btn_h + max(0, btn_rows - 1) * gap + gap

        # Lower cards area — stack vertically on wide/shallow screens, side-by-side otherwise
        lower_y = metric_bottom + gap + tab_h + gap
        if is_media:
            lower_y = tabs.y + tab_h + gap
        lower_h = cl_h - lower_y - pad - btn_area_h

        # For wide screens (1280×800), stack vertically for better use of space
        force_stack = (cl_w > 1100 and lower_h < gui.sc(200)) or cl_w < gui.sc(440)
        stacked = force_stack

        if stacked:
            card_h = max(lower_h // 2 - gap // 2, gui.sc(80))
            primary.move(pad, lower_y)
            primary.resize(cl_w - pad * 2, card_h)
            secondary.move(pad, lower_y + card_h + gap)
            secondary.resize(cl_w - pad * 2, lower_h - card_h - gap)
        else:
            pw = ((cl_w - pad * 2 - gap) * 58) // 100
            sw2 = cl_w - pad * 2 - gap - pw
            primary.move(pad, lower_y)
            primary.resize(pw, lower_h)
            secondary.move(pad + pw + gap, lower_y)
            secondary.resize(sw2, lower_h)

        media_pad = gui.sc(10)
        if is_media:
            media_preview.move(pad, lower_y)
            media_preview.resize(
                max(gui.sc(160), cl_w - pad * 2),
                max(gui.sc(120), cl_h - lower_y - pad),
            )
        else:
            media_preview.move(secondary.x + media_pad, secondary.y + media_pad)
            media_preview.resize(
                max(gui.sc(96), secondary.w - media_pad * 2),
                max(gui.sc(72), secondary.h - media_pad * 2),
            )

        # ── Reposition buttons ───────────────────────────────────────────────
        btn_y = cl_h - pad - btn_h
        if btn_count > 0:
            btn_gap = gap
            btn_w = (cl_w - pad * 2 - btn_gap * (btn_cols - 1)) // btn_cols
            for i in range(btn_count):
                row = i // btn_cols
                col = i % btn_cols
                bx = pad + col * (btn_w + btn_gap)
                by = btn_y + row * (btn_h + btn_gap)
                state["buttons"][i].move(bx, by)
                state["buttons"][i].resize(btn_w, btn_h)

        # ── Detail sheet covers full client ──────────────────────────────────
        detail.move(0, 0)
        detail.resize(cl_w, cl_h)

        ctl.refresh()
        app.invalidate()

    try:
        app.set_screen_resize_handler(lambda _sw, _sh, _old_sw, _old_sh: relayout())
    except Exception:
        pass

    # ── Section sync ─────────────────────────────────────────────────────────
    def sync_section():
        section = state["section"]
        accent = _SEC_ACCENT[section]
        is_media = (section == "Media")
        hero.set_section(section)
        tabs.set_active(section)
        for i in range(3):
            title, value, subtitle, tone_key, pct = _SEC_METRICS[section][i]
            m_accent = _tone_color(tone_key)
            metrics[i].set_content(title, value, subtitle, m_accent, pct)
            metrics[i].active = (i == 0)
        p = _SEC_PRIMARY[section]
        primary.accent = accent
        primary.active_row = state["row_focus"]
        primary.set_content(p["title"], p["badge"], p["rows"], p["footer"], accent)
        s = _SEC_SECONDARY[section]
        secondary.accent = accent
        secondary.active_row = state["log_focus"]
        secondary.set_content(s["title"], s["badge"], s["lines"], s["footer"], accent)

        # Media mode changes the VISIBLE widget SET (hides the cards, shows the
        # video). A visibility change reveals background the scene cache can't
        # supply, so it needs a full redraw. Switching between the non-media
        # sections keeps the same widgets + layout and only changes card
        # CONTENT — repaint just those widgets (scene-cache partials, ~tens of
        # ms) instead of the whole ~700 ms interpreter full redraw.
        prev_media = state.get("_prev_is_media", None)
        content_only = (prev_media is not None) and (prev_media == is_media) and (not is_media)
        state["_prev_is_media"] = is_media

        hero.visible = not is_media
        for m in metrics:
            m.visible = not is_media
        primary.visible = not is_media
        secondary.visible = not is_media
        media_preview.visible = is_media
        for btn in state["buttons"]:
            btn.visible = not is_media

        if content_only:
            # Same visible set + geometry: targeted partials for the widgets
            # whose content changed above. No relayout (positions unchanged),
            # no full-scene redraw.
            hero.invalidate()
            for m in metrics:
                m.invalidate()
            primary.invalidate()
            secondary.invalidate()
        else:
            relayout()
            if is_media:
                if not media_preview.playing:
                    media_preview.play()
            else:
                media_preview.pause()
            app.invalidate()

    def on_section(section):
        state["section"] = str(section)
        state["row_focus"] = 0
        state["log_focus"] = 0
        if state["detail_open"]:
            close_detail()
        sync_section()

    tabs.callback = on_section

    # ── Action handlers ──────────────────────────────────────────────────────
    def add_window(_btn=None):
        state["win_count"] += 1
        idx = state["win_count"]
        _sw, _sh = state["sw"], state["sh"]
        w3 = max(_sw // 3, 250)
        h3 = max(_sh // 3, 190)
        _bar_h = gui.sc(36)
        wx = gui.sc(12) + (idx * gui.sc(30)) % max(1, _sw - w3 - gui.sc(24))
        wy = _bar_h + gui.sc(18) + (idx * gui.sc(24)) % max(1, _sh - h3 - _bar_h - gui.sc(36))
        win = ctl.add_window(wx, wy, w3, h3, "Py Surface #" + str(idx))
        if win >= 0:
            gui.anim_start(win, gui.ANIM_SLIDE_DOWN, 22)

    def add_icon(_btn=None):
        state["icon_count"] += 1
        idx = state["icon_count"]
        _bar_h = gui.sc(36)
        ix = gui.sc(12) + ((idx - 1) % 4) * (gui.sc(104) + gui.sc(10))
        iy = _bar_h + gui.sc(18) + gui.sc(108) + ((idx - 1) // 4) * gui.sc(100)
        ctl.add_icon(ix, iy, "Py " + str(idx), idx % 4)

    def cycle_theme(_btn=None):
        ctl.cycle_theme()
        ctl.refresh()

    def reset_theme(_btn=None):
        ctl.disable_custom_theme()
        _apply_shell_theme(ctl)

    def quit_app(_btn=None):
        app.stop()

    # ── Detail sheet open/close ──────────────────────────────────────────────
    def open_detail(key):
        if state["detail_open"]:
            return
        section = state["section"]
        d = _SEC_DETAIL.get(section)
        if d is None:
            return
        entry = d.get(key)
        if entry is None:
            return
        title, badge, l1, l2, l3, l4 = entry
        accent = _SEC_ACCENT[section]
        detail.show(title, badge, [l1, l2, l3, l4, "Tap anywhere to dismiss."], accent)
        state["detail_open"] = True
        hero.focus_open = True
        hero.invalidate()

    def close_detail():
        state["detail_open"] = False
        detail.hide()
        hero.focus_open = False
        hero.invalidate()

    detail.close_callback = close_detail

    # Wire detail callbacks on cards
    for m in metrics:
        m.detail_callback = open_detail
    primary.detail_callback = open_detail
    secondary.detail_callback = open_detail

    # ── Create buttons (positioned by relayout) ─────────────────────────────
    actions = [
        ("Window",  add_window,   T["accent"],  0xFF0A1424),
        ("Icon",    add_icon,     T["success"],  0xFF0A1424),
        ("Theme",   cycle_theme,  T["warning"],  0xFF0A1424),
        ("Reset",   reset_theme,  T["border"],   T["text"]),
        ("Close",   quit_app,     T["error"],    T["text"]),
    ]
    for label, cb, bg, fg in actions:
        btn = gui.Button(0, 0, 10, 10, label, callback=cb, bg=bg, fg=fg)
        state["buttons"].append(btn)
        app.add(btn)

    # ── Initial layout ───────────────────────────────────────────────────────
    relayout()
    sync_section()

    # ── Pulse timer with resolution change detection ─────────────────────────
    def pulse(_timer):
        state["ticks"] = (state["ticks"] + 1) % 256
        # Skip pulse rotation while detail sheet is open
        if state["detail_open"]:
            return False
        if state["section"] == "Media":
            return False
        section = state["section"]
        prows = _SEC_PRIMARY[section]["rows"]
        slines = _SEC_SECONDARY[section]["lines"]
        state["row_focus"] = (state["row_focus"] + 1) % len(prows) if prows else 0
        state["log_focus"] = (state["log_focus"] + 1) % len(slines) if slines else 0
        primary.active_row = state["row_focus"]
        secondary.active_row = state["log_focus"]
        active_idx = state["ticks"] % 3
        # Invalidate only the cards whose highlight actually changed (the
        # one gaining and the one losing focus) — repainting all three every
        # tick was the steady partial tax behind the ~108 ms partms spikes.
        # Compare against each card's own flag (ticks keeps advancing while
        # Media/detail skip rotation, so a cached prev index would go stale).
        for i in range(3):
            want = (i == active_idx)
            if metrics[i].active != want:
                metrics[i].active = want
                metrics[i].invalidate()
        primary.invalidate()
        secondary.invalidate()
        return True

    # 800 ms (was 400): halves the continuous animation partial load; the
    # rotation is decorative and stays clearly visible at this rate.
    app.add_timer(gui.Timer(800, pulse, repeat=True))
    app.add_shortcut(gui.KEY_Q, lambda _b=None: app.stop(), ctrl=True)

    if test_hook is not None:
        try:
            return test_hook(app, state, media_preview, on_section, sync_section)
        finally:
            media_preview.close()

    app.run()


def probe_demo_media_preview(timeout_ms=1800):
    def _run_probe(app, _state, media_preview, on_section, _sync_section):
        on_section("Media")
        return _probe_player_progress(app, media_preview, timeout_ms=timeout_ms)

    return run_demo(test_hook=_run_probe)


def probe_demo_media_preview_summary(timeout_ms=1800):
    return _format_probe_result("GUI_MEDIA", probe_demo_media_preview(timeout_ms=timeout_ms))


def pm():
    return probe_demo_media_preview_summary()


def _widget_probe_name(widget):
    parts = [str(type(widget))]
    for attr in ("title", "label", "name"):
        value = getattr(widget, attr, "")
        if value:
            parts.append(str(value))
            break
    return " ".join(parts)


def _widget_probe_draw(widget, path):
    try:
        widget.draw()
        return None
    except Exception as exc:
        children = getattr(widget, 'children', None)
        if children:
            idx = 0
            for child in children:
                inner = _widget_probe_draw(child, path + "/child[%d] %s" % (idx, _widget_probe_name(child)))
                if inner is not None:
                    return inner
                idx += 1
        return {
            "path": path,
            "error": str(exc),
        }


def _widget_probe_center(widget):
    return (
        widget.x + max(1, widget.w // 2),
        widget.y + max(1, widget.h // 2),
    )


def _widget_probe_click(app, widget, mx=None, my=None):
    if mx is None or my is None:
        mx, my = _widget_probe_center(widget)
    try:
        app._update_hover(mx, my, 0)
    except Exception:
        pass
    hit = app._hit_widget(mx, my)
    if hit is None:
        root_hits = []
        root_rects = []
        try:
            for root in app.widgets:
                if getattr(root, 'visible', False) and root.hit_test(mx, my):
                    root_hits.append(_widget_probe_name(root))
                root_rects.append((
                    _widget_probe_name(root),
                    getattr(root, 'x', 0),
                    getattr(root, 'y', 0),
                    getattr(root, 'w', 0),
                    getattr(root, 'h', 0),
                ))
        except Exception:
            pass
        raise RuntimeError(
            "probe click missed target @ (%d,%d) for %s rect=(%d,%d,%d,%d) roots=%s widgets=%s"
            % (mx, my, _widget_probe_name(widget), widget.x, widget.y, widget.w, widget.h, root_hits, root_rects)
        )
    if hit is not widget:
        try:
            expected = _widget_probe_name(widget)
            actual = _widget_probe_name(hit)
        except Exception:
            expected = "target"
            actual = "other"
        raise RuntimeError("probe click hit %s instead of %s" % (actual, expected))
    if hit.focusable:
        app.set_focus(hit)
    hit.on_press(mx, my)
    hit.on_click(mx, my)
    hit.on_release(mx, my)
    app.redraw(mx, my)
    return mx, my


def _widget_probe_activate_tab(app, state, tabs, tab_index):
    if tab_index < 0 or tab_index >= len(tabs._tabs):
        raise ValueError("invalid tab index")
    tx, ty, tw, th = tabs._tab_rect(tab_index)
    mx = tx + max(1, tw // 2)
    my = ty + max(1, th // 2)
    return _widget_probe_click(app, tabs, mx, my)


def _widget_probe_listbox_select(app, listbox, index):
    if index < 0 or index >= len(listbox.items):
        raise ValueError("invalid list index")
    if index < listbox.scroll:
        listbox.scroll = index
    elif index >= listbox.scroll + listbox._visible_rows():
        listbox.scroll = max(0, index - listbox._visible_rows() + 1)
    if listbox._scrollbar:
        listbox._scrollbar.pos = listbox.scroll
    mx = listbox.x + max(gui.sc(8), min(listbox.w - gui.sc(8), gui.sc(24)))
    my = listbox.y + (index - listbox.scroll) * listbox.ROW_H + listbox.ROW_H // 2
    return _widget_probe_click(app, listbox, mx, my)


def _widget_probe_dropdown_select(app, dropdown, index):
    if index < 0 or index >= len(dropdown.items):
        raise ValueError("invalid dropdown index")
    _widget_probe_click(app, dropdown)
    popup = dropdown._popup
    mx = popup.x + max(gui.sc(8), min(popup.w - gui.sc(8), gui.sc(24)))
    my = popup.y + index * popup.ROW_H + popup.ROW_H // 2
    return _widget_probe_click(app, popup, mx, my)


def _widget_probe_table_select(app, table, index):
    if index < 0 or index >= len(table.rows):
        raise ValueError("invalid table index")
    if index < table.scroll:
        table.scroll = index
    elif index >= table.scroll + table._visible_rows():
        table.scroll = max(0, index - table._visible_rows() + 1)
    if table._scrollbar:
        table._scrollbar.pos = table.scroll
    mx = table.x + max(gui.sc(10), min(table.w - gui.sc(10), gui.sc(28)))
    my = table.y + table.HEADER_H + (index - table.scroll) * table.ROW_H + table.ROW_H // 2
    return _widget_probe_click(app, table, mx, my)


def _probe_widget_tab_switch_in_app(app, state, tab_index, tab_names=None):
    if tab_names is None:
        tab_names = ["Controls", "Inputs", "Data", "Layout"]

    result = {
        "ok": False,
        "tab_index": tab_index,
        "target": "",
        "step": "init",
        "active_before": -1,
        "active_after": -1,
        "hover_tab": -1,
        "current_before": "",
        "current_after": "",
        "error": "",
    }

    if tab_index < 0 or tab_index >= len(tab_names):
        result["step"] = "validate"
        result["error"] = "invalid tab index"
        return result

    result["target"] = tab_names[tab_index]

    tabs = None
    probe = getattr(app, '_widget_demo_probe', None)
    if probe is not None:
        tabs = probe.get("tabs")
    if tabs is None:
        for widget in app.widgets:
            # _tabs is now a class default (None) on Widget, so hasattr is
            # always True — test for a real (non-None) tab list instead.
            if getattr(widget, '_tabs', None) is not None and hasattr(widget, '_tab_rect'):
                tabs = widget
                break

    if tabs is None:
        result["step"] = "lookup"
        result["error"] = "tab view not found"
        return result

    result["active_before"] = tabs.active
    result["current_before"] = str(state["current_tab"])

    tx, ty, tw, th = tabs._tab_rect(tab_index)
    mx = tx + max(1, tw // 2)
    my = ty + max(1, th // 2)

    try:
        result["step"] = "hover"
        app._update_hover(mx, my, 0)
        result["hover_tab"] = tabs.hover_tab
    except Exception as exc:
        try:
            import sys
            sys.print_exception(exc)
        except Exception:
            pass
        result["error"] = str(exc)
        result["active_after"] = tabs.active
        result["current_after"] = str(state["current_tab"])
        return result

    try:
        result["step"] = "hit"
        hit = app._hit_widget(mx, my)
        if hit is None:
            result["error"] = "no hit widget"
            result["active_after"] = tabs.active
            result["current_after"] = str(state["current_tab"])
            return result
    except Exception as exc:
        try:
            import sys
            sys.print_exception(exc)
        except Exception:
            pass
        result["error"] = str(exc)
        result["active_after"] = tabs.active
        result["current_after"] = str(state["current_tab"])
        return result

    try:
        result["step"] = "click"
        hit.on_press(mx, my)
        hit.on_click(mx, my)
    except Exception as exc:
        try:
            import sys
            sys.print_exception(exc)
        except Exception:
            pass
        result["error"] = str(exc)
        result["active_after"] = tabs.active
        result["current_after"] = str(state["current_tab"])
        return result

    try:
        result["step"] = "release"
        hit.on_release(mx, my)
        result["step"] = "redraw"
        app.redraw(mx, my)
    except Exception as exc:
        try:
            import sys
            sys.print_exception(exc)
        except Exception:
            pass
        detail = None
        tab_children = tabs._tabs[tab_index][1]
        idx = 0
        for child in tab_children:
            detail = _widget_probe_draw(child, "tab[%d] %s" % (idx, _widget_probe_name(child)))
            if detail is not None:
                break
            idx += 1
        result["error"] = str(exc)
        if detail is not None:
            result["error"] = result["error"] + " @ " + detail["path"] + " -> " + detail["error"]
        result["active_after"] = tabs.active
        result["current_after"] = str(state["current_tab"])
        return result

    result["active_after"] = tabs.active
    result["current_after"] = str(state["current_tab"])
    result["ok"] = tabs.active == tab_index and result["current_after"] == tab_names[tab_index]
    if not result["ok"]:
        result["error"] = "tab state did not update"
    return result


def probe_widget_tab_switch(tab_index=1):
    tab_names = ["Controls", "Inputs", "Data", "Layout"]

    def _run_probe(app, state, _relayout):
        return _probe_widget_tab_switch_in_app(app, state, tab_index, tab_names=tab_names)

    return run_widget_demo(test_hook=_run_probe)


def probe_widget_tab_switch_summary(tab_index=1):
    result = probe_widget_tab_switch(tab_index=tab_index)
    return (
        "GUI_WIDGET_TAB ok=%d target=%s step=%s before=%d after=%d hover=%d current_before=%s current_after=%s err=%s"
        % (
            1 if result["ok"] else 0,
            result["target"],
            result["step"],
            result["active_before"],
            result["active_after"],
            result["hover_tab"],
            result["current_before"],
            result["current_after"],
            result["error"],
        )
    )


def pwt(tab_index=1):
    return probe_widget_tab_switch_summary(tab_index=tab_index)


def probe_widget_all_tabs(tab_indices=None):
    if tab_indices is None:
        tab_indices = [1, 2, 3]

    def _run_probe(app, state, _relayout):
        results = []
        for tab_index in tab_indices:
            results.append(_probe_widget_tab_switch_in_app(app, state, tab_index))
        return results

    return run_widget_demo(test_hook=_run_probe)


def probe_widget_all_tabs_summary(tab_indices=None):
    results = probe_widget_all_tabs(tab_indices=tab_indices)

    def _compact(value):
        return str(value).replace(" ", "_")

    passed = 0
    details = []
    errors = []
    for result in results:
        if result["ok"]:
            passed += 1
        details.append(
            "%s:%d:%s" % (
                _compact(result["target"]),
                1 if result["ok"] else 0,
                _compact(result["step"]),
            )
        )
        if not result["ok"] and result["error"]:
            errors.append(
                "%s:%s:%s" % (
                    _compact(result["target"]),
                    _compact(result["step"]),
                    _compact(result["error"]),
                )
            )

    return (
        "GUI_WIDGET_TABS ok=%d passed=%d total=%d details=%s err=%s"
        % (
            1 if passed == len(results) else 0,
            passed,
            len(results),
            ",".join(details),
            ";".join(errors),
        )
    )


def pwa(tab_indices=None):
    return probe_widget_all_tabs_summary(tab_indices=tab_indices)


_WIDGET_INTERACTION_CASES = [
    "controls.actions",
    "controls.tuning",
    "controls.toggles",
    "inputs.form",
    "inputs.choices",
    "inputs.editor",
    "data.table",
    "data.activity",
    "data.detail",
    "layout.groups",
    "layout.canvas",
    "layout.overlay",
]


def probe_widget_interactions(case_ids=None):
    if case_ids is None:
        case_ids = list(_WIDGET_INTERACTION_CASES)

    def _run_probe(app, state, _relayout):
        probe = getattr(app, '_widget_demo_probe', None)
        if probe is None:
            return [{
                "case": "probe.handles",
                "ok": False,
                "step": "lookup",
                "error": "widget probe handles missing",
            }]

        tabs = probe["tabs"]
        widgets = probe["widgets"]
        actions = probe["actions"]

        def _compact_error(exc):
            detail = None
            if 0 <= tabs.active < len(tabs._tabs):
                idx = 0
                for child in tabs._tabs[tabs.active][1]:
                    detail = _widget_probe_draw(child, "tab[%d] %s" % (idx, _widget_probe_name(child)))
                    if detail is not None:
                        break
                    idx += 1
            error = str(exc)
            if detail is not None:
                error = error + " @ " + detail["path"] + " -> " + detail["error"]
            return error

        def _require(condition, message):
            if not condition:
                raise RuntimeError(message)

        def _clear_overlays():
            while app._overlays:
                overlay = app._overlays[-1]
                if hasattr(overlay, 'close'):
                    overlay.close()
                else:
                    app.pop_overlay(overlay)

        def _reset_case():
            _clear_overlays()
            actions["reset_demo"](False)
            widgets["cb_toasts"].checked = False
            widgets["cb_toasts"].invalidate()
            _widget_probe_activate_tab(app, state, tabs, 0)

        results = []
        for case_id in case_ids:
            step = "reset"
            try:
                _reset_case()
                if case_id == "controls.actions":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 0)
                    step = "click"
                    _widget_probe_click(app, widgets["btn_primary"])
                    step = "assert"
                    _require(state["activity"] and state["activity"][0] == "Deploy surface", "primary action did not update activity")
                elif case_id == "controls.tuning":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 0)
                    step = "select"
                    _widget_probe_dropdown_select(app, widgets["surface_dd"], 1)
                    step = "assert"
                    _require(widgets["surface_dd"].selected == 1, "surface dropdown did not change selection")
                    _require(str(widgets["surface_dd"].items[widgets["surface_dd"].selected]) == "Media wall", "surface dropdown selected unexpected value")
                elif case_id == "controls.toggles":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 0)
                    before = widgets["cb_autopulse"].checked
                    step = "toggle"
                    _widget_probe_click(app, widgets["cb_autopulse"])
                    step = "assert"
                    _require(widgets["cb_autopulse"].checked != before, "autopulse checkbox did not toggle")
                    _require(state["activity"] and state["activity"][0].startswith(widgets["cb_autopulse"].label), "checkbox toggle did not record activity")
                elif case_id == "inputs.form":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 1)
                    step = "select"
                    _widget_probe_dropdown_select(app, widgets["profile_dd"], 2)
                    step = "assert"
                    _require(widgets["profile_dd"].selected == 2, "profile dropdown did not change selection")
                    _require("Touch kiosk" in widgets["form_summary"].text, "form summary did not refresh")
                elif case_id == "inputs.choices":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 1)
                    step = "select"
                    _widget_probe_listbox_select(app, widgets["preset_list"], 4)
                    step = "apply"
                    _widget_probe_click(app, widgets["btn_apply_preset"])
                    step = "assert"
                    _require(widgets["input_name"].text == "Touch lab", "preset apply did not update surface name")
                    _require(widgets["notes_editor"].text.startswith("Preset: Touch lab"), "preset apply did not update notes")
                elif case_id == "inputs.editor":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 1)
                    step = "click"
                    _widget_probe_click(app, widgets["btn_stamp_notes"])
                    step = "assert"
                    _require("Stamp:" in widgets["notes_editor"].text, "notes stamp did not update editor text")
                    _require(state["activity"] and state["activity"][0] == "Notes stamped", "notes stamp did not update activity")
                elif case_id == "data.table":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 2)
                    step = "select"
                    _widget_probe_table_select(app, widgets["ops_table"], 4)
                    step = "assert"
                    _require(state["selected_name"] == "Mesh Watch", "table selection did not update selected row")
                    _require("Mesh Watch" in widgets["detail_box"].text, "detail panel did not refresh after table selection")
                elif case_id == "data.activity":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 2)
                    step = "select"
                    _widget_probe_listbox_select(app, widgets["activity_list"], 0)
                    step = "assert"
                    _require(widgets["detail_box"].text.startswith("Recent action\nSurface ready: operator deck"), "activity selection did not refresh detail panel")
                elif case_id == "data.detail":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 2)
                    step = "click"
                    _widget_probe_click(app, widgets["btn_advance_state"])
                    step = "assert"
                    _require(state["table_rows"][0]["state"] == "Active", "advance state did not update the selected row")
                    _require(state["activity"] and state["activity"][0].startswith("State advanced: Command Center -> Active"), "advance state did not record activity")
                elif case_id == "layout.groups":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 3)
                    step = "click"
                    _widget_probe_click(app, widgets["gp_a_btn_apply"])
                    step = "assert"
                    _require(state["activity"] and state["activity"][0] == "Grouped apply", "group action did not record activity")
                elif case_id == "layout.canvas":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 3)
                    before = state["chart_idx"]
                    step = "click"
                    _widget_probe_click(app, widgets["canvas_widget"])
                    step = "assert"
                    _require(state["chart_idx"] == (before + 1) % len(_WIDGET_CHARTS), "canvas click did not rotate the chart preset")
                elif case_id == "layout.overlay":
                    step = "activate"
                    _widget_probe_activate_tab(app, state, tabs, 3)
                    step = "open"
                    _widget_probe_click(app, widgets["btn_overlay_dialog"])
                    step = "assert-open"
                    _require(state["dialog"] is not None, "overlay dialog did not open")
                    dialog = state["dialog"]
                    _require(getattr(dialog, 'children', None) and len(dialog.children) >= 2, "overlay dialog controls missing")
                    step = "close"
                    _widget_probe_click(app, dialog.children[-1])
                    step = "assert-close"
                    _require(state["dialog"] is None, "overlay dialog did not close")
                else:
                    raise ValueError("unknown case: " + str(case_id))

                results.append({
                    "case": case_id,
                    "ok": True,
                    "step": step,
                    "error": "",
                })
            except Exception as exc:
                try:
                    import sys
                    sys.print_exception(exc)
                except Exception:
                    pass
                results.append({
                    "case": case_id,
                    "ok": False,
                    "step": step,
                    "error": _compact_error(exc),
                })
        _clear_overlays()
        return results

    return run_widget_demo(test_hook=_run_probe)


def probe_widget_interactions_summary(case_ids=None):
    results = probe_widget_interactions(case_ids=case_ids)

    def _compact(value):
        return str(value).replace(" ", "_")

    passed = 0
    details = []
    errors = []
    for result in results:
        if result["ok"]:
            passed += 1
        details.append(
            "%s:%d:%s" % (
                _compact(result["case"]),
                1 if result["ok"] else 0,
                _compact(result["step"]),
            )
        )
        if not result["ok"] and result["error"]:
            errors.append(
                "%s:%s:%s" % (
                    _compact(result["case"]),
                    _compact(result["step"]),
                    _compact(result["error"]),
                )
            )

    return (
        "GUI_WIDGET_INTERACTIONS ok=%d passed=%d total=%d details=%s err=%s"
        % (
            1 if passed == len(results) else 0,
            passed,
            len(results),
            ",".join(details),
            ";".join(errors),
        )
    )


def pwi(case_ids=None):
    return probe_widget_interactions_summary(case_ids=case_ids)


def probe_widget_runtime(runtime_ms=480):
    def _run_probe(app, state, _relayout):
        result = {
            "ok": False,
            "step": "setup",
            "error": "",
            "activity_head": "",
            "tab": str(state["current_tab"]),
        }

        def _stop_runtime(_timer):
            app.stop()
            return False

        try:
            app.add_timer(gui.Timer(runtime_ms, _stop_runtime, repeat=False))
            result["step"] = "run"
            app.run()
            result["step"] = "stopped"
            result["ok"] = True
            if state["activity"]:
                result["activity_head"] = str(state["activity"][0])
            result["tab"] = str(state["current_tab"])
            return result
        except Exception as exc:
            try:
                import sys
                sys.print_exception(exc)
            except Exception:
                pass
            result["error"] = str(exc)
            if state["activity"]:
                result["activity_head"] = str(state["activity"][0])
            result["tab"] = str(state["current_tab"])
            return result

    return run_widget_demo(test_hook=_run_probe)


def probe_widget_runtime_summary(runtime_ms=480):
    result = probe_widget_runtime(runtime_ms=runtime_ms)
    return (
        "GUI_WIDGET_RUNTIME ok=%d step=%s tab=%s activity=%s err=%s"
        % (
            1 if result["ok"] else 0,
            result["step"],
            str(result["tab"]).replace(" ", "_"),
            str(result["activity_head"]).replace(" ", "_"),
            str(result["error"]).replace(" ", "_"),
        )
    )


def pwr(runtime_ms=480):
    return probe_widget_runtime_summary(runtime_ms=runtime_ms)


def probe_widget_dialog_frame():
    def _run_probe(app, state, _relayout):
        probe = getattr(app, '_widget_demo_probe', None)
        if probe is None:
            return {
                "ok": False,
                "step": "lookup",
                "tab": "Layout",
                "title": "",
                "size": "0x0",
                "error": "widget probe handles missing",
            }

        tabs = probe["tabs"]
        widgets = probe["widgets"]

        try:
            _widget_probe_activate_tab(app, state, tabs, 3)
            _widget_probe_click(app, widgets["btn_overlay_dialog"])
            dialog = state["dialog"]
            if dialog is None:
                raise RuntimeError("overlay dialog did not open")
            app.redraw()
            return {
                "ok": True,
                "step": "open",
                "tab": "Layout",
                "title": getattr(dialog, 'title', ''),
                "size": "%dx%d" % (dialog.w, dialog.h),
                "error": "",
            }
        except Exception as exc:
            try:
                import sys
                sys.print_exception(exc)
            except Exception:
                pass
            return {
                "ok": False,
                "step": "open",
                "tab": "Layout",
                "title": "",
                "size": "0x0",
                "error": str(exc),
            }

    return run_widget_demo(test_hook=_run_probe)


def probe_widget_dialog_frame_summary():
    result = probe_widget_dialog_frame()

    def _compact(value):
        return str(value).replace(" ", "_")

    return (
        "GUI_WIDGET_DIALOG ok=%d step=%s tab=%s title=%s size=%s err=%s"
        % (
            1 if result["ok"] else 0,
            _compact(result["step"]),
            _compact(result["tab"]),
            _compact(result["title"]),
            _compact(result["size"]),
            _compact(result["error"]),
        )
    )


def pwd():
    return probe_widget_dialog_frame_summary()


WIDGET_RUNTIME_AUTOSTOP_MS = None


_WIDGET_ROW_STATES = ["Ready", "Active", "Queued", "Warning", "Idle"]

_WIDGET_TABLE_ROWS = [
    {"name": "Command Center", "state": "Ready", "owner": "Shell", "budget": "12 ms", "detail": "Pinned shell, logs, and command focus are within budget."},
    {"name": "Capture Pipeline", "state": "Active", "owner": "Media", "budget": "18 ms", "detail": "Live ingest path is decoding and feeding the preview lane."},
    {"name": "Preview Wall", "state": "Ready", "owner": "Display", "budget": "14 ms", "detail": "Wall output is synchronized and ready for operator review."},
    {"name": "Archive Sync", "state": "Queued", "owner": "Storage", "budget": "42 ms", "detail": "Buffered writes are scheduled behind active foreground work."},
    {"name": "Mesh Watch", "state": "Warning", "owner": "Network", "budget": "31 ms", "detail": "One route is degraded and currently on a rerouted path."},
    {"name": "Widget Smoke", "state": "Ready", "owner": "QA", "budget": "11 ms", "detail": "Interactive surface checks passed on the current geometry profile."},
    {"name": "Touch Calibration", "state": "Idle", "owner": "Input", "budget": "27 ms", "detail": "Touch metrics are cached and waiting for the next validation pass."},
    {"name": "Dialog Surface", "state": "Active", "owner": "UX", "budget": "16 ms", "detail": "Modal overlays are available and can be exercised from the layout tab."},
]

_WIDGET_PRESETS = {
    "Warm start": "Restores the last active surface and keeps recent actions visible.",
    "Cold boot": "Starts from a neutral shell with diagnostics and actions reset.",
    "Offline capture": "Prioritizes ingest and archive controls over network surfaces.",
    "High fidelity preview": "Favors preview smoothness, larger controls, and fewer dense groups.",
    "Touch lab": "Expands target sizes and keeps layout spacing generous for touch testing.",
}

_WIDGET_CHARTS = [
    ("Balanced", [22, 30, 26, 34, 28, 24]),
    ("Burst", [34, 20, 42, 18, 36, 28]),
    ("Archive", [18, 22, 24, 38, 40, 44]),
]

_SURFACE_ACCENTS = {
    "Console shell": T["accent"],
    "Media wall": gui.color_blend(T["accent"], T["success"], 188),
    "Network fabric": gui.color_blend(T["accent"], T["text_secondary"], 184),
    "Settings deck": gui.color_blend(T["accent"], T["title_text_active"], 164),
}

_DESKTOP_SURFACE_ACCENTS = {
    "Console shell": 0xFF5E7AF7,
    "Media wall": 0xFF6488F0,
    "Network fabric": 0xFF6B84CC,
    "Settings deck": 0xFF7A89DA,
}

_PROFILE_ACCENTS = {
    "Operator deck": T["accent"],
    "Diagnostics board": gui.color_blend(T["accent"], T["text_secondary"], 172),
    "Touch kiosk": gui.color_blend(T["accent"], T["title_text_active"], 148),
}

_DESKTOP_PROFILE_ACCENTS = {
    "Operator deck": _DESKTOP_SURFACE_ACCENTS["Console shell"],
    "Diagnostics board": _DESKTOP_SURFACE_ACCENTS["Network fabric"],
    "Touch kiosk": _DESKTOP_SURFACE_ACCENTS["Settings deck"],
}


def _surface_accent(surface, desktop_mode=False):
    if desktop_mode:
        return _DESKTOP_SURFACE_ACCENTS.get(surface, _DESKTOP_SURFACE_ACCENTS["Console shell"])
    return _SURFACE_ACCENTS.get(surface, T["accent"])


def _profile_accent(profile, desktop_mode=False):
    if desktop_mode:
        return _DESKTOP_PROFILE_ACCENTS.get(profile, _DESKTOP_SURFACE_ACCENTS["Media wall"])
    return _PROFILE_ACCENTS.get(profile, T["success"])

_TAB_SUBTITLE = {
    "Controls": "Buttons, ranges, toggles, and quick actions.",
    "Inputs": "Text fields, lists, combos, and editor states.",
    "Data": "Tables, filters, recent actions, and detail views.",
    "Layout": "Groups, canvases, dialogs, and feedback.",
}

_WIDGET_SHELL_TITLE = "Operations Hub Widgets"

_WIDGET_SHELL_ICONS = [
    ("Controls", gui.ICON_COMPUTER),
    ("Inputs", gui.ICON_FOLDER),
    ("Data", gui.ICON_DOCUMENT),
    ("Layout", gui.ICON_RECYCLE),
]


def _draw_showcase_badge(x, y, text, accent, fg=None, subtle=False):
    label = str(text)
    badge_h = _ui_px(18 if subtle else 22, 12 if subtle else 14)
    badge_w = _text_w(label) + _ui_px(16 if subtle else 22, 10 if subtle else 12)
    border = gui.color_blend(T["border"], accent, 40 if subtle else 56)
    badge_base = gui.color_blend(T["client_bg"], T["window_bg"], 176 if subtle else 188)
    bg = gui.color_blend(badge_base, accent, 14 if subtle else 24)
    gui.fill_rounded_rect(x, y, badge_w, badge_h, badge_h // 2, border)
    if badge_w > 2 and badge_h > 2:
        gui.fill_rounded_rect(x + 1, y + 1, badge_w - 2, badge_h - 2, max(1, badge_h // 2 - 1), bg)
    gui.draw_text(x + _ui_px(9, 5), y + (badge_h - gui.sc(16)) // 2, label, fg if fg is not None else gui.color_blend(T["text_secondary"], T["text"], 132), 0, gui.ui_scale())
    return badge_w, badge_h


def _draw_showcase_grid(x, y, w, h, accent):
    left = x + _ui_px(16, 10)
    top = y + _ui_px(14, 8)
    right = x + w - _ui_px(16, 10)
    bottom = y + h - _ui_px(14, 8)
    desktop_mode = _showcase_desktop_mode()
    step = max(_ui_px(26 if desktop_mode else 22, 16 if desktop_mode else 12), 12)
    grid = gui.color_blend(T["separator"], accent, 10 if desktop_mode else 16)
    gx = left + step
    while gx < right:
        gui.draw_vline(gx, top, max(1, bottom - top), grid)
        gx += step
    gy = top + step
    while gy < bottom:
        gui.draw_hline(left, gy, max(1, right - left), grid)
        gy += step


def _fill_soft_round_panel(x, y, w, h, radius, border, edge, top, bot):
    if w <= 0 or h <= 0:
        return
    gui.fill_rounded_rect(x, y, w, h, radius, border)
    if w > 2 and h > 2:
        gui.fill_rounded_rect(x + 1, y + 1, w - 2, h - 2, max(1, radius - 1), edge)
    if w > 4 and h > 4:
        if _showcase_desktop_mode():
            gui.fill_rounded_rect(x + 2, y + 2, w - 4, h - 4, max(1, radius - 2), gui.color_blend(top, bot, 128))
        else:
            gui.fill_gradient_v(x + 2, y + 2, w - 4, h - 4, top, bot)


def _button_grid_metrics(count, available_w, gap, min_w, max_cols, control_h):
    cols = max(1, min(max_cols, count))
    row_gap = max(_ui_px(8, 4), gap // 2)
    usable_w = max(1, available_w)
    while cols > 1:
        cell_w = (usable_w - gap * (cols - 1)) // cols
        if cell_w >= min_w:
            break
        cols -= 1
    cell_w = max(1, (usable_w - gap * (cols - 1)) // cols)
    rows = (count + cols - 1) // cols if count > 0 else 0
    block_h = rows * control_h + max(0, rows - 1) * row_gap
    return cols, cell_w, row_gap, block_h


def _split_columns(total_w, gap, left_target_w, left_min_w, right_min_w):
    total_w = max(1, int(total_w))
    gap = max(0, int(gap))
    max_left_w = max(1, total_w - gap - max(1, int(right_min_w)))
    left_w = min(max_left_w, max(int(left_min_w), int(left_target_w)))
    right_w = max(1, total_w - gap - left_w)
    return left_w, right_w


def _place_button_grid(buttons, x, y, cell_w, cols, gap, row_gap, control_h):
    for idx, button in enumerate(buttons):
        row = idx // cols
        col = idx % cols
        button.move(x + col * (cell_w + gap), y + row * (control_h + row_gap))
        button.resize(cell_w, control_h)


def _place_centered_widget_row(widgets, x, y, available_w, gap):
    count = len(widgets)
    if count <= 0:
        return 0
    usable_w = max(1, available_w)
    cell_w = max(1, (usable_w - gap * (count - 1)) // count)
    row_h = 0
    for idx, widget in enumerate(widgets):
        cell_x = x + idx * (cell_w + gap)
        widget.move(cell_x + max(0, (cell_w - widget.w) // 2), y)
        row_h = max(row_h, widget.h)
    return row_h


def _place_wrapped_widget_rows(widgets, x, y, available_w, gap, row_gap):
    if not widgets:
        return 0
    usable_w = max(1, available_w)
    rows = []
    current = []
    current_w = 0
    for widget in widgets:
        widget_w = max(1, widget.w)
        needed_w = widget_w if not current else widget_w + gap
        if current and current_w + needed_w > usable_w:
            rows.append(current)
            current = [widget]
            current_w = widget_w
        else:
            current.append(widget)
            current_w = widget_w if len(current) == 1 else current_w + gap + widget_w
    if current:
        rows.append(current)

    offset_y = y
    total_h = 0
    for row_index, row in enumerate(rows):
        row_w = 0
        row_h = 0
        for widget in row:
            row_w += max(1, widget.w)
            if widget.h > row_h:
                row_h = widget.h
        row_w += gap * max(0, len(row) - 1)
        row_x = x + max(0, (usable_w - row_w) // 2)
        cursor_x = row_x
        for widget in row:
            widget.move(cursor_x, offset_y + max(0, (row_h - widget.h) // 2))
            cursor_x += widget.w + gap
        offset_y += row_h
        total_h += row_h
        if row_index < len(rows) - 1:
            offset_y += row_gap
            total_h += row_gap
    return total_h


def _refresh_labeled_option_size(widget, marker_size, min_h):
    char_w = gui._char_w() if hasattr(gui, "_char_w") else gui.sc(8)
    char_h = gui._char_h() if hasattr(gui, "_char_h") else gui.sc(16)
    label = str(getattr(widget, "label", ""))
    widget.resize(len(label) * char_w + marker_size + gui.sc(12), max(min_h, marker_size, char_h))


class ShowcaseBackdrop(gui.Widget):
    def __init__(self, x, y, w, h, accent=None):
        super().__init__(x, y, w, h)
        self.accent = accent if accent is not None else T["accent"]
        self.enabled = False
        self.shell_title = "Operations Hub"
        self.launcher_items = []
        self.launcher_active = ""
        self.launcher_y = 0
        self.launcher_h = 0
        self.stage_rect = (0, 0, 0, 0)

    def set_accent(self, accent):
        if accent != self.accent:
            self.accent = accent
            self.invalidate()

    def set_shell(self, title, items, active, launcher_y, launcher_h):
        # Diff like set_accent/set_stage: this is called from refresh_header
        # on EVERY interaction with identical args, and an unconditional
        # invalidate queued a FULL-SCREEN backdrop repaint per click (~4
        # screen-sized copies + a draw that erases menu/tab-strip chrome
        # from the snapshot). Skip when nothing changed.
        title = str(title)
        items = list(items)
        active = str(active)
        launcher_y = int(launcher_y)
        launcher_h = int(launcher_h)
        if (title == self.shell_title and items == self.launcher_items
                and active == self.launcher_active
                and launcher_y == self.launcher_y
                and launcher_h == self.launcher_h):
            return
        self.shell_title = title
        self.launcher_items = items
        self.launcher_active = active
        self.launcher_y = launcher_y
        self.launcher_h = launcher_h
        self.invalidate()

    def set_stage(self, x, y, w, h):
        rect = (int(x), int(y), int(w), int(h))
        if rect != self.stage_rect:
            self.stage_rect = rect
            self.invalidate()

    def draw(self):
        if not self.visible:
            return
        desktop_mode = _showcase_desktop_mode(self.w, self.h)
        palette = _SHOWCASE_PREVIEW
        # The fullscreen gradient never changes for a given geometry/palette:
        # blit it from the native cache instead of regenerating (the gradient
        # + chip loop measured ~137 ms per backdrop re-render).
        gui._draw_cached_region(
            self, '_grad_cache',
            (self.x, self.y, self.w, self.h, palette["page_top"], palette["page_bot"]),
            self.x, self.y, self.w, self.h,
            lambda: gui.fill_gradient_v(self.x, self.y, self.w, self.h,
                                        palette["page_top"], palette["page_bot"]))

        if self.launcher_items and self.launcher_h > 0:
            chip_gap = _ui_px(10, 6)
            chip_count = len(self.launcher_items)
            chip_w = _ui_px(108, 72)
            strip_w = chip_count * chip_w + max(0, chip_count - 1) * chip_gap + _ui_px(28, 18)
            max_strip = max(_ui_px(280, 190), self.w - _ui_px(48, 28))
            strip_w = min(strip_w, max_strip)
            strip_x = self.x + max(_ui_px(18, 10), (self.w - strip_w) // 2)
            strip_y = self.launcher_y
            strip_h = self.launcher_h
            gui.fill_rounded_rect(strip_x, strip_y, strip_w, strip_h, strip_h // 2, palette["sheet_border"])
            if strip_w > 2 and strip_h > 2:
                gui.fill_rounded_rect(strip_x + 1, strip_y + 1, strip_w - 2, strip_h - 2, max(1, strip_h // 2 - 1), palette["accent_soft"])
            inner_x = strip_x + _ui_px(14, 9)
            available_w = strip_w - _ui_px(28, 18)
            chip_w = max(_ui_px(84, 56), (available_w - chip_gap * (chip_count - 1)) // chip_count)
            chip_h = strip_h - _ui_px(12, 8)
            chip_y = strip_y + (strip_h - chip_h) // 2
            for idx in range(chip_count):
                label = str(self.launcher_items[idx])
                active = (label == self.launcher_active)
                cx = inner_x + idx * (chip_w + chip_gap)
                bg = palette["sheet_top"] if active else palette["button"]
                fg = palette["text"] if active else palette["text_secondary"]
                gui.fill_rounded_rect(cx, chip_y, chip_w, chip_h, chip_h // 2, bg)
                gui.draw_text(cx + max(0, (chip_w - _text_w(label)) // 2), chip_y + (chip_h - gui.sc(16)) // 2, label, fg, 0, gui.ui_scale())

        stage_x, stage_y, stage_w, stage_h = self.stage_rect
        if stage_w > 0 and stage_h > 0:
            stage_r = gui.sc(18 if desktop_mode else 14)
            # The stage covers most of the screen; a multi-layer drop shadow
            # over that area alpha-blends millions of pixels per layer (~hundreds
            # of ms — measured as the dominant full-redraw cost) for a shadow
            # that's barely visible at that size. One thin layer suffices.
            gui.draw_shadow(stage_x, stage_y, stage_w, stage_h, gui.sc(2), 1)
            _fill_soft_round_panel(
                stage_x,
                stage_y,
                stage_w,
                stage_h,
                stage_r,
                palette["sheet_border"],
                palette["sheet_edge"],
                palette["sheet_top"],
                palette["sheet_bot"],
            )


class ShowcaseHeader(gui.Widget):
    def __init__(self, x, y, w, h, title='', subtitle=''):
        super().__init__(x, y, w, h)
        self.title = title
        self.subtitle = subtitle
        self.accent = T["accent"]
        self.metrics = []

    def set_content(self, title, subtitle, metrics, accent=None):
        self.title = str(title)
        self.subtitle = str(subtitle)
        self.metrics = list(metrics)
        if accent is not None:
            self.accent = accent
        self.invalidate()

    def preferred_height(self):
        desktop_mode = _showcase_desktop_mode()
        return _showcase_header_metrics(desktop_mode, subtitle=bool(self.subtitle))[5]

    def draw(self):
        if not self.visible:
            return
        desktop_mode = _showcase_desktop_mode()
        palette = _SHOWCASE_PREVIEW
        pad = _ui_px(28 if desktop_mode else 14, 16 if desktop_mode else 10)
        title_fg = palette["text"]
        subtitle_fg = palette["text_secondary"]

        top_pad, text_h, subtitle_gap, _rule_gap, bottom_pad, _total_h = _showcase_header_metrics(desktop_mode, subtitle=bool(self.subtitle))
        title_x = self.x + pad
        title_y = self.y + top_pad

        meta_parts = []
        for label, value in self.metrics[:3]:
            meta_parts.append(str(label).lower() + "=" + str(value))
        if meta_parts:
            meta_text = "   ".join(meta_parts)
            meta_w = _text_w(meta_text)
            meta_x = max(title_x + gui.sc(120), self.x + self.w - pad - meta_w)
            title_max_w = max(gui.sc(120), meta_x - title_x - _ui_px(14, 8))
            gui.draw_text(title_x, title_y, _fit_text(self.title, title_max_w), title_fg, 0, gui.ui_scale())
            gui.draw_text(meta_x, title_y, meta_text, palette["text_soft"], 0, gui.ui_scale())
        else:
            gui.draw_text(title_x, title_y, self.title, title_fg, 0, gui.ui_scale())

        if self.subtitle:
            subtitle_y = title_y + text_h + subtitle_gap
            subtitle_w = max(gui.sc(120), self.w - pad * 2)
            gui.draw_text(title_x, subtitle_y, _fit_text(self.subtitle, subtitle_w), subtitle_fg, 0, gui.ui_scale())

        rule_y = self.y + self.h - bottom_pad - 1
        gui.fill_rect(title_x, rule_y, max(gui.sc(60), self.w - pad * 2), max(1, gui.sc(1)), palette["line"])


class ShowcaseCard(gui.Widget):
    hover_visual = False  # no hover visual — don't repaint on mouse-over
    def __init__(self, x, y, w, h, title='', subtitle='', accent=None, badge=''):
        super().__init__(x, y, w, h)
        self.title = title
        self.subtitle = subtitle
        self.accent = accent if accent is not None else T["accent"]
        self.badge = badge
        # draw() fills the whole card rect opaquely (_fill_soft_round_panel),
        # so bg-less children (CheckBox/RadioButton/Label) escalate here for a
        # ~card-sized partial instead of a full-scene redraw.
        self.bg = T["window_bg"]
        self.children = []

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

    def header_height(self):
        desktop_mode = _showcase_desktop_mode()
        return _showcase_card_header_metrics(desktop_mode, subtitle=bool(self.subtitle))[5]

    def content_rect(self):
        desktop_mode = _showcase_desktop_mode()
        pad = _ui_px(22 if desktop_mode else 12, 14 if desktop_mode else 8)
        top = self.header_height() + _ui_px(20 if desktop_mode else 12, 12 if desktop_mode else 8)
        return (self.x + pad, self.y + top, self.w - pad * 2, max(1, self.h - top - pad))

    def _draw_chrome(self):
        desktop_mode = _showcase_desktop_mode()
        palette = _SHOWCASE_PREVIEW
        card_r = gui.sc(12 if desktop_mode else 10)
        _fill_soft_round_panel(self.x, self.y, self.w, self.h, card_r, palette["card_border"], palette["card_edge"], palette["card_top"], palette["card_bot"])
        header_h = self.header_height()
        left_pad = _ui_px(14 if desktop_mode else 10, 10 if desktop_mode else 8)
        right_pad = _ui_px(18 if desktop_mode else 14, 12 if desktop_mode else 10)
        top_pad, text_h, subtitle_gap, _rule_gap, bottom_pad, _total_h = _showcase_card_header_metrics(desktop_mode, subtitle=bool(self.subtitle))
        title_x = self.x + left_pad
        title_y = self.y + top_pad
        badge_gap = _ui_px(12 if desktop_mode else 10, 8)
        badge_reserve = 0
        if self.badge:
            badge_w = _text_w(self.badge)
            badge_x = self.x + self.w - badge_w - right_pad
            gui.draw_text(badge_x, title_y, self.badge, palette["text_secondary"], 0, gui.ui_scale())
            badge_reserve = badge_w + badge_gap
        title_text = _fit_text(self.title, max(1, self.w - left_pad - right_pad - badge_reserve))
        gui.draw_text(title_x, title_y, title_text, palette["text"], 0, gui.ui_scale())
        if self.subtitle:
            subtitle_y = title_y + text_h + subtitle_gap
            subtitle_w = max(1, self.w - left_pad - right_pad)
            gui.draw_text(title_x, subtitle_y, _fit_text(self.subtitle, subtitle_w), palette["text_secondary"], 0, gui.ui_scale())
        rule_y = self.y + header_h - bottom_pad - 1
        gui.fill_rect(title_x, rule_y, max(gui.sc(48), self.w - left_pad - right_pad), max(1, gui.sc(1)), palette["line"])

    def draw(self):
        if not self.visible:
            return
        desktop_mode = _showcase_desktop_mode()
        palette = _SHOWCASE_PREVIEW
        # Shadow blends over neighbors outside the rect: skip during partial
        # passes (geometry unchanged) or hover partials accumulate darkening.
        if not gui.in_partial_redraw():
            gui.draw_shadow(self.x, self.y, self.w, self.h, _ui_px(5 if desktop_mode else 4, 3), _ui_px(3 if desktop_mode else 2, 1))
        # Card chrome (gradient panel + header text) blits from cache when
        # nothing it depends on changed — a dirty card (an animated grandchild
        # changed) previously re-ran the interpreted gradient fill every redraw
        # (board: ~50-100 ms/card even shadow-free). The key captures every
        # input to the chrome; the content area under it is repainted by the
        # children below, so a stale-content capture is harmless.
        _ck = (self.x, self.y, self.w, self.h, gui.ui_scale(), desktop_mode,
               self.title, self.subtitle, self.badge,
               palette["card_top"], palette["card_bot"], palette["card_border"],
               palette["card_edge"], palette["text"], palette["text_secondary"],
               palette["line"])
        gui._draw_cached_region(self, '_chrome_cache', _ck,
                                self.x, self.y, self.w, self.h,
                                lambda: self._draw_chrome())
        # Route children through the recursive bitmap cache: unchanged children
        # blit natively instead of re-running their Python draw().
        for child in self.children:
            gui._draw_child(child)

    def on_click(self, mx, my):
        gui._dispatch_child_pointer_event(self.children, mx, my, 'on_click', 'click', reverse=True)

    def on_right_click(self, mx, my):
        gui._dispatch_child_pointer_event(self.children, mx, my, 'on_right_click', 'right click', reverse=True)


class ShowcaseSummary(gui.Widget):
    def __init__(self, x, y, w, h, text='', accent=None, fg=None, bg=None):
        super().__init__(x, y, w, h)
        self.text = str(text)
        self.accent = accent if accent is not None else T["accent"]
        self.fg = fg if fg is not None else _SHOWCASE_PREVIEW["text"]
        self.bg = bg if bg is not None else _SHOWCASE_PREVIEW["field_bg"]

    def set_text(self, value):
        v = str(value)
        # No-op guard: refresh_action_summary/refresh_tuning_summary rebuild
        # and re-set this multi-line text on every interaction. Its draw() is
        # the dominant per-click cost (~73 ms partial). Skip when the text is
        # unchanged so a click only pays for summaries that actually changed.
        if v == self.text:
            return
        self.text = v
        self.invalidate()

    def preferred_height(self):
        desktop_mode = _showcase_desktop_mode()
        pad = _ui_px(14 if desktop_mode else 10, 10 if desktop_mode else 8)
        lines = self.text.split('\n') if self.text else []
        line_step = _ui_px(18 if desktop_mode else 16, 12 if desktop_mode else 10)
        body_y = pad + _showcase_summary_header_metrics(desktop_mode)[6]
        idx = 1
        while idx < len(lines):
            line = str(lines[idx])
            if not line:
                body_y += max(gui.sc(6), line_step // 2)
            else:
                body_y += line_step
            idx += 1
        base_h = _ui_px(84 if desktop_mode else 64, 60 if desktop_mode else 44)
        return max(base_h, body_y + pad)

    def draw(self):
        if not self.visible:
            return
        desktop_mode = _showcase_desktop_mode()
        palette = _SHOWCASE_PREVIEW
        radius = gui.sc(8)
        border = palette["card_border"]
        edge = palette["card_edge"]
        top = self.bg
        bot = gui.color_blend(self.bg, palette["card_bot"], 168 if desktop_mode else 152)
        _fill_soft_round_panel(self.x, self.y, self.w, self.h, radius, border, edge, top, bot)
        pad = _ui_px(14 if desktop_mode else 10, 10 if desktop_mode else 8)

        lines = self.text.split('\n') if self.text else []
        if not lines:
            return
        text_x = self.x + pad
        text_w = max(gui.sc(48), self.w - pad * 2)
        title_y = self.y + pad
        title_w = max(gui.sc(32), text_w - gui.sc(12))
        title_h, marker_gap, marker_h, divider_gap, divider_h, body_gap, _header_h = _showcase_summary_header_metrics(desktop_mode)
        title_text = _fit_text(lines[0], title_w)
        gui.draw_text(text_x, title_y, title_text, palette["text"], 0, gui.ui_scale())
        marker_w = min(max(gui.sc(36), text_w // 4), gui.sc(56))
        marker_y = title_y + title_h + marker_gap
        gui.fill_rect(text_x, marker_y, marker_w, marker_h, palette["accent"])
        divider_y = marker_y + marker_h + divider_gap
        gui.fill_rect(text_x, divider_y, max(gui.sc(24), text_w), divider_h, palette["line"])

        value_fg = self.fg
        label_fg = palette["text_secondary"]
        section_fg = palette["text_soft"]
        body_fg = palette["text_secondary"]
        marker_col = self.accent if self.accent is not None else palette["accent"]
        line_step = _ui_px(18 if desktop_mode else 16, 12 if desktop_mode else 10)
        body_y = divider_y + divider_h + body_gap
        body_bottom = self.y + self.h - pad
        idx = 1
        while idx < len(lines) and body_y + gui.sc(16) <= body_bottom:
            line = str(lines[idx])
            if not line:
                body_y += max(gui.sc(6), line_step // 2)
                idx += 1
                continue
            if line.startswith("- "):
                bullet = gui.sc(4)
                gui.fill_rounded_rect(text_x, body_y + gui.sc(5), bullet, bullet, max(1, bullet // 2), marker_col)
                gui.draw_text(text_x + bullet + gui.sc(6), body_y, _fit_text(line[2:], max(gui.sc(24), text_w - bullet - gui.sc(6))), body_fg, 0, gui.ui_scale())
                body_y += line_step
                idx += 1
                continue
            if ": " in line:
                label, value = line.split(": ", 1)
                label_text = label + ":"
                label_w = _text_w(label_text)
                gui.draw_text(text_x, body_y, label_text, label_fg, 0, gui.ui_scale())
                gui.draw_text(text_x + label_w + gui.sc(4), body_y, _fit_text(value, max(gui.sc(24), text_w - label_w - gui.sc(4))), value_fg, 0, gui.ui_scale())
                body_y += line_step
                idx += 1
                continue
            gui.draw_text(text_x, body_y, _fit_text(line, text_w), section_fg, 0, gui.ui_scale())
            body_y += line_step
            idx += 1


def _summary_target_height(summary, available_h, min_h):
    if available_h <= 0:
        return 0
    return min(available_h, max(min_h, summary.preferred_height()))


def _content_driven_card_height(card, extra_bottom, min_h=0):
    content_bottom = card.y + card.header_height()
    for child in (getattr(card, 'children', None) or []):
        if not getattr(child, 'visible', True):
            continue
        child_w = getattr(child, 'w', 0)
        child_h = getattr(child, 'h', 0)
        if child_w <= 0 or child_h <= 0:
            continue
        content_bottom = max(content_bottom, child.y + child_h)
    return max(int(min_h), content_bottom - card.y + int(extra_bottom))


def _refresh_showcase_scale(app, sw, sh):
    try:
        _set_crisp_ui_scale(sh)
    except Exception:
        pass
    try:
        gui.set_touch_profile(sw, sh)
    except Exception:
        pass
    if hasattr(gui, '_apply_touch_metrics'):
        try:
            gui._apply_touch_metrics()
        except Exception:
            pass
    try:
        app._screen_w = sw
        app._screen_h = sh
    except Exception:
        pass


def run_widget_demo(test_hook=None):
    global WIDGET_RUNTIME_AUTOSTOP_MS
    print("WD: phase 1 - init")
    ctl = gui.DesktopController()
    _sync_live_theme()
    _apply_shell_theme(ctl)

    print("WD: phase 2 - App")
    app = gui.App(_WIDGET_SHELL_TITLE, bg=T["client_bg"])

    print("WD: phase 3 - widgets")
    backdrop = ShowcaseBackdrop(0, 0, 10, 10, accent=T["accent"])
    backdrop.visible = True

    menu = gui.MenuBar(0, 0, 10)
    menu.bg = gui.color_blend(T["taskbar_bg"], T["window_bg"], 68)
    menu.fg = gui.color_blend(T["text_secondary"], T["text"], 48)
    header = ShowcaseHeader(0, 0, 10, 10, _WIDGET_SHELL_TITLE, _TAB_SUBTITLE["Controls"])
    tabs = gui.TabView(0, 0, 10, 10, content_bg=gui.color_blend(T["client_bg"], T["desktop_bot"], 14))
    default_density = "Touch" if getattr(gui, "TOUCH_MODE", False) and app._screen_h >= 900 else "Balanced"
    status = gui.StatusBar(0, 0, 10, bg=gui.color_blend(T["taskbar_bg"], T["window_bg"], 68), fg=T["text_secondary"])
    status.add_pane("Tab: Controls", gui.sc(180))
    status.add_pane("Selection: none", gui.sc(320))
    status.add_pane("Density: " + default_density, gui.sc(170))
    status.add_pane("Filter: All", gui.sc(130))

    app.add(backdrop)
    app.add(menu)
    app.add(header)
    app.add(tabs)
    app.add(status)

    tab_controls = tabs.add_tab("Controls")
    tab_inputs = tabs.add_tab("Inputs")
    tab_data = tabs.add_tab("Data")
    tab_layout = tabs.add_tab("Layout")

    actions_card = ShowcaseCard(0, 0, 10, 10, "Buttons", "Action set.", accent=T["accent"], badge="Interactive")
    tuning_card = ShowcaseCard(0, 0, 10, 10, "Ranges & options", "Density, toggles, and progress.", accent=T["accent"], badge="Live")
    form_card = ShowcaseCard(0, 0, 10, 10, "Form fields", "Inputs, password, and profile pickers.", accent=T["accent"], badge="Editable")
    choices_card = ShowcaseCard(0, 0, 10, 10, "Selections", "Preset list with summary feedback.", accent=T["accent"], badge="List")
    editor_card = ShowcaseCard(0, 0, 10, 10, "Editor", "Multiline notes and live updates.", accent=T["accent"], badge="Text")
    table_card = ShowcaseCard(0, 0, 10, 10, "Operations table", "Data grid with filters and row state.", accent=T["accent"], badge="Table")
    activity_card = ShowcaseCard(0, 0, 10, 10, "Recent actions", "Event feed from interactive controls.", accent=T["accent"], badge="Queue")
    detail_card = ShowcaseCard(0, 0, 10, 10, "Selection detail", "Selected rows and actions summarized.", accent=T["accent"], badge="Detail")
    groups_card = ShowcaseCard(0, 0, 10, 10, "Groups & panels", "Grouped actions.", accent=T["accent"], badge="Panels")
    canvas_card = ShowcaseCard(0, 0, 10, 10, "Canvas preview", "Preview chart surface.", accent=T["accent"], badge="Canvas")
    overlay_card = ShowcaseCard(0, 0, 10, 10, "Overlays", "Transient dialogs and toasts.", accent=T["accent"], badge="Modal")

    for card in [actions_card, tuning_card]:
        tabs.add_to_tab(tab_controls, card)
    for card in [form_card, choices_card, editor_card]:
        tabs.add_to_tab(tab_inputs, card)
    for card in [table_card, activity_card, detail_card]:
        tabs.add_to_tab(tab_data, card)
    for card in [groups_card, canvas_card, overlay_card]:
        tabs.add_to_tab(tab_layout, card)

    btn_primary = gui.Button(0, 0, 10, 10, "Deploy", callback=lambda _b: perform_action("Deploy surface", "success"), bg=T["accent"], fg=gui.COL_TEXT_INV, tooltip="Apply the current layout (success notification)")
    btn_preview = gui.Button(0, 0, 10, 10, "Preview", callback=lambda _b: perform_action("Preview layout", "info"), bg=gui.color_blend(T["dock_item"], T["accent"], 72), fg=T["text"], tooltip="Preview the layout without committing")
    btn_quiet = gui.Button(0, 0, 10, 10, "Quiet", callback=lambda _b: perform_action("Quiet mode armed", "warning"), bg=gui.color_blend(T["dock_item"], T["border"], 52), fg=T["text"], tooltip="Arm quiet mode (warning notification)")
    btn_reset = gui.Button(0, 0, 10, 10, "Reset", callback=lambda _b: reset_demo(), bg=gui.color_blend(T["window_bg"], T["border"], 72), fg=T["text"], tooltip="Reset all demo state to defaults")
    btn_dialog = gui.Button(0, 0, 10, 10, "Dialog", callback=lambda _b: open_demo_dialog(), bg=T["warning"], fg=0xFF0A1424, tooltip="Open a sample modal dialog")
    btn_toast = gui.Button(0, 0, 10, 10, "Toast", callback=lambda _b: perform_action("Toast preview", "info", toast_only=True), bg=T["success"], fg=0xFF0A1424, tooltip="Show a sample toast notification")
    action_summary = ShowcaseSummary(0, 0, 10, gui.sc(78), text="", accent=T["accent"])

    lbl_surface = gui.Label(0, 0, "Surface", fg=T["text_secondary"], scale=gui.ui_scale())
    surface_dd = gui.Dropdown(0, 0, 10, items=["Console shell", "Media wall", "Network fabric", "Settings deck"])
    lbl_density = gui.Label(0, 0, "Density", fg=T["text_secondary"], scale=gui.ui_scale())
    density_group = gui.RadioGroup()
    rb_balanced = gui.RadioButton(0, 0, "Balanced", group=density_group)
    rb_dense = gui.RadioButton(0, 0, "Dense", group=density_group)
    rb_touch = gui.RadioButton(0, 0, "Touch", group=density_group)
    cb_autopulse = gui.CheckBox(0, 0, "Pulse", checked=True)
    # Toasts are cheap again (inline overlay: draw-over on push, rect
    # restore on pop) — default ON everywhere.
    cb_toasts = gui.CheckBox(0, 0, "Toasts", checked=True)
    cb_compact = gui.CheckBox(0, 0, "Compact", checked=False)
    lbl_slider = gui.Label(0, 0, "Throttle", fg=T["text_secondary"], scale=gui.ui_scale())
    throttle_slider = gui.Slider(0, 0, 10, min_val=0, max_val=100, value=62, show_value=True)
    # The pulse partial-redraws this slider every tick; the round thumb overhangs
    # the thin track, so give it the card's (near-flat) body colour to clear with
    # — without it the moved thumb leaves a ghost/hangover trail.
    throttle_slider.clear_bg = gui.color_blend(_SHOWCASE_PREVIEW["card_top"],
                                               _SHOWCASE_PREVIEW["card_bot"], 128)
    progress_bar = gui.ProgressBar(0, 0, 10, value=62, show_text=True)
    lbl_spin = gui.Label(0, 0, "Retries", fg=T["text_secondary"], scale=gui.ui_scale())
    retry_spin = gui.SpinBox(0, 0, value=3, min_val=1, max_val=8)
    tuning_summary = ShowcaseSummary(0, 0, 10, gui.sc(84), text="", accent=T["accent"])

    lbl_name = gui.Label(0, 0, "Surface name", fg=T["text_secondary"], scale=gui.ui_scale())
    input_name = gui.InputField(0, 0, 10, text="Widget Studio", placeholder="Named surface")
    lbl_search = gui.Label(0, 0, "Search", fg=T["text_secondary"], scale=gui.ui_scale())
    input_search = gui.InputField(0, 0, 10, placeholder="Find command or row")
    lbl_secret = gui.Label(0, 0, "Access token", fg=T["text_secondary"], scale=gui.ui_scale())
    input_secret = gui.InputField(0, 0, 10, placeholder="Masked input", password_char="*")
    lbl_profile = gui.Label(0, 0, "Profile", fg=T["text_secondary"], scale=gui.ui_scale())
    profile_dd = gui.Dropdown(0, 0, 10, items=["Operator deck", "Diagnostics board", "Touch kiosk"])
    form_summary = gui.TextBox(0, 0, 10, gui.sc(88), text="")

    lbl_preset = gui.Label(0, 0, "Preset list", fg=T["text_secondary"], scale=gui.ui_scale())
    preset_list = gui.ListBox(0, 0, 10, 10, items=["Warm start", "Cold boot", "Offline capture", "High fidelity preview", "Touch lab"])
    preset_summary = gui.TextBox(0, 0, 10, gui.sc(90), text="")
    btn_apply_preset = gui.Button(0, 0, 10, 10, "Apply preset", callback=lambda _b: apply_selected_preset(), bg=T["success"], fg=0xFF0A1424)

    notes_editor = gui.MultiLineText(0, 0, 10, 10, text="Widget Studio notes")
    btn_fill_notes = gui.Button(0, 0, 10, 10, "Fill sample", callback=lambda _b: fill_notes(), bg=gui.color_blend(T["dock_item"], T["accent"], 72), fg=T["text"])
    btn_clear_notes = gui.Button(0, 0, 10, 10, "Clear", callback=lambda _b: clear_notes(), bg=gui.color_blend(T["window_bg"], T["border"], 72), fg=T["text"])
    btn_stamp_notes = gui.Button(0, 0, 10, 10, "Stamp", callback=lambda _b: stamp_notes(), bg=T["accent"], fg=gui.COL_TEXT_INV)

    lbl_filter = gui.Label(0, 0, "Filter", fg=T["text_secondary"], scale=gui.ui_scale())
    filter_dd = gui.Dropdown(0, 0, 10, items=["All", "Ready", "Active", "Queued", "Warning", "Idle"])
    ops_table = gui.Table(0, 0, 10, 10, columns=[("Surface", 4), ("State", 2), ("Owner", 2), ("Budget", 2, 'right')])
    activity_list = gui.ListBox(0, 0, 10, 10, items=[])
    detail_box = gui.TextBox(0, 0, 10, gui.sc(118), text="")
    btn_advance_state = gui.Button(0, 0, 10, 10, "Advance", callback=lambda _b: advance_selected_state(), bg=T["warning"], fg=0xFF0A1424)

    group_panel_a = gui.Panel(0, 0, 10, 10, style='flat', bg=gui.color_blend(T["client_bg"], T["window_bg"], 168))
    group_panel_b = gui.Panel(0, 0, 10, 10, style='flat', bg=gui.color_blend(T["client_bg"], T["window_bg"], 168))
    gp_a_title = gui.Label(0, 0, "Action group", fg=T["text"], scale=gui.ui_scale())
    gp_a_dd = gui.Dropdown(0, 0, 10, items=["Balanced grid", "Dense rails", "Touch-first"])
    gp_a_cb = gui.CheckBox(0, 0, "Pinned", checked=True)
    gp_a_summary = ShowcaseSummary(0, 0, 10, gui.sc(72), text="", accent=T["accent"])
    gp_a_btn_preview = gui.Button(0, 0, 10, 10, "Preview", callback=lambda _b: perform_action("Grouped preview", "info"), bg=T["accent"], fg=gui.COL_TEXT_INV)
    gp_a_btn_apply = gui.Button(0, 0, 10, 10, "Apply", callback=lambda _b: perform_action("Grouped apply", "success"), bg=T["success"], fg=0xFF0A1424)
    gp_b_title = gui.Label(0, 0, "Delivery group", fg=T["text"], scale=gui.ui_scale())
    gp_b_input = gui.InputField(0, 0, 10, text="Ops pass", placeholder="Group note")
    gp_b_cb = gui.CheckBox(0, 0, "Lock", checked=False)
    gp_b_summary = ShowcaseSummary(0, 0, 10, gui.sc(72), text="", accent=T["success"])
    gp_b_btn_sync = gui.Button(0, 0, 10, 10, "Sync", callback=lambda _b: perform_action("Grouped sync", "warning"), bg=T["warning"], fg=0xFF0A1424)
    gp_b_btn_clear = gui.Button(0, 0, 10, 10, "Clear", callback=lambda _b: perform_action("Grouped clear", "info"), bg=gui.color_blend(T["window_bg"], T["border"], 72), fg=T["text"])
    group_panel_a.add(gp_a_title)
    group_panel_a.add(gp_a_dd)
    group_panel_a.add(gp_a_cb)
    group_panel_a.add(gp_a_summary)
    group_panel_a.add(gp_a_btn_preview)
    group_panel_a.add(gp_a_btn_apply)
    group_panel_b.add(gp_b_title)
    group_panel_b.add(gp_b_input)
    group_panel_b.add(gp_b_cb)
    group_panel_b.add(gp_b_summary)
    group_panel_b.add(gp_b_btn_sync)
    group_panel_b.add(gp_b_btn_clear)

    canvas_summary = gui.Label(0, 0, "", fg=gui.color_blend(T["text_secondary"], T["text"], 26), scale=gui.ui_scale())
    canvas_widget = gui.Canvas(0, 0, 10, 10, bg=gui.color_blend(T["client_bg"], T["window_bg"], 180), tooltip="Click to cycle chart preset")
    overlay_summary = ShowcaseSummary(0, 0, 10, gui.sc(84), text="", accent=T["accent"])
    btn_overlay_dialog = gui.Button(0, 0, 10, 10, "Dialog", callback=lambda _b: open_demo_dialog(), bg=T["accent"], fg=gui.COL_TEXT_INV)
    btn_overlay_toast = gui.Button(0, 0, 10, 10, "Toast", callback=lambda _b: perform_action("Overlay toast", "info", toast_only=True), bg=T["success"], fg=0xFF0A1424)
    btn_overlay_reset = gui.Button(0, 0, 10, 10, "Reset", callback=lambda _b: reset_demo(), bg=gui.color_blend(T["window_bg"], T["border"], 72), fg=T["text"])

    for widget in [btn_primary, btn_preview, btn_quiet, btn_reset, btn_dialog, btn_toast, action_summary]:
        actions_card.add(widget)
    for widget in [lbl_surface, surface_dd, lbl_density, rb_balanced, rb_dense, rb_touch, cb_autopulse, cb_toasts, cb_compact, lbl_slider, throttle_slider, progress_bar, lbl_spin, retry_spin, tuning_summary]:
        tuning_card.add(widget)
    for widget in [lbl_name, input_name, lbl_search, input_search, lbl_secret, input_secret, lbl_profile, profile_dd, form_summary]:
        form_card.add(widget)
    for widget in [lbl_preset, preset_list, preset_summary, btn_apply_preset]:
        choices_card.add(widget)
    for widget in [btn_fill_notes, btn_clear_notes, btn_stamp_notes, notes_editor]:
        editor_card.add(widget)
    for widget in [lbl_filter, filter_dd, ops_table]:
        table_card.add(widget)
    activity_card.add(activity_list)
    for widget in [detail_box, btn_advance_state]:
        detail_card.add(widget)
    for widget in [group_panel_a, group_panel_b]:
        groups_card.add(widget)
    for widget in [canvas_widget, canvas_summary]:
        canvas_card.add(widget)
    for widget in [overlay_summary, btn_overlay_dialog, btn_overlay_toast, btn_overlay_reset]:
        overlay_card.add(widget)

    state = {
        "sw": 0,
        "sh": 0,
        "client_w": 0,
        "client_h": 0,
        "density": default_density,
        "current_tab": "Controls",
        "selection": "none",
        "filter": "All",
        "pulse_dir": 1,
        "chart_idx": 0,
        "table_rows": [],
        "visible_rows": [],
        "selected_name": None,
        "activity": [],
        "dialog": None,
        "booting": True,
        "win_idx": -1,
        "icon_ids": [],
    }
    for row in _WIDGET_TABLE_ROWS:
        state["table_rows"].append(dict(row))

    def current_surface():
        return _selected_item_text(surface_dd, "Console shell")

    def current_profile():
        return _selected_item_text(profile_dd, "Operator deck")

    def current_filter():
        return _selected_item_text(filter_dd, "All")

    def _selected_item_text(control, fallback=""):
        items = getattr(control, 'items', None)
        selected = getattr(control, 'selected', -1)
        if items is not None and 0 <= selected < len(items):
            return str(items[selected])
        return fallback

    def current_accent():
        desktop_mode = _showcase_desktop_mode(state["sw"], state["sh"])
        return _surface_accent(current_surface(), desktop_mode)

    def set_selection(label):
        text = str(label) if label else "none"
        if len(text) > 24:
            text = text[:21] + "..."
        state["selection"] = text

    def sync_status():
        # On short panels (sh<=768) the status bar is hidden by relayout —
        # updating its panes then invalidated a hidden, parentless widget,
        # escalating to a ~500 ms full-scene redraw on EVERY interaction
        # (the why=hid-StatusBar lag on the board). relayout re-syncs when
        # the bar becomes visible again.
        if not status.visible:
            return
        status.set_pane(0, "Tab: " + state["current_tab"])
        status.set_pane(1, "Selection: " + state["selection"])
        status.set_pane(2, "Density: " + state["density"])
        status.set_pane(3, "Filter: " + state["filter"])

    def refresh_header():
        palette = _SHOWCASE_PREVIEW
        accent = palette["accent"]
        desktop_mode = _showcase_desktop_mode(state["sw"], state["sh"])
        # Every output of this function is a pure function of the inputs
        # below — yet it ran on EVERY interaction (via push_activity),
        # re-tinting ~76 attributes and invalidating the full-screen
        # backdrop, the header, and all 11 cards each click (~100-450 ms
        # of visibly sequential repainting for one button press). Skip
        # entirely when nothing it depends on changed.
        _hk = (accent, state["current_tab"], desktop_mode, state["density"],
               state["win_idx"], backdrop.launcher_y, backdrop.launcher_h,
               state["sw"], state["sh"], current_profile(), current_surface())
        if _hk == state.get("_header_key"):
            return
        state["_header_key"] = _hk
        accent_fill = accent
        neutral_soft = palette["button"]
        quiet_soft = palette["button_soft"]
        subtle_soft = palette["accent_soft"]
        content_bg = palette["pane_fill"]
        field_bg = palette["field_bg"]
        field_bg_soft = palette["field_bg_soft"]
        field_fg = palette["text"]
        editor_bg = palette["editor_bg"]

        backdrop.set_accent(accent)
        app.bg = palette["page_top"]
        menu.bg = palette["page_top"]
        menu.fg = palette["text_soft"]
        tabs.content_bg = content_bg
        status.bg = palette["status_bg"]
        status.fg = palette["text_secondary"]
        launcher_items = []
        for label, _kind in _WIDGET_SHELL_ICONS:
            launcher_items.append(label)
        backdrop.set_shell("Operations Hub", launcher_items, state["current_tab"], backdrop.launcher_y, backdrop.launcher_h)
        if state["win_idx"] >= 0:
            ctl.set_window_title(state["win_idx"], _WIDGET_SHELL_TITLE + " / " + state["current_tab"])

        btn_primary.bg = accent_fill
        btn_primary.fg = palette["sheet_top"]
        btn_preview.bg = neutral_soft
        btn_preview.fg = palette["text"]
        btn_quiet.bg = quiet_soft
        btn_quiet.fg = palette["text"]
        btn_reset.bg = subtle_soft
        btn_reset.fg = palette["text"]
        btn_dialog.bg = neutral_soft
        btn_dialog.fg = palette["text"]
        btn_toast.bg = quiet_soft
        btn_toast.fg = palette["text"]
        btn_fill_notes.bg = neutral_soft
        btn_fill_notes.fg = palette["text"]
        btn_clear_notes.bg = subtle_soft
        btn_clear_notes.fg = palette["text"]
        btn_stamp_notes.bg = accent_fill
        btn_stamp_notes.fg = palette["sheet_top"]
        btn_apply_preset.bg = accent_fill
        btn_apply_preset.fg = palette["sheet_top"]
        btn_advance_state.bg = neutral_soft
        btn_advance_state.fg = palette["text"]
        gp_a_btn_preview.bg = neutral_soft
        gp_a_btn_preview.fg = palette["text"]
        gp_a_btn_apply.bg = accent_fill
        gp_a_btn_apply.fg = palette["sheet_top"]
        gp_b_btn_sync.bg = accent_fill
        gp_b_btn_sync.fg = palette["sheet_top"]
        gp_b_btn_clear.bg = subtle_soft
        gp_b_btn_clear.fg = palette["text"]
        btn_overlay_dialog.bg = accent_fill
        btn_overlay_dialog.fg = palette["sheet_top"]
        btn_overlay_toast.bg = neutral_soft
        btn_overlay_toast.fg = palette["text"]
        btn_overlay_reset.bg = subtle_soft
        btn_overlay_reset.fg = palette["text"]
        group_panel_a.bg = field_bg_soft
        group_panel_b.bg = field_bg_soft
        canvas_widget.bg = content_bg
        for field in [action_summary, tuning_summary, form_summary, preset_summary, detail_box, overlay_summary, gp_a_summary, gp_b_summary]:
            field.bg = field_bg
            field.fg = field_fg
        action_summary.accent = accent
        tuning_summary.accent = accent
        overlay_summary.accent = accent
        gp_a_summary.accent = accent
        gp_b_summary.accent = accent
        for field in [input_name, input_search, input_secret, gp_b_input]:
            field.bg = field_bg_soft
            field.fg = T["text"]
        if hasattr(notes_editor, "bg"):
            notes_editor.bg = editor_bg
        if hasattr(notes_editor, "fg"):
            notes_editor.fg = T["text"]

        header_metrics = [
            ("Profile", current_profile()),
            ("Density", state["density"]),
        ]
        if desktop_mode:
            header_metrics.insert(0, ("Surface", current_surface()))
        header.set_content(
            _WIDGET_SHELL_TITLE,
            _TAB_SUBTITLE.get(state["current_tab"], _TAB_SUBTITLE["Controls"]),
            header_metrics,
            accent=accent,
        )
        # Targeted damage instead of app.invalidate(): geometry is unchanged
        # (retint only), so queue each retinted card for a budgeted partial.
        # The old full-scene redraw froze animations for 300-500 ms per
        # accent click; the budgeted queue drains at ~24 ms/frame with the
        # loop (and animations) live throughout.
        for _c in (actions_card, tuning_card, form_card, choices_card,
                   editor_card, table_card, activity_card, detail_card,
                   groups_card, canvas_card, overlay_card):
            _c.accent = accent
            _c.invalidate()

    def refresh_action_summary():
        last_line = state["activity"][0] if state["activity"] else "Ready"
        desktop_mode = _showcase_desktop_mode()
        recent_width = gui.sc(260 if desktop_mode else 184)
        recent_items = []
        for item in state["activity"][:(3 if desktop_mode else 2)]:
            recent_items.append("- " + _fit_text(item, recent_width))
        if not recent_items:
            recent_items.append("- Ready")
        action_summary.set_text("Snapshot\nProfile: %s\nSurface: %s\nDensity: %s\nSelection: %s\nDialog: %s\n\nRecent\n%s" % (
            current_profile(),
            current_surface(),
            state["density"],
            state["selection"],
            "open" if state["dialog"] is not None else "closed",
            "\n".join(recent_items),
        ))
        tuning_summary.set_text("Range tuning\nThrottle: %d%%\nRetries: %d\nPulse: %s\nCompact: %s\nToasts: %s\n\nViewport: %dx%d\nLast: %s" % (
            int(throttle_slider.value),
            retry_spin.value,
            "on" if cb_autopulse.checked else "off",
            "yes" if cb_compact.checked else "no",
            "on" if cb_toasts.checked else "off",
            max(0, state["sw"]),
            max(0, state["sh"]),
            _fit_text(last_line, recent_width),
        ))
        overlay_summary.set_text("Overlay state\nToasts: %s\nDialog: %s\nGroup profile: %s\nDelivery: %s\n\nChart: %s\nSelection: %s\nLast: %s" % (
            "enabled" if cb_toasts.checked else "muted",
            "open" if state["dialog"] is not None else "closed",
            _selected_item_text(gp_a_dd, "Balanced grid"),
            gp_b_input.text if gp_b_input.text else "(none)",
            _WIDGET_CHARTS[state["chart_idx"]][0],
            state["selection"],
            _fit_text(last_line, recent_width),
        ))
        gp_a_summary.set_text("Panel state\nLayout: %s\nPinned: %s\nSurface: %s\nSelection: %s" % (
            _selected_item_text(gp_a_dd, "Balanced grid"),
            "yes" if gp_a_cb.checked else "no",
            current_surface(),
            state["selection"],
        ))
        gp_b_summary.set_text("Delivery state\nNote: %s\nLock: %s\nToasts: %s\nDialog: %s" % (
            gp_b_input.text if gp_b_input.text else "(empty)",
            "on" if gp_b_cb.checked else "off",
            "live" if cb_toasts.checked else "muted",
            "open" if state["dialog"] is not None else "closed",
        ))

    def refresh_form_summary():
        form_summary.text = "Form snapshot\nName: %s\nSearch: %s\nProfile: %s\nToken: %s" % (
            input_name.text if input_name.text else "(empty)",
            input_search.text if input_search.text else "(none)",
            current_profile(),
            "set" if input_secret.text else "empty",
        )

    def refresh_preset_summary():
        item = ""
        if 0 <= preset_list.selected < len(preset_list.items):
            item = str(preset_list.items[preset_list.selected])
        preset_summary.text = "Preset summary\n%s" % _WIDGET_PRESETS.get(item, "Select a preset from the list to fill the form and notes.")

    def refresh_chart_summary():
        label, values = _WIDGET_CHARTS[state["chart_idx"]]
        peak = 0
        for value in values:
            if value > peak:
                peak = value
        canvas_summary.text = "Preset: %s | Peak: %d ms" % (label, peak)

    def refresh_detail_box(message=None):
        if message is not None:
            detail_box.text = message
            return
        selected = state["selected_name"]
        if not selected:
            detail_box.text = "Select a table row or a recent action to inspect details."
            return
        for row in state["table_rows"]:
            if row["name"] == selected:
                detail_box.text = "%s\nState: %s\nOwner: %s\n%s" % (
                    row["name"],
                    row["state"],
                    row["owner"],
                    row["detail"],
                )
                return
        detail_box.text = "Selection no longer matches the current filter."

    def push_activity(message, kind="info", toast_only=False):
        if state["booting"]:
            return
        line = str(message)
        state["activity"].insert(0, line)
        if len(state["activity"]) > 12:
            state["activity"] = state["activity"][:12]
        activity_list.set_items(state["activity"])
        if cb_toasts.checked:
            toast = gui.Toast(line, 2200, kind=kind)
            # Position BEFORE show: the inline overlay path draws at push
            # time and pop restores exactly the pushed rect — adjusting x/y
            # after show would desync draw and restore rects.
            base_bottom_gap = _ui_px(24, 14)
            status_gap = status.h if status.visible else 0
            section_gap = _ui_px(8, 5) if state["current_tab"] == "Inputs" else 0
            _ty = max(_ui_px(10, 8), state["sh"] - toast.h - status_gap - base_bottom_gap - section_gap)
            _tx = max(_ui_px(10, 8), state["sw"] - toast.w - _ui_px(18, 12))
            toast.show(app, x=_tx, y=_ty)
        if not toast_only:
            set_selection(line)
        refresh_action_summary()
        sync_status()
        refresh_header()

    def refresh_table_rows(preserve_name=True):
        state["filter"] = current_filter()
        visible = []
        rows = []
        selected_name = state["selected_name"] if preserve_name else None
        for row in state["table_rows"]:
            if state["filter"] != "All" and row["state"] != state["filter"]:
                continue
            visible.append(row)
            rows.append((row["name"], row["state"], row["owner"], row["budget"]))
        state["visible_rows"] = visible
        ops_table.set_rows(rows)
        if selected_name:
            found = -1
            for idx in range(len(visible)):
                if visible[idx]["name"] == selected_name:
                    found = idx
                    break
            if found >= 0:
                ops_table.select(found, notify=False)
            else:
                state["selected_name"] = None
        elif rows:
            ops_table.select(0, notify=False)
            state["selected_name"] = visible[0]["name"]
        refresh_detail_box()
        sync_status()

    def on_table_selected(table):
        if 0 <= table.selected < len(state["visible_rows"]):
            row = state["visible_rows"][table.selected]
            state["selected_name"] = row["name"]
            set_selection(row["name"])
            refresh_detail_box()
            sync_status()
            refresh_header()

    def on_activity_selected(lb):
        if 0 <= lb.selected < len(lb.items):
            message = str(lb.items[lb.selected])
            set_selection("log")
            refresh_detail_box("Recent action\n%s" % message)
            sync_status()
            refresh_header()

    def advance_selected_state():
        if not state["selected_name"]:
            return
        for row in state["table_rows"]:
            if row["name"] == state["selected_name"]:
                idx = _WIDGET_ROW_STATES.index(row["state"]) if row["state"] in _WIDGET_ROW_STATES else 0
                row["state"] = _WIDGET_ROW_STATES[(idx + 1) % len(_WIDGET_ROW_STATES)]
                push_activity("State advanced: %s -> %s" % (row["name"], row["state"]), kind="warning")
                refresh_table_rows()
                on_table_selected(ops_table)
                return

    def apply_selected_preset():
        if 0 <= preset_list.selected < len(preset_list.items):
            preset = str(preset_list.items[preset_list.selected])
        else:
            preset = "Warm start"
        input_name.text = preset
        input_search.text = preset.lower().replace(' ', '-')
        notes_editor.text = "Preset: %s\n%s" % (preset, _WIDGET_PRESETS.get(preset, ""))
        refresh_form_summary()
        refresh_preset_summary()
        push_activity("Preset applied: " + preset, kind="success")

    def fill_notes():
        notes_editor.text = "Widget Studio notes\n- Buttons balanced\n- Table responsive\n- Groups visible\n- Inputs validated"
        push_activity("Notes filled with sample content", kind="info")

    def clear_notes():
        notes_editor.text = ""
        push_activity("Notes cleared", kind="info")

    def stamp_notes():
        notes_editor.text = notes_editor.text + ("\n" if notes_editor.text else "") + "Stamp: %s / %s" % (current_profile(), state["density"])
        push_activity("Notes stamped", kind="success")

    def perform_action(message, kind="info", toast_only=False):
        push_activity(message, kind=kind, toast_only=toast_only)

    def on_density_change(group):
        if group.selected is rb_dense:
            state["density"] = "Dense"
        elif group.selected is rb_touch:
            state["density"] = "Touch"
        else:
            state["density"] = "Balanced"
        relayout()
        refresh_action_summary()
        sync_status()
        refresh_header()
        push_activity("Density set: " + state["density"], kind="info")

    def set_density(mode):
        prev = density_group.on_change
        density_group.on_change = None
        if mode == "Dense":
            density_group.select(rb_dense)
        elif mode == "Touch":
            density_group.select(rb_touch)
        else:
            density_group.select(rb_balanced)
        density_group.on_change = prev
        state["density"] = mode

    def open_demo_dialog():
        if state["dialog"] is not None:
            return
        sw = state["client_w"] if state["client_w"] > 0 else (state["sw"] if state["sw"] > 0 else app._screen_w)
        sh = state["client_h"] if state["client_h"] > 0 else (state["sh"] if state["sh"] > 0 else app._screen_h)
        dw = max(gui.sc(320), sw // 3)
        dh = max(gui.sc(224), sh // 3)
        dx = (sw - dw) // 2
        dy = (sh - dh) // 2

        def _dialog_closed(_dlg):
            state["dialog"] = None
            refresh_action_summary()
            app.invalidate()

        dialog = gui.Dialog(dx, dy, dw, dh, "Apply Layout Profile", app=app, on_close=_dialog_closed)
        cx, cy = dialog.client_origin()
        cw, ch = dialog.client_size()
        dialog_pad = gui.sc(18)
        dialog_btn_w = gui.sc(116)
        dialog_btn_h = gui.sc(36)
        dialog_btn_y = cy + ch - dialog_pad - dialog_btn_h
        content_x = cx + dialog_pad
        content_w = max(gui.sc(120), cw - dialog_pad * 2)
        lbl = WrapLabel(content_x, cy + gui.sc(22), content_w,
                "Promote the current profile and density settings.",
                fg=T["text"], scale=gui.ui_scale(), max_lines=2)
        preview_y = lbl.y + lbl.h + gui.sc(14)
        preview_h = max(gui.sc(62), dialog_btn_y - gui.sc(16) - preview_y)
        preview = gui.TextBox(content_x, preview_y, content_w, preview_h, text="Profile: %s\nDensity: %s\nSurface: %s" % (current_profile(), state["density"], current_surface()))

        def _apply_dialog(_btn=None):
            push_activity("Dialog applied: %s / %s" % (current_profile(), state["density"]), kind="success")
            dialog.close()

        btn_apply = gui.Button(content_x, dialog_btn_y, dialog_btn_w, dialog_btn_h, "Apply", callback=_apply_dialog, bg=T["accent"], fg=gui.COL_TEXT_INV)
        btn_close = gui.Button(cx + cw - dialog_pad - dialog_btn_w, dialog_btn_y, dialog_btn_w, dialog_btn_h, "Close", callback=lambda _b: dialog.close(), bg=gui.color_blend(T["window_bg"], T["border"], 72), fg=T["text"])
        dialog.add(lbl)
        dialog.add(preview)
        dialog.add(btn_apply)
        dialog.add(btn_close)
        state["dialog"] = dialog
        refresh_action_summary()
        dialog.show()

    def paint_chart(canvas):
        label, values = _WIDGET_CHARTS[state["chart_idx"]]
        pad = gui.sc(14)
        inner_x = canvas.x + pad
        inner_y = canvas.y + pad
        inner_w = canvas.w - pad * 2
        inner_h = canvas.h - pad * 2
        if inner_w < _ui_px(40, 24) or inner_h < _ui_px(28, 18):
            return
        label_h = _ui_px(14, 9)
        plot_y = inner_y + label_h + _ui_px(6, 3)
        plot_h = inner_h - label_h - _ui_px(8, 5)
        if plot_h < _ui_px(24, 14):
            return
        plot_radius = gui.sc(6)
        gui.fill_rounded_rect(inner_x, plot_y, inner_w, plot_h, plot_radius, T["client_bg"])
        gui.draw_hline(inner_x, plot_y, inner_w, T["border"])
        gui.draw_hline(inner_x, plot_y + plot_h - 1, inner_w, T["border"])
        gui.draw_vline(inner_x, plot_y, plot_h, T["border"])
        gui.draw_vline(inner_x + inner_w - 1, plot_y, plot_h, T["border"])
        chart_pad_x = max(_ui_px(10, 6), min(_ui_px(14, 8), inner_w // 10))
        chart_pad_top = max(_ui_px(6, 4), min(_ui_px(12, 7), plot_h // 5))
        chart_pad_bot = max(_ui_px(16, 10), min(_ui_px(24, 14), plot_h // 3))
        plot_x = inner_x + chart_pad_x
        plot_inner_y = plot_y + chart_pad_top
        plot_w = max(_ui_px(24, 14), inner_w - chart_pad_x * 2)
        plot_inner_h = max(_ui_px(12, 8), plot_h - chart_pad_top - chart_pad_bot)
        grid_steps = 2 if plot_inner_h < _ui_px(28, 18) else 3
        for step in range(1, grid_steps + 1):
            gy = plot_inner_y + (plot_inner_h * step) // (grid_steps + 1)
            gui.draw_hline(plot_x, gy, plot_w, gui.color_blend(T["separator"], T["border"], 84))
        bar_gap = max(_ui_px(4, 3), min(_ui_px(8, 5), plot_w // 32))
        bar_w = max(_ui_px(18, 10), (plot_w - bar_gap * (len(values) - 1)) // len(values))
        bx = plot_x
        for idx in range(len(values)):
            value = values[idx]
            bar_h = max(_ui_px(4, 3), (plot_inner_h * value) // 48)
            by = plot_inner_y + plot_inner_h - bar_h
            color = gui.color_blend(T["accent"], T["text_secondary"], min(168, 28 + idx * 22))
            radius = max(gui.sc(3), min(bar_w // 4, gui.sc(6)))
            gui.fill_rounded_rect(bx, by, bar_w, bar_h, radius, color)
            tick = str(idx + 1)
            gui.draw_text(bx + max(0, (bar_w - _text_w(tick)) // 2), plot_y + plot_h - _ui_px(16, 10), tick, T["text_secondary"], 0, gui.ui_scale())
            bx += bar_w + bar_gap
        gui.draw_text(inner_x, inner_y, label + " profile", T["text"], 0, gui.ui_scale())

    def cycle_chart(_canvas=None, _mx=None, _my=None):
        state["chart_idx"] = (state["chart_idx"] + 1) % len(_WIDGET_CHARTS)
        refresh_chart_summary()
        canvas_widget.invalidate()
        push_activity("Chart preset: " + _WIDGET_CHARTS[state["chart_idx"]][0], kind="info")

    def reset_demo(announce=False):
        rows = []
        for row in _WIDGET_TABLE_ROWS:
            rows.append(dict(row))
        state["table_rows"] = rows
        state["activity"] = [
            "Surface ready: operator deck",
            "Controls synced: %s density" % default_density.lower(),
            "Data grid loaded: 8 rows",
        ]
        activity_list.set_items(state["activity"])
        activity_list.selected = -1
        activity_list.invalidate()
        surface_dd.selected = 0
        surface_dd.invalidate()
        profile_dd.selected = 0
        profile_dd.invalidate()
        filter_dd.selected = 0
        filter_dd.invalidate()
        throttle_slider.value = 62
        progress_bar.value = 62
        retry_spin.value = 3
        cb_autopulse.checked = True
        cb_toasts.checked = True
        reset_sw, reset_sh = gui.screen_size()
        cb_compact.checked = reset_sh > 0 and reset_sh <= 768 and not _showcase_desktop_mode(reset_sw, reset_sh)
        set_density(default_density)
        input_name.text = "Widget Studio"
        input_search.text = ""
        input_secret.text = ""
        preset_list.selected = 0
        preset_list.invalidate()
        gp_a_dd.selected = 0
        gp_a_dd.invalidate()
        gp_a_cb.checked = True
        gp_b_input.text = "Ops pass"
        gp_b_cb.checked = False
        notes_editor.text = "Widget Studio notes"
        state["chart_idx"] = 0
        state["selected_name"] = None
        set_selection("none")
        refresh_form_summary()
        refresh_preset_summary()
        refresh_chart_summary()
        refresh_table_rows(preserve_name=False)
        refresh_action_summary()
        sync_status()
        refresh_header()
        relayout()
        if announce:
            push_activity("Widget studio reset", kind="success")

    def on_surface_changed(_dd):
        refresh_action_summary()
        sync_status()
        refresh_header()
        push_activity("Surface set: " + current_surface(), kind="info")

    def on_profile_changed(_dd):
        refresh_form_summary()
        refresh_header()
        push_activity("Profile set: " + current_profile(), kind="info")

    def on_filter_changed(_dd):
        refresh_table_rows()
        refresh_header()
        push_activity("Filter set: " + current_filter(), kind="info")

    def on_slider_changed(slider):
        # No app.invalidate() here: this fires PER MOVE while dragging, and a
        # full-scene redraw per tick (~700 ms) is what made the throttle
        # slider + progress bar feel frozen. The value assignment and the
        # summary refresh queue their own partial redraws.
        progress_bar.value = int(slider.value)
        progress_bar.invalidate()
        refresh_action_summary()

    def on_spin_changed(_spin):
        refresh_action_summary()

    def on_toggle_changed(cb):
        refresh_action_summary()
        if cb is cb_compact:
            relayout()
        sync_status()
        refresh_header()
        push_activity(cb.label + (" enabled" if cb.checked else " disabled"), kind="info")

    def on_group_profile_changed(dd):
        push_activity("Group profile: " + _selected_item_text(dd, "Balanced grid"), kind="info")

    def on_preset_selected(lb):
        refresh_preset_summary()
        label = _selected_item_text(lb, "")
        set_selection("Preset: " + label if label else "Preset cleared")
        sync_status()
        refresh_header()

    surface_dd.callback = on_surface_changed
    profile_dd.callback = on_profile_changed
    filter_dd.callback = on_filter_changed
    gp_a_dd.callback = on_group_profile_changed
    throttle_slider.callback = on_slider_changed
    retry_spin.callback = on_spin_changed
    cb_autopulse.callback = on_toggle_changed
    cb_toasts.callback = on_toggle_changed
    cb_compact.callback = on_toggle_changed
    gp_a_cb.callback = lambda cb: push_activity(cb.label + (" enabled" if cb.checked else " disabled"), kind="info")
    gp_b_cb.callback = lambda cb: push_activity(cb.label + (" enabled" if cb.checked else " disabled"), kind="info")
    density_group.on_change = on_density_change
    input_name.on_change = lambda _f: refresh_form_summary()
    input_search.on_change = lambda _f: refresh_form_summary()
    input_secret.on_change = lambda _f: refresh_form_summary()
    gp_b_input.on_change = lambda _f: refresh_action_summary()
    preset_list.callback = on_preset_selected
    notes_editor.on_change = lambda _e: refresh_action_summary()
    ops_table.callback = on_table_selected
    ops_table.on_double_click_cb = lambda _table: open_demo_dialog()
    activity_list.callback = on_activity_selected
    canvas_widget.on_paint = paint_chart
    canvas_widget.on_click_cb = cycle_chart

    def on_tab_change(_tabs, index):
        names = ["Controls", "Inputs", "Data", "Layout"]
        if 0 <= index < len(names):
            state["current_tab"] = names[index]
        sync_status()
        refresh_header()

    tabs.on_tab_change = on_tab_change

    def relayout():
        sw, sh = gui.screen_size()
        if sw < 1 or sh < 1:
            sw = app._screen_w
            sh = app._screen_h
        state["sw"] = sw
        state["sh"] = sh
        _refresh_showcase_scale(app, sw, sh)

        ids = state["icon_ids"]
        idx = len(ids) - 1
        while idx >= 0:
            ctl.remove_icon(ids[idx])
            idx -= 1
        state["icon_ids"] = []

        desktop_mode = _showcase_desktop_mode(sw, sh)
        bar_h = gui.sc(36)
        # Decorative shell icons and the mirrored launcher strip waste too much
        # vertical space once 1080p captures switch to ui_scale=2.
        show_shell_icons = (not desktop_mode) and sh >= 1200 and sw < 1900
        tile_y = (bar_h + gui.sc(18) if sh >= 720 else bar_h + gui.sc(10)) if show_shell_icons else bar_h + _ui_px(8, 5)
        icon_w = _ui_px(104, 68)
        icon_gap = _ui_px(10, 6)
        if show_shell_icons:
            total_icons_w = icon_w * len(_WIDGET_SHELL_ICONS) + icon_gap * (len(_WIDGET_SHELL_ICONS) - 1)
            tile_x = max(gui.sc(12), (sw - total_icons_w) // 2)
            for idx in range(len(_WIDGET_SHELL_ICONS)):
                label, kind = _WIDGET_SHELL_ICONS[idx]
                icon_idx = ctl.add_icon(tile_x + idx * (icon_w + icon_gap), tile_y, label, kind)
                state["icon_ids"].append(icon_idx)

        win_border = gui.sc(1)
        title_h = gui.sc(32)
        icon_area_h = _ui_px(84, 54) + _ui_px(24, 16) + _ui_px(24, 16) if show_shell_icons else 0
        ultra_compact = sh <= 540 and not desktop_mode
        if desktop_mode:
            win_y = bar_h + _ui_px(8, 4)
            win_x = _ui_px(6, 4)
            win_w = sw - _ui_px(12, 8)
            win_h = sh - win_y - _ui_px(8, 6)
        else:
            # Non-desktop shell must be true fullscreen so all follow-on
            # absolute widget math stays in one coordinate space.
            win_x = 0
            win_y = 0
            win_w = max(1, sw)
            win_h = max(1, sh)
        if win_h < gui.sc(260):
            win_y = bar_h + gui.sc(8)
            win_h = sh - win_y - gui.sc(8)

        if state["win_idx"] < 0:
            state["win_idx"] = ctl.add_window(win_x, win_y, win_w, win_h, _WIDGET_SHELL_TITLE)
            if state["win_idx"] >= 0:
                gui.anim_start(state["win_idx"], gui.ANIM_SLIDE_DOWN, 22)
        else:
            ctl.move_window(state["win_idx"], win_x, win_y)
            ctl.resize_window(state["win_idx"], win_w, win_h)
            ctl.set_window_title(state["win_idx"], _WIDGET_SHELL_TITLE + " / " + state["current_tab"])

        cl_w = max(1, win_w - win_border * 2)
        cl_h = max(1, win_h - win_border * 2 - title_h)
        state["client_w"] = cl_w
        state["client_h"] = cl_h

        compact_h = sh <= 768
        compact_720 = compact_h and not desktop_mode
        density = state["density"]
        dense_control_h = max(gui.touch_px(30 if compact_720 else 34), _ui_px(28 if compact_720 else 30, 18 if compact_720 else 20))
        balanced_control_h = max(gui.touch_px(34 if compact_720 else 38), _ui_px(30 if compact_720 else 32, 20 if compact_720 else 22))
        touch_control_h = max(gui.touch_px(38 if compact_720 else 42), _ui_px(34 if compact_720 else 36, 22 if compact_720 else 24))
        if density == "Dense":
            gap = _ui_px(10, 6 if compact_h else 7)
            control_h = dense_control_h
        elif density == "Touch":
            gap = _ui_px(14, 8 if compact_h else 9)
            control_h = touch_control_h
        else:
            gap = _ui_px(12, 7 if compact_h else 8)
            control_h = balanced_control_h
        if cb_compact.checked:
            gap = max(_ui_px(6, 4), gap - _ui_px(4, 2))
        if ultra_compact:
            gap = max(_ui_px(4, 3), gap - _ui_px(4, 2))
        if desktop_mode:
            gap = max(gap, _ui_px(18, 10))
        pad = max(_ui_px(8, 6), gap - _ui_px(4, 2)) if desktop_mode else gap
        if desktop_mode:
            pad += _ui_px(8, 5)
        # Keep text-to-control spacing aligned with the active font and touch metrics.
        text_line_h = gui.sc(16)
        label_to_control = max(_ui_px(16 if compact_720 else 18, 10 if compact_720 else 12), text_line_h + _ui_px(2 if compact_720 else 4, 1 if compact_720 else 2))
        option_gap = max(_ui_px(6 if compact_720 else 8, 3 if compact_720 else 4), gap // 2)
        option_h = max(control_h, getattr(gui.CheckBox, "BOX", 0), getattr(gui.RadioButton, "DOT", 0))
        radio_widgets = [rb_balanced, rb_dense, rb_touch]
        check_widgets = [cb_autopulse, cb_toasts, cb_compact]
        for widget in radio_widgets:
            _refresh_labeled_option_size(widget, getattr(gui.RadioButton, "DOT", 0), option_h)
        for widget in check_widgets:
            _refresh_labeled_option_size(widget, getattr(gui.CheckBox, "BOX", 0), option_h)
        option_step = option_h + option_gap

        # Backdrop is added to the App (screen-absolute coords); sizing it to
        # cl_w × cl_h leaves the area below the window's client bottom showing
        # the kernel desktop. Fill the full screen so the page gradient covers
        # everything beneath the status bar.
        backdrop.move(0, 0)
        backdrop.resize(sw, sh)

        menu.visible = not desktop_mode and not ultra_compact
        menu.move(0, 0)
        menu.resize(cl_w, menu.h)
        status.visible = not desktop_mode and not compact_h
        if status.visible:
            # Re-sync panes skipped while the bar was hidden (sync_status
            # early-returns on hidden to avoid full-scene redraws).
            sync_status()
        launcher_h = _ui_px(50 if density != "Dense" else 44, 32 if density != "Dense" else 28)
        if compact_h and not desktop_mode:
            launcher_h = 0
        if desktop_mode or not show_shell_icons:
            launcher_h = 0
        menu_h = menu.h if menu.visible else 0
        status_h = status.h if status.visible else 0
        launcher_y = menu_h + gap
        header_h = _ui_px(92 if density != "Dense" else 82, 56 if density != "Dense" else 50)
        if sh >= 900 and density != "Dense":
            header_h += _ui_px(6, 3)
        if compact_h and not desktop_mode:
            header_h = _ui_px(72 if density != "Dense" else 64, 44 if density != "Dense" else 40)
        if ultra_compact:
            header_h = _ui_px(56 if density != "Dense" else 50, 34 if density != "Dense" else 30)
        if desktop_mode:
            header_h = _ui_px(62 if density != "Dense" else 56, 40 if density != "Dense" else 36)
            header_h = max(header_h, header.preferred_height())
        stage_w = max(1, cl_w - pad * 2)
        if desktop_mode:
            stage_w = min(stage_w, _showcase_stage_width(sw, sh, stage_w))
        stage_x = max(0, (cl_w - stage_w) // 2)
        if desktop_mode:
            sheet_pad_x = _ui_px(44, 28)
            sheet_pad_y = _ui_px(34, 22)
            frame_x = max(0, stage_x - sheet_pad_x)
            frame_w = min(cl_w - frame_x, stage_w + sheet_pad_x * 2)
            frame_h = max(1, _showcase_stage_height(sw, sh, cl_h - sheet_pad_y * 2))
            frame_y = max(sheet_pad_y, (cl_h - frame_h) // 2)
        else:
            frame_y = menu_h + gap if launcher_h <= 0 else launcher_y + launcher_h + gap
            frame_x = max(0, stage_x - max(_ui_px(6, 4), gap // 2))
            frame_w = min(sw - frame_x, stage_w + max(_ui_px(12, 8), gap))
            frame_h = max(1, (sh - status_h) - frame_y - gap)
        launcher_items = []
        for label, _kind in _WIDGET_SHELL_ICONS:
            launcher_items.append(label)
        backdrop.set_shell("Operations Hub", launcher_items, state["current_tab"], launcher_y, launcher_h)
        backdrop.set_stage(frame_x, frame_y, frame_w, frame_h)

        header.move(stage_x, frame_y + (_ui_px(18, 12) if desktop_mode else gap))
        header.resize(stage_w, header_h)
        # Status bar is added to the App (screen-absolute coords) and should
        # sit at the screen bottom, not the window client bottom — at non-
        # fullscreen window heights cl_h < sh, leaving a dead band below.
        status.move(0, sh - status.h)
        status.resize(sw, status.h)

        tabs_y = header.y + header.h + (_ui_px(10, 7) if desktop_mode else gap)
        stage_bottom = frame_y + frame_h
        tabs_side_inset = _ui_px(12, 8) if desktop_mode else 0
        tabs_bottom_inset = _ui_px(12, 8) if desktop_mode else 0
        # Widgets are added to the App and use screen-absolute coords. The
        # status bar sits at sh - status.h. In non-desktop layouts the legacy
        # math used stage_bottom (= cl_h, a window-relative height) as a
        # screen y-coordinate, which only worked when the window started at
        # y=0; with win_y > 0 it left a dead band between the tabs widget
        # and the status bar. Use the actual screen bottom for non-desktop;
        # desktop_mode keeps the centered-stage geometry.
        if desktop_mode:
            tabs_bottom_limit = stage_bottom - status_h
        else:
            tabs_bottom_limit = sh - status_h
        tabs_h = max(1, tabs_bottom_limit - tabs_y - (_ui_px(18, 12) if desktop_mode else gap) - tabs_bottom_inset)
        tabs.move(stage_x + tabs_side_inset, tabs_y)
        tabs.resize(max(1, stage_w - tabs_side_inset * 2), tabs_h)

        content_x = tabs.x + pad
        content_y = tabs.y + tabs._tab_strip_h() + pad
        content_w = tabs.w - pad * 2
        content_h = tabs.h - tabs._tab_strip_h() - pad * 2
        btn_gap = max(_ui_px(10, 6), gap // 2)

        card_body_pad = _ui_px(22 if desktop_mode else 12, 14 if desktop_mode else 8)
        card_top_chrome = _ui_px(20 if desktop_mode else 12, 12 if desktop_mode else 8)
        compact_wide = compact_720 and content_w >= _ui_px(560, 360)
        compact_shell_split = compact_720 and content_w >= _ui_px(900, 560)

        short_data_shell = (not desktop_mode) and (ultra_compact or content_h <= _ui_px(320, 208))
        short_layout_shell = (not desktop_mode) and (ultra_compact or content_h <= _ui_px(336, 220))
        # 1080p / 1440p sit between compact (≤768) and desktop_mode (≥1800):
        # they have plenty of room for content-driven card sizing but the rest
        # of desktop_mode's metrics (oversized padding) don't suit them. Gate
        # only the content-driven layout block on this; padding stays compact.
        wide_layout = (not desktop_mode) and content_h >= _ui_px(560, 360) and content_w >= _ui_px(1280, 800)

        tuning_card.subtitle = "" if compact_shell_split or ultra_compact else "Density, toggles, and progress."
        form_card.subtitle = "" if ultra_compact else "Inputs, password, and profile pickers."
        choices_card.subtitle = "" if compact_shell_split or ultra_compact else "Preset list with summary feedback."
        editor_card.subtitle = "" if compact_shell_split or ultra_compact else "Multiline notes and live updates."
        table_card.subtitle = "" if compact_shell_split or ultra_compact or short_data_shell else "Data grid with filters and row state."
        activity_card.subtitle = "" if compact_shell_split or ultra_compact or short_data_shell else "Event feed from interactive controls."
        detail_card.subtitle = "" if compact_shell_split or ultra_compact or short_data_shell else "Selected rows and actions summarized."
        groups_card.subtitle = "" if compact_720 or short_layout_shell else "Grouped actions."
        canvas_card.subtitle = "" if compact_720 or short_layout_shell else "Preview chart surface."
        overlay_card.subtitle = "" if compact_720 or compact_shell_split or short_layout_shell else "Transient dialogs and toasts."

        controls_split = content_w >= _ui_px(900, 560) and (not compact_720 or compact_shell_split or content_h >= _ui_px(320, 200))
        if controls_split:
            left_w = (content_w * 44) // 100
            right_w = content_w - left_w - gap
            actions_card.move(content_x, content_y)
            actions_card.resize(left_w, content_h)
            tuning_card.move(content_x + left_w + gap, content_y)
            tuning_card.resize(right_w, content_h)
        else:
            stacked_button_min_w = max(_ui_px(96 if compact_720 else 120, 64 if compact_720 else 84), control_h * 2)
            stacked_cols = 3 if compact_wide else 2
            _stack_cols, _stack_btn_w, stacked_row_gap, stacked_block_h = _button_grid_metrics(6, content_w, btn_gap, stacked_button_min_w, stacked_cols, control_h)
            top_h = actions_card.header_height() + card_top_chrome + stacked_block_h + card_body_pad + _ui_px(10, 6)
            if compact_720:
                top_h = min(max(top_h, _ui_px(136, 90)), max(_ui_px(132, 88), content_h - gap - _ui_px(252, 168)))
            else:
                top_h = max(_ui_px(156, 104), (content_h - gap) // 2)
            actions_card.move(content_x, content_y)
            actions_card.resize(content_w, top_h)
            tuning_card.move(content_x, content_y + top_h + gap)
            tuning_card.resize(content_w, content_h - top_h - gap)

        ax, ay, aw, ah = actions_card.content_rect()
        button_min_w = max(_ui_px(108 if compact_720 else 120, 72 if compact_720 else 84), control_h * 2)
        action_buttons = [btn_primary, btn_preview, btn_quiet, btn_reset, btn_dialog, btn_toast]
        action_summary.visible = not compact_720
        action_side_summary = False
        summary_y = ay
        action_cols = 3 if compact_wide else 2
        action_cols, btn_w, action_row_gap, action_block_h = _button_grid_metrics(len(action_buttons), aw, btn_gap, button_min_w, action_cols, control_h)
        _place_button_grid(action_buttons, ax, ay, btn_w, action_cols, btn_gap, action_row_gap, control_h)
        if not compact_720 and aw >= _ui_px(640, 420):
            action_summary_w = min(
                max(_ui_px(220, 152), aw // 3),
                max(_ui_px(220, 152), aw - (button_min_w * 2 + btn_gap)),
            )
            action_button_w = aw - action_summary_w - btn_gap
            if action_button_w >= button_min_w * 2 + btn_gap:
                action_side_summary = True
                action_cols, btn_w, action_row_gap, _action_block_h = _button_grid_metrics(len(action_buttons), action_button_w, btn_gap, button_min_w, 2, control_h)
                _place_button_grid(action_buttons, ax, ay, btn_w, action_cols, btn_gap, action_row_gap, control_h)
                action_summary.move(ax + action_button_w + btn_gap, ay)
                action_summary.resize(action_summary_w, _summary_target_height(action_summary, max(_ui_px(120, 84), ah), _ui_px(144, 96) if desktop_mode else _ui_px(120, 84)))
        if compact_720:
            action_summary.move(ax, summary_y)
            action_summary.resize(0, 0)
        elif not action_side_summary:
            summary_y = ay + action_block_h + btn_gap
            action_summary.move(ax, summary_y)
            summary_h = max(_ui_px(56, 40), actions_card.y + actions_card.h - _ui_px(14, 8) - summary_y)
            if desktop_mode:
                summary_h = _summary_target_height(action_summary, summary_h, _ui_px(136, 92))
            action_summary.resize(aw, summary_h)
        else:
            summary_y = ay

        tx, ty, tw, th = tuning_card.content_rect()
        label_gap = max(_ui_px(6, 4), gap // 2)
        compact_tuning_grid = (compact_shell_split or ultra_compact) and tw >= _ui_px(420, 260)
        wide_tuning_layout = not compact_720 and tw >= _ui_px(620, 400)
        slider_pref_w = throttle_slider.preferred_width(_ui_px(108, 76))
        if compact_tuning_grid:
            tuning_col_gap = max(_ui_px(10, 6), btn_gap)
            right_min_w = max(_ui_px(148, 108), slider_pref_w)
            left_w, right_w = _split_columns(tw, tuning_col_gap, max(_ui_px(248, 172), (tw * 58) // 100), _ui_px(228, 156), right_min_w)
            right_x = tx + left_w + tuning_col_gap

            lbl_surface.visible = False
            lbl_density.visible = False
            surface_dd.move(tx, ty)
            surface_dd.resize(left_w, control_h)

            radios_y = ty + control_h + label_gap
            radio_gap = max(_ui_px(6 if ultra_compact else 8, 4 if ultra_compact else 5), btn_gap // 2)
            radio_block_h = max(option_h, _place_wrapped_widget_rows(radio_widgets, tx, radios_y, left_w, radio_gap, option_gap))

            checks_y = radios_y + radio_block_h + option_gap
            check_gap = max(_ui_px(8 if ultra_compact else 10, 5 if ultra_compact else 6), btn_gap // (2 if ultra_compact else 1))
            _place_wrapped_widget_rows(check_widgets, tx, checks_y, left_w, check_gap, option_gap)

            lbl_slider.move(right_x, ty)
            throttle_slider.move(right_x, ty + label_to_control)
            throttle_slider.resize(right_w, control_h)
            progress_y = ty + label_to_control + control_h + label_gap
            progress_bar.move(right_x, progress_y)
            progress_bar_h = max(_ui_px(14 if compact_720 else 18, 10 if compact_720 else 12), control_h // 3)
            progress_bar.resize(right_w, progress_bar_h)
            spin_y = progress_y + progress_bar_h + label_gap
            lbl_spin.move(right_x, spin_y)
            retry_spin.move(right_x, spin_y + label_to_control)
            retry_spin.resize(right_w, control_h)
            tuning_summary_y = retry_spin.y + control_h + _ui_px(10, 6)
            tuning_summary.visible = True
            tuning_summary.move(right_x, tuning_summary_y)
            tuning_summary_h = max(_ui_px(92, 64), tuning_card.y + tuning_card.h - _ui_px(14, 8) - tuning_summary_y)
            if desktop_mode:
                tuning_summary_h = _summary_target_height(tuning_summary, tuning_summary_h, _ui_px(156, 104))
            tuning_summary.resize(right_w, tuning_summary_h)
        elif wide_tuning_layout:
            tuning_col_gap = max(_ui_px(12, 8), btn_gap)
            right_min_w = max(_ui_px(196, 140), slider_pref_w)
            left_w, right_w = _split_columns(tw, tuning_col_gap, max(_ui_px(252, 176), (tw * 46) // 100), _ui_px(228, 160), right_min_w)
            right_x = tx + left_w + tuning_col_gap

            lbl_surface.visible = True
            lbl_density.visible = True
            lbl_surface.move(tx, ty)
            surface_dd.move(tx, ty + label_to_control)
            surface_dd.resize(left_w, control_h)

            density_y = ty + label_to_control + control_h + label_gap + _ui_px(6, 4)
            lbl_density.move(tx, density_y)
            radios_y = density_y + label_to_control
            radio_gap = max(_ui_px(12, 8), btn_gap)
            radio_block_h = max(option_h, _place_centered_widget_row(radio_widgets, tx, radios_y, left_w, radio_gap))

            checks_y = radios_y + radio_block_h + option_gap
            cb_autopulse.move(tx, checks_y)
            cb_toasts.move(tx, checks_y + option_step)
            cb_compact.move(tx, checks_y + option_step * 2)

            lbl_slider.move(right_x, ty)
            throttle_slider.move(right_x, ty + label_to_control)
            throttle_slider.resize(right_w, control_h)
            progress_y = ty + label_to_control + control_h + label_gap
            progress_bar.move(right_x, progress_y)
            progress_bar_h = max(_ui_px(18, 12), control_h // 3)
            progress_bar.resize(right_w, progress_bar_h)
            spin_y = progress_y + progress_bar_h + label_gap + _ui_px(6, 4)
            lbl_spin.move(right_x, spin_y)
            retry_spin.move(right_x, spin_y + label_to_control)
            retry_spin.resize(min(right_w, max(_ui_px(108, 76), right_w // 2)), control_h)

            tuning_summary_y = retry_spin.y + control_h + _ui_px(12, 8)
            tuning_summary.visible = True
            tuning_summary.move(right_x, tuning_summary_y)
            tuning_summary_h = max(_ui_px(96, 72), tuning_card.y + tuning_card.h - _ui_px(14, 8) - tuning_summary_y)
            if desktop_mode:
                tuning_summary_h = _summary_target_height(tuning_summary, tuning_summary_h, _ui_px(164, 112))
            tuning_summary.resize(right_w, tuning_summary_h)
        else:
            lbl_surface.visible = True
            lbl_density.visible = True
            lbl_surface.move(tx, ty)
            surface_dd.move(tx, ty + label_to_control)
            surface_dd.resize(tw, control_h)
            density_y = ty + label_to_control + control_h + label_gap + _ui_px(6, 4)
            lbl_density.move(tx, density_y)
            radios_y = density_y + label_to_control
            tuning_row_layout = compact_shell_split or tw >= _ui_px(560, 360) or (tw >= _ui_px(420, 260) and not compact_720)
            if tuning_row_layout:
                radio_gap = max(_ui_px(12, 8), btn_gap)
                radio_block_h = max(option_h, _place_wrapped_widget_rows(radio_widgets, tx, radios_y, tw, radio_gap, option_gap))
            else:
                rb_balanced.move(tx, radios_y)
                rb_dense.move(tx, radios_y + option_step)
                rb_touch.move(tx, radios_y + option_step * 2)
                radio_block_h = option_h + option_step * 2
            checks_y = radios_y + radio_block_h + option_gap
            if compact_wide:
                check_gap = max(_ui_px(12, 8), btn_gap)
                checks_block_h = max(option_h, _place_wrapped_widget_rows(check_widgets, tx, checks_y, tw, check_gap, option_gap))
            else:
                cb_autopulse.move(tx, checks_y)
                cb_toasts.move(tx, checks_y + option_step)
                cb_compact.move(tx, checks_y + option_step * 2)
                checks_block_h = option_h + option_step * 2
            slider_y = checks_y + checks_block_h + _ui_px(10, 6)
            lbl_slider.move(tx, slider_y)
            throttle_slider.move(tx, slider_y + label_to_control)
            throttle_slider.resize(min(tw, max(slider_pref_w, tw - _ui_px(44, 28))), control_h)
            progress_y = slider_y + label_to_control + control_h + _ui_px(10, 6)
            progress_bar.move(tx, progress_y)
            progress_bar_h = max(_ui_px(14 if compact_720 else 18, 10 if compact_720 else 12), control_h // 3)
            progress_bar.resize(tw, progress_bar_h)
            spin_y = progress_y + progress_bar_h + label_gap + _ui_px(6, 4)
            lbl_spin.move(tx, spin_y)
            retry_spin.move(tx, spin_y + label_to_control)
            retry_spin.resize(min(tw, max(_ui_px(108, 76), tw // 3)), control_h)
            tuning_summary_y = spin_y + label_to_control + control_h + _ui_px(10, 6)
            tuning_summary.visible = True
            tuning_summary.move(tx, tuning_summary_y)
            tuning_summary_h = max(_ui_px(66, 46), tuning_card.y + tuning_card.h - _ui_px(14, 8) - tuning_summary_y)
            if desktop_mode:
                tuning_summary_h = _summary_target_height(tuning_summary, tuning_summary_h, _ui_px(148, 100))
            tuning_summary.resize(tw, tuning_summary_h)
        if compact_720:
            tuning_summary.visible = False
            tuning_summary.move(tx, spin_y + label_to_control + control_h + _ui_px(10, 6))
            tuning_summary.resize(0, 0)

        if desktop_mode and controls_split:
            card_bottom_pad = _ui_px(18, 12)
            actions_target_h = _content_driven_card_height(
                actions_card,
                card_bottom_pad,
                actions_card.header_height() + card_top_chrome + _ui_px(132, 92),
            )
            tuning_target_h = _content_driven_card_height(
                tuning_card,
                card_bottom_pad,
                tuning_card.header_height() + card_top_chrome + _ui_px(148, 104),
            )
            controls_card_h = min(content_h, max(actions_target_h, tuning_target_h))
            actions_card.resize(actions_card.w, controls_card_h)
            tuning_card.resize(tuning_card.w, controls_card_h)

        # Wide-but-not-tall shells (like 720p/800p) looked over-compressed:
        # top cards were too short while the editor became oversized. Keep
        # compact split for truly constrained heights, but allow normal split
        # earlier on wider canvases.
        wide_inputs_shell = (not desktop_mode) and content_w >= _ui_px(1120, 700)
        compact_inputs_cutoff = _ui_px(460, 300) if wide_inputs_shell else _ui_px(680, 420)
        inputs_compact_split = ultra_compact or compact_shell_split or (
            not desktop_mode and content_w >= _ui_px(960, 600) and content_h < compact_inputs_cutoff
        )
        inputs_split = content_w >= _ui_px(960, 600) or compact_shell_split or ultra_compact
        editor_toolbar_gap = _ui_px(6 if inputs_compact_split else 10, 4 if inputs_compact_split else 6)
        if inputs_split:
            left_w = (content_w * 45) // 100
            right_w = content_w - left_w - gap
            if inputs_compact_split:
                editor_gap = max(_ui_px(6, 4), gap - _ui_px(8, 4))
                compact_inputs_min_h = _ui_px(144 if ultra_compact else 132 if compact_720 else 140, 100 if ultra_compact else 92 if compact_720 else 96)
                max_top_h = max(compact_inputs_min_h, content_h - _ui_px(170 if ultra_compact else 196, 112 if ultra_compact else 132) - editor_gap)
                top_h = min(max_top_h, max(compact_inputs_min_h, (content_h * (34 if compact_720 else 36)) // 100))
            else:
                editor_gap = gap
                max_top_h = max(_ui_px(152, 104), content_h - _ui_px(178, 116) - editor_gap)
                top_h = min(max_top_h, max(_ui_px(184, 120), (content_h * (44 if wide_inputs_shell else 38)) // 100))
            form_card.move(content_x, content_y)
            form_card.resize(left_w, top_h)
            choices_card.move(content_x + left_w + gap, content_y)
            choices_card.resize(right_w, top_h)
            editor_card.move(content_x, content_y + top_h + editor_gap)
            editor_card.resize(content_w, content_h - top_h - editor_gap)
        else:
            top_h = max(_ui_px(156, 108), (content_h - gap * 2) // 3)
            form_card.move(content_x, content_y)
            form_card.resize(content_w, top_h)
            choices_card.move(content_x, content_y + top_h + gap)
            choices_card.resize(content_w, top_h)
            editor_card.move(content_x, content_y + top_h * 2 + gap * 2)
            editor_card.resize(content_w, content_h - top_h * 2 - gap * 2)

        editor_bottom = content_y + content_h
        if editor_card.y + editor_card.h > editor_bottom:
            editor_card.move(content_x, max(content_y, editor_bottom - editor_card.h))

        fx, fy, fw, fh = form_card.content_rect()
        field_gap = _ui_px(8, 4)
        field_h = control_h
        form_step = label_to_control + field_h + field_gap
        if inputs_compact_split:
            form_col_gap = max(_ui_px(10, 6), btn_gap)
            form_col_w = max(_ui_px(144, 100), (fw - form_col_gap) // 2)
            form_right_x = fx + form_col_w + form_col_gap
            input_search.placeholder = "Find command"

            lbl_name.visible = False
            lbl_search.visible = False
            lbl_secret.visible = False
            lbl_profile.visible = False

            input_name.move(fx, fy)
            input_name.resize(form_col_w, field_h)
            input_search.move(fx, fy + field_h + field_gap)
            input_search.resize(form_col_w, field_h)

            input_secret.move(form_right_x, fy)
            input_secret.resize(form_col_w, field_h)
            profile_dd.move(form_right_x, fy + field_h + field_gap)
            profile_dd.resize(form_col_w, field_h)

            form_summary.visible = False
            form_summary.move(fx, fy)
            form_summary.resize(0, 0)
        else:
            input_search.placeholder = "Find command or row"
            lbl_name.visible = True
            lbl_search.visible = True
            lbl_secret.visible = True
            lbl_profile.visible = True
            lbl_name.move(fx, fy)
            input_name.move(fx, fy + label_to_control)
            input_name.resize(fw, field_h)
            lbl_search.move(fx, fy + form_step)
            input_search.move(fx, fy + form_step + label_to_control)
            input_search.resize(fw, field_h)
            lbl_secret.move(fx, fy + form_step * 2)
            input_secret.move(fx, fy + form_step * 2 + label_to_control)
            input_secret.resize(fw, field_h)
            lbl_profile.move(fx, fy + form_step * 3)
            profile_dd.move(fx, fy + form_step * 3 + label_to_control)
            profile_dd.resize(fw, field_h)
            form_bottom = form_card.y + form_card.h - _ui_px(14, 8)
            form_summary_y = profile_dd.y + field_h + _ui_px(12, 8)
            form_summary_h = max(_ui_px(54, 38), form_bottom - form_summary_y)
            form_summary.visible = True
            form_summary.move(fx, form_summary_y)
            form_summary.resize(fw, form_summary_h)

        cx, cy, cw, ch = choices_card.content_rect()
        preset_list_y = cy + label_to_control
        if inputs_compact_split:
            lbl_preset.visible = False
            preset_list_y = cy
            compact_apply_w = min(cw, max(_ui_px(156, 112), control_h * 2))
            btn_apply_preset.move(cx + cw - compact_apply_w, choices_card.y + choices_card.h - _ui_px(14 if compact_720 else 20, 10 if compact_720 else 14) - control_h)
            btn_apply_preset.resize(compact_apply_w, control_h)
        else:
            lbl_preset.visible = True
            lbl_preset.move(cx, cy)
            btn_apply_preset.move(cx, choices_card.y + choices_card.h - _ui_px(20, 14) - control_h)
            btn_apply_preset.resize(min(cw, max(_ui_px(196, 136), control_h * 3)), control_h)
        preset_list.move(cx, preset_list_y)
        if inputs_compact_split:
            preset_summary.visible = False
            preset_summary.move(cx, preset_list_y)
            preset_summary.resize(0, 0)
            preset_list.resize(cw, max(_ui_px(120 if compact_720 else 112, 84 if compact_720 else 76), btn_apply_preset.y - _ui_px(12 if compact_720 else 18, 8 if compact_720 else 12) - preset_list_y))
        else:
            preset_list.resize(cw, max(_ui_px(100, 72), ch - (preset_list_y - cy) - _ui_px(104, 68)))
            preset_summary.visible = True
            preset_summary.move(cx, choices_card.y + choices_card.h - _ui_px(100, 64))
            preset_summary.resize(cw, _ui_px(62, 44))

        ex, ey, ew, eh = editor_card.content_rect()
        editor_btn_y = ey
        editor_btn_h = max(_ui_px(26 if inputs_compact_split else 34, 18 if inputs_compact_split else 22), control_h - (_ui_px(10, 6) if inputs_compact_split else 0))
        if inputs_compact_split:
            editor_btn_w = max(_ui_px(96, 72), (ew - btn_gap * 2) // 3)
        else:
            editor_btn_w = max(_ui_px(120, 84), (ew - btn_gap * 2) // 3)
        btn_fill_notes.move(ex, editor_btn_y)
        btn_fill_notes.resize(editor_btn_w, editor_btn_h)
        btn_clear_notes.move(ex + editor_btn_w + btn_gap, editor_btn_y)
        btn_clear_notes.resize(editor_btn_w, editor_btn_h)
        btn_stamp_notes.move(ex + (editor_btn_w + btn_gap) * 2, editor_btn_y)
        btn_stamp_notes.resize(editor_btn_w, editor_btn_h)
        notes_editor_y = editor_btn_y + editor_btn_h + editor_toolbar_gap
        notes_editor.move(ex, notes_editor_y)
        notes_editor_bottom = min(
            editor_card.y + editor_card.h - _ui_px(32 if inputs_compact_split else 20, 20 if inputs_compact_split else 12),
            content_y + content_h - _ui_px(22 if inputs_compact_split else 14, 14 if inputs_compact_split else 10),
        )
        notes_editor.resize(ew, max(1, notes_editor_bottom - notes_editor_y))

        if content_w >= _ui_px(960, 600) or compact_shell_split or ultra_compact:
            left_w = (content_w * (58 if short_data_shell else 62)) // 100
            right_w = content_w - left_w - gap
            top_right_h = max(_ui_px(96 if short_data_shell else 84, 64 if short_data_shell else 56), (content_h - gap) // 2)
            table_card.move(content_x, content_y)
            table_card.resize(left_w, content_h)
            activity_card.move(content_x + left_w + gap, content_y)
            activity_card.resize(right_w, top_right_h)
            detail_card.move(content_x + left_w + gap, content_y + top_right_h + gap)
            detail_card.resize(right_w, content_h - top_right_h - gap)
        else:
            table_h = max(_ui_px(220, 140), (content_h * 50) // 100)
            side_h = (content_h - table_h - gap) // 2
            table_card.move(content_x, content_y)
            table_card.resize(content_w, table_h)
            activity_card.move(content_x, content_y + table_h + gap)
            activity_card.resize(content_w, side_h)
            detail_card.move(content_x, content_y + table_h + gap + side_h + gap)
            detail_card.resize(content_w, content_h - table_h - side_h - gap * 2)

        dx, dy, dw, dh = table_card.content_rect()
        if compact_shell_split or short_data_shell:
            lbl_filter.visible = False
            filter_dd.move(dx, dy)
            filter_dd.resize(dw, control_h)
            ops_table_y = dy + control_h + _ui_px(4, 2)
        else:
            lbl_filter.visible = True
            lbl_filter.move(dx, dy)
            filter_dd.move(dx, dy + label_to_control)
            filter_dd.resize(min(dw, max(_ui_px(196, 136), control_h * 3)), control_h)
            ops_table_y = dy + label_to_control + control_h + _ui_px(10, 6)
        ops_table.move(dx, ops_table_y)
        ops_table.resize(dw, max(_ui_px(120, 84), dh - (ops_table_y - dy)))

        qx, qy, qw, qh = activity_card.content_rect()
        activity_list.move(qx, qy)
        activity_list.resize(qw, qh)

        sx, sy, sw2, sh2 = detail_card.content_rect()
        btn_advance_state.move(sx, detail_card.y + detail_card.h - _ui_px(14, 8) - control_h)
        btn_advance_state.resize(min(sw2, max(_ui_px(156 if short_data_shell else 196, 108 if short_data_shell else 136), control_h * (2 if short_data_shell else 3))), control_h)
        detail_box.move(sx, sy)
        detail_box.resize(sw2, max(_ui_px(72 if short_data_shell else 90, 48 if short_data_shell else 60), btn_advance_state.y - _ui_px(8 if short_data_shell else 10, 4 if short_data_shell else 6) - sy))

        canvas_summary_h = max(gui.sc(16), canvas_summary.h)
        layout_overlay_min_h = _ui_px(96 if short_layout_shell else 84, 64 if short_layout_shell else 56) + control_h
        layout_split = (content_w >= _ui_px(760, 420) and (
            content_w >= _ui_px(960, 520) or content_h < _ui_px(480, 240) or compact_shell_split
        )) or ultra_compact or short_layout_shell
        if layout_split:
            left_w = (content_w * 44) // 100
            right_w = content_w - left_w - gap
            max_top_h = max(_ui_px(132, 88), content_h - layout_overlay_min_h - gap)
            top_h = max(_ui_px(184 if short_layout_shell else 208, 120 if short_layout_shell else 136), (content_h * (52 if short_layout_shell else 58)) // 100)
            top_h = min(max_top_h, top_h)
            groups_card.move(content_x, content_y)
            groups_card.resize(left_w, content_h)
            canvas_card.move(content_x + left_w + gap, content_y)
            canvas_card.resize(right_w, top_h)
            overlay_card.move(content_x + left_w + gap, content_y + top_h + gap)
            overlay_card.resize(right_w, content_h - top_h - gap)
        else:
            if compact_720:
                overlay_h = max(_ui_px(150, 104), control_h + _ui_px(54, 36))
                groups_h = max(_ui_px(170, 116), (content_h * 38) // 100)
                groups_h = min(groups_h, max(_ui_px(148, 102), content_h - overlay_h - gap * 2 - _ui_px(88, 60)))
                canvas_h = max(_ui_px(88, 60), content_h - groups_h - overlay_h - gap * 2)
                groups_card.move(content_x, content_y)
                groups_card.resize(content_w, groups_h)
                canvas_card.move(content_x, content_y + groups_h + gap)
                canvas_card.resize(content_w, canvas_h)
                overlay_card.move(content_x, content_y + groups_h + gap + canvas_h + gap)
                overlay_card.resize(content_w, content_h - groups_h - canvas_h - gap * 2)
            else:
                each_h = (content_h - gap * 2) // 3
                groups_card.move(content_x, content_y)
                groups_card.resize(content_w, each_h)
                canvas_card.move(content_x, content_y + each_h + gap)
                canvas_card.resize(content_w, each_h)
                overlay_card.move(content_x, content_y + each_h * 2 + gap * 2)
                overlay_card.resize(content_w, content_h - each_h * 2 - gap * 2)

        gx, gy, gw, gh = groups_card.content_rect()
        group_gap = _ui_px(10, 6)
        group_side_by_side = (not compact_720 and (compact_shell_split or gw >= _ui_px(360, 232))) or (compact_720 and gw >= _ui_px(760, 480) and gh >= _ui_px(228, 152))
        if group_side_by_side:
            panel_w = (gw - group_gap) // 2
            group_panel_a.move(gx, gy)
            group_panel_a.resize(panel_w, gh)
            group_panel_b.move(gx + panel_w + group_gap, gy)
            group_panel_b.resize(gw - panel_w - group_gap, gh)
        else:
            panel_h = (gh - group_gap) // 2
            group_panel_a.move(gx, gy)
            group_panel_a.resize(gw, panel_h)
            group_panel_b.move(gx, gy + panel_h + group_gap)
            group_panel_b.resize(gw, gh - panel_h - group_gap)

        group_panel_compact = compact_720 or compact_h or short_layout_shell or min(group_panel_a.h, group_panel_b.h) < _ui_px(164, 116)
        group_inner_pad = _ui_px(10 if group_panel_compact else 12, 6 if group_panel_compact else 8)
        group_option_gap = max(_ui_px(4, 3), option_gap - _ui_px(2, 1)) if group_panel_compact else option_gap
        group_summary_gap = _ui_px(6, 4) if group_panel_compact else _ui_px(10, 6)
        group_inner_w_a = max(1, group_panel_a.w - group_inner_pad * 2)
        group_inner_w_b = max(1, group_panel_b.w - group_inner_pad * 2)
        group_control_w = max(_ui_px(96 if group_panel_compact else 120, 64 if group_panel_compact else 80), min(group_inner_w_a, group_inner_w_b))
        group_x_a = group_panel_a.x + group_inner_pad
        group_x_b = group_panel_b.x + group_inner_pad
        group_y_a = group_panel_a.y + group_inner_pad
        group_y_b = group_panel_b.y + group_inner_pad
        gp_min_btn_w = max(
            _ui_px(60 if group_panel_compact else 108, 42 if group_panel_compact else 80),
            control_h + _ui_px(2 if group_panel_compact else 12, 1 if group_panel_compact else 8),
        )
        gp_cols, gp_btn_w, gp_row_gap, gp_block_h = _button_grid_metrics(2, group_control_w, btn_gap, gp_min_btn_w, 2, control_h)
        gp_a_summary.visible = not group_panel_compact
        gp_b_summary.visible = not group_panel_compact

        gp_a_title.visible = not group_panel_compact
        if group_panel_compact:
            gp_a_cb.visible = False
            compact_group_btn_y_a = group_panel_a.y + group_panel_a.h - group_inner_pad - gp_block_h
            gp_a_dd.move(group_x_a, group_y_a)
            gp_a_dd.resize(group_control_w, control_h)
            gp_a_btn_y = compact_group_btn_y_a
            gp_a_summary.move(group_x_a, gp_a_btn_y)
            gp_a_summary.resize(0, 0)
        else:
            gp_a_cb.visible = True
            gp_a_title.move(group_x_a, group_y_a)
            gp_a_dd.move(group_x_a, group_y_a + label_to_control)
            gp_a_dd.resize(group_control_w, control_h)
            gp_a_cb.move(group_x_a, group_y_a + label_to_control + control_h + group_option_gap)
            gp_a_summary_y = gp_a_cb.y + option_h + group_summary_gap
            gp_a_summary.move(group_x_a, gp_a_summary_y)
            gp_a_btn_y = group_panel_a.y + group_panel_a.h - _ui_px(12 if group_panel_compact else 14, 8) - gp_block_h
            gp_a_summary_h = max(_ui_px(58, 40), gp_a_btn_y - gp_a_summary_y - group_summary_gap)
            if desktop_mode or wide_layout:
                gp_a_summary_h = _summary_target_height(gp_a_summary, gp_a_summary_h, _ui_px(128, 88))
            gp_a_summary.resize(group_control_w, gp_a_summary_h)
        _place_button_grid([gp_a_btn_preview, gp_a_btn_apply], group_x_a, gp_a_btn_y, gp_btn_w, gp_cols, btn_gap, gp_row_gap, control_h)

        gp_b_title.visible = not group_panel_compact
        if group_panel_compact:
            gp_b_cb.visible = False
            compact_group_btn_y_b = group_panel_b.y + group_panel_b.h - group_inner_pad - gp_block_h
            gp_b_input.move(group_x_b, group_y_b)
            gp_b_input.resize(group_control_w, control_h)
            gp_b_btn_y = compact_group_btn_y_b
            gp_b_summary.move(group_x_b, gp_b_btn_y)
            gp_b_summary.resize(0, 0)
        else:
            gp_b_cb.visible = True
            gp_b_title.move(group_x_b, group_y_b)
            gp_b_input.move(group_x_b, group_y_b + label_to_control)
            gp_b_input.resize(group_control_w, control_h)
            gp_b_cb.move(group_x_b, group_y_b + label_to_control + control_h + group_option_gap)
            gp_b_summary_y = gp_b_cb.y + option_h + group_summary_gap
            gp_b_summary.move(group_x_b, gp_b_summary_y)
            gp_b_btn_y = group_panel_b.y + group_panel_b.h - _ui_px(12 if group_panel_compact else 14, 8) - gp_block_h
            gp_b_summary_h = max(_ui_px(58, 40), gp_b_btn_y - gp_b_summary_y - group_summary_gap)
            if desktop_mode or wide_layout:
                gp_b_summary_h = _summary_target_height(gp_b_summary, gp_b_summary_h, _ui_px(128, 88))
            gp_b_summary.resize(group_control_w, gp_b_summary_h)
        _place_button_grid([gp_b_btn_sync, gp_b_btn_clear], group_x_b, gp_b_btn_y, gp_btn_w, gp_cols, btn_gap, gp_row_gap, control_h)

        cx, cy, cw, ch = canvas_card.content_rect()
        canvas_widget.move(cx, cy)
        canvas_summary.visible = False
        canvas_widget.resize(cw, max(1, ch))

        ox, oy, ow, oh = overlay_card.content_rect()
        overlay_summary.move(ox, oy)
        overlay_compact = compact_720 or short_layout_shell
        overlay_target_cols = 2 if overlay_compact else 3
        overlay_cols, overlay_btn_w, overlay_row_gap, overlay_block_h = _button_grid_metrics(3, ow, btn_gap, max(_ui_px(84 if overlay_compact else 108, 60 if overlay_compact else 80), control_h * 2), overlay_target_cols, control_h)
        if overlay_compact:
            overlay_summary.visible = False
            overlay_summary.resize(0, 0)
            overlay_btn_y = overlay_card.y + overlay_card.h - _ui_px(10, 6) - overlay_block_h
        else:
            overlay_summary.visible = True
            overlay_btn_y = overlay_card.y + overlay_card.h - _ui_px(14, 8) - overlay_block_h
            overlay_summary_h = max(1, overlay_btn_y - oy - _ui_px(12, 8))
            if desktop_mode or wide_layout:
                overlay_summary_h = _summary_target_height(overlay_summary, overlay_summary_h, _ui_px(156, 108))
            overlay_summary.resize(ow, overlay_summary_h)
        _place_button_grid([btn_overlay_dialog, btn_overlay_toast, btn_overlay_reset], ox, overlay_btn_y, overlay_btn_w, overlay_cols, btn_gap, overlay_row_gap, control_h)

        if (desktop_mode or wide_layout) and layout_split:
            card_bottom_pad = _ui_px(18, 12)

            overlay_btn_y = overlay_summary.y + overlay_summary.h + _ui_px(12, 8)
            _place_button_grid([btn_overlay_dialog, btn_overlay_toast, btn_overlay_reset], ox, overlay_btn_y, overlay_btn_w, overlay_cols, btn_gap, overlay_row_gap, control_h)
            overlay_target_h = _content_driven_card_height(
                overlay_card,
                card_bottom_pad,
                overlay_card.header_height() + card_top_chrome + _ui_px(84, 56)
            )

            gp_a_btn_y = gp_a_summary.y + gp_a_summary.h + group_summary_gap
            _place_button_grid([gp_a_btn_preview, gp_a_btn_apply], group_x_a, gp_a_btn_y, gp_btn_w, gp_cols, btn_gap, gp_row_gap, control_h)
            group_panel_a.resize(group_panel_a.w, gp_a_btn_y + gp_block_h - group_panel_a.y + group_inner_pad)

            gp_b_btn_y = gp_b_summary.y + gp_b_summary.h + group_summary_gap
            _place_button_grid([gp_b_btn_sync, gp_b_btn_clear], group_x_b, gp_b_btn_y, gp_btn_w, gp_cols, btn_gap, gp_row_gap, control_h)
            group_panel_b.resize(group_panel_b.w, gp_b_btn_y + gp_block_h - group_panel_b.y + group_inner_pad)

            if not group_side_by_side:
                group_panel_b.move(group_panel_b.x, group_panel_a.y + group_panel_a.h + group_gap)

            groups_target_h = _content_driven_card_height(
                groups_card,
                card_bottom_pad,
                groups_card.header_height() + card_top_chrome + _ui_px(200, 140)
            )

            canvas_target_h = _content_driven_card_height(
                canvas_card,
                card_bottom_pad,
                canvas_card.header_height() + card_top_chrome + _ui_px(100, 60)
            )

            layout_left_h = groups_target_h
            layout_right_h = canvas_target_h + gap + overlay_target_h
            layout_card_h = min(content_h, max(layout_left_h, layout_right_h))

            groups_card.resize(groups_card.w, layout_card_h)
            canvas_card.resize(canvas_card.w, canvas_target_h)
            overlay_card.move(overlay_card.x, canvas_card.y + canvas_card.h + gap)
            overlay_card.resize(overlay_card.w, layout_card_h - canvas_target_h - gap)

        ctl.refresh()
        app.invalidate()

    try:
        app.set_screen_resize_handler(lambda _sw, _sh, _old_sw, _old_sh: relayout())
    except Exception:
        pass

    def pulse(_timer):
        # Only animate while the Controls tab (the one showing the bars) is
        # active: the pulse fires ~every loop step and previously burned
        # Python + partial redraws on the three tabs where the bars are not
        # even visible.
        # Pause while a modal dialog is open: the bars sit UNDER the dialog,
        # so animating them is invisible work and risks the redraw machinery
        # repainting them over the modal on any edge case. (Toasts are
        # non-modal and transient — don't pause for them.)
        if state.get("dialog") is not None:
            return False
        if cb_autopulse.checked and state["current_tab"] == "Controls":
            next_value = int(throttle_slider.value) + state["pulse_dir"]
            if next_value >= 100:
                next_value = 100
                state["pulse_dir"] = -1
            elif next_value <= 0:
                next_value = 0
                state["pulse_dir"] = 1
            throttle_slider.value = next_value
            progress_bar.value = next_value
            # Animate the BARS every tick — they're cheap to repaint. The two
            # text summaries dominate redraw cost (RDBG/FRAMETIME showed the
            # redraw_widgets partial path at ~73ms/frame = re-rendering their
            # multi-line text), and they don't need per-frame updates. Refresh
            # them ~1x/sec so the bars stay smooth instead of being pinned to the
            # summary render time. Smaller step (+/-1) keeps the now-faster sweep
            # smooth rather than jumpy.
            redraw_list = [progress_bar, throttle_slider]
            pc = state.get("pulse_count", 0) + 1
            state["pulse_count"] = pc
            if pc % 30 == 0:
                refresh_action_summary()
                redraw_list.append(action_summary)
                redraw_list.append(tuning_summary)
            # Damage-tracked redraw: only the changed widgets re-render (~ms)
            # instead of the whole dashboard. Pure software; falls back to a full
            # redraw only if an overlay is open.
            app.redraw_widgets(redraw_list)
        # Return False: we already did a targeted partial redraw above, so the
        # event loop must NOT also trigger a full-screen redraw (that caused the
        # duplicated/janky animation + the 0.5s full redraw every tick).
        return False

    menu.add_menu("Demo", ["Reset widgets", "Show toast", "Open dialog", "Exit"], callback=lambda _m, _i, label: (reset_demo(True) if label == "Reset widgets" else perform_action("Menu toast", "info", toast_only=True) if label == "Show toast" else open_demo_dialog() if label == "Open dialog" else app.stop()))
    menu.add_menu("Density", ["Balanced", "Dense", "Touch"], callback=lambda _m, _i, label: (set_density(label), relayout(), refresh_action_summary(), sync_status(), refresh_header(), push_activity("Density set: " + label, kind="info")))

    print("WD: phase 4 - init sequence")
    state["booting"] = True
    set_density(default_density)
    print("WD: phase 4a - reset_demo")
    reset_demo(False)
    print("WD: phase 4b - refresh")
    refresh_form_summary()
    refresh_preset_summary()
    refresh_chart_summary()
    refresh_action_summary()
    sync_status()
    refresh_header()
    print("WD: phase 4c - relayout")
    relayout()
    state["booting"] = False

    print("WD: phase 5 - timers/shortcuts")
    # Pace the animation to the MONITOR's refresh rate (EDID-derived): one
    # update per displayed frame, no faster than the panel can show. On a
    # 60 Hz panel that's ~16 ms, on 30 Hz ~33 ms — the present cap already
    # throttles rendering to the same rate, so a faster timer only burned CPU
    # redrawing frames the panel never displayed.
    app.add_timer(gui.Timer(gui.frame_interval_ms(), pulse, repeat=True))
    app.add_shortcut(gui.KEY_Q, lambda _btn=None: app.stop(), ctrl=True)
    app.add_shortcut(gui.KEY_ESC, lambda _btn=None: app.stop())

    app._widget_demo_probe = {
        "tabs": tabs,
        "tab_names": ["Controls", "Inputs", "Data", "Layout"],
        "widgets": {
            "btn_primary": btn_primary,
            "surface_dd": surface_dd,
            "cb_autopulse": cb_autopulse,
            "cb_toasts": cb_toasts,
            "profile_dd": profile_dd,
            "form_summary": form_summary,
            "preset_list": preset_list,
            "btn_apply_preset": btn_apply_preset,
            "btn_stamp_notes": btn_stamp_notes,
            "notes_editor": notes_editor,
            "input_name": input_name,
            "ops_table": ops_table,
            "activity_list": activity_list,
            "detail_box": detail_box,
            "btn_advance_state": btn_advance_state,
            "gp_a_btn_apply": gp_a_btn_apply,
            "canvas_widget": canvas_widget,
            "btn_overlay_dialog": btn_overlay_dialog,
        },
        "actions": {
            "reset_demo": reset_demo,
        },
    }

    if test_hook is not None:
        return test_hook(app, state, relayout)

    if WIDGET_RUNTIME_AUTOSTOP_MS is not None:
        stop_after_ms = int(WIDGET_RUNTIME_AUTOSTOP_MS)
        WIDGET_RUNTIME_AUTOSTOP_MS = None

        def _stop_runtime(_timer):
            app.stop()
            return False

        app.add_timer(gui.Timer(stop_after_ms, _stop_runtime, repeat=False))

    print("WD: phase 6 - app.run()")
    print("WD: phase 6a - starting redraw")
    app.redraw()
    print("WD: phase 6b - redraw OK, entering loop")
    app.run()
