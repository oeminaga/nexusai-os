# cv2.py — OpenCV-compatible API for NexusAI OS video playback
#
# Provides a subset of the cv2 (OpenCV) interface for bare-metal NexusAI OS:
#   • VideoCapture — read frames from camera or video files (MJPEG, raw RGB)
#   • imshow()    — display frames on the active VGA/virtio-gpu display
#   • waitKey()   — minimal stub for compatibility (no event loop)
#
# Example usage:
#
#   import cv2
#
#   # Play video from file
#   cap = cv2.VideoCapture("/path/to/video.mjpeg")
#   while cap.isOpened():
#       ret, frame = cap.read()
#       if not ret:
#           break
#       cv2.imshow("Video", frame)
#   cap.release()
#
#   # Capture from camera
#   cap = cv2.VideoCapture(0)
#   ret, frame = cap.read()
#   cv2.imshow("Camera", frame)
#   cap.release()

try:
    _camera = __import__('_camera')
    _HAS_CAMERA = True
except ImportError:
    _camera = None
    _HAS_CAMERA = False

_HAS_DEMO_STREAM = _HAS_CAMERA and hasattr(_camera, 'demo_stream_open') and hasattr(_camera, 'demo_stream_read') and hasattr(_camera, 'demo_stream_close')
_HAS_DEMO_STREAM_BLIT = _HAS_DEMO_STREAM and hasattr(_camera, 'demo_stream_blit')
_HAS_RAW_STREAM = _HAS_CAMERA and hasattr(_camera, 'raw_stream_open') and hasattr(_camera, 'raw_stream_upload') and hasattr(_camera, 'raw_stream_commit') and hasattr(_camera, 'raw_stream_close')
_HAS_RAW_STREAM_BLIT = _HAS_RAW_STREAM and hasattr(_camera, 'raw_stream_blit')
_HAS_MJPEG_STREAM = _HAS_CAMERA and hasattr(_camera, 'mjpeg_stream_open') and hasattr(_camera, 'mjpeg_stream_upload') and hasattr(_camera, 'mjpeg_stream_commit') and hasattr(_camera, 'mjpeg_stream_close')
_HAS_MJPEG_STREAM_BLIT = _HAS_MJPEG_STREAM and hasattr(_camera, 'mjpeg_stream_blit')
_HAS_MJPEG_DEMO_STREAM = _HAS_CAMERA and hasattr(_camera, 'mjpeg_demo_stream_open') and hasattr(_camera, 'mjpeg_stream_close')
_HAS_MJPEG_SWITCH_TO_DEMO = _HAS_CAMERA and hasattr(_camera, 'mjpeg_stream_switch_to_demo')
_HAS_DEMO_STREAM_FRAME_INDEX = _HAS_CAMERA and hasattr(_camera, 'demo_stream_frame_index')
_HAS_DEMO_FRAME = _HAS_CAMERA and hasattr(_camera, 'demo_frame')
_HAS_STREAM_WORKER_PROBE = _HAS_CAMERA and hasattr(_camera, 'stream_worker_has_frames')
_HAS_GPU_3D = _HAS_CAMERA and hasattr(_camera, 'gpu_3d_status') and hasattr(_camera, 'gpu_3d_probe')
_HAS_GPU_3D_RESOURCE = _HAS_CAMERA and hasattr(_camera, 'gpu_3d_resource_probe')

try:
    import os
    _HAS_OS = True
except ImportError:
    _HAS_OS = False

try:
    import time as _time
    _HAS_TIME = True
except ImportError:
    _time = None
    _HAS_TIME = False


def _require_camera():
    if _camera is None:
        raise ImportError("Camera/display backend not available (_camera module missing)")
    return _camera


def gpu_3d_status():
    """Return GPU 3D status as a dict for OpenGL/virgl readiness checks."""
    if not _HAS_GPU_3D:
        return {
            'feature': 'unavailable',
            'capsets': 0,
            'guest_submit': False,
            'virgl_capset': 0,
            'virgl_version': 0,
            'virgl_size': 0,
        }

    feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size = _require_camera().gpu_3d_status()
    return {
        'feature': feature,
        'capsets': int(capsets),
        'guest_submit': bool(guest_submit),
        'virgl_capset': int(virgl_capset),
        'virgl_version': int(virgl_version),
        'virgl_size': int(virgl_size),
    }


def gpu_3d_probe():
    """Actively probe guest-side 3D submission support (context create/destroy)."""
    if not _HAS_GPU_3D:
        return False
    return bool(_require_camera().gpu_3d_probe())


def gpu_3d_resource_probe():
    """Actively probe guest-side 3D resource attach/detach support."""
    if not _HAS_GPU_3D_RESOURCE:
        return False
    return bool(_require_camera().gpu_3d_resource_probe())


# ── VideoCapture property constants (OpenCV-compatible) ──────────────────────

CAP_PROP_POS_MSEC       = 0
CAP_PROP_POS_FRAMES     = 1
CAP_PROP_POS_AVI_RATIO  = 2
CAP_PROP_FRAME_WIDTH    = 3
CAP_PROP_FRAME_HEIGHT   = 4
CAP_PROP_FPS            = 5
CAP_PROP_FOURCC         = 6
CAP_PROP_FRAME_COUNT    = 7

# Keep demo sources within kernel video stream bounds.
DEMO_STREAM_MAX_W       = 640
DEMO_STREAM_MAX_H       = 480


# ── VideoCapture class ────────────────────────────────────────────────────────

# asyncio support without importing it: under MicroPython a generator IS
# awaitable, CPython wants it marked.
try:
    from types import coroutine as _coro
except Exception:
    def _coro(fn):
        return fn


