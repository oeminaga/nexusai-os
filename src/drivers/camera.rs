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
}

// ─── Internal state ───────────────────────────────────────────────────────────
struct CameraState {
    backend: CameraBackend,
    width: usize,
    height: usize,
    fps: u32,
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
pub fn open_hdmi(width: usize, height: usize, fps: u32) -> bool {
    if width == 0 || height == 0 || width > CAM_MAX_WIDTH || height > CAM_MAX_HEIGHT {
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
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    s.backend = backend;
    let mut open_w = width;
    let mut open_h = height;
    if backend == CameraBackend::Rk3588HdmiRx {
        if let Some((det_w, det_h)) = detect_rk3588_hdmi_format() {
            open_w = det_w;
            open_h = det_h;
        } else {
            return false;
        }
    }
    if backend == CameraBackend::UsbUvc {
        // Adopt the claim-time negotiated resolution (like the HDMI backend).
        if let Some((det_w, det_h)) = detect_usb_uvc_format() {
            open_w = det_w;
            open_h = det_h;
        } else {
            return false;
        }
    }
    s.width = open_w;
    s.height = open_h;
    s.fps = fps.max(1);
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
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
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
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let buf = unsafe { CAMERA.buf_mut() };
    note_buf_write(false); // until the frame is complete (main_frame_intact)
    buf[..bytes].copy_from_slice(&data[..bytes]);
    s.width = w;
    s.height = h;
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
    // Safety: CAMERA accessor contract (single-threaded cooperative kernel — see state_mut).
    let s = unsafe { CAMERA.state_mut() };
    s.backend = CameraBackend::HostStream;
    s.width = width;
    s.height = height;
    s.fps = fps.max(1);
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

fn detect_rk3588_hdmi_format() -> Option<(usize, usize)> {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use crate::drivers::hdmi_rx_rk3588::{HdmiRx, HdmiRxPixelFormat};

        let mut rx = HdmiRx::new();
        if !rx.probe() {
            return None;
        }
        rx.set_pixel_format(HdmiRxPixelFormat::Rgb888);
        let fmt = rx.init().ok()?;
        let w = fmt.width as usize;
        let h = fmt.height as usize;
        if w == 0 || h == 0 || w > CAM_MAX_WIDTH || h > CAM_MAX_HEIGHT {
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

/// Read one frame from the RK3588 ISP DMA output buffer via the
/// MIPI CSI + D-PHY driver.  Falls back to false if the port is
/// not active or no new frame is available.
#[allow(unused_variables)]
fn read_rk3588_hdmi_frame(buf: &mut [u8; CAM_BUF_BYTES], w: usize, h: usize) -> bool {
    #[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
    {
        use crate::drivers::hdmi_rx_rk3588::{HdmiRx, HdmiRxPixelFormat, HdmiRxState};

        static mut HDMI_RX: Option<HdmiRx> = None;

        let rx = unsafe {
            if HDMI_RX.is_none() {
                HDMI_RX = Some(HdmiRx::new());
            }
            HDMI_RX.as_mut().unwrap()
        };

        if !rx.probe() {
            return false;
        }

        rx.set_pixel_format(HdmiRxPixelFormat::Rgb888);
        if rx.state() == HdmiRxState::NoSignal {
            let fmt = match rx.init() {
                Ok(v) => v,
                Err(_) => return false,
            };
            if fmt.width as usize != w || fmt.height as usize != h {
                return false;
            }
        }

        let fmt = rx.format();
        if fmt.width as usize != w || fmt.height as usize != h {
            return false;
        }

        rx.set_capture_buffer(buf.as_mut_ptr() as usize);
        let pitch = rx.pitch();
        if rx.capture_frame().is_err() {
            return false;
        }
        // The DMA pitch is ALIGN(w×bpp, 64) (no hardware stride register);
        // compact the rows in place when the source width is not 64-aligned
        // so read_frame() sees packed RGB888.
        let row_bytes = w * 3;
        if pitch != row_bytes {
            for row in 1..h {
                let src_off = row * pitch;
                let dst_off = row * row_bytes;
                buf.copy_within(src_off..src_off + row_bytes, dst_off);
            }
        }
        true
    }
    #[cfg(not(all(feature = "hdmi-rx", feature = "soc-rk3588")))]
    false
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
