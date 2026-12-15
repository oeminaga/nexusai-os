# Playing Videos from Python on NexusAI OS

NexusAI OS provides an OpenCV-compatible `cv2` module for video playback and camera capture.

## Quick Start

### Play a Video File

```python
import cv2

# Open MJPEG video
cap = cv2.VideoCapture("/assets/video_test.mjpeg")

while cap.isOpened():
    ret, frame = cap.read()
    if not ret:
        break

    # Display frame
    width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    cv2.imshow("Video", frame, width, height)

cap.release()
```

### Capture from Camera

```python
import cv2

# Open camera at 640x480 @ 30fps
cap = cv2.VideoCapture(0, width=640, height=480, fps=30)

ret, frame = cap.read()
if ret:
    w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    cv2.imshow("Camera", frame, w, h)

cap.release()
```

## API Reference

### cv2.VideoCapture

**Constructor:**
```python
cv2.VideoCapture(source, width=640, height=480, fps=30)
```

#### Parameters:
- `source`: int or str
    - **int** (0, 1, ...) — Camera device index
    - **str** — Path to video file (`.mjpeg`, `.mjpg`, `.raw`, `.rgb`, `.bin`)
- `width`: int — Frame width (camera mode only)
- `height`: int — Frame height (camera mode only)
- `fps`: int — Frame rate (camera mode only)

#### Methods:

**`open()`**
Open the video source. Returns self for chaining.

**`isOpened()`**
Returns True if the video source is open.

**`read()`**
Read the next frame.
Returns `(True, frame)` on success or `(False, None)` on error/EOF.
Frame is `bytes` (packed RGB888, `width * height * 3` bytes).

**`get(prop_id)`**
Get a video property:
- `cv2.CAP_PROP_FRAME_WIDTH` (3) — Frame width
- `cv2.CAP_PROP_FRAME_HEIGHT` (4) — Frame height
- `cv2.CAP_PROP_FPS` (5) — Frame rate
- `cv2.CAP_PROP_POS_FRAMES` (1) — Current frame index
- `cv2.CAP_PROP_FRAME_COUNT` (7) — Total frame count

**`set(prop_id, value)`**
Set a video property:
- `cv2.CAP_PROP_POS_FRAMES` (1) — Seek to frame index

**`release()`**
Close the video source and free resources.

### cv2.imshow

```python
cv2.imshow(window_name, frame, width=None, height=None)
```

Display a frame on the active VGA/virtio-gpu display.

#### Parameters:
- `window_name`: str — Window title (ignored, no windowing on bare-metal)
- `frame`: bytes or bytearray — Packed RGB888 frame data
- `width`: int, optional — Frame width in pixels
- `height`: int, optional — Frame height in pixels

### Other Functions

**`cv2.waitKey(delay=0)`**
Stub for OpenCV compatibility. Always returns -1 (no event loop).

**`cv2.destroyAllWindows()`**
No-op on bare-metal.

**`cv2.namedWindow(name, flags=0)`**
No-op on bare-metal.

### GPU 3D / OpenGL Readiness

`cv2` now exposes helpers to inspect and probe guest-side virtio-gpu 3D submission:

```python
import cv2

print(cv2.gpu_3d_status())
ok = cv2.gpu_3d_probe()
print("probe:", ok)
print(cv2.gpu_3d_status())
```

- `cv2.gpu_3d_status()` returns a dict:
    - `feature` (`unavailable`, `virgl`, or `virgl+context-init`)
    - `capsets`
    - `guest_submit`
    - `virgl_capset`, `virgl_version`, `virgl_size`
- `cv2.gpu_3d_probe()` runs an active context create/destroy probe and returns `True` on success.

For lower-level access, `camera` exposes matching helpers:

```python
import camera
print(camera.gpu_3d_status())
print(camera.gpu_3d_probe())
```

When a `gui.App` event loop starts, GUI Python emits a one-time startup
line with GPU 3D readiness (status-only, no active probe at startup).

Use a manual probe when needed:

```python
import cv2
ok = cv2.gpu_3d_probe()
print("probe:", ok)
```

`gui.App` also shows an on-screen OpenGL readiness badge (top-right) by
default. To disable it in a specific app:

```python
app = gui.App("My App")
app.show_gpu_3d_badge = False
```

