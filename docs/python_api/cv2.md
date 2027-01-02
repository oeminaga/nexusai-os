# `cv2` — OpenCV-compatible video capture, display, and writing API

- **Source:** `micropython_port/cv2.py`
- **Import:** `import cv2`
- **Native FFI:** `_camera` (kernel camera/display/video-stream backend)
- **Category:** Multimedia

## Overview

A subset of the CPython `cv2` (OpenCV) interface for bare-metal NexusAI OS: `VideoCapture` reads frames from the camera, HDMI RX, demo streams, or video files (MJPEG or raw RGB888); `imshow()` blits packed RGB888 frames to the active VGA/virtio-gpu display; `VideoWriter` records raw RGB888 streams to the EFS2 filesystem. Everything hardware-side bridges the native `_camera` module; if that module is missing, display/camera functions raise `ImportError` and the GPU 3D probes degrade to "unavailable" results. File playback is attempted first through kernel-side native streaming (a core-1 stream worker) with software fallback in the VM; when a native MJPEG stream is used, `read()` returns `(True, None)` since frames are rendered by the kernel, not decoded in Python. MJPEG software decode is a placeholder — frames come back as synthetic solid-color tiles. `waitKey`, `namedWindow`, `destroyWindow`, and `destroyAllWindows` are no-op compatibility stubs (bare-metal has no event loop or windowing system).

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `CAP_PROP_POS_MSEC` | `0` | OpenCV property id: playback position in ms (`get()` returns `0.0`; unsupported) |
| `CAP_PROP_POS_FRAMES` | `1` | OpenCV property id: current frame index / seek target (supported by `get()`/`set()`) |
| `CAP_PROP_POS_AVI_RATIO` | `2` | OpenCV property id: relative position 0–1 (unsupported; `get()` returns `0.0`) |
| `CAP_PROP_FRAME_WIDTH` | `3` | OpenCV property id: frame width in pixels |
| `CAP_PROP_FRAME_HEIGHT` | `4` | OpenCV property id: frame height in pixels |
| `CAP_PROP_FPS` | `5` | OpenCV property id: frame rate |
| `CAP_PROP_FOURCC` | `6` | OpenCV property id: codec fourcc (unsupported; `get()` returns `0.0`) |
| `CAP_PROP_FRAME_COUNT` | `7` | OpenCV property id: total frame count (0 if unknown) |
| `DEMO_STREAM_MAX_W` | `640` | Demo stream width clamp (kernel stream buffer bound) |
| `DEMO_STREAM_MAX_H` | `480` | Demo stream height clamp (kernel stream buffer bound) |
| `COLOR_BGR2RGB` | `4` | Color-conversion code: swap R/B channels (packed 3-byte input) |
| `COLOR_RGB2BGR` | `4` | Same constant as `COLOR_BGR2RGB` (swap is symmetric) |
| `COLOR_BGR2GRAY` | `6` | Color-conversion code: BGR → 8-bit gray (integer luma) |
| `COLOR_RGB2GRAY` | `7` | Color-conversion code: RGB → 8-bit gray (integer luma) |
| `COLOR_GRAY2BGR` | `8` | Color-conversion code: gray → 3-channel (channel replication) |
| `COLOR_GRAY2RGB` | `8` | Same constant as `COLOR_GRAY2BGR` |
| `__version__` | `"4.8.0-root"` | Package version string |
| `__all__` | `list` | Public export list (captures, writer, display fns, color fns, `CAP_PROP_*`, `COLOR_*`, GPU probes) |

## Functions

### `gpu_3d_status()`

- **Signature:** `gpu_3d_status()`
- **Parameters:** none
- **Returns:** `dict` with keys `feature` (str; `'unavailable'` when the native backend lacks 3D status), `capsets` (int), `guest_submit` (bool), `virgl_capset` (int), `virgl_version` (int), `virgl_size` (int). For OpenGL/virgl readiness checks.
- **Errors:** none — returns the `'unavailable'` dict when the `_camera` GPU 3D status FFI is absent.
- FFI bridge to `_camera.gpu_3d_status()`; capability-gated via `hasattr` probes at import time.