class VideoCapture:
    """OpenCV-compatible video capture from camera or file.

    Parameters
    ----------
    source : int or str
        • int (0, 1, ...) — camera device index (1 forces HDMI RX, 2 forces USB UVC)
        • str "hdmi"      — force HDMI RX camera backend
        • str "usb"/"uvc" — force USB UVC capture-dongle backend
        • str "usb0"/"usb1" — that USB camera, read on its own without
          changing the selected one: two captures run in one loop (see
          read_nowait).  width/height/fps are not applied.
        • str — path to video file (supports .mjpeg, .raw/.rgb/.bin RGB888)

    Keyword arguments for camera mode:
        width  : int — requested capture width  (default 640)
        height : int — requested capture height (default 480)
        fps    : int — requested frame rate     (default 30)
    """

    @staticmethod
    def _source_is_hdmi(source):
        if isinstance(source, str):
            s = source.strip().lower()
            return s in ('hdmi', 'hdmi-in', 'hdmi_rx', 'hdmirx', 'camera:hdmi')
        return isinstance(source, int) and source == 1

    @staticmethod
    def _source_is_usb(source):
        if isinstance(source, str):
            s = source.strip().lower()
            return s in ('usb', 'uvc', 'usb-uvc', 'camera:usb', 'usb0', 'usb1')
        return isinstance(source, int) and source == 2

    @staticmethod
    def _source_usb_index(source):
        """0 or 1 for 'usb0' / 'usb1', else None (the selected camera)."""
        if isinstance(source, str):
            s = source.strip().lower()
            if s in ('usb0', 'usb1'):
                return int(s[3])
        return None

    def __init__(self, source, width=640, height=480, fps=30):
        self._source = source
        self._is_camera = (isinstance(source, int)
                           or self._source_is_hdmi(source)
                           or self._source_is_usb(source))
        self._is_hdmi_camera = self._source_is_hdmi(source)
        self._is_usb_camera = self._source_is_usb(source)
        self._usb_k = self._source_usb_index(source)
        self._is_demo = isinstance(source, str) and source.startswith('demo:')
        self._opened = False
        self._width = width
        self._height = height
        self._fps = fps

        # File playback state
        self._file_data = None
        self._file_format = None  # 'mjpeg' or 'raw'
        self._frame_index = 0
        self._frame_count = 0
        self._mjpeg_offset = 0
        self._last_error = ''
        self._demo_background = None
        self._demo_square_row = None
        self._demo_square_size = 40
        self._demo_streaming = False
        self._demo_stream_blit = False
        self._raw_streaming = False
        self._mjpeg_streaming = False

        # Match OpenCV-style behavior: construction attempts to open immediately.
        # Keep missing/invalid sources non-fatal so callers can rely on isOpened().
        try:
            self.open()
        except Exception as exc:
            self._opened = False
            self._last_error = str(exc)

    def open(self):
        """Open the video source. Returns self for method chaining."""
        if self._is_camera:
            cam = _require_camera()
            if self._usb_k is not None:
                if not (hasattr(cam, 'read_usb') and cam.usb_present(self._usb_k)):
                    raise OSError(19)  # ENODEV: no USB camera with that number
            elif self._is_hdmi_camera and hasattr(cam, 'open_hdmi'):
                cam.open_hdmi(self._width, self._height, self._fps)
            elif self._is_usb_camera and hasattr(cam, 'open_usb'):
                cam.open_usb(self._width, self._height, self._fps)
            else:
                cam.open(self._width, self._height, self._fps)
            self._opened = True
            # Read camera dimensions
            info = cam.info()
            self._width = info.get('cam_width', self._width)
            self._height = info.get('cam_height', self._height)
            self._fps = info.get('cam_fps', self._fps)
            self._last_error = ''
        elif self._is_demo:
            # Clamp demo requests to the kernel's stream buffer bounds.
            if self._width <= 0:
                self._width = 1
            if self._height <= 0:
                self._height = 1
            if self._width > DEMO_STREAM_MAX_W:
                self._width = DEMO_STREAM_MAX_W
            if self._height > DEMO_STREAM_MAX_H:
                self._height = DEMO_STREAM_MAX_H
            self._frame_index = 0
            if self._source == 'demo:mjpeg':
                self._file_format = 'mjpeg'
                self._frame_count = 0
                self._mjpeg_streaming = False
                if _HAS_MJPEG_DEMO_STREAM and self._worker_has_frames():
                    try:
                        _require_camera().mjpeg_demo_stream_open(self._width, self._height, self._fps)
                        self._mjpeg_streaming = True
                        # Query actual stream dimensions from the kernel
                        if hasattr(_camera, 'demo_stream_info'):
                            dims = _camera.demo_stream_info()
                            if dims is not None:
                                self._width, self._height = dims
                    except Exception:
                        self._mjpeg_streaming = False

                # Some targets expose demo:mjpeg symbolically but don't provide
                # an actual MJPEG stream backend; fall back to synthetic demo
                # frames so VideoPlayer never gets stuck in a paused state.
                if not self._mjpeg_streaming:
                    self._file_format = 'demo'
                    self._frame_count = 120
                    self._demo_streaming = False
                    self._demo_stream_blit = False
                    if _HAS_DEMO_STREAM and self._worker_has_frames():
                        try:
                            _require_camera().demo_stream_open(self._width, self._height, self._fps)
                            self._demo_streaming = True
                            self._demo_stream_blit = True
                        except Exception:
                            self._demo_streaming = False
                            self._demo_stream_blit = False
                    if not self._demo_streaming:
                        self._prepare_demo_cache()
            else:
                self._file_format = 'demo'
                self._frame_count = 120
                self._demo_streaming = False
                self._demo_stream_blit = False
                if _HAS_DEMO_STREAM and self._worker_has_frames():
                    try:
                        _require_camera().demo_stream_open(self._width, self._height, self._fps)
                        self._demo_streaming = True
                        self._demo_stream_blit = True
                    except Exception:
                        self._demo_streaming = False
                        self._demo_stream_blit = False
                if not self._demo_streaming:
                    self._prepare_demo_cache()
            self._opened = True
            self._last_error = ''
        else:
            # File-based capture
            if not _HAS_OS:
                raise ImportError("File I/O not available (os module missing)")
            path = str(self._source)
            try:
                with open(path, 'rb') as f:
                    self._file_data = f.read()
            except Exception as e:
                self._last_error = "Failed to open video file: %s" % path
                raise IOError("Failed to open video file: %s" % path)

            # Detect format
            if path.endswith('.mjpeg') or path.endswith('.mjpg'):
                self._file_format = 'mjpeg'
                self._mjpeg_offset = 0
                # Count frames by scanning for JPEG markers
                self._frame_count = self._count_mjpeg_frames()
                self._mjpeg_streaming = False
                first_frame = self._next_mjpeg_frame_from(0)
                if first_frame is not None:
                    start, end = first_frame
                    w, h = self._parse_jpeg_dimensions(self._file_data[start:end])
                    if w is not None and h is not None:
                        self._width = w
                        self._height = h
                if _HAS_MJPEG_STREAM and self._frame_count > 0 and self._worker_has_frames():
                    try:
                        cam = _require_camera()
                        cam.mjpeg_stream_open(self._width, self._height, self._fps, len(self._file_data))
                        chunk = 4096
                        offset = 0
                        while offset < len(self._file_data):
                            end = offset + chunk
                            cam.mjpeg_stream_upload(offset, self._file_data[offset:end])
                            offset = end
                        self._mjpeg_streaming = bool(cam.mjpeg_stream_commit())
                    except Exception:
                        self._mjpeg_streaming = False
            elif path.endswith('.rgb') or path.endswith('.raw') or path.endswith('.bin'):
                self._file_format = 'raw'
                # Expect raw RGB888: frame_size = width * height * 3
                frame_size = self._width * self._height * 3
                self._frame_count = len(self._file_data) // frame_size
                self._raw_streaming = False
                if _HAS_RAW_STREAM and self._frame_count > 0 and self._worker_has_frames():
                    try:
                        cam = _require_camera()
                        cam.raw_stream_open(self._width, self._height, self._fps, len(self._file_data))
                        chunk = 4096
                        offset = 0
                        while offset < len(self._file_data):
                            end = offset + chunk
                            cam.raw_stream_upload(offset, self._file_data[offset:end])
                            offset = end
                        self._raw_streaming = bool(cam.raw_stream_commit())
                    except Exception:
                        self._raw_streaming = False
            else:
                raise ValueError("Unsupported video format: %s" % path)

            self._frame_index = 0
            self._opened = True
            self._last_error = ''

        return self

    def error(self):
        return self._last_error

    def isOpened(self):
        """Return True if the video source is open."""
        return self._opened

    def release(self):
        """Close the video source and free resources."""
        if self._usb_k is not None:
            pass  # a numbered USB camera never owned the shared open camera
        elif self._is_camera and _HAS_CAMERA:
            _require_camera().close()
        elif self._is_demo and self._demo_streaming and _HAS_DEMO_STREAM:
            try:
                _require_camera().demo_stream_close()
            except Exception:
                pass
        elif self._is_demo and self._mjpeg_streaming and (_HAS_MJPEG_STREAM or _HAS_MJPEG_DEMO_STREAM):
            try:
                _require_camera().mjpeg_stream_close()
            except Exception:
                pass
        elif self._file_format == 'mjpeg' and self._mjpeg_streaming and _HAS_MJPEG_STREAM:
            try:
                _require_camera().mjpeg_stream_close()
            except Exception:
                pass
        elif self._file_format == 'raw' and self._raw_streaming and _HAS_RAW_STREAM:
            try:
                _require_camera().raw_stream_close()
            except Exception:
                pass
        self._opened = False
        self._file_data = None
        self._demo_streaming = False
        self._demo_stream_blit = False
        self._raw_streaming = False
        self._mjpeg_streaming = False

    def _worker_has_frames(self):
        """Check if the core-1 stream worker has produced at least one frame."""
        if not _HAS_STREAM_WORKER_PROBE:
            return True  # assume yes if probe unavailable
        try:
            return bool(_require_camera().stream_worker_has_frames())
        except Exception:
            return True

    def uses_native_blit(self):
        return ((self._is_demo and self._demo_streaming and self._demo_stream_blit and _HAS_DEMO_STREAM_BLIT) or
            (self._file_format == 'raw' and self._raw_streaming and _HAS_RAW_STREAM_BLIT) or
            (self._file_format == 'mjpeg' and self._mjpeg_streaming and _HAS_MJPEG_STREAM_BLIT))

    def blit(self, x, y):
        if not self.uses_native_blit():
            return False
        try:
            if self._is_demo and self._demo_streaming:
                return bool(_require_camera().demo_stream_blit(x, y))
            if self._file_format == 'mjpeg':
                return bool(_require_camera().mjpeg_stream_blit(x, y))
            return bool(_require_camera().raw_stream_blit(x, y))
        except Exception:
            return False

    def fallback_from_native_blit(self):
        """Switch native-blit sources to a software-readable path.

        Used when the kernel/native stream opens successfully but no frames ever
        make it to the screen.  For embedded `demo:mjpeg` there is no file data
        to decode from, so fall back to the synthetic demo frames instead.
        """
        if self._is_demo and self._file_format == 'mjpeg':
            print('[cv2] demo:mjpeg native blit stalled; switching to software demo frames')
            switched = False
            if self._mjpeg_streaming and _HAS_MJPEG_SWITCH_TO_DEMO:
                try:
                    _require_camera().mjpeg_stream_switch_to_demo(self._width, self._height, self._fps)
                    switched = True
                except Exception:
                    switched = False
            self._mjpeg_streaming = False
            self._file_format = 'demo'
            self._frame_count = 120
            self._demo_streaming = switched
            self._demo_stream_blit = switched
            return True

        if self._is_demo and self._file_format == 'demo' and self._demo_streaming and self._demo_stream_blit:
            print('[cv2] demo native blit stalled; switching to software frame generation')
            # Avoid reading the shared demo stream buffer from Python after a
            # failed native-blit handoff. Falling back to demo_frame() keeps
            # rendering single-owner and avoids racing the worker stream.
            if _HAS_DEMO_STREAM:
                try:
                    _require_camera().demo_stream_close()
                except Exception:
                    pass
            self._demo_streaming = False
            self._demo_stream_blit = False
            return True

        if self._file_format == 'mjpeg' and self._mjpeg_streaming:
            print('[cv2] mjpeg native blit stalled; switching to software decode')
            if _HAS_MJPEG_STREAM or _HAS_MJPEG_DEMO_STREAM:
                try:
                    _require_camera().mjpeg_stream_close()
                except Exception:
                    pass
            self._mjpeg_streaming = False
            self._mjpeg_offset = 0
            return True

        if self._file_format == 'raw' and self._raw_streaming:
            print('[cv2] raw native blit stalled; switching to software frame reads')
            if _HAS_RAW_STREAM:
                try:
                    _require_camera().raw_stream_close()
                except Exception:
                    pass
            self._raw_streaming = False
            self._frame_index = 0
            return True

        return False

    def read(self):
        """Read the next frame.

        Returns
        -------
        (True, frame) : tuple
            On success, frame is bytes (RGB888 packed, width*height*3)
        (False, None) : tuple
            If end of video or error
        """
        if not self._opened:
            return False, None

        if self._usb_k is not None:
            # Wait up to ~1 s for this camera's next frame.
            cam = _require_camera()
            for _ in range(1000):
                got = self.read_nowait()
                if got[0]:
                    return got
                if not cam.usb_present(self._usb_k):
                    break
                if _time is not None and hasattr(_time, 'sleep_ms'):
                    _time.sleep_ms(1)
            return False, None
        if self._is_camera:
            try:
                data = _require_camera().read()
                return True, data
            except Exception:
                return False, None
        else:
            # File playback
            if self._file_format == 'mjpeg':
                return self._read_mjpeg_frame()
            elif self._file_format == 'demo':
                return self._read_demo_frame()
            elif self._file_format == 'raw':
                return self._read_raw_frame()
            else:
                return False, None

    @_coro
    def read_async(self):
        """read() for asyncio tasks: ``ok, frame = await cap.read_async()``.
        Other tasks run while a USB camera's next frame is awaited, and get
        one turn per frame on every other source (reading or decoding one
        frame does not yield)."""
        yield None
        if not self._opened or self._usb_k is None:
            return self.read()
        cam = _require_camera()
        for _ in range(500):
            got = self.read_nowait()
            if got[0]:
                return got
            if not cam.usb_present(self._usb_k):
                break
            yield 2
        return False, None

    def read_nowait(self):
        """A new frame if one is ready, without waiting: (True, frame) or
        (False, None).  The call for one loop serving 'usb0' and 'usb1';
        other sources behave like read().  The frame size is then what
        get(CAP_PROP_FRAME_WIDTH / _HEIGHT) reports."""
        if self._usb_k is None:
            return self.read()
        if not self._opened:
            return False, None
        try:
            got = _require_camera().read_usb(self._usb_k)
        except Exception:
            return False, None
        if got is None:
            return False, None
        self._width, self._height = got[1], got[2]
        return True, got[0]

    def _native_stream_frame_index(self):
        if not self.uses_native_blit() or not _HAS_DEMO_STREAM_FRAME_INDEX:
            return None
        try:
            frame_index = _require_camera().demo_stream_frame_index()
        except Exception:
            return None
        if frame_index is None:
            return None
        return int(frame_index)

    def get(self, prop_id):
        """Get a video property (OpenCV CAP_PROP_* constants).

        Supported properties:
            CAP_PROP_FRAME_WIDTH  (3) — frame width in pixels
            CAP_PROP_FRAME_HEIGHT (4) — frame height in pixels
            CAP_PROP_FPS          (5) — frame rate
            CAP_PROP_POS_FRAMES   (1) — current frame index
            CAP_PROP_FRAME_COUNT  (7) — total frame count (0 if unknown)
        """
        if prop_id == CAP_PROP_FRAME_WIDTH:
            return float(self._width)
        elif prop_id == CAP_PROP_FRAME_HEIGHT:
            return float(self._height)
        elif prop_id == CAP_PROP_FPS:
            return float(self._fps)
        elif prop_id == CAP_PROP_POS_FRAMES:
            native_frame_index = self._native_stream_frame_index()
            if native_frame_index is not None:
                self._frame_index = native_frame_index
            return float(self._frame_index)
        elif prop_id == CAP_PROP_FRAME_COUNT:
            return float(self._frame_count)
        else:
            return 0.0

    def set(self, prop_id, value):
        """Set a video property (limited support).

        Supported:
            CAP_PROP_POS_FRAMES (1) — seek to frame index
        """
        if prop_id == CAP_PROP_POS_FRAMES:
            frame_idx = int(value)
            if 0 <= frame_idx < self._frame_count:
                self._frame_index = frame_idx
                if self._file_format == 'mjpeg':
                    # Rescan from beginning to reach frame_idx
                    self._mjpeg_offset = 0
                    for _ in range(frame_idx):
                        frame_info = self._next_mjpeg_frame()
                        if frame_info is None:
                            break
                        self._mjpeg_offset = frame_info[1]
                elif self._file_format == 'raw':
                    # Direct seek in raw RGB
                    pass  # index is already updated
                elif self._file_format == 'demo':
                    pass
                return True
        return False

    # ── Internal helpers ──────────────────────────────────────────────────────

    def _count_mjpeg_frames(self):
        """Count frames in MJPEG stream by scanning markers."""
        count = 0
        offset = 0
        while True:
            info = self._next_mjpeg_frame_from(offset)
            if info is None:
                break
            offset = info[1]
            count += 1
        return count

    def _next_mjpeg_frame_from(self, offset):
        """Locate next JPEG frame in file data starting at offset.
        Returns (start, end) or None."""
        data = self._file_data
        if data is None:
            return None
        length = len(data)
        if offset + 2 > length:
            return None

        # Find SOI (0xFF 0xD8)
        i = offset
        while i + 1 < length:
            if data[i] == 0xFF and data[i + 1] == 0xD8:
                break
            i += 1
        if i + 1 >= length:
            return None
        start = i

        # Find EOI (0xFF 0xD9)
        j = start + 2
        while j + 1 < length:
            if data[j] == 0xFF and data[j + 1] == 0xD9:
                return (start, j + 2)
            j += 1
        return None

    def _next_mjpeg_frame(self):
        """Advance to next MJPEG frame from current offset."""
        return self._next_mjpeg_frame_from(self._mjpeg_offset)

    def _read_mjpeg_frame(self):
        """Read next MJPEG frame, decode to RGB888 (placeholder tile)."""
        if self._mjpeg_streaming:
            self._frame_index += 1
            if self._frame_count > 0 and self._frame_index >= self._frame_count:
                self._frame_index = 0
            return True, None

        info = self._next_mjpeg_frame()
        if info is None:
            return False, None

        data = self._file_data
        if data is None:
            return False, None

        start, end = info
        jpeg_data = data[start:end]
        self._mjpeg_offset = end
        self._frame_index += 1

        # Parse JPEG dimensions from SOF marker
        w, h = self._parse_jpeg_dimensions(jpeg_data)
        if w is None or h is None:
            w, h = self._width, self._height
        else:
            self._width = w
            self._height = h

        # TODO: Full JPEG decode not yet implemented.
        # For now, return a placeholder solid-color tile to indicate frame presence.
        # Replace this with a real JPEG decoder (e.g., tiny-jpeg or similar).
        placeholder = self._generate_placeholder_frame(w, h, self._frame_index)
        return True, placeholder

    def _parse_jpeg_dimensions(self, data):
        """Extract (width, height) from JPEG SOF marker."""
        i = 0
        length = len(data)
        while i + 3 < length:
            if data[i] != 0xFF:
                i += 1
                continue
            marker = data[i + 1]
            # SOF0, SOF1, SOF2
            if marker in (0xC0, 0xC1, 0xC2) and i + 8 < length:
                h = (data[i + 5] << 8) | data[i + 6]
                w = (data[i + 7] << 8) | data[i + 8]
                return w, h
            # SOI/EOI have no length
            if marker in (0xD8, 0xD9):
                i += 2
            else:
                # Other markers: skip segment
                if i + 3 < length:
                    seg_len = (data[i + 2] << 8) | data[i + 3]
                    i += 2 + seg_len
                else:
                    i += 2
        return None, None

    def _generate_placeholder_frame(self, w, h, frame_idx):
        """Generate a solid-color RGB888 frame as a placeholder."""
        # Cycle through colors per frame
        colors = [
            (220, 40, 40),   # red
            (40, 200, 40),   # green
            (40, 40, 220),   # blue
            (220, 220, 40),  # yellow
            (40, 220, 220),  # cyan
            (220, 40, 220),  # magenta
        ]
        r, g, b = colors[frame_idx % len(colors)]
        # Create packed RGB888 bytearray
        frame_size = w * h * 3
        frame = bytearray(frame_size)
        for i in range(0, frame_size, 3):
            frame[i] = r
            frame[i + 1] = g
            frame[i + 2] = b
        return bytes(frame)

    def _prepare_demo_cache(self):
        if self._width <= 0 or self._height <= 0:
            self._demo_background = None
            self._demo_square_row = None
            return

        frame_size = self._width * self._height * 3
        background = bytearray(frame_size)
        offset = 0
        for y in range(self._height):
            g = (y * 255) // self._height
            for x in range(self._width):
                background[offset] = (x * 255) // self._width
                background[offset + 1] = g
                background[offset + 2] = 100
                offset += 3

        sq_size = self._demo_square_size
        if sq_size > self._width:
            sq_size = self._width
        if sq_size > self._height:
            sq_size = self._height
        if sq_size < 1:
            sq_size = 1
        self._demo_square_size = sq_size
        self._demo_background = background
        self._demo_square_row = bytes((255, 255, 0) * sq_size)

    def _read_demo_frame(self):
        """Generate a synthetic RGB888 demo animation without filesystem I/O."""
        if self._width <= 0 or self._height <= 0:
            return False, None

        if self._demo_streaming and _HAS_DEMO_STREAM:
            frame_size = self._width * self._height * 3
            try:
                frame = _require_camera().demo_stream_read(frame_size)
            except Exception:
                frame = None
            if frame is not None:
                self._frame_index += 1
                if self._frame_count > 0 and self._frame_index >= self._frame_count:
                    self._frame_index = 0
                return True, frame

        # Prefer native demo_frame() — generates the frame in Rust without
        # any large Python allocations or pixel loops that stress the VM.
        if _HAS_DEMO_FRAME:
            try:
                frame = _require_camera().demo_frame(self._width, self._height, self._frame_index)
            except Exception:
                frame = None
            if frame is not None:
                self._frame_index += 1
                if self._frame_count > 0 and self._frame_index >= self._frame_count:
                    self._frame_index = 0
                return True, frame

        if self._demo_background is None or self._demo_square_row is None:
            self._prepare_demo_cache()
        if self._demo_background is None or self._demo_square_row is None:
            return False, None

        frame_idx = self._frame_index
        bg = self._demo_background
        frame = bytearray(len(bg))
        for i in range(len(bg)):
            frame[i] = bg[i]
        sq_size = self._demo_square_size
        max_x = self._width - sq_size
        if max_x < 1:
            max_x = 1
        sq_x = (frame_idx * 18) % max_x
        sq_y = self._height // 2 - sq_size // 2
        if sq_y < 0:
            sq_y = 0

        row_len = sq_size * 3
        row_data = self._demo_square_row
        for row in range(sq_size):
            y = sq_y + row
            if y >= self._height:
                break
            start = (y * self._width + sq_x) * 3
            for col in range(row_len):
                frame[start + col] = row_data[col]

        self._frame_index += 1
        if self._frame_count > 0 and self._frame_index >= self._frame_count:
            self._frame_index = 0
        return True, bytes(frame)

    def _read_raw_frame(self):
        """Read next frame from raw RGB888 file."""
        if self._raw_streaming:
            self._frame_index += 1
            if self._frame_count > 0 and self._frame_index >= self._frame_count:
                self._frame_index = 0
            return True, None

        data = self._file_data
        if data is None:
            return False, None

        frame_size = self._width * self._height * 3
        start = self._frame_index * frame_size
        end = start + frame_size

        if end > len(data):
            return False, None

        frame = data[start:end]
        self._frame_index += 1
        return True, frame

    # ── Context manager ───────────────────────────────────────────────────────

    def __enter__(self):
        return self.open()

    def __exit__(self, *args):
        self.release()