Click the badge to toggle a compact diagnostics panel showing:
- feature
- capsets
- guest_submit
- virgl_capset / virgl_version / virgl_size

## Supported Video Formats

### MJPEG (`.mjpeg`, `.mjpg`)
- Motion JPEG: sequence of JPEG frames
- Automatic frame counting and seeking
- **Note:** Full JPEG decode not yet implemented; displays placeholder color tiles per frame

### Raw RGB888 (`.raw`, `.rgb`, `.bin`)
- Uncompressed RGB888 pixel data
- Format: `width × height × 3` bytes per frame
- Frames concatenated sequentially

## Examples

### Play Video Inside `gui python`

```python
import gui

app = gui.App("Video Demo")
player = gui.VideoPlayer(
    24, 24,
    0, 0,
    "/assets/video_test.mjpeg",
    autoplay=True,
    loop=True,
    tooltip="Click or press Space to pause",
)

app.add(player)
app.run()
```

`VideoPlayer` uses the same `cv2.VideoCapture` backend as the standalone examples,
but renders frames through the GUI compositor with `_gui.draw_rgb()`. If you pass
`w=0` or `h=0`, the widget adopts the source frame size automatically after open.

For the embedded `gui python` demo, the fullscreen player and the Media preview use
the internal `demo:mjpeg` source instead of a filesystem video path so playback works
even when no guest-side video file has been uploaded.

### Loop Video Playback

```python
import cv2

cap = cv2.VideoCapture("/assets/video_test.mjpeg")
frame_count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))

while True:
    ret, frame = cap.read()
    if not ret:
        # Seek back to start for looping
        cap.set(cv2.CAP_PROP_POS_FRAMES, 0)
        continue

    w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    cv2.imshow("Loop", frame, w, h)
```

### Video Properties

```python
import cv2

cap = cv2.VideoCapture("/path/to/video.mjpeg")

# Get video metadata
width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
fps = int(cap.get(cv2.CAP_PROP_FPS))
frame_count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))

print(f"{width}x{height} @ {fps} fps, {frame_count} frames")

cap.release()
```

### Context Manager

```python
import cv2

with cv2.VideoCapture("/path/to/video.mjpeg") as cap:
    while True:
        ret, frame = cap.read()
        if not ret:
            break
        cv2.imshow("Video", frame)
```

## Implementation Notes

1. **JPEG Decoding:** Currently displays placeholder color tiles. Full baseline JPEG decoder integration planned (e.g., tiny-jpeg).

2. **Frame Format:** All frames are RGB888 (3 bytes per pixel, packed).

3. **Display:** Frames are centered on the active VGA/virtio-gpu display via `_camera.display_frame()`.

4. **Camera Backend:** Uses native `_camera` module for hardware camera access.

5. **File I/O:** Requires `os` module for file-based video playback.

## Testing

### Quick Test After Boot

Boot NexusAI OS and test cv2 in interactive REPL:

```bash
$ make run
# Wait for NexusAI OS to boot, then at the root ~ % prompt:

root ~ % python
>>> import cv2
>>> print("cv2 module loaded!")
>>> cap = cv2.VideoCapture(0)
>>> ret, frame = cap.read()
>>> if ret:
...     w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
...     h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
...     cv2.imshow("Camera Test", frame, w, h)
>>> cap.release()
```

### Run a Script File

Create a Python script at `/tmp/video_demo.py` and run it:

```bash
root ~ % python import os; exec(open('/tmp/video_demo.py').read())
```

Or inline commands:

```bash
root ~ % python import cv2; cap = cv2.VideoCapture(0); ret, frame = cap.read(); cap.release(); print("done" if ret else "failed")
```

### Run GPU 3D Probe Demo

Use the bundled demo script in `micropython_port/gpu_3d_probe_demo.py` as reference:

```bash
root ~ % python import cv2; print(cv2.gpu_3d_status()); ok=cv2.gpu_3d_probe(); print("probe", ok); print(cv2.gpu_3d_status())
```

## Future Enhancements

- [ ] Full JPEG decoder integration for MJPEG playback
- [ ] H.264 video codec support
- [x] Video writing (`cv2.VideoWriter`) for `.raw`/`.rgb` RGB888 output
- [x] Basic color space conversions (`cv2.cvtColor`) for RGB/BGR/GRAY byte buffers
- [ ] Frame rate synchronization
- [ ] Audio track support
