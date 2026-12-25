// Camera capture driver for NexusAI OS
//
// Backends (selected automatically at runtime):
//   TestPattern      — animated colour-bar + scan-line; always available
//   HostStream       — frames injected from host via `camera inject` CLI
//   Rk3588HdmiRx     — RK3588 HDMI input capture (Orange Pi 5 Plus/Ultra)
//   UsbUvc           — USB Video Class capture dongle (feature = "usb-uvc")
//   Rk3588MipiCsi    — RK3588/RK3588S ISP / MIPI-CSI0
//                      (feature = "camera-rk3588" or "camera-rk3588s")
//   RpiCsi           — Raspberry Pi CSI-2 (feature = "camera-rpi")
//
// Frame format: packed RGB888, row-major, no padding.
// Maximum supported resolution: CAM_MAX_WIDTH × CAM_MAX_HEIGHT.
//
// Thread safety: single-threaded bare-metal kernel; unsafe UnsafeCell used
// consistently with the rest of the driver layer (see vga.rs).

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

// ─── Public constants ─────────────────────────────────────────────────────────
pub const CAM_MAX_WIDTH: usize = 3840;
pub const CAM_MAX_HEIGHT: usize = 2160;
const CAM_BUF_BYTES: usize = CAM_MAX_WIDTH * CAM_MAX_HEIGHT * 3; // RGB888

// ─── Backend enum ─────────────────────────────────────────────────────────────
#[derive(Copy, Clone, Eq, PartialEq)]
pub enum CameraBackend {
    None,
    TestPattern,
    HostStream,
    Rk3588HdmiRx,
    UsbUvc,
    Rk3588MipiCsi,
    RpiCsi,
    TiAm62xCsi,
}

// ─── Public camera info ───────────────────────────────────────────────────────
#[derive(Copy, Clone)]
pub struct CameraInfo {
    pub width: usize,
    pub height: usize,
    pub fps: u32,
    pub backend: CameraBackend,
    pub frames_captured: u32,
    /// What the source delivers (HDMI: the received mode; elsewhere equal
    /// to width/height/fps). width/height/fps differ from these when the
    /// operator asked for another size or a lower rate (2026-12-17).
    pub src_width: usize,
    pub src_height: usize,
    pub src_fps: u32,
}

// ─── Internal state ───────────────────────────────────────────────────────────
struct CameraState {
    backend: CameraBackend,
    width: usize,
    height: usize,
    fps: u32,
    /// The source's own size and rate (see `CameraInfo::src_width`).
    src_w: usize,
    src_h: usize,
    src_fps: u32,
    is_open: bool,
    frames_captured: u32,
    frame_counter: u32,     // drives test-pattern animation
    host_frame_ready: bool, // true when host has injected a new frame
    host_frame_bytes: usize,
}

impl CameraState {
    const fn new() -> Self {
        Self {
            backend: CameraBackend::None,
            width: 0,
            height: 0,
            fps: 0,
            src_w: 0,
            src_h: 0,
            src_fps: 0,
            is_open: false,
            frames_captured: 0,
            frame_counter: 0,
            host_frame_ready: false,
            host_frame_bytes: 0,
        }
    }
}

/// The frame buffer, 64-byte aligned so the RK3588 JPEG block can decode
/// straight into it (`jpegd_rk3588::hw::decode`, 2026-12-10: saves a 25 MB
/// copy per 4K frame).  It lives in the kernel image, below 4 GiB.
#[repr(C, align(64))]
struct CamBuf([u8; CAM_BUF_BYTES]);

struct GlobalCamera {
    state: UnsafeCell<CameraState>,
    buf: UnsafeCell<CamBuf>,
}

// Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
unsafe impl Sync for GlobalCamera {}

impl GlobalCamera {
    const fn new() -> Self {
        Self {
            state: UnsafeCell::new(CameraState::new()),
            buf: UnsafeCell::new(CamBuf([0u8; CAM_BUF_BYTES])),
        }
    }
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    // `unsafe fn` so the invariant is part of the call contract (clippy
    // mut_from_ref sees an explicit opt-in, not a suppressed lint).
    unsafe fn state_mut(&self) -> &'static mut CameraState {
        // Safety: fn-level contract above (single-threaded cooperative kernel).
        unsafe { &mut *self.state.get() }
    }
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    fn state_ref(&self) -> &CameraState {
        // Safety: fn-level contract above (single-threaded cooperative kernel).
        unsafe { &*self.state.get() }
    }
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    // `unsafe fn`: same contract as state_mut.
    unsafe fn buf_mut(&self) -> &'static mut [u8; CAM_BUF_BYTES] {
        // Safety: fn-level contract above (single-threaded cooperative kernel).
        unsafe { &mut (*self.buf.get()).0 }
    }
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    fn buf_ref(&self) -> &[u8; CAM_BUF_BYTES] {
        // Safety: fn-level contract above (single-threaded cooperative kernel).
        unsafe { &(*self.buf.get()).0 }
    }
}

static CAMERA: GlobalCamera = GlobalCamera::new();

/// Writes into the shared frame buffer by ANY path, and the value it had
/// after the open camera's own last frame (source-image integrity,
/// 2026-12-10).  `read_usb_frame_of` decodes the numbered cameras into the
/// same buffer without touching the open camera's bookkeeping, so a source
/// recording must not take the buffer for the open camera's frame unless
/// the two still match (`main_frame_intact`).
static BUF_WRITES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static MAIN_WRITE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn note_buf_write(main: bool) {
    use core::sync::atomic::Ordering;
    let n = BUF_WRITES.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    if main {
        MAIN_WRITE.store(n, Ordering::Release);
    }
}

/// New pixel content of the OPEN camera (a decode, an injected host frame
/// or a rendered test pattern) - NOT bumped when `read_frame` hands back
/// the previous frame again (UVC between decodes, host stream with nothing
/// new), unlike `frames_captured`.  A source recording keys on this so a
/// repeat is never stored as a new frame (security review 2026-12-10).
static NEW_FRAMES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// The latest content is the generated test pattern, not a camera picture.
static LAST_SYNTHETIC: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The open camera wrote new pixels into the buffer.
fn publish_main(synthetic: bool) {
    use core::sync::atomic::Ordering;
    LAST_SYNTHETIC.store(synthetic, Ordering::Release);
    NEW_FRAMES.fetch_add(1, Ordering::AcqRel);
    note_buf_write(true);
}

/// Count of new frames of the open camera (see `NEW_FRAMES`).
pub fn content_frames() -> u32 {
    NEW_FRAMES.load(core::sync::atomic::Ordering::Acquire)
}

/// The latest frame of the open camera is the generated test pattern.
pub fn last_frame_synthetic() -> bool {
    LAST_SYNTHETIC.load(core::sync::atomic::Ordering::Acquire)
}

/// True while the shared buffer still holds the OPEN camera's latest frame
/// (no numbered-camera read has decoded over it since).
pub fn main_frame_intact() -> bool {
    use core::sync::atomic::Ordering;
    BUF_WRITES.load(Ordering::Acquire) == MAIN_WRITE.load(Ordering::Acquire)
}

/// What is needed to open the camera again as it is.
#[derive(Clone, Copy, PartialEq)]
struct Setup {
    backend: CameraBackend,
    width: usize,
    height: usize,
    fps: u32,
}

/// Whose the open camera is (2026-12-24).
static OWNER: crate::kernel::script_marks::CameraOwner<Setup> =
    crate::kernel::script_marks::CameraOwner::new();

fn setup_now() -> Option<Setup> {
    let i = info()?;
    let hdmi = i.backend == CameraBackend::Rk3588HdmiRx;
    // 0 = the source's own (`open_hdmi`): it may send another mode by then.
    let own_size = hdmi && (i.width, i.height) == (i.src_width, i.src_height);
    Some(Setup {
        backend: i.backend,
        width: if own_size { 0 } else { i.width },
        height: if own_size { 0 } else { i.height },
        fps: if hdmi && i.fps == i.src_fps { 0 } else { i.fps },
    })
}

fn reopen(s: Setup) -> bool {
    match s.backend {
        CameraBackend::None => false,
        CameraBackend::Rk3588HdmiRx => open_hdmi(s.width, s.height, s.fps),
        CameraBackend::UsbUvc => open_usb(s.width, s.height, s.fps),
        CameraBackend::HostStream => open_host_stream(s.width, s.height, s.fps),
        b => open_with_backend(s.width, s.height, s.fps, b),
    }
}

/// Run a script's open or close: undone by [`undo_script_camera`].
pub fn by_script<R>(act: impl FnOnce() -> R) -> R {
    OWNER.by_script(setup_now, act)
}