# ── Display functions ─────────────────────────────────────────────────────────

def imshow(window_name, frame, width=None, height=None, fit=None):
    """Display a frame on the active display (VGA/virtio-gpu).

    Parameters
    ----------
    window_name : str
        Window title (ignored on bare-metal, no windowing system)
    frame : bytes or bytearray
        Packed RGB888 frame data (width * height * 3 bytes)
    width : int, optional
        Frame width in pixels (auto-detected from frame size if omitted)
    height : int, optional
        Frame height in pixels (auto-detected from frame size if omitted)
    fit : str, optional
        None = 1:1, centred.  'contain', 'cover' or 'stretch' = scaled to
        the whole screen (see camera.imshow).
    """
    if not _HAS_CAMERA:
        raise ImportError("Display not available (_camera module missing)")

    # Convert to bytes if needed
    if hasattr(frame, 'tobytes'):
        frame = frame.tobytes()

    # Auto-detect dimensions if not provided
    if width is None or height is None:
        # Common resolutions
        size = len(frame) // 3
        if size == 640 * 480:
            width, height = 640, 480
        elif size == 320 * 240:
            width, height = 320, 240
        elif size == 1280 * 720:
            width, height = 1280, 720
        elif size == 1920 * 1080:
            width, height = 1920, 1080
        else:
            # Default to 640x480 if unknown
            width, height = 640, 480

    if fit is None:
        _require_camera().display_frame(frame, width, height)
    else:
        fits = ('contain', 'cover', 'stretch')
        if fit not in fits:
            raise ValueError("fit must be one of 'contain', 'cover', 'stretch'")
        _require_camera().display_frame_fit(frame, width, height, fits.index(fit))


