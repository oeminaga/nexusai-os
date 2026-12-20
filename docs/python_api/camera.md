# `camera` — OpenCV-compatible camera capture and frame display

- **Source:** `micropython_port/camera.py`
- **Import:** `import camera`
- **Native FFI:** `_camera` (native kernel module; imported as `_cam`)
- **Category:** Multimedia

## Overview

Provides a subset of the OpenCV (`cv2`) camera API — `VideoCapture`, `imshow`,
`imwrite`, `waitKey`, `destroyAllWindows` — backed by the native `_camera`
kernel module. On the Unix test host, where `_camera` is not available, the
module still imports successfully, but any operation that needs the native
backend raises `ImportError`. Capture sources are selected by index or name:
`0`/`"auto"` uses automatic backend selection, `1`/`"hdmi"` (or the aliases
`hdmi-in`, `hdmi_rx`, `hdmirx`) forces the RK3588 HDMI RX backend, and
`2`/`"usb"` (aliases `uvc`, `usb-uvc`, `camera:usb`) forces the USB UVC
capture-dongle backend. The `hdmi-rx` and `usb-uvc` Cargo features are on by
default; the hardware paths activate only on RK3588 builds (`soc-rk3588`),
so on QEMU the auto backend resolves to the animated test pattern. Frames are
returned as packed RGB888 bytes (`width*height*3`). The module also exposes
virtio-gpu 3D probing helpers (used to detect guest-side VirGL submission
support). No Cargo feature-gates appear in this shim itself; capability checks
are runtime `hasattr` probes against the native module so the same shim works
on hosts where newer `_camera` functions are absent.

## Constants and module variables

| Name | Value / Type | Meaning |
| --- | --- | --- |
| `CAP_PROP_FRAME_WIDTH` | `3` (int) | Property ID for capture width (OpenCV-compatible) |
| `CAP_PROP_FRAME_HEIGHT` | `4` (int) | Property ID for capture height |
| `CAP_PROP_FPS` | `5` (int) | Property ID for frame rate |
| `CAP_PROP_POS_FRAMES` | `1` (int) | Property ID for current frame position (declared constant; not handled by `get`) |
| `CAP_PROP_FRAME_COUNT` | `7` (int) | Property ID for total frame count (declared constant; not handled by `get`) |

## Functions

### `imshow(title, frame_data, width=640, height=480, fit=None)`