/// The operator's `detect on source=view` analyses the camera that is open,
/// whoever opened it: it is the operator's now, as it is.  With a USB camera
/// that includes which one; when another camera is open, a script's USB choice
/// has no part in the picture and still ends with the script.  `detect on
/// source=camera` opens its own and drops a script's choice first
/// (`det_svc.rs`).
pub fn take_over_from_script() {
    #[cfg(feature = "usb-uvc")]
    if info().is_some_and(|i| i.backend == CameraBackend::UsbUvc) {
        crate::drivers::usb_uvc::keep_selection();
    }
    OWNER.operators();
}

/// Nothing a script chose for the camera survives (interpreter reset, and
/// before `monitor` / `detect app` look for an open one): the operator's
/// USB camera choice and camera come back with their own settings, a camera
/// only a script had opened is closed.  One that cannot be opened again is
/// said here, for every caller: it was the operator's, and it is gone.
pub fn undo_script_camera() {
    // First: it decides which USB camera is opened again.
    #[cfg(feature = "usb-uvc")]
    crate::drivers::usb_uvc::forget_script_selection();
    if !OWNER.undo_script(reopen, close) {
        crate::drivers::uart::Uart::new().write_line(
            "camera: a script had changed the open camera and it could not be opened again; it is closed (type camera open)",
        );
    }
}

// ─── Public API ───────────────────────────────────────────────────────────────

/// Open the camera at the requested width × height @ fps.
/// Returns `true` on success.  The actual backend is detected automatically.
pub fn open(width: usize, height: usize, fps: u32) -> bool {
    if width == 0 || height == 0 || width > CAM_MAX_WIDTH || height > CAM_MAX_HEIGHT {
        return false;
    }
    open_with_backend(width, height, fps, detect_backend())
}

/// Open the camera with the RK3588 HDMI RX backend explicitly.
/// Returns `false` when HDMI RX is unavailable or no active HDMI signal is locked.
///
/// 2026-12-17 (owner: "the camera should reflect the origin resolution or
/// the one the user set"): `0, 0` = the source's own size, anything else =
/// frames scaled to that size (`read_frame`); `fps` 0 = the source's rate,
/// else at most that rate (`camera stream` paces to it). The receiver
/// cannot scale and the source picks its mode from our EDID, so a set size
/// is produced by the CPU (`img_ops::resize_bgr_to_rgb_rows`).
pub fn open_hdmi(width: usize, height: usize, fps: u32) -> bool {
    if (width == 0) != (height == 0)
        || (width != 0 && (width < 16 || height < 16))
        || width > CAM_MAX_WIDTH
        || height > CAM_MAX_HEIGHT
    {
        return false;
    }
    if !probe_rk3588_hdmi() {
        return false;
    }
    open_with_backend(width, height, fps, CameraBackend::Rk3588HdmiRx)
}

/// Open the camera with the USB UVC (capture-dongle) backend explicitly.
/// Returns `false` when no UVC device has claimed a controller.
pub fn open_usb(width: usize, height: usize, fps: u32) -> bool {
    if width == 0 || height == 0 || width > CAM_MAX_WIDTH || height > CAM_MAX_HEIGHT {
        return false;
    }
    if !probe_usb_uvc() {
        return false;
    }
    open_with_backend(width, height, fps, CameraBackend::UsbUvc)
}

/// Return true when the RK3588 HDMI RX block is present and link-locked.
pub fn hdmi_connected() -> bool {
    // soc-rk3588: hdmi-rx is a default-on feature, but the probe below is a raw
    // RK3588 MMIO read (hdmi_rx_rk3588::probe) — on QEMU virt that physical
    // address is unmapped and would take a data abort. HDMI-RX silicon only
    // exists on full-die RK3588 anyway (2026-09-24 default-enablement review).
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        let rx = crate::drivers::hdmi_rx_rk3588::HdmiRx::new();
        return rx.probe() && rx.is_connected();
    }
    #[allow(unreachable_code)]
    false
}

fn open_with_backend(width: usize, height: usize, fps: u32, backend: CameraBackend) -> bool {
    OWNER.operators();
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    // A running HDMI RX DMA writes into the shared buffer: stop it before
    // another backend (or a re-detect) takes the buffer over.
    stop_rk3588_hdmi();
    s.backend = backend;
    let mut open_w = width;
    let mut open_h = height;
    let (mut src_w, mut src_h) = (width, height);
    if backend == CameraBackend::Rk3588HdmiRx {
        if let Some((det_w, det_h)) = detect_rk3588_hdmi_format() {
            // The source's size, scaled to the operator's when one was set.
            (src_w, src_h) = (det_w, det_h);
            if width == 0 || height == 0 {
                open_w = det_w;
                open_h = det_h;
            }
        } else {
            return false;
        }
    }
    if backend == CameraBackend::UsbUvc {
        // Adopt the claim-time negotiated resolution (like the HDMI backend).
        if let Some((det_w, det_h)) = detect_usb_uvc_format() {
            open_w = det_w;
            open_h = det_h;
            (src_w, src_h) = (det_w, det_h);
        } else {
            return false;
        }
    }
    s.width = open_w;
    s.height = open_h;
    s.src_w = src_w;
    s.src_h = src_h;
    s.fps = fps.max(1);
    s.src_fps = s.fps;
    // HDMI: the receiver takes every frame the source sends, so the rate
    // is the source's (2026-12-17: `camera status` said fps=30 for a 60 Hz
    // source); a set fps only lowers it. A requested fps stands alone only
    // when the rate is unknown.
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    if backend == CameraBackend::Rk3588HdmiRx {
        let mhz = hdmi_rx().format().refresh_mhz;
        if mhz > 0 {
            s.src_fps = mhz.div_ceil(1000).max(1);
            s.fps = if fps == 0 {
                s.src_fps
            } else {
                fps.min(s.src_fps)
            };
        }
    }
    s.is_open = true;
    s.frames_captured = 0;
    s.frame_counter = 0;
    s.host_frame_ready = false;
    s.host_frame_bytes = 0;
    true
}

/// Capture the next frame into the internal buffer and return a slice for it.
/// Returns `None` if the camera is not open.
/// The returned slice is valid until the next call to `read_frame()`.
pub fn read_frame() -> Option<&'static [u8]> {
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    if !s.is_open {
        return None;
    }
    let (w, h) = (s.width, s.height);
    let fc = s.frame_counter;
    let backend = s.backend;

    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let buf = unsafe { CAMERA.buf_mut() };
    let was_intact = main_frame_intact();
    note_buf_write(false); // until the frame is complete (main_frame_intact)
                           // What this call put in the buffer: Some(synthetic) for new pixels,
                           // None when it left the previous frame in place.
    let mut wrote: Option<bool> = Some(false);
    // `wrote == None` and the buffer provably untouched (host stream only:
    // a failed UVC decode may have written part of a frame into `buf`).
    let mut untouched = false;
    match backend {
        CameraBackend::Rk3588HdmiRx => {
            if !read_rk3588_hdmi_frame(buf, w, h) {
                render_test_pattern(buf, w, h, fc);
                wrote = Some(true);
            }
        }
        CameraBackend::UsbUvc => {
            // Geometry is adopted here too: read_frame() hands back a
            // w*h*3 slice, so a decoded frame of a different size must
            // update the state before that arithmetic runs.
            if let Some((fw, fh)) = read_usb_uvc_frame(buf, w, h) {
                if fw != w || fh != h {
                    s.width = fw;
                    s.height = fh;
                    (s.src_w, s.src_h) = (fw, fh);
                }
            } else {
                // No new frame decoded yet (software MJPEG decode is slower
                // than the wire rate): keep the previous frame on screen
                // instead of flashing the test pattern between frames —
                // this is what makes `camera stream` usable as an HDMI-input
                // monitor. The pattern shows only until the first real frame
                // arrives (frames_captured is bumped after this match).
                if s.frames_captured == 0 {
                    render_test_pattern(buf, w, h, fc);
                    wrote = Some(true);
                } else {
                    wrote = None;
                }
            }
        }
        CameraBackend::Rk3588MipiCsi => {
            if !read_rk3588_frame(buf, w, h) {
                render_test_pattern(buf, w, h, fc);
                wrote = Some(true);
            }
        }
        CameraBackend::RpiCsi => {
            if !read_rpi_frame(buf, w, h) {
                render_test_pattern(buf, w, h, fc);
                wrote = Some(true);
            }
        }
        CameraBackend::TiAm62xCsi => {
            if !read_ti_am62x_frame(buf, w, h) {
                render_test_pattern(buf, w, h, fc);
                wrote = Some(true);
            }
        }
        CameraBackend::HostStream => {
            if s.host_frame_ready {
                // Frame already in buffer from inject_frame(), which
                // published it as new content.
                s.host_frame_ready = false;
                wrote = None;
                untouched = true;
            } else {
                // No new host frame — return last injected frame as-is
                // (or test pattern if none ever injected)
                if s.host_frame_bytes == 0 {
                    render_test_pattern(buf, w, h, fc);
                    wrote = Some(true);
                } else {
                    wrote = None;
                    untouched = true;
                }
            }
        }
        _ => {
            render_test_pattern(buf, w, h, fc);
            wrote = Some(true);
        }
    }

    s.frame_counter = s.frame_counter.wrapping_add(1);
    s.frames_captured = s.frames_captured.saturating_add(1);
    match wrote {
        Some(synthetic) => publish_main(synthetic),
        // The previous frame stays: still the open camera's only if it was
        // before this call AND nothing wrote into the buffer (a failed UVC
        // decode may have; security review 2026-12-10).
        None if was_intact && untouched => note_buf_write(true),
        None => {}
    }

    let bytes = w * h * 3;
    Some(&CAMERA.buf_ref()[..bytes])
}

