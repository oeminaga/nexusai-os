# display.py — the screen and the HDMI output mode (2026-12-17)
#
# Wraps the _display native module.
#
#   import display
#
#   display.size()            # (3840, 2160)
#   display.refresh()         # 60
#   for m in display.modes():  # what the monitor offers
#       print(m['width'], m['height'], m['hz'], m['usable'], m['now'])
#   display.set_mode('1920x1080@60')   # or 'auto', 'max', 'preferred', '4k'
#
#   gen = display.generation()
#   ...
#   if display.changed(gen):  # the monitor or the mode changed
#       w, h = display.size()  # lay the screen out again
#
# The second HDMI output (Orange Pi 5 Plus) as a screen of its own:
#
#   display.second('extend')           # or 'mirror', 'off'; the operator's
#   scr = display.screen(1)            # the monitor's own size, not on the desktop
#   scr.clear(0x101018)
#   scr.text(40, 40, 'Waiting room', 0xFFFFFF, scale=4)
#   scr.show(frame, 1280, 720, 'bgr')  # a camera frame, fitted
#   scr.flip()                         # nothing shows before this
#
# A mode set here lasts until reboot, like the console's `hdmi mode`; the
# boot mode is baked with `make flash HDMI_MODE=...`.

try:
    import _display as _disp
    _HAS_NATIVE = True
except ImportError:
    _disp = None
    _HAS_NATIVE = False

LINKS = ('DVI', 'HDMI 1.4', 'HDMI 2.0')
USABLE = ('ok', 'too fast for this link', 'larger than 3840x2160', 'too small')


def _require_native():
    if not _HAS_NATIVE:
        raise ImportError("_display native module not available on this host")


def size():
    """``(width, height)`` of the screen now."""
    _require_native()
    w, h, _hz, _gen = _disp.info()
    return (w, h)


def refresh():
    """Refresh rate of the screen now in Hz, 0 when not known."""
    _require_native()
    return _disp.info()[2]


def generation():
    """A number that changes every time the display mode changes (a new
    monitor, ``set_mode``, the console's ``hdmi mode``).  Keep it and pass
    it to ``changed()``."""
    _require_native()
    return _disp.info()[3]


def changed(since):
    """True when the display mode changed after ``generation()`` returned
    ``since``."""
    return generation() != since


def link():
    """What the HDMI monitor's link offers: ``{'version': 'HDMI 2.0',
    'max_pixclk_khz': 594000, 'scrambling': True}``.  Raises
    OSError(ENODEV) when this build has no native HDMI output and
    OSError(EIO) when the monitor's EDID does not answer."""
    _require_native()
    lk, _rows = _disp.modes()
    return {
        'version': LINKS[lk[0]] if lk[0] < len(LINKS) else str(lk[0]),
        'max_pixclk_khz': lk[1],
        'scrambling': bool(lk[2]),
    }


def modes():
    """Every progressive mode the HDMI monitor's EDID lists, as dicts:
    ``width``, ``height``, ``hz``, ``pixclk_khz``, ``vic`` (0 = the
    monitor's own timing), ``usable`` ('ok' or why this output cannot drive
    it), ``preferred`` (the monitor's own choice), ``now`` (on the screen
    now), ``max`` / ``preferred_pick`` (what those policies pick).  Raises
    OSError(ENODEV) when this build has no native HDMI output and
    OSError(EIO) when the monitor's EDID does not answer."""
    _require_native()
    _lk, rows = _disp.modes()
    out = []
    for w, h, hz, pix, vic, usable, flags in rows:
        out.append({
            'width': w,
            'height': h,
            'hz': hz,
            'pixclk_khz': pix,
            'vic': vic,
            'usable': USABLE[usable] if usable < len(USABLE) else str(usable),
            'preferred': bool(flags & 1),
            'now': bool(flags & 2),
            'max': bool(flags & 4),
            'preferred_pick': bool(flags & 8),
        })
    return out


def mode():
    """The screen now: ``{'width', 'height', 'hz', 'policy'}``; ``policy`` is
    None when this build has no native HDMI output."""
    _require_native()
    w, h, hz, _gen = _disp.info()
    try:
        pol = _disp.policy()
    except OSError:
        pol = None
    return {'width': w, 'height': h, 'hz': hz, 'policy': pol}


def policy():
    """The HDMI output mode policy: 'auto' (the default: 4K when
    the monitor offers it, else its own choice), 'max', 'preferred' or
    'WxH[@Hz]'."""
    _require_native()
    return _disp.policy()


