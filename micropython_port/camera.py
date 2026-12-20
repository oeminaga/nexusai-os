# camera.py — NexusAI OS camera and video-streaming module
#
# Provides an OpenCV-compatible API wrapping the _camera native kernel module.
# When running on the Unix test host (where _camera is not available), the
# module loads successfully but any attempt to open a camera raises ImportError.
#
# Typical use:
#
#   import camera
#
#   cap = camera.VideoCapture(0, width=640, height=480, fps=30)
#   cap.open()
#   ok, frame = cap.read()          # frame is raw RGB888 bytes
#   camera.imshow("view", frame, 640, 480)
#   cap.release()
#
# OpenCV VideoCapture constants (subset):
CAP_PROP_FRAME_WIDTH  = 3
CAP_PROP_FRAME_HEIGHT = 4
CAP_PROP_FPS          = 5
CAP_PROP_POS_FRAMES   = 1
CAP_PROP_FRAME_COUNT  = 7

try:
    import _camera as _cam
    _HAS_NATIVE = True
except ImportError:
    _cam = None
    _HAS_NATIVE = False


try:
    from time import sleep_ms as _sleep_ms
except ImportError:
    def _sleep_ms(ms):
        import time
        time.sleep(ms / 1000)


def _require_native():
    if not _HAS_NATIVE:
        raise ImportError("_camera native module not available on this host")


# asyncio support without importing it: under MicroPython a generator IS
# awaitable, CPython wants it marked.
try:
    from types import coroutine as _coro
except Exception:
    def _coro(fn):
        return fn


class VideoCapture:
    """OpenCV-compatible camera capture.

    Parameters
    ----------
    index  : int/str
             - 0 or "auto": automatic backend selection
             - 1 or "hdmi": force RK3588 HDMI RX backend
             - 2 or "usb"/"uvc": force USB UVC capture-dongle backend
               (the selected USB camera, see console `camera use`)
             - "usb0" / "usb1": that USB camera (see usb_cameras()).  Each
               reads its own camera and leaves the selected one alone, so
               two captures run side by side in one loop.  width/height/fps
               are not applied: the camera keeps its current mode.
    width  : int  — requested capture width in pixels
    height : int  — requested capture height in pixels
    fps    : int  — requested capture rate
             HDMI: leave width/height/fps out for the source's own size and
             rate; give them and frames come scaled to that size, at most
             that rate.  Other backends default to 640x480 at 30.
    """

    def __init__(self, index=0, width=None, height=None, fps=None):
        self._source = index
        self._w      = width
        self._h      = height
        self._fps    = fps
        self._opened = False

    def _use_hdmi(self):
        src = self._source
        if isinstance(src, str):
            s = src.strip().lower()
            return s in ('hdmi', 'hdmi-in', 'hdmi_rx', 'hdmirx', '1')
        return int(src) == 1

    def _use_usb(self):
        src = self._source
        if isinstance(src, str):
            s = src.strip().lower()
            return s in ('usb', 'uvc', 'usb-uvc', 'camera:usb', '2',
                         'usb0', 'usb1')
        return int(src) == 2

    def _usb_index(self):
        """0 or 1 for 'usb0' / 'usb1', else None (the selected camera)."""
        src = self._source
        if isinstance(src, str):
            s = src.strip().lower()
            if s in ('usb0', 'usb1'):
                return int(s[3])
        return None

    # ── Lifecycle ────────────────────────────────────────────────────────────

    def open(self):
        """Open the camera.  Returns self to allow chaining."""
        _require_native()
        k = self._usb_index()
        if k is not None:
            if not (hasattr(_cam, 'read_usb') and _cam.usb_present(k)):
                raise OSError(19)  # ENODEV: no USB camera with that number
            self._opened = True
            return self
        if self._use_hdmi() and hasattr(_cam, 'open_hdmi'):
            # 0 = the source's own size / rate (the receiver cannot scale;
            # a size is made by the kernel from the source's frames).
            if (self._w is None) != (self._h is None):
                raise ValueError('give both width and height, or neither')
            _cam.open_hdmi(self._w or 0, self._h or 0, self._fps or 0)
        else:
            w = 640 if self._w is None else self._w
            h = 480 if self._h is None else self._h
            fps = 30 if self._fps is None else self._fps
            if self._use_usb() and hasattr(_cam, 'open_usb'):
                _cam.open_usb(w, h, fps)
            else:
                _cam.open(w, h, fps)
        self._opened = True
        return self

    def isOpened(self):
        """Return True if the camera is currently open."""
        return self._opened

    def release(self):
        """Close the camera and free hardware resources."""
        if self._opened:
            if self._usb_index() is None:
                _cam.close()
            self._opened = False

    def __enter__(self):
        return self.open()

    def __exit__(self, *args):
        self.release()

    # ── Frame capture ────────────────────────────────────────────────────────

    def read(self):
        """Capture one frame.

        Returns
        -------
        (True, bytes)  — on success; bytes is packed RGB888 (w*h*3 bytes)
        (False, None)  — if the camera is not open or capture failed
        """
        if not self._opened:
            return False, None
        k = self._usb_index()
        if k is not None:
            # Wait up to ~1 s for this camera's next frame.
            for _ in range(1000):
                got = self.read_nowait()
                if got[0]:
                    return got
                if not _cam.usb_present(k):
                    break
                _sleep_ms(1)
            return False, None
        try:
            data = _cam.read()
            return True, data
        except Exception:
            return False, None

    @_coro
    def read_async(self):
        """read() for asyncio tasks: ``ok, frame = await cap.read_async()``.
        Other tasks run while a USB camera's next frame is awaited, and get
        one turn per frame on every other source (the copy of a frame
        itself does not yield)."""
        yield None
        if not self._opened:
            return False, None
        k = self._usb_index()
        if k is None:
            return self.read()
        for _ in range(500):
            got = self.read_nowait()
            if got[0]:
                return got
            if not _cam.usb_present(k):
                break
            yield 2
        return False, None

    def read_nowait(self):
        """A new frame if one is ready, without waiting: (True, bytes) or
        (False, None).  For 'usb0' / 'usb1' captures this is the call to
        use when one loop serves two cameras; the frame size is then in
        self.width / self.height."""
        k = self._usb_index()
        if k is None:
            return self.read()
        if not self._opened:
            return False, None
        try:
            got = _cam.read_usb(k)
        except Exception:
            return False, None
        if got is None:
            return False, None
        self.width, self.height = got[1], got[2]
        return True, got[0]

    # ── Property access (subset of cv2.VideoCapture.get) ────────────────────

    def get(self, prop_id):
        """Return a named camera property as float.

        Supported prop_id values:
            CAP_PROP_FRAME_WIDTH  (3) — capture width
            CAP_PROP_FRAME_HEIGHT (4) — capture height
            CAP_PROP_FPS          (5) — frame rate
        """
        if not self._opened:
            return 0.0
        try:
            inf = _cam.info()
            if prop_id == 3:  # CAP_PROP_FRAME_WIDTH
                return float(inf['cam_width'])
            if prop_id == 4:  # CAP_PROP_FRAME_HEIGHT
                return float(inf['cam_height'])
            if prop_id == 5:  # CAP_PROP_FPS
                return float(inf['cam_fps'])
        except Exception:
            pass
        return 0.0

    # ── Convenience ──────────────────────────────────────────────────────────

    def info(self):
        """Return a dict with current camera metadata.

        Keys: cam_width, cam_height, cam_fps, cam_frames, cam_backend
        """
        _require_native()
        return _cam.info()