/// Like `read_frame`, but returns `None` unless a NEW frame actually arrived.
/// For pull-style sources whose decode is slower than the wire rate (USB UVC
/// MJPEG), `read_frame` would synthesize/keep content and callers like
/// `camera stream` would count phantom frames — this variant lets a stream
/// loop wait for real frames. Backends that always produce fresh data fall
/// back to `read_frame` semantics.
pub fn read_frame_fresh() -> Option<&'static [u8]> {
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    if !s.is_open {
        return None;
    }
    if s.backend != CameraBackend::UsbUvc {
        return read_frame();
    }
    let (w, h) = (s.width, s.height);
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let buf = unsafe { CAMERA.buf_mut() };
    note_buf_write(false); // until the frame is complete (main_frame_intact)
    let (fw, fh) = read_usb_uvc_frame(buf, w, h)?;
    // Adopt the decoded geometry when it differs from the negotiated mode,
    // so `info()` describes the bytes actually in the buffer and callers
    // scale from the right source size instead of reading past the frame.
    if fw != w || fh != h {
        s.width = fw;
        s.height = fh;
        (s.src_w, s.src_h) = (fw, fh);
    }
    s.frame_counter = s.frame_counter.wrapping_add(1);
    s.frames_captured = s.frames_captured.saturating_add(1);
    publish_main(false);
    let bytes = fw * fh * 3;
    Some(&CAMERA.buf_ref()[..bytes])
}

/// One FRESH frame from USB camera `k` (0 = the xHCI one, 1 = the EHCI
/// one; `usb_uvc::CAMS`) as packed RGB888 with its decoded size, for the
/// two-camera view (2026-12-08).  It decodes into the shared frame buffer,
/// so the slice is valid until the next read of ANY camera, and it does not
/// touch the open/selected camera's bookkeeping.  BOARD-UNVERIFIED.
pub fn read_usb_frame_of(k: usize) -> Option<(&'static [u8], usize, usize)> {
    #[cfg(feature = "usb-uvc")]
    {
        // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
        let buf = unsafe { CAMERA.buf_mut() };
        let got = crate::drivers::usb_uvc::read_frame_rgb_of(k, buf);
        // The buffer may have been written even on a failed decode.
        note_buf_write(false);
        let (fw, fh) = got?;
        if fw == 0 || fh == 0 || fw.saturating_mul(fh).saturating_mul(3) > CAM_BUF_BYTES {
            return None;
        }
        Some((&CAMERA.buf_ref()[..fw * fh * 3], fw, fh))
    }
    #[cfg(not(feature = "usb-uvc"))]
    {
        let _ = k;
        None
    }
}

/// The shared frame buffer as last written (for the Python per-camera read,
/// which sizes its own copy after `read_usb_frame_of`).
pub fn frame_buf() -> &'static [u8] {
    CAMERA.buf_ref()
}

/// Close the camera and free the internal state.
pub fn close() {
    OWNER.operators();
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    // Whatever the backend now (2026-12-16 review): `camera inject` and the
    // host stream switch the backend away from HDMI without a stop, and the
    // camera kept the receiver's owner token for good. A no-op for a camera
    // that holds neither the token nor a running stream.
    stop_rk3588_hdmi();
    s.is_open = false;
    s.backend = CameraBackend::None;
}

/// Return current camera metadata, or `None` if not open.
pub fn info() -> Option<CameraInfo> {
    let s = CAMERA.state_ref();
    if !s.is_open {
        return None;
    }
    Some(CameraInfo {
        width: s.width,
        height: s.height,
        fps: s.fps,
        backend: s.backend,
        frames_captured: s.frames_captured,
        src_width: s.src_w,
        src_height: s.src_h,
        src_fps: s.src_fps,
    })
}

/// Human-readable backend name (null-terminated ASCII).
pub fn backend_name(b: CameraBackend) -> &'static str {
    match b {
        CameraBackend::None => "none",
        CameraBackend::TestPattern => "test-pattern",
        CameraBackend::HostStream => "host-stream",
        CameraBackend::Rk3588HdmiRx => "rk3588-hdmi-rx",
        CameraBackend::UsbUvc => "usb-uvc",
        CameraBackend::Rk3588MipiCsi => "rk3588-mipi-csi",
        CameraBackend::RpiCsi => "rpi-csi",
        CameraBackend::TiAm62xCsi => "ti-am62x-csi",
    }
}

/// Inject a raw RGB888 frame from the host into the camera buffer.
/// The camera must be open. Returns `true` on success.
/// After injection the backend is switched to `HostStream`.
pub fn inject_frame(data: &[u8], w: usize, h: usize) -> bool {
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    if !s.is_open {
        return false;
    }
    let bytes = w * h * 3;
    if bytes == 0 || bytes > CAM_BUF_BYTES || data.len() < bytes {
        return false;
    }
    if s.backend == CameraBackend::Rk3588HdmiRx {
        // Leaving HDMI: stop its stream and give the receiver back.
        stop_rk3588_hdmi();
    }
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let buf = unsafe { CAMERA.buf_mut() };
    note_buf_write(false); // until the frame is complete (main_frame_intact)
    buf[..bytes].copy_from_slice(&data[..bytes]);
    s.width = w;
    s.height = h;
    (s.src_w, s.src_h) = (w, h);
    s.backend = CameraBackend::HostStream;
    s.host_frame_ready = true;
    s.host_frame_bytes = bytes;
    s.frames_captured = s.frames_captured.saturating_add(1);
    publish_main(false);
    true
}

/// Check whether the camera is using the host-stream backend.
pub fn is_host_stream() -> bool {
    let s = CAMERA.state_ref();
    s.is_open && s.backend == CameraBackend::HostStream
}

/// Open the camera with the `HostStream` backend directly.
/// Does not probe hardware — intended for host-injected frames.
pub fn open_host_stream(width: usize, height: usize, fps: u32) -> bool {
    if width == 0 || height == 0 || width > CAM_MAX_WIDTH || height > CAM_MAX_HEIGHT {
        return false;
    }
    OWNER.operators();
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    if s.backend == CameraBackend::Rk3588HdmiRx {
        // Leaving HDMI: stop its stream and give the receiver back.
        stop_rk3588_hdmi();
    }
    s.backend = CameraBackend::HostStream;
    s.width = width;
    s.height = height;
    s.fps = fps.max(1);
    (s.src_w, s.src_h, s.src_fps) = (width, height, s.fps);
    s.is_open = true;
    s.frames_captured = 0;
    s.frame_counter = 0;
    s.host_frame_ready = false;
    s.host_frame_bytes = 0;
    true
}

// ─── Backend detection ────────────────────────────────────────────────────────

fn detect_backend() -> CameraBackend {
    if probe_rk3588_hdmi() {
        return CameraBackend::Rk3588HdmiRx;
    }
    if probe_rk3588() {
        return CameraBackend::Rk3588MipiCsi;
    }
    if probe_usb_uvc() {
        return CameraBackend::UsbUvc;
    }
    if probe_rpi() {
        return CameraBackend::RpiCsi;
    }
    if probe_ti_am62x() {
        return CameraBackend::TiAm62xCsi;
    }
    CameraBackend::TestPattern
}

fn probe_usb_uvc() -> bool {
    #[cfg(feature = "usb-uvc")]
    {
        return crate::drivers::usb_uvc::is_streaming();
    }
    #[allow(unreachable_code)]
    false
}

fn detect_usb_uvc_format() -> Option<(usize, usize)> {
    #[cfg(feature = "usb-uvc")]
    {
        let st = crate::drivers::usb_uvc::state()?;
        let (w, h) = (st.w as usize, st.h as usize);
        if w == 0 || h == 0 || w > CAM_MAX_WIDTH || h > CAM_MAX_HEIGHT {
            return None;
        }
        return Some((w, h));
    }
    #[allow(unreachable_code)]
    None
}