def waitKey(delay=0):
    """Wait for a key press (stub for OpenCV compatibility).

    Parameters
    ----------
    delay : int
        Milliseconds to wait (ignored on bare-metal, returns immediately)

    Returns
    -------
    int
        Always returns -1 (no key pressed, no event loop available)
    """
    # Bare-metal has no event loop; this is a no-op for compatibility
    return -1


def destroyAllWindows():
    """Close all display windows (no-op on bare-metal)."""
    pass


def probe_demo_mjpeg_progress(samples=6, interval_ms=120):
    """Return (opened, native_blit, start_frame, max_frame) for demo:mjpeg.

    Intended for runtime regression checks in constrained CLI environments.
    """
    cap = VideoCapture('demo:mjpeg', width=320, height=240, fps=8)
    opened = cap.isOpened()
    native = cap.uses_native_blit() if opened else False
    start = int(cap.get(CAP_PROP_POS_FRAMES)) if opened else -1
    max_frame = start

    if opened and native:
        n = int(samples)
        if n < 1:
            n = 1
        delay_ms = int(interval_ms)
        if delay_ms < 0:
            delay_ms = 0
        for _ in range(n):
            ok, _frame = cap.read()
            if not ok:
                break
            cur = int(cap._frame_index)
            if cur > max_frame:
                max_frame = cur
            if delay_ms > 0 and _HAS_TIME:
                try:
                    _time.sleep_ms(delay_ms)
                except Exception:
                    pass

    cap.release()
    return opened, native, start, max_frame