def set_mode(policy):
    """Switch the HDMI output: 'auto' (4K when the monitor and link take
    it, else the monitor's own choice), 'max' (largest mode the monitor and link
    take), 'preferred' (the monitor's own choice), '1080p', '4k' or
    'WxH[@Hz]', e.g. '1920x1080@60'.  Lasts until reboot.  Returns True.

    Raises ValueError for text that is not a policy, OSError(EIO) when the
    screen did not take the mode (the previous mode is kept), OSError(EPERM)
    for a script acting for the agent, OSError(ENODEV) when this build has
    no native HDMI output.  The screen goes dark for a moment; GUI windows
    are laid out again for the new size."""
    _require_native()
    if not isinstance(policy, str):
        raise TypeError("policy must be a str")
    return _disp.set_mode(policy)


# ── second screen (2026-12-18) ───────────────────────────────────────────────

SECOND_MODES = ('off', 'mirror', 'extend')
FORMATS = {'rgb': 0, 'bgr': 1, 'xrgb': 2, 'gray': 3, 'grey': 3}


def second(mode=None):
    """What the second HDMI output shows: 'off', 'mirror' (a copy of the
    main screen) or 'extend' (a screen of its own, see ``screen(1)``).
    With an argument, switch it; lasts until reboot.  Returns the mode now.

    Raises OSError(ENODEV) on a board without a second HDMI output,
    OSError(EIO) when the switch did not complete (no monitor connected is
    the usual reason; the console's ``hdmi1 status`` says why),
    OSError(EPERM) for a script acting for the agent."""
    _require_native()
    if mode is not None:
        if mode not in SECOND_MODES:
            raise ValueError("mode must be 'off', 'mirror' or 'extend'")
        _disp.screen2_set_mode(SECOND_MODES.index(mode))
    return SECOND_MODES[_disp.screen2_info()[0]]


def screens():
    """How many screens a script can draw on: 2 while the second HDMI
    output is an extended display, else 1."""
    _require_native()
    try:
        return 2 if _disp.screen2_info()[0] == 2 else 1
    except OSError:
        return 1


class Screen:
    """The extended display.  Colours are 0xRRGGBB.  Every draw goes to a
    hidden picture; ``flip()`` shows it, and the hidden picture then starts
    as a copy of what is shown, so only what changed needs redrawing.
    Drawing outside the screen is clipped.  Draw calls raise OSError(ENXIO)
    when the output is no longer an extended display."""

    def size(self):
        _mode, w, h = _disp.screen2_info()
        return (w, h)

    def clear(self, color=0):
        w, h = self.size()
        _disp.screen2_fill(0, 0, w, h, color)

    def fill(self, x, y, w, h, color):
        _disp.screen2_fill(x, y, w, h, color)

    def blit(self, data, w, h, x=0, y=0, fmt='rgb'):
        """Copy a ``w`` x ``h`` picture (bytes, row by row) 1:1 with its
        top-left at ``(x, y)``.  ``fmt``: 'rgb', 'bgr' (camera frames),
        'xrgb' (4 bytes B, G, R, x) or 'gray'."""
        _disp.screen2_blit(data, w, h, _fmt(fmt), x, y, False)

    def show(self, data, w, h, fmt='rgb'):
        """Show a picture as large as the screen allows, shape kept,
        black bars around it."""
        _disp.screen2_blit(data, w, h, _fmt(fmt), 0, 0, True)

    def text(self, x, y, text, color=0xFFFFFF, scale=1):
        """Text in the builtin 8x16 font, ``scale`` (1..16) times enlarged.
        Returns the x after the last character."""
        return _disp.screen2_text(text, x, y, color, scale)

    def flip(self):
        _disp.screen2_flip()


def _fmt(name):
    try:
        return FORMATS[name]
    except KeyError:
        raise ValueError("fmt must be 'rgb', 'bgr', 'xrgb' or 'gray'")


def screen(n=1):
    """The screen object of the extended display (``n`` must be 1; screen 0
    is the main screen, drawn with ``gui`` / ``ui``).  Raises
    OSError(ENODEV) on a board without a second HDMI output and
    OSError(ENXIO) when it is not an extended display now - call
    ``second('extend')`` or type ``hdmi1 extend`` first."""
    _require_native()
    if n != 1:
        raise ValueError("screen(1) is the extended display; screen 0 is drawn with gui / ui")
    if _disp.screen2_info()[0] != 2:
        raise OSError(6)
    return Screen()