/// Pull one RGB888 frame from the claimed UVC device into `buf`.
/// Returns false when no new frame is ready (caller falls back to pattern).
/// Decode one UVC frame into `buf`, returning its TRUE geometry.
///
/// 2026-09-22: this used to return `fw == w && fh == h` — a bool that threw
/// the frame away whenever the decoded size differed from the size the
/// camera was opened at. `read_frame_rgb` consumes the frame either way, so
/// a mismatch silently destroyed every frame and the caller reported "no
/// frames (device gone?)" while the driver's own counters showed frames
/// completing. Exactly what the board did: `frames_completed=2`, `eof_chunks=2`,
/// and `camera stream` at zero.
///
/// The decoded geometry is authoritative for MJPEG — the JPEG header is what
/// the device actually sent, and a capture dongle with no input commonly
/// emits its placeholder at a different size than the negotiated mode. So
/// report the real size and let the caller adapt; `camera stream` already
/// scales when it differs from the display.
fn read_usb_uvc_frame(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize) -> Option<(usize, usize)> {
    #[cfg(feature = "usb-uvc")]
    {
        let _ = (w, h);
        let (fw, fh) = crate::drivers::usb_uvc::read_frame_rgb(buf)?;
        // Guard the caller's slice arithmetic: anything that does not fit the
        // frame buffer is not usable however true its geometry.
        if fw == 0 || fh == 0 || fw.saturating_mul(fh).saturating_mul(3) > CAM_BUF_BYTES {
            return None;
        }
        Some((fw, fh))
    }
    #[cfg(not(feature = "usb-uvc"))]
    {
        let _ = (buf, w, h);
        None
    }
}

fn probe_rk3588_hdmi() -> bool {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        let rx = crate::drivers::hdmi_rx_rk3588::HdmiRx::new();
        return rx.probe();
    }
    #[allow(unreachable_code)]
    false
}

/// The camera's one HDMI RX handle (2026-12-16). `open` used to detect the
/// format on a throw-away handle and the frame reader then ran `init` again
/// on its own, resetting the PHY and the lock a second time.
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
fn hdmi_rx() -> &'static mut crate::drivers::hdmi_rx_rk3588::HdmiRx {
    static mut HDMI_RX: crate::drivers::hdmi_rx_rk3588::HdmiRx =
        crate::drivers::hdmi_rx_rk3588::HdmiRx::new();
    // Safety: single-threaded cooperative kernel; the camera paths are the
    // only users of this handle and never hold it across a yield.
    unsafe { &mut *core::ptr::addr_of_mut!(HDMI_RX) }
}

/// One capture buffer of the HDMI stream: the largest frame the RK3588
/// receiver delivers (4096 wide, RGB888 pitch 12288, 2160 lines).
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
const HDMI_RING_BYTES: usize = 12288 * 2160;

/// Byte the ring is filled with before the first stream: a frame still
/// holding it was never written by the DMA (`hdmi_frame_check`).
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
const HDMI_RING_MARK: u8 = 0xA5;

/// The HDMI stream's two DMA buffers: `(addresses, bytes each)`, taken
/// once from the page frames and never given back (the DMA may still be
/// writing one after a stop request). Always sized for the largest frame
/// the receiver delivers (2 x 25.3 MiB below 4 GiB): the DMA has no write
/// limit, and a source that changes mode writes its new frame size before
/// any check can stop it - a smaller, mode-sized ring was tried and
/// rejected the same day (security review). The ring is taken at boot
/// (`hdmi_reserve_ring`, right after the page frames come up), because the
/// frame pool below 4 GiB is 256 MiB and shared: taken on first use it was
/// one more candidate for the silent black picture of 2026-12-16 (5 Plus).
/// None when the memory is not there; the reason goes to `hdmi_fail`.
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
fn hdmi_ring(need: usize) -> Option<([usize; 2], usize)> {
    use core::sync::atomic::{AtomicUsize, Ordering};
    static RING: AtomicUsize = AtomicUsize::new(0);
    if need > HDMI_RING_BYTES {
        hdmi_fail(HdmiFail::TooLarge, need as u64);
        return None;
    }
    let a = RING.load(Ordering::Acquire);
    if a != 0 {
        return Some(([a, a + HDMI_RING_BYTES], HDMI_RING_BYTES));
    }
    let Some(pa) =
        crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(2 * HDMI_RING_BYTES / 4096)
    else {
        hdmi_fail(HdmiFail::RingNoMemory, (2 * HDMI_RING_BYTES) as u64);
        return None;
    };
    if !crate::kernel::memory::dma_pa_ok(pa as u64)
        || !crate::kernel::memory::dma_pa_ok((pa + 2 * HDMI_RING_BYTES) as u64)
    {
        // Not DMA-reachable: keep it (never handed back half-used).
        hdmi_fail(HdmiFail::RingNotDma, pa as u64);
        return None;
    }
    // Safety: `pa..pa + 2 * HDMI_RING_BYTES` was just handed to us alone by
    // the frame allocator (identity-mapped kernel RAM).
    unsafe { core::ptr::write_bytes(pa as *mut u8, HDMI_RING_MARK, 2 * HDMI_RING_BYTES) };
    // Nothing of the CPU's may stay dirty: a line evicted later would land
    // on top of a frame the DMA wrote.
    crate::arch::aarch64::flush_data_cache_range(pa, pa + 2 * HDMI_RING_BYTES);
    RING.store(pa, Ordering::Release);
    Some(([pa, pa + HDMI_RING_BYTES], HDMI_RING_BYTES))
}

/// Boot: take the HDMI capture ring while the frame pool is still empty
/// (`hdmi_ring`). A no-op without an HDMI receiver build.
pub fn hdmi_reserve_ring() {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    let _ = hdmi_ring(0);
}

/// The same ring for `detect on source=hdmi` (2026-12-16 review): only the
/// holder of the receiver's owner token streams into it, so the camera and
/// detection never share it at the same time, and as it is never given back
/// no stopped stream's last frame can land in memory someone else got. The
/// detector took 2 x 25.3 MiB of its own before (and freed it right after
/// clearing DMA_EN, with a frame possibly still in flight). After detection
/// used it the camera's `unwritten=` sample count (`hdmi_frame_check`: the
/// ring fill byte) no longer means "never written by the DMA".
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
pub fn hdmi_stream_ring() -> Option<([usize; 2], usize)> {
    hdmi_ring(0)
}

/// Why an HDMI frame read gave no frame (2026-12-16: the board showed the
/// fallback picture at 49.8 fps with not one word of why).
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
#[derive(Clone, Copy)]
#[repr(u8)]
enum HdmiFail {
    NoReceiver = 0,
    InitFailed,
    SizeChanged,
    TooLarge,
    RingNoMemory,
    RingNotDma,
    StartFailed,
    WaitNotLocked,
    WaitTimeout,
    WaitOther,
    InUse,
    Unsupported,
    /// 2026-12-17: the source sends YCbCr although the EDID says RGB only.
    NotRgb,
}

#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
const HDMI_FAIL_NAMES: [&str; 13] = [
    "no receiver",
    "lock/format failed",
    "source size differs from the open camera size",
    "frame larger than the camera buffer",
    "no memory below 4 GiB for the capture buffers",
    "capture buffers not DMA-reachable",
    "DMA start failed",
    "signal lost while waiting for a frame",
    "no frame within the wait",
    "stream stopped",
    "receiver in use by detection (detect off)",
    "input not supported (interlaced)",
    "source sends YCbCr although the EDID says RGB only",
];

#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
static HDMI_FAILS: [core::sync::atomic::AtomicU32; 13] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 13];
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
static HDMI_FAIL_LAST: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0xFF);

/// Count a failed read; the first of each kind is printed with `detail`.
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
fn hdmi_fail(why: HdmiFail, detail: u64) {
    use core::sync::atomic::Ordering;
    let i = why as usize;
    HDMI_FAIL_LAST.store(why as u8, Ordering::Relaxed);
    if HDMI_FAILS[i].fetch_add(1, Ordering::Relaxed) == 0 {
        #[cfg(target_os = "none")]
        {
            let mut u = crate::drivers::uart::Uart::new();
            u.write_line(&alloc::format!(
                "hdmirx: no frame: {} ({:#x})",
                HDMI_FAIL_NAMES[i],
                detail
            ));
        }
        #[cfg(not(target_os = "none"))]
        let _ = detail;
    }
}