def p():
    opened, native, start, max_frame = probe_demo_mjpeg_progress(6, 0)
    return "FRAMECHK %s %s %d %d" % (opened, native, start, max_frame)


def namedWindow(window_name, flags=0):
    """Create a named window (no-op on bare-metal)."""
    pass


def destroyWindow(window_name):
    """Close a named window (no-op on bare-metal)."""
    pass


# ── Video writing (stub for compatibility) ────────────────────────────────────

class VideoWriter:
    """Minimal OpenCV-compatible VideoWriter for raw RGB888 streams.

    Supported output extensions: .raw, .rgb
    Frames are written as packed RGB888 bytes.
    """

    def __init__(self, filename, fourcc, fps, frameSize, isColor=True):
        if not _HAS_OS:
            raise ImportError("File I/O not available (os module missing)")

        self._filename = str(filename)
        self._fourcc = int(fourcc)
        self._fps = int(fps)
        self._is_color = bool(isColor)
        self._opened = False
        self._fh = None
        self._frames_written = 0

        if not isinstance(frameSize, (tuple, list)) or len(frameSize) != 2:
            raise ValueError("frameSize must be (width, height)")

        self._width = int(frameSize[0])
        self._height = int(frameSize[1])
        if self._width <= 0 or self._height <= 0:
            raise ValueError("frameSize width/height must be > 0")

        self._rgb_frame_bytes = self._width * self._height * 3
        self._gray_frame_bytes = self._width * self._height

        if not (self._filename.endswith('.raw') or self._filename.endswith('.rgb')):
            raise ValueError("VideoWriter supports only .raw/.rgb output on NexusAI OS")

        try:
            self._fh = open(self._filename, 'wb')
            self._opened = True
        except Exception as e:
            raise IOError("Failed to open output file: %s" % self._filename)

    def isOpened(self):
        return self._opened

    def write(self, frame):
        if not self._opened or self._fh is None:
            raise IOError("VideoWriter is not opened")

        if hasattr(frame, 'tobytes'):
            frame = frame.tobytes()
        elif isinstance(frame, bytearray):
            frame = bytes(frame)

        if not isinstance(frame, (bytes, bytearray)):
            raise TypeError("frame must be bytes-like")

        frame_len = len(frame)
        if frame_len == self._rgb_frame_bytes:
            self._fh.write(frame)
        elif frame_len == self._gray_frame_bytes:
            # Expand gray to RGB so resulting file is playable by existing raw path.
            rgb = bytearray(self._rgb_frame_bytes)
            j = 0
            for i in range(frame_len):
                p = frame[i]
                rgb[j] = p
                rgb[j + 1] = p
                rgb[j + 2] = p
                j += 3
            self._fh.write(rgb)
        else:
            raise ValueError(
                "frame size mismatch: got %d bytes, expected %d (RGB) or %d (GRAY)"
                % (frame_len, self._rgb_frame_bytes, self._gray_frame_bytes)
            )

        self._frames_written += 1

    def release(self):
        if self._fh is not None:
            try:
                self._fh.close()
            finally:
                self._fh = None
        self._opened = False

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.release()


