"""barcode — QR, Code 128, EAN-13, UPC-A and Data Matrix on the display.

    import barcode
    barcode.show('qr', 'https://example.org/p?id=7', 'Patient 7')  # full screen, ESC closes
    barcode.draw('code128', 'LOT 42', x, y, w, h)    # into a box, centred
    sym = barcode.encode('datamatrix', 'SN-0042')    # module matrix only
    sym.width, sym.height, sym.get(x, y)

Formats: 'qr', 'code128', 'ean13', 'upca', 'datamatrix' ('dm' is an alias).
EAN-13 takes 12 digits (check digit added) or 13 (check verified); UPC-A
takes 11 or 12.  Errors raise ValueError('<code>: <message>') with code
one of unknown-format, empty, too-long, bad-char, bad-length,
bad-check-digit, too-small.

The encoders run in the kernel (src/kernel/barcode.rs, verified against a
reference decoder); symbols are always dark on light, at a whole number of
pixels per module with the required quiet zone, so phones and lab scanners
read them.  Inside an NXUI document use the `barcode` widget instead.
"""
import _gui

FORMATS = ('qr', 'code128', 'ean13', 'upca', 'datamatrix')

_ESC = 1
_WHITE = 0xFFFFFFFF
_BLACK = 0xFF000000
_GRAY = 0xFF606060


class Symbol:
    """An encoded symbol: `width` x `height` modules (`height` is 1 for the
    linear formats), `quiet` modules of required margin, and `text` — the
    human-readable line printed under a linear code."""

    def __init__(self, fmt, data):
        w, h, q, text, modules = _gui.barcode_matrix(fmt, data)
        self.format = fmt
        self.width = w
        self.height = h
        self.quiet = q
        self.text = text
        self._m = modules

    def get(self, x, y):
        """True when module (x, y) is dark; out of range reads light."""
        if 0 <= x < self.width and 0 <= y < self.height:
            return self._m[y * self.width + x] == 1
        return False

    def rows(self):
        """The matrix as a list of strings of '1'/'0', one per row."""
        w = self.width
        return [''.join('1' if self._m[y * w + x] else '0' for x in range(w))
                for y in range(self.height)]


def encode(fmt, data):
    """Encode without drawing."""
    return Symbol(fmt, data)


def draw(fmt, data, x, y, w, h):
    """Draw centred in the box (x, y, w, h).  Call between
    _gui.begin_frame()/_gui.end_frame() when drawing a frame yourself."""
    _gui.draw_barcode(x, y, w, h, fmt, data)


def show(fmt, data, caption=None, wait=True):
    """Fill the screen with the symbol (and an optional caption) on white.
    With wait=True, block until ESC (or any key) and return; the caller
    redraws its own screen afterwards.  A key already down when it opens
    does not count until it is let go and pressed again (2026-12-22)."""
    if wait:
        _gui.keys_at_open(True)
    sw = _gui.screen_w()
    sh = _gui.screen_h()
    _gui.begin_frame()
    _gui.clear(_WHITE)
    top = 24
    if caption:
        cw = _gui.text_width(caption, 3)
        _gui.draw_text(max(0, (sw - cw) // 2), top, caption, _BLACK, 0, 3)
        top += 72
    hint = 'ESC to close'
    hw = _gui.text_width(hint, 2)
    bottom = 56
    avail_h = sh - top - bottom
    if fmt in ('qr', 'datamatrix', 'dm'):
        side = min(sw - 64, avail_h)
        box = ((sw - side) // 2, top, side, side)
    else:
        bw = sw * 3 // 4
        bh = min(avail_h, sh // 3)
        box = ((sw - bw) // 2, top + (avail_h - bh) // 2, bw, bh)
    try:
        _gui.draw_barcode(box[0], box[1], box[2], box[3], fmt, data)
    finally:
        if wait:
            _gui.draw_text(max(0, (sw - hw) // 2), sh - 40, hint, _GRAY, 0, 2)
        _gui.end_frame()
    if not wait:
        return
    while True:
        ev = _gui.pop_key()
        if ev is not None and ev[1]:
            return
        _gui.idle_wait(50, 0, 0, 0)


def scan(frame, width, height, channels=3):
    """Read a code from one camera frame (2026-11-30).

    `frame` is the packed RGB888 bytes `camera.VideoCapture.read()` returns
    (`channels=3`) or gray bytes (`channels=1`).  Returns `None` when this
    frame holds no readable code (normal: call again with the next frame) or
    `(format, text)` with format one of 'code128', 'ean13', 'upca', 'qr'.
    Data Matrix cannot be read yet; a QR code must be roughly square to the
    camera and dark on light.  A wrong frame size raises ValueError."""
    return _gui.scan_barcode(frame, width, height, channels)