/// `camera hdmi` diagnostics line: frames handed out, failed reads by
/// reason, the ring and the stream's own counters.
pub fn hdmi_capture_status() -> alloc::string::String {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use core::fmt::Write;
        use core::sync::atomic::Ordering;
        let mut out = alloc::string::String::new();
        let _ = write!(
            out,
            "hdmi-rx capture: frames={}",
            HDMI_FRAMES_OK.load(Ordering::Relaxed)
        );
        for (i, c) in HDMI_FAILS.iter().enumerate() {
            let n = c.load(Ordering::Relaxed);
            if n > 0 {
                let _ = write!(out, "; {}: {}", HDMI_FAIL_NAMES[i], n);
            }
        }
        let last = HDMI_FAIL_LAST.load(Ordering::Relaxed) as usize;
        if last < HDMI_FAIL_NAMES.len() {
            let _ = write!(out, "; last failure: {}", HDMI_FAIL_NAMES[last]);
        }
        let rx = hdmi_rx();
        let f = rx.format();
        let (odd, odd_last) = rx.stream_size_odd();
        let _ = write!(
            out,
            "; state={:?} locked={}x{} stream frame ends={} size-differs={} (last {:#x})",
            rx.state(),
            f.width,
            f.height,
            rx.stream_frames(),
            odd,
            odd_last
        );
        // 2026-12-17 (4K60): what the lock saw and the EDID in force.
        let _ = write!(
            out,
            "; fps={}.{:02} pixclk={} kHz vic={} range={} ratio={} avi={} fifo-overflows={} edid={}",
            f.refresh_mhz / 1000,
            (f.refresh_mhz % 1000) / 10,
            f.pix_clk_khz,
            f.vic,
            if f.rgb_full { "full" } else { "limited" },
            if f.ratio_40 { "1/40" } else { "1/10" },
            u8::from(f.avi),
            rx.stream_overflows(),
            crate::drivers::hdmi_rx_rk3588::edid_profile().name()
        );
        let st: [u32; 6] = core::array::from_fn(|i| HDMI_LAST_STATS[i].load(Ordering::Relaxed));
        let _ = write!(
            out,
            "\r\nhdmi-rx last frame (256 samples): unwritten={} black={} picture={} px(0,0)={:06x} px(centre)={:06x} max={}",
            st[0], st[1], st[2], st[3], st[4], st[5]
        );
        return out;
    }
    #[allow(unreachable_code)]
    alloc::string::String::new()
}

#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
static HDMI_FRAMES_OK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// `monotonic_ms` of the last frame the camera took from the HDMI stream,
/// and how often an unread stream was stopped (`release_idle_capture`).
static HDMI_LAST_READ_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static HDMI_IDLE_STOPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// How long the idle console lets an open HDMI camera go unread before its
/// capture DMA is stopped.
pub const HDMI_IDLE_RELEASE_MS: u64 = 2000;

/// Stop the HDMI capture DMA of an open camera that nobody has read for
/// `max_idle_ms` (2026-12-18, owner: "clear bandwidth once it is not
/// needed"). Since 2026-12-16 the DMA runs for as long as the camera is
/// open, so a `camera hdmi` left open at the console, or a script that
/// ended without `release()`, kept the receiver writing every frame to
/// DRAM for good: 3840x2160 RGB888 at 60 Hz is 1.5 GB/s of the ~30 GB/s
/// the decode shares with it (`membench mix`, 2026-11-17). The camera
/// stays open and keeps the receiver's owner token; the next read finds
/// the stream stopped and starts it again (`hdmi_next_slot`, at most the
/// seven frame times a new stream costs). Detection's stream is its own
/// handle and is never touched. Returns true when a stream was stopped.
/// Called from the idle console tick (`HDMI_IDLE_RELEASE_MS`) and with 0
/// at the start of every local inference. BOARD-UNVERIFIED.
#[allow(unused_variables)]
pub fn release_idle_capture(max_idle_ms: u64) -> bool {
    // USB cameras keep their own, longer window whatever the caller's
    // (`usb_uvc::IDLE_PARK_MS`): a restart is a negotiation, and detection
    // or a script loop that reads between two tokens must not thrash.
    #[cfg(feature = "usb-uvc")]
    crate::drivers::usb_uvc::park_idle(crate::drivers::usb_uvc::IDLE_PARK_MS);
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use core::sync::atomic::Ordering;
        let rx = hdmi_rx();
        if rx.state() != crate::drivers::hdmi_rx_rk3588::HdmiRxState::Capturing {
            return false;
        }
        let idle = crate::kernel::wallclock::monotonic_ms()
            .saturating_sub(HDMI_LAST_READ_MS.load(Ordering::Relaxed));
        if idle < max_idle_ms {
            return false;
        }
        rx.stop();
        HDMI_IDLE_STOPS.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    #[allow(unreachable_code)]
    false
}

/// (capture DMA running for the camera, times an unread stream was stopped).
pub fn hdmi_capture_state() -> (bool, u32) {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        return (
            hdmi_rx().state() == crate::drivers::hdmi_rx_rk3588::HdmiRxState::Capturing,
            HDMI_IDLE_STOPS.load(core::sync::atomic::Ordering::Relaxed),
        );
    }
    #[allow(unreachable_code)]
    (false, 0)
}

/// What the last streamed HDMI frame held (board check of the 2026-12-16
/// black picture: 5200 frames arrived, screen black). 256 samples over the
/// picture: `unwritten` = still the ring fill byte (the DMA never wrote
/// there), `black` = all zero, `picture` = anything else; plus the first
/// and the centre pixel and the largest sample byte. Updated every frame
/// (256 reads), printed for the first frame and by `camera hdmi`.
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
static HDMI_LAST_STATS: [core::sync::atomic::AtomicU32; 6] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 6];

/// The last HDMI frame the camera handed out: ring buffer PA, pitch, width,
/// height (all 0 before the first). For `camera hdmi regs` (2026-12-16).
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
static HDMI_LAST_FRAME: [core::sync::atomic::AtomicUsize; 4] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; 4];

/// `camera hdmi regs`: every active byte of the last frame the camera
/// handed out, not 256 samples (2026-12-16 all-zero frames on the 5 Plus):
/// the largest byte, how many are not zero, the first non-zero offset and
/// the largest byte per channel (store order). One non-zero byte anywhere
/// means data reaches memory. The buffer is the ring's (never written by
/// the CPU after `hdmi_ring` cleaned it), so it is invalidated and read in
/// place; if a stream still runs, the DMA may be writing it again, which a
/// read cannot harm (the numbers then mix two frames). None before the
/// first frame.
pub fn hdmi_last_frame_scan() -> Option<alloc::string::String> {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use core::sync::atomic::Ordering;
        let [pa, pitch, w, h] =
            core::array::from_fn::<usize, 4, _>(|i| HDMI_LAST_FRAME[i].load(Ordering::Relaxed));
        if pa == 0 || w == 0 || h == 0 || pitch * h > HDMI_RING_BYTES {
            return None;
        }
        crate::arch::aarch64::invalidate_data_cache_range(pa, pa + pitch * h);
        // Safety: `pa..pa + pitch * h` lies inside one ring buffer
        // (`hdmi_ring`, identity mapped, never freed); read only.
        let frame = unsafe { core::slice::from_raw_parts(pa as *const u8, pitch * h) };
        let s = crate::drivers::hdmi_rx_rk3588::scan_frame(frame, pitch, w, h, 3, HDMI_RING_MARK);
        // Horizontal placement (2026-12-17, 5 Plus: the camera picture sat
        // right of the screen after the display delay was fixed): dark
        // columns at each end of three rows, and the first pixels of the
        // middle row - a band the source never sent is a capture offset.
        let dark = |o: usize| frame[o] < 16 && frame[o + 1] < 16 && frame[o + 2] < 16;
        let mut edges = alloc::string::String::new();
        for y in [h / 4, h / 2, 3 * h / 4] {
            let row = y * pitch;
            let left = (0..w).take_while(|&x| dark(row + x * 3)).count();
            let right = (0..w).rev().take_while(|&x| dark(row + x * 3)).count();
            edges.push_str(&alloc::format!(
                " row{y}: dark_left={left} dark_right={right}"
            ));
        }
        let mid = (h / 2) * pitch;
        edges.push_str(" first8(mid row, store order):");
        for x in 0..8.min(w) {
            let o = mid + x * 3;
            edges.push_str(&alloc::format!(
                " {:02x}{:02x}{:02x}",
                frame[o],
                frame[o + 1],
                frame[o + 2]
            ));
        }
        return Some(alloc::format!(
            "{}\r\nhdmi-rx edges:{}",
            alloc::format!(
            "hdmi-rx last frame (all {} active bytes, {}x{} pitch {} at {:#x}): max={} nonzero={} first_nonzero={} fill_0xa5={} ch_max(store order)={:02x}/{:02x}/{:02x}",
            s.bytes,
            w,
            h,
            pitch,
            pa,
            s.max,
            s.nonzero,
            s.first_nonzero.map_or(alloc::string::String::from("none"), |o| alloc::format!("{o:#x}")),
            s.mark,
            s.ch_max[0],
            s.ch_max[1],
            s.ch_max[2]
            ),
            edges
        ));
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
fn hdmi_frame_check(frame: &[u8], pitch: usize, w: usize, h: usize) {
    use core::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if w == 0 || h == 0 {
        return;
    }
    let (mut mark, mut zero, mut data, mut max) = (0u32, 0u32, 0u32, 0u8);
    for k in 0..256usize {
        let (y, x) = ((k / 16) * h / 16 + h / 32, (k % 16) * w / 16 + w / 32);
        let o = y * pitch + x * 3;
        let px = &frame[o..o + 3];
        if px.iter().all(|&b| b == HDMI_RING_MARK) {
            mark += 1;
        } else if px.iter().all(|&b| b == 0) {
            zero += 1;
        } else {
            data += 1;
            max = max.max(px[0]).max(px[1]).max(px[2]);
        }
    }
    let px = |o: usize| {
        (u32::from(frame[o]) << 16) | (u32::from(frame[o + 1]) << 8) | u32::from(frame[o + 2])
    };
    let (p0, pc) = (px(0), px((h / 2) * pitch + (w / 2) * 3));
    for (slot, v) in HDMI_LAST_STATS
        .iter()
        .zip([mark, zero, data, p0, pc, u32::from(max)])
    {
        slot.store(v, Ordering::Relaxed);
    }
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    #[cfg(target_os = "none")]
    {
        let mut u = crate::drivers::uart::Uart::new();
        u.write_line(&alloc::format!(
            "hdmirx: first frame {}x{} pitch {}: of 256 samples unwritten={} black={} picture={}; px(0,0)={:06x} px(centre)={:06x} max={}",
            w, h, pitch, mark, zero, data, p0, pc, max
        ));
    }
}

/// Stop the HDMI RX DMA if the camera's handle runs it (close / backend
/// switch), and give the receiver back (2026-12-16 owner token: the hotplug
/// poller and `detect on` may use it again).
fn stop_rk3588_hdmi() {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        let rx = hdmi_rx();
        if rx.state() == crate::drivers::hdmi_rx_rk3588::HdmiRxState::Capturing {
            rx.stop();
        }
        crate::drivers::hdmi_rx_rk3588::owner_release(
            crate::drivers::hdmi_rx_rk3588::RxOwner::Camera,
        );
    }
}

