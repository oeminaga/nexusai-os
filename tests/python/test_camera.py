"""
test_camera.py — NexusAI OS camera capture and video streaming tests

Tests are structured in two tiers:
  1. Host-tier: tests that run on the Unix MicroPython binary (always executed).
     These validate the Python-layer logic and MJPEG utilities that need no HW.
  2. Kernel-tier: tests guarded by ``HAS_CAMERA`` that only run on the real
     kernel where the _camera native module is present.

All tests must leave no side-effects (no open camera handles, no screen garbage).
"""

import camera

# ── Detect native module ──────────────────────────────────────────────────────
try:
    import _camera
    HAS_CAMERA = True
except ImportError:
    HAS_CAMERA = False

# ── Constants ─────────────────────────────────────────────────────────────────
assert camera.CAP_PROP_FRAME_WIDTH  == 3
assert camera.CAP_PROP_FRAME_HEIGHT == 4
assert camera.CAP_PROP_FPS          == 5
assert camera.CAP_PROP_POS_FRAMES   == 1
assert camera.CAP_PROP_FRAME_COUNT  == 7

# ── VideoCapture constructor and defaults ─────────────────────────────────────
cap = camera.VideoCapture(0, width=320, height=240, fps=30)
assert not cap.isOpened(),      "camera must be closed after construction"
assert cap._w   == 320
assert cap._h   == 240
assert cap._fps == 30

# read() on closed camera → (False, None)
ok, frame = cap.read()
assert not ok,    "read on closed camera must return False"
assert frame is None, "read on closed camera must return None frame"

# get() on closed camera → 0.0
assert cap.get(camera.CAP_PROP_FRAME_WIDTH)  == 0.0
assert cap.get(camera.CAP_PROP_FRAME_HEIGHT) == 0.0
assert cap.get(camera.CAP_PROP_FPS)          == 0.0

# ── waitKey / destroyAllWindows (stubs) ───────────────────────────────────────
assert camera.waitKey(0)   == -1
assert camera.waitKey(100) == -1
camera.destroyAllWindows()  # must not raise

# imwrite stub must not raise
camera.imwrite("/tmp/test.bin", b'\x00' * 9)

# ── _require_native guard ─────────────────────────────────────────────────────
if not HAS_CAMERA:
    # All kernel-level calls must raise ImportError gracefully
    try:
        cap.open()
        assert False, "open() without _camera must raise ImportError"
    except ImportError:
        pass

    try:
        camera.imshow("x", b'\xff' * 9, 1, 1)
        assert False, "imshow() without _camera must raise ImportError"
    except ImportError:
        pass

    try:
        camera.stream_mjpeg(b'')
        assert False, "stream_mjpeg() without _camera must raise ImportError"
    except ImportError:
        pass

# ── MJPEG frame-boundary scanner (inline, no _camera needed) ─────────────────
# Build synthetic MJPEG: SOI + EOI pairs separated by non-JPEG garbage.
SOI = bytes([0xFF, 0xD8])
EOI = bytes([0xFF, 0xD9])

def make_fake_jpeg(payload=b''):
    return SOI + payload + EOI

# Module exposes next_mjpeg_frame / jpeg_dimensions through stream_mjpeg; we
# test the observable behaviour rather than internal helpers.
fake_mjpeg_1 = make_fake_jpeg()                        # 4 bytes
fake_mjpeg_2 = make_fake_jpeg(b'\x00' * 10)           # 14 bytes
two_frame_stream = fake_mjpeg_1 + fake_mjpeg_2

assert len(fake_mjpeg_1) == 4
assert len(two_frame_stream) == 18

# ── Kernel-tier tests (only on device) ───────────────────────────────────────
if HAS_CAMERA:
    # ── open / close lifecycle ────────────────────────────────────────────────
    cap2 = camera.VideoCapture(0, width=320, height=240, fps=30)
    cap2.open()
    assert cap2.isOpened(), "camera.open() must set isOpened() True"

    # ── metadata via get() ────────────────────────────────────────────────────
    assert cap2.get(camera.CAP_PROP_FRAME_WIDTH)  == 320.0, "get(WIDTH)"
    assert cap2.get(camera.CAP_PROP_FRAME_HEIGHT) == 240.0, "get(HEIGHT)"
    assert cap2.get(camera.CAP_PROP_FPS)          == 30.0,  "get(FPS)"

    # ── info() dict ───────────────────────────────────────────────────────────
    inf = _camera.info()
    assert isinstance(inf, dict),       "info() must return dict"
    assert inf['cam_width']  == 320,    "info cam_width mismatch"
    assert inf['cam_height'] == 240,    "info cam_height mismatch"
    assert inf['cam_fps']    == 30,     "info cam_fps mismatch"
    assert 'cam_backend' in inf,        "info must contain cam_backend"
    assert 'cam_frames'  in inf,        "info must contain cam_frames"

    # ── capture first frame ───────────────────────────────────────────────────
    ok, frame1 = cap2.read()
    assert ok,                          "first read must succeed"
    assert isinstance(frame1, bytes),   "frame must be bytes"
    assert len(frame1) == 320*240*3,    f"expected {320*240*3} bytes, got {len(frame1)}"

    # After one read, frame counter must be ≥ 1
    inf2 = _camera.info()
    assert inf2['cam_frames'] >= 1, "frame count must be >= 1 after first read"

    # ── animated test pattern: consecutive frames must differ ─────────────────
    ok2, frame2 = cap2.read()
    assert ok2, "second read must succeed"
    different = any(a != b for a, b in zip(frame1, frame2))
    assert different, "consecutive frames must differ (animated scan line)"

    # ── display_frame must not raise ──────────────────────────────────────────
    _camera.display_frame(frame1, 320, 240)

    # display_frame with mismatched size must raise ValueError
    try:
        _camera.display_frame(b'\x00' * 10, 320, 240)
        assert False, "display_frame with undersized buffer must raise"
    except ValueError:
        pass

    # ── stream_mjpeg on synthetic stream ─────────────────────────────────────
    n = _camera.stream_mjpeg(two_frame_stream)
    assert isinstance(n, int), "stream_mjpeg must return int"
    assert n == 2, f"expected 2 frames, got {n}"

    # stream_mjpeg on empty bytes → 0
    assert _camera.stream_mjpeg(b'') == 0, "empty stream must return 0 frames"

    # ── imshow wrapper ────────────────────────────────────────────────────────
    camera.imshow("test", frame1, 320, 240)  # must not raise

    # ── invalid open params must fail ─────────────────────────────────────────
    try:
        _camera.open(0, 0, 30)
        assert False, "zero dimensions must raise ValueError"
    except ValueError:
        pass

    try:
        _camera.open(99999, 99999, 30)
        assert False, "oversized resolution must raise ValueError"
    except ValueError:
        pass

    # ── release ───────────────────────────────────────────────────────────────
    cap2.release()
    assert not cap2.isOpened(), "after release() isOpened must be False"

    # double-release must not raise
    cap2.release()

    # read after release → (False, None)
    ok3, frame3 = cap2.read()
    assert not ok3,       "read after release must return False"
    assert frame3 is None, "read after release must return None"

    # ── context-manager protocol ──────────────────────────────────────────────
    with camera.VideoCapture(0, width=160, height=120, fps=15) as cap3:
        assert cap3.isOpened(), "camera must be open inside with-block"
        ok4, f4 = cap3.read()
        assert ok4, "read inside with-block must succeed"
        assert len(f4) == 160 * 120 * 3, "frame size must match 160x120"
    assert not cap3.isOpened(), "camera must be closed after with-block exit"

print("PASS: test_camera")
