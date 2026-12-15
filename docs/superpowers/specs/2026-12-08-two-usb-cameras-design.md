# Two USB cameras at the same time

Date: 2026-12-08. Status: built on `feat/two-cameras`, host- and QEMU-tested,
**not run on a board**.

## Why

On the Orange Pi 5B an HDMI capture dongle on the USB-C port and a webcam on
a black port were plugged in together (2026-12-07). The UVC driver held one
camera state and one set of frame buffers, so the second camera overwrote the
first one's state while both controllers kept streaming. The owner wants both
sources live.

## What is supported

One camera on each kind of host controller:

| Camera | Where | Controller | State |
|---|---|---|---|
| 0 | USB-C port, blue port | xHCI | `UVC` |
| 1 | black ports | EHCI (high speed) | `UVC_H` |

Both stream at the same time. Each has its own wire-frame buffer (5 MiB),
second assembly buffer (3 MiB), assembler state and `camera diag` counters.

Not supported, and refused with a console line instead of corrupting state:

- two cameras on the same kind of controller (USB-C + blue, or both black
  ports): the xHCI stream path and the EHCI driver each serve one camera;
- both cameras above 1080p: the 4K buffer pair exists once (`BIG_OWNER`).

## What is shared, and why that is safe

The XRGB staging buffer, the hardware JPEG decoder and the camera front-end's
RGB frame buffer are used only inside one synchronous `read_frame_rgb_of`
call from the single reader, so the two cameras take turns. A frame of
camera B that arrives while camera A is decoded waits in B's own buffers.

The two controllers are separate hardware, so the cameras do not share USB
bandwidth.

## Console

- `camera list` - both places, the mode each camera runs, which is selected.
- `camera use 0|1|auto` - the camera every other `camera` verb and Python
  read from. `auto` (the default) is the only camera present, camera 0 when
  both are. RAM-only.
- `camera both [count]` - both pictures side by side, with a per-camera
  frame rate line every second; `q` stops it.

With one camera plugged in nothing changes: every existing verb talks to it.

## Not done

- Python has no camera argument yet; it reads the selected camera.
- `camera signal` / `camera xdump` (MS2109 mailbox) always address camera 0.
- No hub support, no per-port power accounting, no over-current handling.
- Board checks: both live in `camera both`, unplug of either while the other
  streams, `camera use` switching, 4K on one with 1080p on the other.

## Tests

- Host: `uvc_fit_box_*`, `uvc_scale_rgb_nearest_*`,
  `uvc_two_camera_api_is_inert_on_the_host` in `tests/kernel_unit_tests.rs`.
- QEMU: `make test-camera-two` (no camera: the verbs refuse cleanly).