/// Take the receiver for the camera (2026-12-16 single-owner token). A
/// running detection session (`detect on source=hdmi`) holds it: refused at
/// once, never waited for. `say` prints the refusal (the open path; the
/// per-frame read path stays quiet).
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
fn take_rk3588_hdmi(say: bool) -> bool {
    use crate::drivers::hdmi_rx_rk3588::{owner_take, RxOwner};
    match owner_take(RxOwner::Camera) {
        Ok(()) => true,
        Err(holder) => {
            if say {
                crate::drivers::uart::Uart::new().write_line(&alloc::format!(
                    "camera hdmi: receiver in use by {}",
                    holder.name()
                ));
            }
            false
        }
    }
}

fn detect_rk3588_hdmi_format() -> Option<(usize, usize)> {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use crate::drivers::hdmi_rx_rk3588::HdmiRxPixelFormat;

        let rx = hdmi_rx();
        if !rx.probe() {
            return None;
        }
        // The camera holds the receiver from open to close (2026-12-16):
        // its `init` would stop a detection session's DMA.
        if !take_rk3588_hdmi(true) {
            return None;
        }
        rx.set_pixel_format(HdmiRxPixelFormat::Rgb888);
        let fmt = match rx.init() {
            Ok(f) => f,
            Err(_) => {
                stop_rk3588_hdmi();
                return None;
            }
        };
        let w = fmt.width as usize;
        let h = fmt.height as usize;
        if w == 0 || h == 0 || w > CAM_MAX_WIDTH || h > CAM_MAX_HEIGHT {
            // 2026-12-17: said, not silent. Our EDIDs offer nothing above
            // 3840x2160 (no 4096-wide VIC), so this is a source that
            // ignored them.
            crate::drivers::uart::Uart::new().write_line(&alloc::format!(
                "camera hdmi: input {w}x{h} is larger than the camera's {CAM_MAX_WIDTH}x{CAM_MAX_HEIGHT}"
            ));
            stop_rk3588_hdmi();
            return None;
        }
        return Some((w, h));
    }
    #[allow(unreachable_code)]
    None
}

fn probe_rk3588() -> bool {
    #[cfg(any(feature = "camera-rk3588", feature = "camera-rk3588s"))]
    {
        // Probe CSI port 0 via the new MIPI CSI + D-PHY driver.
        use crate::drivers::mipi_csi_rk3588;
        return mipi_csi_rk3588::probe(mipi_csi_rk3588::CsiPort::Csi0);
    }
    #[allow(unreachable_code)]
    false
}

fn probe_rpi() -> bool {
    #[cfg(any(feature = "camera-rpi", feature = "camera-arduino-ventuno-q"))]
    {
        // Read the Raspberry Pi CSI-2 controller status register.
        const RPI_CSI_BASE: usize = 0xFE80_0000;
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        let val = unsafe { (RPI_CSI_BASE as *const u32).read_volatile() };
        return val != 0 && val != 0xFFFF_FFFF;
    }
    #[allow(unreachable_code)]
    false
}

fn probe_ti_am62x() -> bool {
    #[cfg(feature = "camera-ti-am62x")]
    {
        // Read the TI AM62x CSIRX0 controller ID register (SPRUJ18 §13.3.1).
        // Base address: 0xA000_0000 (CSIRX0 on AM62x).
        const AM62X_CSIRX_BASE: usize = 0xA000_0000;
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        let val = unsafe { (AM62X_CSIRX_BASE as *const u32).read_volatile() };
        return val != 0 && val != 0xFFFF_FFFF;
    }
    #[allow(unreachable_code)]
    false
}

// ─── Hardware frame capture (stubs — DMA from known MMIO regions) ─────────────

/// Wait for the next HDMI-RX frame and return its ring buffer (physical =
/// virtual address, row pitch). Starts the stream on first use. The DMA
/// does not write that buffer again before the next call. No cache
/// maintenance here: a CPU reader invalidates, a DMA reader needs none.
#[allow(unused_variables)]
fn hdmi_next_slot(w: usize, h: usize, buf_len: usize) -> Option<(usize, usize)> {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use crate::drivers::hdmi_rx_rk3588::{HdmiRxPixelFormat, HdmiRxState};

        let rx = hdmi_rx();

        if !rx.probe() {
            hdmi_fail(HdmiFail::NoReceiver, 0);
            return None;
        }
        // Normally still held since open; re-taken after a release (owner
        // token, 2026-12-16). Refused while detection holds the receiver.
        if !take_rk3588_hdmi(false) {
            hdmi_fail(HdmiFail::InUse, 0);
            return None;
        }

        rx.set_pixel_format(HdmiRxPixelFormat::Rgb888);
        if rx.state() == HdmiRxState::NoSignal {
            if let Err(e) = rx.init() {
                let why = match e {
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::Unsupported => {
                        HdmiFail::Unsupported
                    }
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::UnsupportedFormat => {
                        HdmiFail::NotRgb
                    }
                    _ => HdmiFail::InitFailed,
                };
                hdmi_fail(why, e as u64);
                return None;
            }
        }

        let fmt = rx.format();
        if fmt.width as usize != w || fmt.height as usize != h {
            hdmi_fail(
                HdmiFail::SizeChanged,
                ((fmt.width as u64) << 32) | ((fmt.height as u64) << 16) | ((w as u64) << 4),
            );
            return None;
        }

        let pitch = rx.pitch();
        let row_bytes = w * 3;
        if row_bytes * h > buf_len || pitch < row_bytes {
            hdmi_fail(HdmiFail::TooLarge, (pitch * h) as u64);
            return None;
        }
        // Continuous stream into the camera's own two buffers (2026-12-16).
        // Board, same day: one DMA enable per read gave only black frames
        // (the frames right after DMA_EN come out zeroed). The DMA now runs
        // while the camera is open and writes only `ring`, which nothing
        // else uses and is never freed (`hdmi_ring`). `stop_rk3588_hdmi`
        // (close / backend switch) stops it. The shared camera buffer gets
        // a copy.
        let started = rx.state() != HdmiRxState::Capturing;
        let ring = if started {
            let Some((ring, len)) = hdmi_ring(pitch * h) else {
                return None;
            };
            if let Err(e) = rx.stream_start(ring[0], ring[1], len) {
                hdmi_fail(HdmiFail::StartFailed, e as u64);
                return None;
            }
            ring
        } else {
            match hdmi_ring(pitch * h) {
                Some((ring, _)) => ring,
                None => return None,
            }
        };
        // The first frame comes after the six a stream drops (<= 7 frame
        // times, 292 ms at 24 Hz).
        let i = match rx.stream_wait(if started { 1000 } else { 250 }) {
            Ok(i) => i,
            Err(e) => {
                let why = match e {
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::NotLocked
                    | crate::drivers::hdmi_rx_rk3588::HdmiRxError::NoSignal => {
                        HdmiFail::WaitNotLocked
                    }
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::Timeout => HdmiFail::WaitTimeout,
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::FifoOverflow => {
                        HdmiFail::WaitOther
                    }
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::Unsupported => {
                        HdmiFail::Unsupported
                    }
                    crate::drivers::hdmi_rx_rk3588::HdmiRxError::UnsupportedFormat => {
                        HdmiFail::NotRgb
                    }
                };
                hdmi_fail(why, u64::from(rx.stream_frames()));
                return None;
            }
        };
        HDMI_FRAMES_OK.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        HDMI_LAST_READ_MS.store(
            crate::kernel::wallclock::monotonic_ms(),
            core::sync::atomic::Ordering::Relaxed,
        );
        let src = ring[i];
        for (slot, v) in HDMI_LAST_FRAME.iter().zip([src, pitch, w, h]) {
            slot.store(v, core::sync::atomic::Ordering::Relaxed);
        }
        Some((src, pitch))
    }
    #[cfg(not(all(feature = "hdmi-rx", feature = "soc-rk3588")))]
    None
}

