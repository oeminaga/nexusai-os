# `barcode` — barcodes on the display

QR Code, Code 128, EAN-13, UPC-A and Data Matrix (ECC 200).  Encoding runs in
the kernel (`src/kernel/barcode.rs`); every symbol it produces is checked
against a reference decoder (zxing-cpp, `tools/barcode_check.py`) and pinned by
host tests.  Symbols are always drawn dark on light, at a whole number of
pixels per module, with the quiet zone the format requires.

```python
import barcode

barcode.show('qr', 'https://example.org/p?id=7', 'Patient 7')  # full screen; any key closes
barcode.draw('code128', 'LOT 42', 100, 100, 600, 160)           # into a box, centred
sym = barcode.encode('datamatrix', 'SN-0042')                   # matrix only
print(sym.width, sym.height, sym.get(0, 0))
```

Inside an NXUI GUI use the `barcode` widget instead (see `docs/gui/nxui.md`):

```
barcode #tag "Patient" format=qr value="ID-0042" h=200
```

## Formats

| Name | Kind | Accepts |
|---|---|---|
| `qr` | 2D | any bytes, up to 512 (level M, version 1–40, numeric/alphanumeric/byte mode chosen automatically) |
| `code128` | linear | printable ASCII (space to `~`); digit runs are packed |
| `ean13` | linear | 12 digits (check digit added) or 13 (check digit verified) |
| `upca` | linear | 11 digits or 12 (check digit verified) |
| `datamatrix` (`dm`) | 2D | any bytes; square 10×10 to 48×48 (up to 174 codewords) |

A wrong check digit is an error, never corrected: a label that scans as a
different product is worse than no label.

## Functions

### `show(fmt, data, caption=None, wait=True)`
Clear the screen to white, draw the symbol as large as it fits (2D: square;
linear: three quarters of the width), an optional `caption` above it, and
"ESC to close" below.  With `wait=True` it blocks until a key is pressed; a key
already held when it opens does not count until it is pressed again.  The caller
redraws its own screen afterwards.

### `draw(fmt, data, x, y, w, h)`
Draw centred in the box.  Paints a light ground under the symbol and its quiet
zone only.  When you draw a frame yourself, call it between `_gui.begin_frame()`
and `_gui.end_frame()`.

### `encode(fmt, data) -> Symbol`
Encode without drawing.  `Symbol` attributes:

| Attribute | Meaning |
|---|---|
| `format` | the format name |
| `width`, `height` | modules (`height` is 1 for linear formats) |
| `quiet` | required margin, in modules, on every side |
| `text` | human-readable line for linear formats (EAN/UPC with check digit) |
| `get(x, y)` | `True` when module (x, y) is dark |
| `rows()` | list of `'1'/'0'` strings, one per row |

### `scan(frame, width, height, channels=3)`
Read a code from one camera frame (2026-11-30).  `frame` is the packed RGB888
bytes `camera.VideoCapture.read()` returns (`channels=3`) or gray bytes
(`channels=1`).  Returns `None` when this frame holds no readable code (normal:
call again with the next frame) or `(format, text)` with format one of
`'code128'`, `'ean13'`, `'upca'`, `'qr'`.  Data Matrix cannot be read yet; a QR
code must be roughly square to the camera and dark on light.  A wrong frame
size raises `ValueError`.

### `FORMATS`
`('qr', 'code128', 'ean13', 'upca', 'datamatrix')`

## Errors

`ValueError('<code>: <message>')`, where `<code>` is one of:
`unknown-format`, `empty`, `too-long`, `bad-char`, `bad-length`,
`bad-check-digit`, `too-small` (the box is smaller than one pixel per module).

## Console

`barcode <qr|code128|ean13|upca|datamatrix> <text>` prints a half-block preview
on the serial console (phones can scan it from the terminal) and shows the
symbol full screen until a key is pressed.

## Native layer

`_gui.draw_barcode(x, y, w, h, fmt, data)`, `_gui.barcode_matrix(fmt, data)`
→ `(width, height, quiet, text, modules_bytes)`,
`_gui.scan_barcode(frame, width, height, channels)`, and
`_gui.ui_draw_barcode(handle, id)` (used by `ui.py`'s Python renderer).