### `gpu_3d_probe()`

- **Signature:** `gpu_3d_probe()`
- **Parameters:** none
- **Returns:** `bool` — whether guest-side 3D submission (context create/destroy) works.
- **Errors:** none — returns `False` when the FFI is unavailable.
- Active probe; FFI bridge to `_camera.gpu_3d_probe()`.

### `gpu_3d_resource_probe()`

- **Signature:** `gpu_3d_resource_probe()`
- **Parameters:** none
- **Returns:** `bool` — whether guest-side 3D resource attach/detach works.
- **Errors:** none — returns `False` when the FFI is unavailable.
- FFI bridge to `_camera.gpu_3d_resource_probe()`.

### `imshow(window_name, frame, width=None, height=None, fit=None)`

- **Signature:** `imshow(window_name, frame, width=None, height=None, fit=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `window_name` | `str` | — | Window title; ignored on bare-metal (no windowing system) |
  | `frame` | `bytes` / `bytearray` | — | Packed RGB888 pixel data, `width * height * 3` bytes (`.tobytes()` called if present) |
  | `width` | `int` | `None` | Frame width in pixels; auto-detected from frame size if omitted |
  | `height` | `int` | `None` | Frame height in pixels; auto-detected from frame size if omitted |
  | `fit` | `str` | `None` | `None` = 1:1, centred; `'contain'`, `'cover'` or `'stretch'` = scaled to the whole screen, as in [`camera.imshow`](camera.md) |

- **Returns:** `None`.
- **Errors:** raises `ImportError` if the `_camera` module is missing; `ValueError` for another `fit`.
- Auto-detection recognizes 640×480, 320×240, 1280×720, 1920×1080 by byte length; any other size defaults to 640×480. Blits via `_camera.display_frame()` (`_camera.display_frame_fit()` with a `fit`).

### `waitKey(delay=0)`

- **Signature:** `waitKey(delay=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `delay` | `int` | `0` | Milliseconds to wait; ignored on bare-metal, returns immediately |

- **Returns:** `int` — always `-1` (no key pressed; no event loop available).
- **Errors:** none.
- **STUB** — compatibility no-op for OpenCV code shape.

### `destroyAllWindows()`

- **Signature:** `destroyAllWindows()`
- **Parameters:** none
- **Returns:** `None`.
- **Errors:** none.
- **STUB** — no-op on bare-metal.

### `probe_demo_mjpeg_progress(samples=6, interval_ms=120)`

- **Signature:** `probe_demo_mjpeg_progress(samples=6, interval_ms=120)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `samples` | `int` | `6` | Number of frame reads to sample (clamped to ≥ 1) |
  | `interval_ms` | `int` | `120` | Delay between samples in ms (clamped to ≥ 0; uses `time.sleep_ms` when available) |

- **Returns:** `(opened, native_blit, start_frame, max_frame)` tuple of `(bool, bool, int, int)` — whether `demo:mjpeg` opened, whether it uses native blit, the starting frame index, and the maximum frame index observed.
- **Errors:** none; read failures during sampling simply break the loop.
- Intended for runtime regression checks in constrained CLI environments; internally constructs a `VideoCapture('demo:mjpeg', width=320, height=240, fps=8)` and releases it.

### `p()`

- **Signature:** `p()`
- **Parameters:** none
- **Returns:** `str` — `"FRAMECHK <opened> <native> <start> <max>"` from `probe_demo_mjpeg_progress(6, 0)`; a single-line machine-checkable progress report.
- **Errors:** none.
- Convenience wrapper for CLI probing.

### `namedWindow(window_name, flags=0)`

- **Signature:** `namedWindow(window_name, flags=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `window_name` | `str` | — | Window name; unused |
  | `flags` | `int` | `0` | Window flags; unused |

- **Returns:** `None`.
- **Errors:** none.
- **STUB** — no-op on bare-metal.

### `destroyWindow(window_name)`

- **Signature:** `destroyWindow(window_name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `window_name` | `str` | — | Window name; unused |

- **Returns:** `None`.
- **Errors:** none.
- **STUB** — no-op on bare-metal.

### `VideoWriter_fourcc(*args)`

- **Signature:** `VideoWriter_fourcc(*args)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `*args` | chars / strings | — | 1–4 characters (or one 4-char string) to pack |

- **Returns:** `int` — little-endian packed FOURCC (`ord(c0) | ord(c1)<<8 | ord(c2)<<16 | ord(c3)<<24`); `0` if no args given.
- **Errors:** none — args are stringified; text longer than 4 chars is truncated, shorter is NUL-padded.
- OpenCV-compatible shape, but the `VideoWriter` itself only writes raw RGB888, so the codec value is stored, not used.

### `cvtColor(src, code)`

- **Signature:** `cvtColor(src, code)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `src` | `bytes` / `bytearray` | — | Packed pixel buffer: `width*height*3` for RGB/BGR, `width*height` for gray |
  | `code` | `int` | — | One of `COLOR_BGR2RGB`/`COLOR_RGB2BGR` (4), `COLOR_BGR2GRAY` (6), `COLOR_RGB2GRAY` (7), `COLOR_GRAY2BGR`/`COLOR_GRAY2RGB` (8) |

- **Returns:** `bytes` — converted buffer (3 bytes/pixel → 3 bytes/pixel for channel swap, → 1 byte/pixel for gray conversion, → 3 bytes/pixel for gray expansion).
- **Errors:** raises `TypeError` if `src` is not bytes-like; `ValueError` if a 3-channel code gets input whose length is not a multiple of 3, or the code is unsupported.
- Pure-Python byte loop; gray conversion uses integer luma `y = (77*r + 150*g + 29*b) >> 8`. Divergence: operates on packed byte buffers, not numpy arrays.

## Classes

### `VideoCapture(source, width=640, height=480, fps=30)`

OpenCV-compatible video capture from camera, HDMI RX, USB UVC, a demo stream, or a file. Source forms:

- `int` (`0`, `1`, ...) — camera device index; `1` forces the HDMI RX backend, `2` forces the USB UVC backend.
- `str` `'hdmi'` (also `'hdmi-in'`, `'hdmi_rx'`, `'hdmirx'`, `'camera:hdmi'`) — force HDMI RX.
- `str` `'usb'` (also `'uvc'`, `'usb-uvc'`, `'camera:usb'`) — force the USB UVC capture-dongle backend; raises `OSError(ENODEV)` when no dongle is streaming.
- `str` `'usb0'` / `'usb1'` — that USB camera (0 = USB-C / blue port, 1 = black port), read on its own without changing the selected camera, so two captures run in one loop: `read_nowait()` returns `(False, None)` when there is no new frame, `read()` waits up to about a second, `await cap.read_async()` is the same wait for [`asyncio`](asyncio.md) tasks (other tasks run meanwhile; one turn per frame on every other source). `width`/`height`/`fps` are not applied; the frame size is reported by `get()` after the first frame. Raises `OSError(ENODEV)` when that camera is not connected. Board-unverified (2026-12-08).
- `str` starting with `'demo:'` — synthetic demo stream (e.g. `'demo:mjpeg'`); dimensions clamped to `DEMO_STREAM_MAX_W`×`DEMO_STREAM_MAX_H`.
- other `str` — video file path; `.mjpeg`/`.mjpg` (MJPEG) or `.rgb`/`.raw`/`.bin` (raw RGB888, frame size `width*height*3`).

Construction attempts to open immediately (matching OpenCV); a missing/invalid source is non-fatal so callers can rely on `isOpened()`. Also usable as a context manager (`__enter__` reopens via `open()`, `__exit__` calls `release()`).

Constructor parameters:

| Name | Type | Default | Description |
|---|---|---|---|
| `source` | `int` / `str` | — | Camera index, HDMI/USB alias, `demo:` stream, or file path |
| `width` | `int` | `640` | Requested capture width (camera mode); raw-file frame width |
| `height` | `int` | `480` | Requested capture height (camera mode); raw-file frame height |
| `fps` | `int` | `30` | Requested frame rate (camera/demo modes) |

#### `open()`

- **Signature:** `open()`
- **Parameters:** none
- **Returns:** `self` (for method chaining).
- **Errors:** `ImportError` if the `_camera` module (camera mode) or `os` module (file mode) is missing; `IOError` if the video file cannot be opened; `ValueError` for an unsupported file extension.
- Camera mode reads back actual dimensions/FPS via `_camera.info()`. MJPEG/raw file mode first tries to hand the whole file to the kernel native stream worker (`mjpeg_stream_*`/`raw_stream_*`), falling back to software reads.

#### `error()`

- **Signature:** `error()`
- **Parameters:** none
- **Returns:** `str` — the last recorded error message (empty string if none).
- **Errors:** none.

#### `isOpened()`

- **Signature:** `isOpened()`
- **Parameters:** none
- **Returns:** `bool` — whether the source is open.
- **Errors:** none.

#### `release()`

- **Signature:** `release()`
- **Parameters:** none
- **Returns:** `None`.
- **Errors:** none — backend close errors are swallowed.
- Closes the camera / demo / MJPEG / raw native stream (whichever is active), frees the file buffer, and marks the capture closed.

#### `uses_native_blit()`

- **Signature:** `uses_native_blit()`
- **Parameters:** none
- **Returns:** `bool` — whether this capture renders through the kernel's native blit path (demo, raw, or MJPEG stream with a `*_stream_blit` FFI available) instead of returning frames to Python.
- **Errors:** none.

#### `blit(x, y)`

- **Signature:** `blit(x, y)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `x` | `int` | — | Destination X coordinate on the display |
  | `y` | `int` | — | Destination Y coordinate on the display |

- **Returns:** `bool` — `True` if the native blit was submitted; `False` if not on the native-blit path or the FFI call failed.
- **Errors:** none — backend exceptions return `False`.

#### `fallback_from_native_blit()`

- **Signature:** `fallback_from_native_blit()`
- **Parameters:** none
- **Returns:** `bool` — `True` if a fallback switch was performed, `False` if no applicable native-blit path was active.
- **Errors:** none — backend exceptions are swallowed.
- Switches a stalled native-blit source to a software-readable path: `demo:mjpeg` → kernel `mjpeg_stream_switch_to_demo()` or synthetic demo frames; demo stream → `demo_frame()` software generation; MJPEG file → software frame decode; raw file → software frame reads. Prints a `[cv2] ... stalled` diagnostic.

#### `read()`

- **Signature:** `read()`
- **Parameters:** none
- **Returns:** `(bool, frame)` tuple. On success `frame` is `bytes` (RGB888 packed, `width*height*3`) — except on the native MJPEG/raw streaming path, where it is `None` because the kernel renders frames directly. `(False, None)` at end of stream, when not opened, or on error.
- **Errors:** none — camera read failures return `(False, None)`.
- **Partial:** MJPEG software decode is a placeholder — frames are synthetic solid-color tiles cycling red/green/blue/yellow/cyan/magenta per frame index (TODO in source: real JPEG decoder). Demo mode prefers the native `demo_stream_read`/`demo_frame()` paths and only falls back to a pure-Python moving-square animation.

#### `get(prop_id)`

- **Signature:** `get(prop_id)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `prop_id` | `int` | — | OpenCV `CAP_PROP_*` constant |

- **Returns:** `float`. Supported: `CAP_PROP_FRAME_WIDTH` (3), `CAP_PROP_FRAME_HEIGHT` (4), `CAP_PROP_FPS` (5), `CAP_PROP_POS_FRAMES` (1, current index; synced from the native stream when available), `CAP_PROP_FRAME_COUNT` (7, 0 if unknown). Any other property returns `0.0`.
- **Errors:** none.

#### `set(prop_id, value)`

- **Signature:** `set(prop_id, value)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `prop_id` | `int` | — | OpenCV `CAP_PROP_*` constant |
  | `value` | `float` / `int` | — | New property value |

- **Returns:** `bool` — `True` if the property was set; `False` otherwise.
- **Errors:** none.
- Limited support: only `CAP_PROP_POS_FRAMES` (seek). The target must satisfy `0 <= frame_idx < frame_count`; MJPEG seeks rescan from the file start, raw seeks are direct index arithmetic.

### `VideoWriter(filename, fourcc, fps, frameSize, isColor=True)`

Minimal OpenCV-compatible writer for raw RGB888 streams. Only `.raw`/`.rgb` output is supported; frames are appended as packed RGB888 bytes (gray frames are expanded to RGB so the file stays playable by the raw capture path). Usable as a context manager.

Constructor parameters:

| Name | Type | Default | Description |
|---|---|---|---|
| `filename` | `str` | — | Output path; must end with `.raw` or `.rgb` |
| `fourcc` | `int` | — | Codec fourcc; stored but unused (raw output only) |
| `fps` | `int` | — | Frame rate; stored but unused |
| `frameSize` | `(width, height)` tuple/list | — | Frame dimensions in pixels; both must be > 0 |
| `isColor` | `bool` | `True` | Stored; gray frames are accepted and expanded regardless |

#### `isOpened()`

- **Signature:** `isOpened()`
- **Parameters:** none
- **Returns:** `bool` — whether the output file is open for writing.
- **Errors:** none.

#### `write(frame)`

- **Signature:** `write(frame)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `frame` | `bytes` / `bytearray` | — | One frame: `width*height*3` bytes RGB, or `width*height` bytes gray (expanded to RGB) |

- **Returns:** `None`.
- **Errors:** `IOError` if the writer is not opened; `TypeError` if `frame` is not bytes-like; `ValueError` if the frame length matches neither the RGB nor gray frame size.

#### `release()`

- **Signature:** `release()`
- **Parameters:** none
- **Returns:** `None`.
- **Errors:** none.
- Closes the output file (also called by the context-manager `__exit__`).

## Example

```python
import cv2

# Play a video file frame by frame
cap = cv2.VideoCapture("/path/to/video.mjpeg")
while cap.isOpened():
    ret, frame = cap.read()
    if not ret:
        break
    cv2.imshow("Video", frame)
cap.release()

# Capture one frame from the camera and show it
cap = cv2.VideoCapture(0)
ret, frame = cap.read()
if ret:
    cv2.imshow("Camera", frame)
cap.release()

# Record raw RGB888
writer = cv2.VideoWriter("out.rgb", cv2.VideoWriter_fourcc('R', 'A', 'W', ' '), 30, (640, 480))
writer.write(frame)
writer.release()
```

Divergences from desktop OpenCV: frames are packed `bytes`, not numpy arrays; MJPEG software decode returns placeholder tiles (real decode not yet implemented); `waitKey`/window-management functions are no-ops; `imshow` ignores the window name; `VideoWriter` supports only raw RGB888 output.

## Frame processing on every core (2026-12-08)

Frames are packed bytes (RGB888 = `width*height*3`, grey = `width*height`),
not numpy arrays, so calls that need the picture's shape take it as
`size=(width, height)`. Each call runs in the kernel (`_img` natives,
`src/kernel/img_ffi.rs`) as row bands on the worker pool the LLM uses. Python
on the device has no threads: this is how frame processing uses all cores.
Results are identical on any core count. Checked in QEMU (`make
test-img-ops`, single core) and by host tests; the parallel speed-up is
board-unmeasured.

| Call | Result |
| --- | --- |
| `resize(src, dsize, size=(w, h), interpolation=INTER_LINEAR)` | frame at `dsize = (width, height)`; `INTER_NEAREST` also. No area averaging when shrinking a lot: blur first if aliasing matters |
| `crop(src, x, y, width, height, size=(w, h))` | the window with top-left corner `(x, y)` |
| `cvtColor(src, code)` | `COLOR_RGB2GRAY`, `COLOR_BGR2GRAY`, `COLOR_BGR2RGB` / `COLOR_RGB2BGR`, `COLOR_GRAY2RGB` / `COLOR_GRAY2BGR` |
| `blur(src, ksize, size=(w, h))` | box blur, odd `ksize` up to 31 (or `(k, k)`), edges repeated |
| `threshold(src, thresh, maxval=255, type=THRESH_BINARY)` | `(thresh, bytes)`; types `THRESH_BINARY`, `_BINARY_INV`, `_TRUNC`, `_TOZERO`, `_TOZERO_INV` |
| `absdiff(src1, src2)` | per-byte absolute difference of two equal-sized frames |
| `histogram(src, channels=1, channel=0)` | list of 256 counts of one channel (`channels` = bytes per pixel) |
| `read_pair(size)` | `(frame0, frame1)`: the newest frame of both USB cameras, each resized to `size` RGB888; `None` where a camera has no new frame or is not connected; `OSError(ENODEV)` when no USB camera is connected |

Sizes that do not match the data raise `ValueError`.

```python
import cv2
while True:
    a, b = cv2.read_pair((640, 360))          # both cameras, one call
    for f in (a, b):
        if f is None:
            continue
        gray = cv2.cvtColor(f, cv2.COLOR_RGB2GRAY)
        soft = cv2.blur(gray, 5, size=(640, 360))
        _, mask = cv2.threshold(soft, 128, 255)
```

## Real-time detections (2026-12-09)

The kernel's real-time detection pipeline. It is a detection aid, never a
diagnosis. A person starts it with `detect on` at the local console, or an
app starts it with its own models (since 2027-01-01; checked in QEMU, not
on a board).

### Models

A model is an NXGraph file (`.nxg`, made with `tools/onnx_to_nxgraph.py`),
at most 64 MiB, input side at most 1280:

| Use | Input | Output |
|---|---|---|
| detection (`model`) | `[1, 3, H, W]`, RGB 0..1 | `[1, 4 + classes, anchors]`: rows `cx, cy, w, h` in model pixels, then one probability per class (already sigmoided, no objectness row) - the YOLOv8 head layout |
| segmentation (`segmodel`) | `[1, 3, H, W]` | `[1, classes, 90, 160]`, 1..255 classes, class 0 = background |

Any other shape is refused when the detector starts ("not a detector",
"not a segmenter"). The device ships no trained model: the two files in
`examples/nxtools/hdmi-detect-gui` have random weights and only show that
the pipeline runs.

### `detect_on(model, source='view', run='core', tiles=None, score=None, segmodel=None, segevery=None, text_every_ms=None, log=False, log_every_ms=None)`

Starts the detector with the app's own models.

| Parameter | Values | Notes |
|---|---|---|
| `model` | path | under `/sandbox` or `/opt/nxmodels`, e.g. `/sandbox/<app>/det.nxg` |
| `source` | `'view'`, `'synth1080'`, `'synth4k'` | `'view'` = the camera picture the app shows; open the camera first. The console's `camera` and `hdmi` are refused for an app: it opens its camera itself, so the camera is closed or given back when the app ends |
| `run` | `'core'`, `'inline'` | `'core'` = on a worker core (CPU); falls back to inline where there is none |
| `tiles` | 1..16 | full-resolution tiles per frame (device default 5) |
| `score` | 0..1 | lowest score of a reported box (device default 0.25) |
| `segmodel` | path | adds `segmentation()` |
| `segevery` | 1..100 | segment every Nth frame (device default 3) |
| `text_every_ms` | 100..60000 | adds `caption()`; shipped builds have no captioning model |
| `log` | `True`, `False` | records this session's results in the detection log (below); off by default |
| `log_every_ms` | 100..60000 | at most one row per this time (device default 1000) |

Raises `ValueError` for an argument the detector does not take and
`RuntimeError` with the device's reason when it does not start: already
running, model not found or of the wrong shape, no open camera, the app
lacks the right, an agent's script. A signed app needs the right `detect`
in its manifest; a script run from the console has it. Every start is in
the audit log with the model's hash.

#### The detection log

With `log=True` (console: `detect on ... log=on [logevery_ms=N]`) the device
writes what the model reports to a file of its own, `/var/log/detect.log`
(8 MiB, then one older file `detect.1.log`). Nothing of it goes to the
console, the console log or the audit log. Read it with `cat`, SFTP or
`open()`.

```text
S1 unix=<s|-> up_ms=<n> session=<n> source=<name> frame=<w>x<h> every_ms=<n> model=<8 hex>
D1 unix=<s|-> up_ms=<n> seq=<n> age_ms=<n> n=<k> boxes=<class>:<score x1000>:<x>,<y>,<w>,<h>;...
E1 unix=<s|-> up_ms=<n> session=<n> rows=<n> lost=<n>
```

`S1` starts a session and `E1` ends it. A `D1` row is one frame's result:
class numbers, scores and boxes in source-frame pixels, `boxes=-` when the
model reported nothing. `unix` is `-` while the clock is not set. The log is
sampled (the newest result once per period), holds no picture and no class
name, and is not protected against changes like the audit log. Rows wait in
memory up to 10 s; `detect status` shows `rows=`, `lost=` and what still
waits. It is a record of a detection aid's output, not of findings.

### `detect_off()`

Stops the detection this app started: `True` when stopped, `False` when
nothing of this app runs. A detection a person started at the console is
never stopped from Python. Without the call the detection ends when the
app ends.

```python
import camera, cv2
cap = camera.VideoCapture(0).open()
cv2.detect_on('/sandbox/my-app/det.nxg', source='view', score=0.4)
...
d = cv2.detections()
cv2.detect_off()
```

### `detections()`

`None` when detection is off or the newest result is withdrawn (older than
500 ms, shown as AI PAUSED on the console). Otherwise
`{'seq': int, 'age_ms': int, 'boxes': [(x, y, w, h, cls, score), ...]}`:
box pixels are in source-frame coordinates, `score` is a float 0..1, `seq`
ties the result to the captured frame and rises with every new result,
`age_ms` is derived at read time. Up to 100 boxes. Never blocks: if the
pipeline is busy the previous copy is returned while younger than 500 ms.

### `detect_status()`

`{'state': 'off'|'running'|'ai_paused'|'unknown', 'reason': str or None, 'captured',
'detected', 'dropped', 'failed'}` (pipeline counters). `state` is `ai_paused`
whenever no detection finished for 500 ms or the published result is older
than 500 ms, so `detections()` returning `None` never coincides with
`running`. When the pipeline is busy the last snapshot is returned while
younger than 500 ms; otherwise `state` is `unknown` (reason `busy`) with zero
counters - treat `unknown` like `ai_paused`. Cached copies never cross a
`detect on` / `detect off` boundary.

### `segmentation()`

Coarse segmentation of the same pipeline (needs `detect on tasks=det,seg`).
`None` when detection is off, started without `seg`, or the result is
withdrawn (older than 500 ms). Otherwise `{'seq': int, 'age_ms': int,
'w': 160, 'h': 90, 'classes': bytes}`: `classes` is a 160x90 row-major class
map (one class index per byte, class 0 = background) covering the whole
letterboxed frame, with the same `seq` as that frame's `detections()`. Same
freshness, session and try-lock rules as `detections()`. Read only. A
detection aid, never a diagnosis.

### `caption()`

Generated text of the `txt` layer (needs `txt` in `tasks=`):
`{'seq': int, 'age_ms': int, 'text': str}` with the `seq` of the frame it
describes. `None` when detection is off, `txt` is not enabled, or the caption
is withdrawn (older than `max(500 ms, 3 * txtevery_ms)`). The text is machine
generated: check it against the picture, and do not log or persist it. On
shipped builds `caption()` always returns `None`: there is no caption model
yet, only a test stub (fault-injection builds). Read only.

```python
import cv2
d = cv2.detections()
if d:
    for x, y, w, h, cls, score in d['boxes']:
        print(d['seq'], cls, score)
```

Checked in QEMU with a random-weight test model (`make test-detect`);
board-untested.