# ─── Module-level helpers ─────────────────────────────────────────────────────

FITS = ('contain', 'cover', 'stretch')


def _fit_index(fit):
    if fit not in FITS:
        raise ValueError("fit must be one of 'contain', 'cover', 'stretch'")
    return FITS.index(fit)


def imshow(title, frame_data, width=640, height=480, fit=None):
    """Display a raw RGB888 frame on the active display.

    Compatible with cv2.imshow() in signature.  The ``title`` parameter is
    accepted but ignored (bare-metal has no window manager).

    Parameters
    ----------
    title      : str   — window title (ignored)
    frame_data : bytes — packed RGB888 data, at least width*height*3 bytes
    width      : int   — frame width in pixels
    height     : int   — frame height in pixels
    fit        : None  — the frame 1:1, centred (larger frames are cut)
                 'contain' — scaled to the whole screen, whole picture
                 'cover'   — scaled to fill the screen, edges cut off
                 'stretch' — scaled to fill the screen, distorted
                 ``fit()`` returns the setting ``camera stream`` uses.
    """
    _require_native()
    if hasattr(frame_data, 'tobytes'):
        frame_data = frame_data.tobytes()
    if fit is None:
        _cam.display_frame(frame_data, width, height)
    else:
        _cam.display_frame_fit(frame_data, width, height, _fit_index(fit))


def fit(mode=None):
    """How ``stream()`` and the console's ``camera stream`` place the picture:
    'contain' (whole picture, centred; fills when the shapes match),
    'cover' (fills, edges cut) or 'stretch' (fills, distorted).  With a
    mode, sets it.  Returns the setting.  The same RAM-only setting as the
    console's ``camera fit``; display only.  A change by a script acting
    for the agent raises OSError(EPERM) (as do follow() and direct())."""
    _require_native()
    return FITS[_cam.setting(0, -1 if mode is None else _fit_index(mode))]