/// The source changed its mode under an open HDMI camera (2026-12-18,
/// owner request: the screen follows the input when the source changes).
/// Until this date the first read after the change re-locked the receiver
/// and every read from then on failed `SizeChanged`, so `camera stream`
/// ended with "no frames". Called after a read that gave no frame: when the
/// receiver is locked to another size than the camera holds, the camera
/// takes the new size and rate, and the next read delivers it. A camera
/// opened at the source's own size changes its frame size with it (as a
/// USB camera's can); one opened at an operator size keeps that size
/// (`read_frame` scales). The ring is always sized for the largest frame
/// (`hdmi_ring`), so no buffer changes. BOARD-UNVERIFIED.
#[allow(unused_variables)]
fn hdmi_adopt_source_size(s: &mut CameraState) {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        let rx = hdmi_rx();
        if rx.state() == crate::drivers::hdmi_rx_rk3588::HdmiRxState::NoSignal {
            return;
        }
        let f = rx.format();
        let (nw, nh) = (f.width as usize, f.height as usize);
        if (nw, nh) == (s.src_w, s.src_h)
            || nw < 16
            || nh < 16
            || nw > CAM_MAX_WIDTH
            || nh > CAM_MAX_HEIGHT
        {
            return;
        }
        let own_size = s.width == s.src_w && s.height == s.src_h;
        let own_rate = s.fps == s.src_fps;
        (s.src_w, s.src_h) = (nw, nh);
        if own_size {
            (s.width, s.height) = (nw, nh);
        }
        if f.refresh_mhz > 0 {
            let rate = f.refresh_mhz.div_ceil(1000).max(1);
            s.fps = if own_rate { rate } else { s.fps.min(rate) };
            s.src_fps = rate;
        }
    }
}

/// One HDMI-RX frame where the receiver's DMA left it: B,G,R bytes
/// (`hdmi_rx_rk3588::RGB888_STORE_IS_BGR`), `pitch` bytes a row, valid
/// until the next HDMI read.
#[derive(Clone, Copy, Debug)]
pub struct HdmiSlot {
    pub phys: usize,
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
}

/// The camera is open on the HDMI-RX backend.
pub fn hdmi_open() -> bool {
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    s.is_open && s.backend == CameraBackend::Rk3588HdmiRx
}

/// The HDMI camera delivers the source's own size, so a DMA reader may show
/// the receiver's buffer as it is ([`read_hdmi_slot`]); false when the
/// operator set another size (those frames exist only as `read_frame`'s
/// scaled copy).
pub fn hdmi_at_source_size() -> bool {
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    hdmi_open() && s.width == s.src_w && s.height == s.src_h
}

/// The next HDMI frame WITHOUT copying it into the camera buffer, for a
/// DMA reader (RGA2 in `camera stream`, 2026-12-17: the CPU copy + R/B swap
/// of a 4K frame cost ~23 ms, holding the stream at 30 of the source's
/// 60 fps). `None` when the camera is not open on the HDMI backend or no
/// frame came. `read_frame()` callers still get the copied R,G,B buffer.
pub fn read_hdmi_slot() -> Option<HdmiSlot> {
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    if !s.is_open || s.backend != CameraBackend::Rk3588HdmiRx {
        return None;
    }
    let (w, h) = (s.src_w, s.src_h);
    let Some((phys, pitch)) = hdmi_next_slot(w, h, CAM_BUF_BYTES) else {
        hdmi_adopt_source_size(s);
        return None;
    };
    s.frame_counter = s.frame_counter.wrapping_add(1);
    s.frames_captured = s.frames_captured.saturating_add(1);
    // The `camera status` sample line once every 64 frames: it needs an
    // invalidate of the whole frame (ms at 4K), the stream does not.
    if s.frames_captured % 64 == 1 {
        crate::arch::aarch64::invalidate_data_cache_range(phys, phys + pitch * h);
        // Safety: as in `read_rk3588_hdmi_frame` - the ring buffer belongs
        // to the camera alone, identity mapped, not rewritten before the
        // next read.
        let frame = unsafe { core::slice::from_raw_parts(phys as *const u8, pitch * h) };
        #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
        hdmi_frame_check(frame, pitch, w, h);
    }
    VIEW_PHYS.store(phys, Ordering::Relaxed);
    VIEW_PITCH.store(pitch, Ordering::Relaxed);
    VIEW_DIMS.store(((w as u64) << 32) | h as u64, Ordering::Relaxed);
    VIEW_TICKS.store(crate::arch::aarch64::counter_value(), Ordering::Relaxed);
    VIEW_SEQ.fetch_add(1, Ordering::Release);
    Some(HdmiSlot {
        phys,
        pitch,
        width: w,
        height: h,
    })
}

/// [`read_hdmi_slot`] that never waits: ONE status read of a stream that is
/// already running, and the frame when that read hands one out
/// (2026-12-20: the live picture is kept moving from the Python VM hook
/// while an app's script runs, and a hook must not wait for a frame).
/// `None` = no frame at this instant, or anything the waiting read would
/// have to repair (no stream yet, another size, an error) - the next
/// `read_hdmi_slot` does that.
pub fn read_hdmi_slot_nowait() -> Option<HdmiSlot> {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use crate::drivers::hdmi_rx_rk3588::HdmiRxState;
        // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
        let s = unsafe { CAMERA.state_mut() };
        if !s.is_open || s.backend != CameraBackend::Rk3588HdmiRx {
            return None;
        }
        let (w, h) = (s.src_w, s.src_h);
        let rx = hdmi_rx();
        if rx.state() != HdmiRxState::Capturing || !take_rk3588_hdmi(false) {
            return None;
        }
        let fmt = rx.format();
        let pitch = rx.pitch();
        if fmt.width as usize != w || fmt.height as usize != h || pitch < w * 3 {
            return None;
        }
        let (ring, _) = hdmi_ring(pitch * h)?;
        let i = rx.stream_poll().ok()??;
        let phys = *ring.get(i)?;
        HDMI_FRAMES_OK.fetch_add(1, Ordering::Relaxed);
        HDMI_LAST_READ_MS.store(crate::kernel::wallclock::monotonic_ms(), Ordering::Relaxed);
        for (slot, v) in HDMI_LAST_FRAME.iter().zip([phys, pitch, w, h]) {
            slot.store(v, Ordering::Relaxed);
        }
        s.frame_counter = s.frame_counter.wrapping_add(1);
        s.frames_captured = s.frames_captured.saturating_add(1);
        VIEW_PHYS.store(phys, Ordering::Relaxed);
        VIEW_PITCH.store(pitch, Ordering::Relaxed);
        VIEW_DIMS.store(((w as u64) << 32) | h as u64, Ordering::Relaxed);
        VIEW_TICKS.store(crate::arch::aarch64::counter_value(), Ordering::Relaxed);
        VIEW_SEQ.fetch_add(1, Ordering::Release);
        Some(HdmiSlot {
            phys,
            pitch,
            width: w,
            height: h,
        })
    }
    #[cfg(not(all(feature = "hdmi-rx", feature = "soc-rk3588")))]
    None
}

// The frame `read_hdmi_slot` handed out last, for a second reader that
// must not read the camera itself (2026-12-19: the detector's `source=view`
// analyses the picture an app is already showing; the receiver has one
// owner, and a second read would take frames away from the viewer).
static VIEW_SEQ: AtomicU64 = AtomicU64::new(0);
static VIEW_PHYS: AtomicUsize = AtomicUsize::new(0);
static VIEW_PITCH: AtomicUsize = AtomicUsize::new(0);
static VIEW_DIMS: AtomicU64 = AtomicU64::new(0);
static VIEW_TICKS: AtomicU64 = AtomicU64::new(0);

/// See [`view_slot`].
#[derive(Clone, Copy)]
pub struct ViewSlot {
    /// Counts the frames handed out; never 0.
    pub seq: u64,
    pub phys: usize,
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
    /// Counter value (`CNTVCT`) when the viewer took the frame.
    pub ticks: u64,
}