- **Signature:** `imshow(title, frame_data, width=640, height=480, fit=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `title` | `str` | — | Window title; accepted but **ignored** (bare-metal has no window manager) |
  | `frame_data` | `bytes` (or buffer with `tobytes()`) | — | Packed RGB888 data, at least `width*height*3` bytes |
  | `width` | `int` | `640` | Frame width in pixels |
  | `height` | `int` | `480` | Frame height in pixels |
  | `fit` | `str` or `None` | `None` | `None`: the frame 1:1, centred (a frame larger than the screen is cut). `'contain'`: scaled to the whole screen, whole picture, black bars where the shapes differ. `'cover'`: fills the screen, edges cut off. `'stretch'`: fills the screen, distorted |

- **Returns:** `None`
- **Errors:** Raises `ImportError` if the `_camera` native module is unavailable; `ValueError` for another `fit`.
- FFI bridge to `_cam.display_frame()` (`fit=None`) or `_cam.display_frame_fit()`; accepts MicroPython/NumPy-style buffers via `tobytes()`.
- With a `fit`, the screen is cleared to black once when the placement or the display mode changes.

### `stream(frames=30)`

- **Signature:** `stream(frames=30)`
- **Returns:** `int` — the frames shown.
- **Errors:** `OSError(ENODEV)` when no camera is open; `ValueError` for a negative count.
- The console's `camera stream` from Python: the screen first switches to the
  HDMI input's resolution when the monitor offers it (`follow()`), the
  picture is placed by `fit()`, and the HDMI input at its own size goes
  straight from the receiver to the screen with RGA2 (`direct()`), so a 4K60
  source is shown at the source's rate. A script that copies each frame
  through `read()` and `imshow()` cannot do that: a 4K frame is 24 MB.
- Blocks until `frames` frames were shown; `q` or Ctrl-C at the console ends
  it early. Prints one progress line a second and shows the start logo at the
  end (redraw your own window afterwards). A script acting for the agent
  streams with the screen mode left as it is (no `follow()` switch), the
  same rule as `display.set_mode`.

```python
import camera
cap = camera.open_hdmi()        # the source's own size
print(camera.source())          # (3840, 2160, 60)
camera.fit('cover')             # fill the screen, cut the edges
camera.stream(600)              # ten seconds at 60 fps
cap.release()
```

### `fit(mode=None)`

- **Returns:** `'contain'`, `'cover'` or `'stretch'` — how `stream()` places
  the picture. With a mode, sets it first.
- **Errors:** `ValueError` for another mode; `OSError(EPERM)` for a change
  by a script acting for the agent (also `follow()` and `direct()`; reads
  are allowed).
- The same RAM-only setting as the console's `camera fit` (default
  `contain`); display only, the frames `read()` returns are never changed.

### `follow(on=None)`

- **Returns:** `bool` — whether `stream()` first switches the HDMI output to
  the HDMI input's resolution when the monitor offers it. With a value, sets
  it first. The console's `camera follow`; default on; RAM-only.

### `direct(on=None)`

- **Returns:** `bool` — whether `stream()` may draw the HDMI input straight
  from the receiver to the screen with RGA2 (off = every frame is copied by
  the CPU). With a value, sets it first. The console's `camera direct`;
  default on; RAM-only.

### `source()`

- **Returns:** `(width, height, fps)` of the source behind the open camera:
  for the HDMI input its own resolution and rate, also when the frames are
  scaled to another size (`VideoCapture('hdmi', width=..., height=...)`).
- **Errors:** `OSError(ENODEV)` when no camera is open.

### `imwrite(path, frame_data)`

- **Signature:** `imwrite(path, frame_data)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `path` | `str` | — | Intended output path (unused) |
  | `frame_data` | `bytes` | — | Frame data (unused) |

- **Returns:** `None`
- **Errors:** None.
- **STUB** — no-op; filesystem writes are not available on bare metal.

### `stream_mjpeg(data)`