def _flag(which, on):
    _require_native()
    return bool(_cam.setting(which, -1 if on is None else (1 if on else 0)))


def follow(on=None):
    """Whether ``stream()`` first switches the screen to the HDMI input's
    resolution when the monitor offers it (default on).  With a value, sets
    it.  The console's ``camera follow``; RAM-only."""
    return _flag(1, on)


def direct(on=None):
    """Whether ``stream()`` may draw the HDMI input straight from the
    receiver to the screen with RGA2 (default on; off = every frame is
    copied by the CPU).  With a value, sets it.  The console's
    ``camera direct``; RAM-only."""
    return _flag(2, on)


def source():
    """``(width, height, fps)`` of the source behind the open camera: for the
    HDMI input its own resolution and rate, also when the frames are scaled
    to another size.  Raises OSError(ENODEV) when no camera is open."""
    _require_native()
    return _cam.src_info()


def stream(frames=30):
    """Show ``frames`` fresh frames of the open camera on the screen, the way
    the console's ``camera stream`` does: the screen follows the input
    (``follow()``), the picture is placed by ``fit()``, and the HDMI input
    goes straight to the screen (``direct()``) at its own rate.  Blocks; ``q``
    or Ctrl-C at the console ends it early.  Prints one progress line a
    second and shows the start logo at the end.  Returns the frames shown.
    A script acting for the agent never switches the screen mode here.
    Raises OSError(ENODEV) when no camera is open."""
    _require_native()
    return _cam.stream(frames)


def imwrite(path, frame_data):
    """No-op stub (filesystem writes not available on bare metal)."""
    pass


def stream_mjpeg(data):
    """Stream a raw MJPEG byte blob to the display.

    Iterates through all JPEG frames embedded in ``data`` and blits each one
    to the screen.  Returns the number of frames found and displayed.

    Parameters
    ----------
    data : bytes — raw MJPEG stream (concatenated JPEG frames)
    """
    _require_native()
    return _cam.stream_mjpeg(data)


def open_hdmi(width=None, height=None, fps=None):
    """Open camera explicitly via HDMI RX and return VideoCapture.  No size =
    the source's own (e.g. 3840x2160); a size = frames scaled to it."""
    cap = VideoCapture('hdmi', width=width, height=height, fps=fps)
    return cap.open()


def open_usb(width=640, height=480, fps=30):
    """Open camera explicitly via the USB UVC capture dongle and return
    VideoCapture.  Raises OSError(ENODEV) when no UVC device has claimed a
    USB host controller (nothing plugged in / still enumerating)."""
    cap = VideoCapture('usb', width=width, height=height, fps=fps)
    return cap.open()


def usb_cameras():
    """Numbers of the connected USB cameras, e.g. [0, 1].  Open one with
    VideoCapture('usb0') or VideoCapture('usb1')."""
    _require_native()
    if not hasattr(_cam, 'usb_present'):
        return []
    return [k for k in (0, 1) if _cam.usb_present(k)]


def hdmi_connected():
    """Return True when HDMI RX input is connected and link-locked."""
    _require_native()
    if hasattr(_cam, 'hdmi_connected'):
        return bool(_cam.hdmi_connected())
    return False


def gpu_3d_probe():
    """Actively probe guest-side virtio-gpu 3D submission support.

    Returns
    -------
    bool
        True when context create/destroy succeeds, False otherwise.
    """
    _require_native()
    if not hasattr(_cam, 'gpu_3d_probe'):
        return False
    return bool(_cam.gpu_3d_probe())


def gpu_3d_status():
    """Return current GPU 3D/OpenGL readiness state.

    Returns a dict with keys:
    feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size.
    """
    _require_native()
    if not hasattr(_cam, 'gpu_3d_status'):
        return {
            'feature': 'unavailable',
            'capsets': 0,
            'guest_submit': False,
            'virgl_capset': 0,
            'virgl_version': 0,
            'virgl_size': 0,
        }
    feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size = _cam.gpu_3d_status()
    return {
        'feature': feature,
        'capsets': int(capsets),
        'guest_submit': bool(guest_submit),
        'virgl_capset': int(virgl_capset),
        'virgl_version': int(virgl_version),
        'virgl_size': int(virgl_size),
    }


def gpu_3d_resource_probe():
    """Actively probe guest-side context/resource attach support.

    Returns
    -------
    bool
        True when the guest can create a test resource and attach/detach it
        to a 3D context, False otherwise.
    """
    _require_native()
    if not hasattr(_cam, 'gpu_3d_resource_probe'):
        return False
    return bool(_cam.gpu_3d_resource_probe())


def waitKey(delay_ms=0):
    """No-op stub — matches cv2.waitKey() signature."""
    return -1


def destroyAllWindows():
    """No-op stub — matches cv2.destroyAllWindows() signature."""
    pass
