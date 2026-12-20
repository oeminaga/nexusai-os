# `display` — screen size, mode changes and the HDMI output mode

- **Source:** `micropython_port/display.py`
- **Import:** `import display`
- **Native FFI:** `_display`
- **Category:** Multimedia

## Overview

What the screen is now, a way to notice that it changed, and the HDMI output
mode: the modes the monitor offers and switching between them. The same
operations as the console's `hdmi modes` and `hdmi mode <policy>`.

The mode list and switching need the RK3588 native HDMI output (Orange Pi
5B / 5 Plus / 5 Ultra / AI Station builds); elsewhere they raise
`OSError(ENODEV)`. `size()`, `refresh()` and `generation()` work on every
build.

A mode set here lasts until reboot. The mode at boot is set with
`make flash HDMI_MODE=auto|max|preferred|<W>x<H>[@<Hz>]`.

## Functions

### `size()`

- **Returns:** `(width, height)` of the screen now.

### `refresh()`

- **Returns:** the refresh rate in Hz, `0` when not known.

### `generation()`

- **Returns:** an `int` that changes every time the display mode changes: a
  new monitor, `set_mode()`, the console's `hdmi mode`, `camera stream`
  switching the screen to the input's resolution.

### `changed(since)`

- **Returns:** `True` when the display mode changed after `generation()`
  returned `since`.

GUI windows (`ui`, the window manager) are laid out again for a new size by
themselves. A script that draws on the screen directly checks it:

```python
import display
gen = display.generation()
while True:
    if display.changed(gen):
        gen = display.generation()
        w, h = display.size()
        # lay the screen out again for w x h
    ...
```

### `link()`

- **Returns:** `{'version': 'HDMI 2.0', 'max_pixclk_khz': 600000,
  'scrambling': True}` — the link the monitor speaks and the highest pixel
  clock this output drives on it.
- **Errors:** `OSError(ENODEV)` without a native HDMI output;
  `OSError(EIO)` when the monitor's EDID does not answer.

### `modes()`

- **Returns:** a `list` of `dict`, one per progressive mode the monitor's
  EDID lists:

  | Key | Meaning |
  | --- | --- |
  | `width`, `height`, `hz` | the mode |
  | `pixclk_khz` | its pixel clock |
  | `vic` | CEA video code, `0` = the monitor's own timing |
  | `usable` | `'ok'`, `'too fast for this link'`, `'larger than 3840x2160'` or `'too small'` |
  | `preferred` | the monitor's own choice |
  | `now` | on the screen now |
  | `max` | what `set_mode('max')` picks |
  | `preferred_pick` | what `set_mode('preferred')` picks |

- **Errors:** as `link()`.

### `mode()`

- **Returns:** `{'width', 'height', 'hz', 'policy'}` for the screen now;
  `policy` is `None` without a native HDMI output.

### `policy()`

- **Returns:** the HDMI output mode policy: `'auto'` (the default: 4K when
  the monitor offers it, else its own choice), `'max'`, `'preferred'` or
  `'<W>x<H>[@<Hz>]'`.
- **Errors:** `OSError(ENODEV)` without a native HDMI output.

### `set_mode(policy)`

- **Parameters:** `policy` — `'auto'` (4K when the monitor and the link take
  it, else the monitor's own choice), `'max'` (the largest mode the monitor and the
  link take), `'preferred'` (the monitor's own choice), `'1080p'`, `'4k'`
  or `'<W>x<H>[@<Hz>]'`, e.g. `'1920x1080@60'`.
- **Returns:** `True`.
- **Errors:** `TypeError` for a non-`str`; `ValueError` for text that is not a
  policy; `OSError(EIO)` when the screen did not take the mode (the previous
  mode is kept); `OSError(EPERM)` for a script acting for the agent;
  `OSError(ENODEV)` without a native HDMI output.
- The screen goes dark for a moment. A live mode switch on the board is
  not yet verified; the mode set at boot is.

```python
import display
for m in display.modes():
    if m['usable'] == 'ok':
        print(m['width'], m['height'], m['hz'], '<- now' if m['now'] else '')
display.set_mode('1920x1080@60')
print(display.mode())
```

## Second screen

The Orange Pi 5 Plus has two HDMI outputs. The second one shows nothing, a
copy of the main screen (`mirror`), or a picture of its own (`extend`) that a
script draws. The extended display is not part of the desktop: windows, the
pointer and the console stay on the main screen. Mirror and extend both run at the
monitor's own preferred mode (at most 3840x2160; 1920x1080 at 60 Hz when its
EDID cannot be read), and the extended picture is that size. Not yet run on
a board.

There are two ways to draw on it; use one at a time, because a GUI present
replaces the whole picture:

- `display.screen(1)` below: plain fills, pictures and text.
- The GUI toolkit: while the output is an extended display it is display 1,
  so `gui.screen_count()` returns 2 and `gui.App(display=1)` runs a toolkit
  app there. `_gui.set_display(1)` sends other drawing (NXUI, the software
  OpenGL ES present) to it. The pointer is drawn on the main screen only, and
  the accelerated paths (video overlay, camera direct path, GPU present) stay
  on the main screen.

### `second(mode=None)`

- **Parameters:** `mode` — `'off'`, `'mirror'` or `'extend'`; omit to only read.
- **Returns:** the mode now, as one of those words.
- **Errors:** `ValueError` for another word; `OSError(ENODEV)` on a board
  without a second HDMI output; `OSError(EIO)` when the switch did not
  complete (usually no monitor; the console's `hdmi1 status` says why);
  `OSError(EPERM)` for a script acting for the agent.
- Lasts until reboot. The console verb is `hdmi1 mirror|extend|off|status`.

### `screens()`

- **Returns:** `2` while the second output is an extended display, else `1`.

### `screen(n=1)`

- **Returns:** the `Screen` of the extended display. `n` must be `1`.
- **Errors:** `ValueError` for another `n`; `OSError(ENODEV)` without a second
  output; `OSError(ENXIO)` when it is not an extended display now.

### `Screen`

Colours are `0xRRGGBB`. Draw calls go to a hidden picture and are clipped to
the screen; `flip()` shows them. After a flip the hidden picture is a copy of
what is shown, so only what changed needs redrawing. Every call raises
`OSError(ENXIO)` once the output is no longer an extended display.

| Method | What it does |
|---|---|
| `size()` | `(width, height)` of the picture = the monitor's mode, e.g. `(2560, 1440)` |
| `clear(color=0)` | Fill the whole screen. |
| `fill(x, y, w, h, color)` | Fill a rectangle. |
| `blit(data, w, h, x=0, y=0, fmt='rgb')` | Copy a picture 1:1. `fmt`: `'rgb'`, `'bgr'` (camera frames), `'xrgb'` (4 bytes B, G, R, x), `'gray'`. `ValueError` when `data` is shorter than the picture. |
| `show(data, w, h, fmt='rgb')` | The picture as large as the screen allows, shape kept, black bars. |
| `text(x, y, text, color=0xFFFFFF, scale=1)` | Builtin 8x16 font, enlarged `scale` (1..16) times. Returns the x after the text. |
| `flip()` | Show what was drawn. Waits for the frame boundary (up to 40 ms). |

```python
import display
display.second('extend')
scr = display.screen(1)
scr.clear(0x101018)
scr.text(40, 40, 'Room 3', scale=6)
scr.flip()
```

## See also

- [`camera`](camera.md) — `stream()`, `fit()`, `follow()`, `direct()`.
- [`gui`](gui.md) and [`ui`](ui.md) — windows follow a new screen size.