- **Signature:** `stream_mjpeg(data)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `data` | `bytes` | — | Raw MJPEG stream (concatenated JPEG frames) |

- **Returns:** `int` — number of JPEG frames found and displayed.
- **Errors:** Raises `ImportError` if the native module is unavailable.
- FFI bridge to `_cam.stream_mjpeg()`; iterates embedded JPEG frames and blits each to the display.

### `open_hdmi(width=None, height=None, fps=None)`

- **Signature:** `open_hdmi(width=None, height=None, fps=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `width` | `int` | `None` | Frame width; `None` = the source's own (e.g. 3840) |
  | `height` | `int` | `None` | Frame height; `None` = the source's own (e.g. 2160) |
  | `fps` | `int` | `None` | At most this rate; `None` = the source's rate |

- **Returns:** `VideoCapture` — an opened capture instance (via `VideoCapture('hdmi', ...).open()`).
- **Errors:** Propagates `ImportError` if the native module is unavailable; `ValueError` when only one of `width`/`height` is given.
- Convenience wrapper that forces the RK3588 HDMI RX backend. The receiver
  cannot scale and the source chooses its mode, so a `width`/`height` makes
  the kernel scale every frame (bilinear, on all cores); leave them out to
  get the source's frames as they are. `camera.info()` reports both sizes.

### `open_usb(width=640, height=480, fps=30)`

- **Signature:** `open_usb(width=640, height=480, fps=30)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `width` | `int` | `640` | Requested capture width in pixels (the negotiated UVC mode wins) |
  | `height` | `int` | `480` | Requested capture height in pixels |
  | `fps` | `int` | `30` | Requested capture rate |

- **Returns:** `VideoCapture` — an opened capture instance (via `VideoCapture('usb', ...).open()`).
- **Errors:** Raises `OSError(ENODEV)` when no UVC device has claimed a USB host controller (nothing plugged in or still enumerating); propagates `ImportError` if the native module is unavailable.
- Convenience wrapper that forces the USB UVC (HDMI-to-USB capture dongle) backend.

### `hdmi_connected()`

- **Signature:** `hdmi_connected()`
- **Parameters:** None.
- **Returns:** `bool` — `True` when HDMI RX input is connected and link-locked.
- **Errors:** Raises `ImportError` if the native module is unavailable.
- Runtime capability check: returns `False` when `_cam.hdmi_connected` is absent.

### `gpu_3d_probe()`

- **Signature:** `gpu_3d_probe()`
- **Parameters:** None.
- **Returns:** `bool` — `True` when guest-side virtio-gpu 3D context create/destroy succeeds, `False` otherwise (including when the native function is absent).
- **Errors:** Raises `ImportError` if the native module is unavailable.
- Active probe of guest-side VirGL submission support.

### `gpu_3d_status()`

- **Signature:** `gpu_3d_status()`
- **Parameters:** None.
- **Returns:** `dict` with keys `feature` (str), `capsets` (int), `guest_submit` (bool), `virgl_capset` (int), `virgl_version` (int), `virgl_size` (int). When the native function is absent, returns a fixed "unavailable" dict with all numeric fields `0`/`False` and `feature == 'unavailable'`.
- **Errors:** Raises `ImportError` if the native module is unavailable.
- Reports current GPU 3D/OpenGL readiness state; coerces native values to `int`/`bool`.

### `gpu_3d_resource_probe()`

- **Signature:** `gpu_3d_resource_probe()`
- **Parameters:** None.
- **Returns:** `bool` — `True` when the guest can create a test resource and attach/detach it to a 3D context, `False` otherwise (including when the native function is absent).
- **Errors:** Raises `ImportError` if the native module is unavailable.
- Active probe of guest-side context/resource attach support.

### `waitKey(delay_ms=0)`

- **Signature:** `waitKey(delay_ms=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `delay_ms` | `int` | `0` | Delay in milliseconds (ignored) |

- **Returns:** `-1` (int), always.
- **Errors:** None.
- **STUB** — no-op matching the `cv2.waitKey()` signature; there is no keyboard event source.

### `destroyAllWindows()`

- **Signature:** `destroyAllWindows()`
- **Parameters:** None.
- **Returns:** `None`
- **Errors:** None.
- **STUB** — no-op matching the `cv2.destroyAllWindows()` signature.

### `usb_cameras()`

- **Signature:** `usb_cameras()`
- **Returns:** `list` of connected USB camera numbers, e.g. `[0, 1]` (0 = USB-C / blue port, 1 = black port).
- **Errors:** Raises `ImportError` if the native module is unavailable.

Two cameras in one loop (Python on the device is single-threaded; the kernel
streams both cameras at the same time and the script takes whichever has a
new frame):

```python
import camera
a = camera.VideoCapture('usb0').open()
b = camera.VideoCapture('usb1').open()
while True:
    for cap in (a, b):
        ok, frame = cap.read_nowait()   # (False, None) when no new frame
        if ok:
            pass                        # frame is RGB888, cap.width x cap.height
```

In an [`asyncio`](asyncio.md) task use `ok, frame = await cap.read_async()`:
other tasks run while a USB camera's next frame is awaited (up to about a
second), and get one turn per frame on every other source.

Board-unverified (2026-12-08).

## Classes

### `VideoCapture`

OpenCV-compatible camera capture. Constructing the object does not open the
hardware; call `open()` (or use it as a context manager) first.

**`__init__(index=0, width=640, height=480, fps=30)`**

- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `index` | `int` or `str` | `0` | `0`/`"auto"` = automatic backend selection; `1`/`"hdmi"` (aliases `hdmi-in`, `hdmi_rx`, `hdmirx`) = force RK3588 HDMI RX backend; `2`/`"usb"` (aliases `uvc`, `usb-uvc`, `camera:usb`) = force USB UVC backend (the selected camera, console `camera use`); `"usb0"` / `"usb1"` = that USB camera, read on its own without changing the selection, so two captures run in one loop (`read_nowait()`; width/height/fps are not applied) |
  | `width` | `int` | `640` | Requested capture width in pixels |
  | `height` | `int` | `480` | Requested capture height in pixels |
  | `fps` | `int` | `30` | Requested capture rate |

- **Returns:** `VideoCapture` instance (not opened).
- **Errors:** None at construction time.

#### `open()`

- **Signature:** `open()`
- **Parameters:** None.
- **Returns:** `self` (allows chaining).
- **Errors:** Raises `ImportError` if the native module is unavailable.
- Uses `_cam.open_hdmi(w, h, fps)` when the source resolves to HDMI, `_cam.open_usb(w, h, fps)` when it resolves to USB/UVC, in each case only when the native module provides the entry point; otherwise `_cam.open(w, h, fps)`.

#### `isOpened()`

- **Signature:** `isOpened()`
- **Parameters:** None.
- **Returns:** `bool` — `True` if the camera is currently open (tracks the shim's own open state).
- **Errors:** None.

#### `release()`

- **Signature:** `release()`
- **Parameters:** None.
- **Returns:** `None`
- **Errors:** None.
- Closes the camera via `_cam.close()` and frees hardware resources; safe to call when already closed (no-op).

#### `__enter__()`

- **Signature:** `__enter__()`
- **Parameters:** None.
- **Returns:** `self` (via `open()`), enabling `with camera.VideoCapture(...) as cap:`.
- **Errors:** Same as `open()`.

#### `__exit__(*args)`

- **Signature:** `__exit__(*args)`
- **Parameters:** `*args` — context-manager exit arguments (exception info; ignored).
- **Returns:** `None` (does not suppress exceptions).
- **Errors:** None.

#### `read()`

- **Signature:** `read()`
- **Parameters:** None.
- **Returns:** `(True, bytes)` on success — `bytes` is packed RGB888, `w*h*3` bytes; `(False, None)` if the camera is not open or the native capture raised.
- **Errors:** Native capture exceptions are caught and reported as `(False, None)` rather than propagated.
- FFI bridge to `_cam.read()`.

#### `get(prop_id)`

- **Signature:** `get(prop_id)`
- **Parameters:**

  | Name | Type | Default | Description |
  | --- | --- | --- | --- |
  | `prop_id` | `int` | — | Property ID: `3` (`CAP_PROP_FRAME_WIDTH`), `4` (`CAP_PROP_FRAME_HEIGHT`), or `5` (`CAP_PROP_FPS`) |

- **Returns:** `float` — current value of the property from native camera metadata; `0.0` if not open, unsupported `prop_id`, or the native query failed.
- **Errors:** None (failures collapse to `0.0`).
- Subset of `cv2.VideoCapture.get`; reads `_cam.info()` fields `cam_width`/`cam_height`/`cam_fps`.

#### `info()`

- **Signature:** `info()`
- **Parameters:** None.
- **Returns:** `dict` with keys `cam_width`, `cam_height`, `cam_fps`, `cam_frames`, `cam_backend`.
- **Errors:** Raises `ImportError` if the native module is unavailable.
- Direct FFI bridge to `_cam.info()`.

## Example

From the module docstring:

```python
import camera

cap = camera.VideoCapture(0, width=640, height=480, fps=30)
cap.open()
ok, frame = cap.read()          # frame is raw RGB888 bytes
camera.imshow("view", frame, 640, 480)
cap.release()
```

HDMI RX capture and display:

```python
import camera

if camera.hdmi_connected():
    cap = camera.open_hdmi(1920, 1080, 30)
    ok, frame = cap.read()
    if ok:
        camera.imshow("hdmi", frame, 1920, 1080)
    cap.release()
```