/// The HDMI frame the viewer took last: B,G,R rows of `pitch` bytes in the
/// camera's capture ring.  `None` when the camera is not open on the HDMI
/// input or no frame was handed out yet.
///
/// The memory is the ring's (never freed), so reading it is always safe;
/// its CONTENT is that frame only until the receiver writes the buffer
/// again, which starts no earlier than the viewer's next read.  A reader
/// that takes longer than that may see rows of the following frame.
pub fn view_slot() -> Option<ViewSlot> {
    if !hdmi_open() {
        return None;
    }
    let seq = VIEW_SEQ.load(Ordering::Acquire);
    let dims = VIEW_DIMS.load(Ordering::Relaxed);
    let phys = VIEW_PHYS.load(Ordering::Relaxed);
    if seq == 0 || phys == 0 {
        return None;
    }
    Some(ViewSlot {
        seq,
        phys,
        pitch: VIEW_PITCH.load(Ordering::Relaxed),
        width: (dims >> 32) as usize,
        height: (dims & 0xFFFF_FFFF) as usize,
        ticks: VIEW_TICKS.load(Ordering::Relaxed),
    })
}

/// Next HDMI frame copied into the camera buffer as packed R,G,B.
#[allow(unused_variables)]
fn read_rk3588_hdmi_frame(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize) -> bool {
    // The receiver delivers the source's size; `w` x `h` is what the camera
    // was opened at (the same, or the operator's size, 2026-12-17).
    let (sw, sh) = {
        let s = CAMERA.state_ref();
        (s.src_w, s.src_h)
    };
    let Some((src, pitch)) = hdmi_next_slot(sw, sh, buf.len()) else {
        // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
        hdmi_adopt_source_size(unsafe { CAMERA.state_mut() });
        return false;
    };
    // The CPU never writes the ring after `hdmi_ring` cleaned it, so an
    // invalidate only drops lines fetched before the DMA wrote.
    crate::arch::aarch64::invalidate_data_cache_range(src, src + pitch * sh);
    // Safety: `src..src + HDMI_RING_BYTES` belongs to the ring alone
    // (`hdmi_ring`), identity mapped; the DMA does not write buffer `i`
    // before the next `stream_poll` programs it again.
    let frame = unsafe { core::slice::from_raw_parts(src as *const u8, pitch * sh) };
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    hdmi_frame_check(frame, pitch, sw, sh);
    if (w, h) != (sw, sh) {
        // Operator size: scale + R/B swap + pitch removal in one pass over
        // the worker pool. Board-unverified.
        #[cfg(feature = "micropython")]
        return crate::kernel::img_ffi::resize_bgr_to_rgb_into(frame, pitch, sw, sh, w, h, buf);
        // No worker-pool glue in this build: one serial pass.
        #[cfg(not(feature = "micropython"))]
        {
            crate::kernel::img_ops::resize_bgr_to_rgb_rows(
                frame,
                pitch,
                sw,
                sh,
                w,
                h,
                0,
                h,
                &mut buf[..w * h * 3],
            );
            return true;
        }
    }
    let row_bytes = w * 3;
    // The DMA pitch is ALIGN(w×bpp, 64) (no hardware stride register):
    // copy row by row so read_frame() sees packed RGB888. 2026-12-17:
    // one copy when the pitch is the row (every width whose w*3 is a
    // multiple of 64: 3840, 1920, 1280), 24.9 MB at 4K. The receiver
    // stores B,G,R (`hdmi_rx_rk3588::RGB888_STORE_IS_BGR`, board the
    // same day), so the copy swaps red and blue on the way (NEON).
    if pitch == row_bytes {
        crate::kernel::img_ops::swap_rb(&frame[..row_bytes * h], &mut buf[..row_bytes * h]);
    } else {
        for row in 0..h {
            crate::kernel::img_ops::swap_rb(
                &frame[row * pitch..row * pitch + row_bytes],
                &mut buf[row * row_bytes..(row + 1) * row_bytes],
            );
        }
    }
    true
}

/// Read one frame from the RK3588 ISP DMA output buffer via the
/// MIPI CSI + D-PHY driver.  Falls back to false if the port is
/// not active or no new frame is available.
#[allow(unused_variables)]
fn read_rk3588_frame(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize) -> bool {
    #[cfg(any(feature = "camera-rk3588", feature = "camera-rk3588s"))]
    {
        use crate::drivers::mipi_csi_rk3588;
        use crate::kernel::memory;

        let port = mipi_csi_rk3588::CsiPort::Csi0;

        // Lazily open the port on first call.
        if !mipi_csi_rk3588::is_active(port) {
            let cfg = mipi_csi_rk3588::CsiConfig {
                port,
                width: w as u32,
                height: h as u32,
                lanes: mipi_csi_rk3588::LaneCount::Four,
                format: mipi_csi_rk3588::SensorFormat::BayerRggb10,
                hs_settle: 14,
            };
            if !mipi_csi_rk3588::open(cfg) {
                return false;
            }
            // Point DMA at the ISP frame buffer base.
            mipi_csi_rk3588::set_dma_address(port, memory::RK3588_ISP0_BASE + 0x0100);
        }

        // Check for new frame
        if !mipi_csi_rk3588::frame_ready(port) {
            return false;
        }

        // Copy the frame out of the ISP DMA buffer
        let src = (memory::RK3588_ISP0_BASE + 0x0100) as *const u8;
        let bytes = w * h * 3;
        if bytes > buf.len() {
            return false;
        }
        // Safety: pointer is non-null and valid for the type; bounds checked before use.
        unsafe {
            core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), bytes);
        }

        // Acknowledge frame to ISP
        mipi_csi_rk3588::frame_ack(port);
        true
    }
    #[cfg(not(any(feature = "camera-rk3588", feature = "camera-rk3588s")))]
    false
}

/// Read one frame from the TI `AM62x` CSIRX DMA output buffer.
#[allow(unused_variables)]
fn read_ti_am62x_frame(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize) -> bool {
    #[cfg(feature = "camera-ti-am62x")]
    {
        // CSIRX0 DMA output buffer base and frame-ready status register.
        // SPRUJ18 §13.3 — frame data lands at 0xA000_0200, status at 0xA000_0008.
        const AM62X_CSIRX_FRAME_BASE: usize = 0xA000_0200;
        const AM62X_CSIRX_STATUS: usize = 0xA000_0008;
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        let status = unsafe { (AM62X_CSIRX_STATUS as *const u32).read_volatile() };
        if status & 1 == 0 {
            return false;
        }
        let src = AM62X_CSIRX_FRAME_BASE as *const u8;
        let bytes = w * h * 3;
        if bytes > buf.len() {
            return false;
        }
        // Safety: pointer is non-null and valid for the type; bounds checked before use.
        unsafe {
            core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), bytes);
        }
        true
    }
    #[cfg(not(feature = "camera-ti-am62x"))]
    false
}

/// Read one frame from the `RPi` CSI-2 DMA output buffer.
#[allow(unused_variables)]
fn read_rpi_frame(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize) -> bool {
    #[cfg(any(feature = "camera-rpi", feature = "camera-arduino-ventuno-q"))]
    {
        const RPI_CSI_FRAME_BASE: usize = 0xFE80_0200;
        const RPI_CSI_STATUS: usize = 0xFE80_0004;
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        let status = unsafe { (RPI_CSI_STATUS as *const u32).read_volatile() };
        if status & 1 == 0 {
            return false;
        }
        let src = RPI_CSI_FRAME_BASE as *const u8;
        let bytes = w * h * 3;
        if bytes > buf.len() {
            return false;
        }
        // Safety: pointer is non-null and valid for the type; bounds checked before use.
        unsafe {
            core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), bytes);
        }
        true
    }
    #[cfg(not(any(feature = "camera-rpi", feature = "camera-arduino-ventuno-q")))]
    false
}

// ─── Test-pattern generator ───────────────────────────────────────────────────

/// Renders an 8-column SMPTE colour-bar pattern with an animated horizontal
/// scan line (the scan line advances one row per frame, proving liveness).
fn render_test_pattern(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize, fc: u32) {
    // 75% luminance SMPTE colour bars
    const BARS: [(u8, u8, u8); 8] = [
        (191, 191, 191), // 75% white
        (191, 191, 0),   // 75% yellow
        (0, 191, 191),   // 75% cyan
        (0, 191, 0),     // 75% green
        (191, 0, 191),   // 75% magenta
        (191, 0, 0),     // 75% red
        (0, 0, 191),     // 75% blue
        (0, 0, 0),       // black
    ];

    let bar_w = (w / 8).max(1);
    let scan_y = (fc as usize) % h.max(1); // animated scan row
    let scan_y2 = (scan_y + 1) % h.max(1);

    for y in 0..h {
        for x in 0..w {
            let off = (y * w + x) * 3;
            if off + 2 >= buf.len() {
                break;
            }

            // Bright white scan line (2 px wide) to show animation
            if y == scan_y || y == scan_y2 {
                buf[off] = 255;
                buf[off + 1] = 255;
                buf[off + 2] = 255;
                continue;
            }

            let bar_idx = (x / bar_w).min(7);
            let (r, g, b) = BARS[bar_idx];
            buf[off] = r;
            buf[off + 1] = g;
            buf[off + 2] = b;
        }
    }
}