def VideoWriter_fourcc(*args):
    """Pack 1-4 chars into a FOURCC integer (OpenCV-compatible shape)."""
    if not args:
        return 0

    text = "".join(str(a) for a in args)
    if len(text) > 4:
        text = text[:4]
    while len(text) < 4:
        text += '\x00'

    return (
        (ord(text[0]) & 0xFF)
        | ((ord(text[1]) & 0xFF) << 8)
        | ((ord(text[2]) & 0xFF) << 16)
        | ((ord(text[3]) & 0xFF) << 24)
    )


# ── Color conversion constants (for compatibility) ────────────────────────────

COLOR_BGR2RGB = 4
COLOR_RGB2BGR = 4
COLOR_BGR2GRAY = 6
COLOR_RGB2GRAY = 7
COLOR_GRAY2BGR = 8
COLOR_GRAY2RGB = 8


def cvtColor(src, code):
    """Color space conversion for packed byte buffers.

    Supported input/output layouts:
      - RGB/BGR packed bytes: width*height*3
      - GRAY packed bytes: width*height
    """
    if hasattr(src, 'tobytes'):
        src = src.tobytes()
    elif isinstance(src, bytearray):
        src = bytes(src)

    if not isinstance(src, (bytes, bytearray)):
        raise TypeError("src must be bytes-like")

    code = int(code)

    # Kernel path (2026-12-08): the same arithmetic, run on every core.
    if _img is not None and len(src) > 0:
        if code == COLOR_BGR2RGB:
            if len(src) % 3 != 0:
                raise ValueError("BGR/RGB input must be width*height*3 bytes")
            return _img.convert(src, 0)
        if code == COLOR_BGR2GRAY or code == COLOR_RGB2GRAY:
            if len(src) % 3 != 0:
                raise ValueError("BGR/RGB input must be width*height*3 bytes")
            return _img.convert(src, 2 if code == COLOR_BGR2GRAY else 1)
        if code == COLOR_GRAY2BGR:
            return _img.convert(src, 3)

    if code == COLOR_BGR2RGB or code == COLOR_RGB2BGR:
        if len(src) % 3 != 0:
            raise ValueError("BGR/RGB input must be width*height*3 bytes")
        out = bytearray(len(src))
        for i in range(0, len(src), 3):
            out[i] = src[i + 2]
            out[i + 1] = src[i + 1]
            out[i + 2] = src[i]
        return bytes(out)

    if code == COLOR_BGR2GRAY or code == COLOR_RGB2GRAY:
        if len(src) % 3 != 0:
            raise ValueError("BGR/RGB input must be width*height*3 bytes")
        out = bytearray(len(src) // 3)
        j = 0
        for i in range(0, len(src), 3):
            c0 = src[i]
            c1 = src[i + 1]
            c2 = src[i + 2]

            if code == COLOR_BGR2GRAY:
                b, g, r = c0, c1, c2
            else:
                r, g, b = c0, c1, c2

            # Integer luma approximation: 0.299R + 0.587G + 0.114B
            y = (77 * r + 150 * g + 29 * b) >> 8
            out[j] = y & 0xFF
            j += 1
        return bytes(out)

    if code == COLOR_GRAY2BGR or code == COLOR_GRAY2RGB:
        out = bytearray(len(src) * 3)
        j = 0
        for i in range(len(src)):
            p = src[i]
            out[j] = p
            out[j + 1] = p
            out[j + 2] = p
            j += 3
        return bytes(out)

    raise ValueError("Unsupported color conversion code: %d" % code)


# ── Package metadata ──────────────────────────────────────────────────────────

__version__ = "4.8.0-root"
__all__ = [
    'VideoCapture',
    'VideoWriter',
    'VideoWriter_fourcc',
    'imshow',
    'waitKey',
    'destroyAllWindows',
    'namedWindow',
    'destroyWindow',
    'cvtColor',
    'CAP_PROP_POS_MSEC',
    'CAP_PROP_POS_FRAMES',
    'CAP_PROP_POS_AVI_RATIO',
    'CAP_PROP_FRAME_WIDTH',
    'CAP_PROP_FRAME_HEIGHT',
    'CAP_PROP_FPS',
    'CAP_PROP_FOURCC',
    'CAP_PROP_FRAME_COUNT',
    'COLOR_BGR2RGB',
    'COLOR_RGB2BGR',
    'COLOR_BGR2GRAY',
    'COLOR_RGB2GRAY',
    'COLOR_GRAY2BGR',
    'COLOR_GRAY2RGB',
    'gpu_3d_status',
    'gpu_3d_probe',
    'gpu_3d_resource_probe',
]


# ── Frame processing on every core (2026-12-08) ──────────────────────────────
#
# Frames here are packed bytes (RGB888 = width*height*3, grey = width*height),
# not numpy arrays, so the calls that need the picture's shape take it as
# `size=(width, height)`.  Each call runs in the kernel as row bands on the
# worker pool: Python on the device has no threads, and a Python loop over a
# 1080p frame takes seconds.  Typical use:
#
#   ok, frame = cap.read()                               # 1920x1080 RGB
#   small = cv2.resize(frame, (640, 360), size=(1920, 1080))
#   gray  = cv2.cvtColor(small, cv2.COLOR_RGB2GRAY)
#   soft  = cv2.blur(gray, 5, size=(640, 360))
#   _, mask = cv2.threshold(soft, 128, 255, cv2.THRESH_BINARY)

try:
    _img = __import__('_img')
except ImportError:
    _img = None

INTER_NEAREST = 0
INTER_LINEAR = 1

THRESH_BINARY = 0
THRESH_BINARY_INV = 1
THRESH_TRUNC = 2
THRESH_TOZERO = 3
THRESH_TOZERO_INV = 4


def _require_img():
    if _img is None:
        raise ImportError("image operations not available (_img module missing)")
    return _img


def _channels(src, size):
    """Bytes per pixel of `src` at `size` = (width, height): 1 or 3."""
    w, h = int(size[0]), int(size[1])
    if w <= 0 or h <= 0:
        raise ValueError("size must be (width, height), both > 0")
    n = len(src)
    if n == w * h * 3:
        return w, h, 3
    if n == w * h:
        return w, h, 1
    raise ValueError("data is %d bytes, not %dx%d RGB or grey" % (n, w, h))


def resize(src, dsize, size=None, interpolation=INTER_LINEAR):
    """Resize a frame to dsize = (width, height).  `size` = the source's
    (width, height), required.  INTER_LINEAR (default) or INTER_NEAREST.
    Neither averages when shrinking a lot: blur first if aliasing matters."""
    if size is None:
        raise ValueError("resize needs size=(width, height) of the source")
    w, h, ch = _channels(src, size)
    return _require_img().resize(src, w, h, ch, int(dsize[0]), int(dsize[1]),
                                 interpolation != INTER_NEAREST)


def crop(src, x, y, width, height, size=None):
    """The width x height window whose top-left corner is (x, y)."""
    if size is None:
        raise ValueError("crop needs size=(width, height) of the source")
    w, h, ch = _channels(src, size)
    return _require_img().crop(src, w, h, ch, int(x), int(y), int(width), int(height))


def blur(src, ksize, size=None):
    """Box blur.  ksize = an odd number up to 31, or (k, k); edges repeat."""
    if size is None:
        raise ValueError("blur needs size=(width, height) of the source")
    if isinstance(ksize, (tuple, list)):
        if ksize[0] != ksize[1]:
            raise ValueError("blur window must be square")
        ksize = ksize[0]
    w, h, ch = _channels(src, size)
    return _require_img().blur(src, w, h, ch, int(ksize))


def threshold(src, thresh, maxval=255, type=THRESH_BINARY):
    """Per-byte threshold; returns (thresh, result) like OpenCV."""
    return thresh, _require_img().threshold(src, int(thresh), int(maxval), int(type))


def absdiff(src1, src2):
    """Per-byte |src1 - src2| of two frames of the same size."""
    return _require_img().absdiff(src1, src2)


def histogram(src, channels=1, channel=0):
    """256 counts of one channel.  channels = bytes per pixel (1 grey,
    3 RGB), channel = which of them."""
    return _require_img().hist(src, int(channels), int(channel))


def read_pair(size):
    """The newest frame of BOTH USB cameras in one call, each already
    resized to size = (width, height) RGB888: (frame0, frame1).  An entry is
    None when that camera has no new frame yet or is not connected.  Raises
    OSError(ENODEV) when no USB camera is connected."""
    return _require_img().usb_pair(int(size[0]), int(size[1]))


def detect_on(model, source='view', run='core', tiles=None, score=None,
              segmodel=None, segevery=None, text_every_ms=None,
              log=False, log_every_ms=None):
    """Start the real-time detector with this app's own models (a detection
    aid, not a diagnosis).  The same options as the console verb `detect on`:

      model         path of the detection model (.nxg), under /sandbox or
                    /opt/nxmodels - e.g. '/sandbox/<app>/det.nxg'
      source        'view' (the camera picture this app shows; open the
                    camera first), 'synth1080', 'synth4k' (test pictures).
                    'camera' / 'hdmi' are for the console verb: an app
                    opens its camera itself and gives 'view'
      run           'core' (a worker core, nothing waits for the model) or
                    'inline'
      tiles         1..16 full-resolution tiles per frame
      score         0..1, the lowest score of a reported box
      segmodel      path of a segmentation model: adds segmentation()
      segevery      1..100, segment every Nth frame
      text_every_ms 100..60000: adds caption() (needs a captioning model in
                    the build)

      log           True: record what the model reports in the detection
                    log /var/log/detect.log for this session (frame number,
                    class numbers, scores, boxes; never a picture)
      log_every_ms  100..60000, at most one row per this time (1000)

    Raises ValueError for an argument the detector does not take and
    RuntimeError with the device's reason when it does not start (already
    running, model not found or not a detector, no open camera, the app
    lacks the right `detect`, an agent's script).  The detection ends with
    detect_off() or when the app ends."""
    parts = ['model=' + str(model), 'source=' + str(source), 'run=' + str(run)]
    if tiles is not None:
        parts.append('tiles=%d' % int(tiles))
    if score is not None:
        parts.append('score=' + str(float(score)))
    tasks = 'det'
    if segmodel is not None:
        tasks += ',seg'
        parts.append('segmodel=' + str(segmodel))
        if segevery is not None:
            parts.append('segevery=%d' % int(segevery))
    elif segevery is not None:
        raise ValueError('segevery needs segmodel')
    if text_every_ms is not None:
        tasks += ',txt'
        parts.append('txtevery_ms=%d' % int(text_every_ms))
    if log:
        parts.append('log=on')
        if log_every_ms is not None:
            parts.append('logevery_ms=%d' % int(log_every_ms))
    elif log_every_ms is not None:
        raise ValueError('log_every_ms needs log=True')
    parts.append('tasks=' + tasks)
    for p in parts:
        for ch in p:
            if ch <= ' ' or ch == ';' or ch > '~':
                raise ValueError('detect_on: no space, ; or non-ASCII character in an argument')
    why = _require_img().detect_on(' '.join(parts))
    if why is None:
        return
    if 'must be' in why or 'usage' in why or 'needs' in why or 'is required' in why:
        raise ValueError(why)
    raise RuntimeError(why)


def detect_off():
    """Stop the detection this app started with detect_on().  True when it
    was stopped, False when nothing of this app runs (a detection a person
    started at the console is never stopped from Python)."""
    r = _require_img().detect_off()
    if r < 0:
        raise RuntimeError('detect off: detector busy, try again')
    return r == 1


def detections():
    """Newest real-time detection result (a detection aid, not a diagnosis):
    {'seq': int, 'age_ms': int, 'boxes': [(x, y, w, h, cls, score), ...]} with
    box pixels in source-frame coordinates and score a float 0..1.  None when
    detection is off or the result is withdrawn (older than 500 ms, AI
    PAUSED; detect_status()['state'] is then never 'running').  Started by
    detect_on() here or by a person with the console verb `detect`."""
    r = _require_img().detections()
    if r is None:
        return None
    seq, age, boxes = r
    return {
        'seq': seq,
        'age_ms': age,
        'boxes': [(x, y, w, h, c, s / 1000.0) for (x, y, w, h, c, s) in boxes],
    }


def segmentation():
    """Newest coarse segmentation of the real-time pipeline (a detection
    aid, not a diagnosis): {'seq': int, 'age_ms': int, 'w': 160, 'h': 90,
    'classes': bytes} - one class index per pixel of the w x h class map,
    row-major, describing the whole frame (letterboxed) with the same 'seq'
    as that frame's detections().  None when detection is off, was started
    without tasks=det,seg, or the result is withdrawn (older than 500 ms) -
    the same freshness and session rules as detections().  Read only."""
    r = _require_img().segmentation()
    if r is None:
        return None
    seq, age, w, h, cls = r
    return {'seq': seq, 'age_ms': age, 'w': w, 'h': h, 'classes': cls}


def caption():
    """Newest GENERATED TEXT of the real-time pipeline (txt layer; machine
    generated - check it against the picture, never a diagnosis):
    {'seq': int, 'age_ms': int, 'text': str} with the 'seq' of the frame it
    describes.  None when detection is off, was started without txt in
    tasks=, or the caption is withdrawn (older than max(500 ms,
    3 x txtevery_ms)) - the same session and try-lock rules as
    detections().  Read only.  Do not log or persist the text."""
    r = _require_img().caption()
    if r is None:
        return None
    seq, age, text = r
    return {'seq': seq, 'age_ms': age, 'text': text}


_DET_STATE = ('off', 'running', 'ai_paused', 'unknown')
_DET_REASON = (None, 'off', 'busy', 'no detection for 500 ms', 'result older than 500 ms')


def detect_status():
    """{'state': 'off'|'running'|'ai_paused'|'unknown',
    'reason': str or None, 'captured', 'detected', 'dropped', 'failed'}
    counters of the pipeline.  Treat 'unknown' like 'ai_paused'."""
    st, why, cap, det, drop, fail = _require_img().detect_status()
    return {
        'state': _DET_STATE[st],
        'reason': _DET_REASON[why],
        'captured': cap,
        'detected': det,
        'dropped': drop,
        'failed': fail,
    }
