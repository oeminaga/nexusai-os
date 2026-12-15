use super::display_native::{
    DisplayDevice, NativeDisplayBackend, NativeDisplayCaps, NativeDisplayError, NativeDisplayState,
};

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

/// Set true once the dedicated `vop2_rk3588` driver has configured the VOP2 for
/// the RK3588 HDMI bring-up. While set, this legacy/generic configurator must NOT
/// write VOP2 registers — its register offsets and Cluster-window setup conflict
/// with `vop2_rk3588`'s committed Esmart config and would clobber it (observed as
/// a stride-walk + colour corruption on screen). Bookkeeping (dimensions, render
/// buffer) still updates so the software compositor keeps working.
pub static VOP2_HW_OWNED: AtomicBool = AtomicBool::new(false);

// ── VOP2 MMIO register map (RK3588 TRM §34) ─────────────────────────────────

/// VOP2 peripheral base address (RK3588 TRM Table 2-1).
const VOP2_BASE: usize = 0xFDD9_0000;

// Version & identification
const VOP2_VERSION: usize = 0x0000;

// Global control
const VOP2_SYS_CTRL: usize = 0x0008;
#[allow(dead_code)]
const VOP2_SYS_CTRL1: usize = 0x000C;

// Register commit — write 1 to latch all pending VP/cluster register writes.
const VOP2_CFG_DONE: usize = 0x0010;

// VP0 line counter (read-only: current scanout line).
const VOP2_VP0_LINE_FLAG: usize = 0x0C14;

// Video Port 0 (VP0) timing registers
const VOP2_VP0_CTRL: usize = 0x0C00;
const VOP2_VP0_HTOTAL: usize = 0x0C04;
const VOP2_VP0_HACT: usize = 0x0C08;
const VOP2_VP0_VTOTAL: usize = 0x0C0C;
const VOP2_VP0_VACT: usize = 0x0C10;

// Cluster 0 / win0 — primary framebuffer layer
const VOP2_CLUSTER0_WIN_CTRL: usize = 0x1000;
const VOP2_CLUSTER0_FB_ADDR0: usize = 0x1004;
const VOP2_CLUSTER0_FB_ADDR1: usize = 0x1008;
const VOP2_CLUSTER0_WIN_STRIDE: usize = 0x100C;
const VOP2_CLUSTER0_WIN_SIZE: usize = 0x1010;
const VOP2_CLUSTER0_WIN_DSP_POS: usize = 0x1014;

/// Expected value in `VOP2_VERSION` on RK3588.
const VOP2_VERSION_EXPECTED: u32 = 0x050B_0010;

/// Framebuffer physical base — 32 MiB region reserved in the physical map.
/// Buffer 0: `FRAMEBUFFER_BASE` .. +16 MiB
/// Buffer 1: `FRAMEBUFFER_BASE` + 16 MiB .. +32 MiB
// Must match memory::VGA_MMIO_BASE and main.rs `const FB`. Relocated out of the
// dynamic-heap window so the bump allocator can't overwrite the live scanout
// buffer (was 0x1000_0000, which sat inside the heap → sheared/flickering image).
const FRAMEBUFFER_BASE: usize = 0xE000_0000;
const FRAMEBUFFER_SIZE: usize = 16 * 1024 * 1024; // 16 MiB per buffer

/// Which framebuffer is being rendered to (0 or 1).
static RENDER_BUF: AtomicU8 = AtomicU8::new(0);
/// Width of the currently configured mode (for direct-ptr callers).
static CURRENT_WIDTH: AtomicUsize = AtomicUsize::new(0);
/// Height of the currently configured mode.
static CURRENT_HEIGHT: AtomicUsize = AtomicUsize::new(0);

// ── Low-level MMIO helpers ───────────────────────────────────────────────────

#[inline]
fn vop2_read(offset: usize) -> u32 {
    unsafe { ((VOP2_BASE + offset) as *const u32).read_volatile() }
}

#[inline]
fn vop2_write(offset: usize, value: u32) {
    // Do nothing if vop2_rk3588 owns the VOP2 (RK3588 HDMI bring-up). This driver
    // uses different (incorrect) register offsets and would clobber the committed
    // configuration. See VOP2_HW_OWNED.
    if VOP2_HW_OWNED.load(Ordering::Acquire) {
        return;
    }
    unsafe { ((VOP2_BASE + offset) as *mut u32).write_volatile(value) }
}

// ── Simplified CVT-like timing helper ───────────────────────────────────────

/// Compute standard 60 Hz display timing parameters for a given active area.
///
/// Returns `(htotal, hsync_end, hact_start, hact_end,
///           vtotal, vsync_end, vact_start, vact_end)`.
///
/// The formula mirrors the simplified CVT (VESA Coordinated Video Timings)
/// approach: fixed front-porch / sync / back-porch fractions around the active
/// region, rounding up to even pixel counts where required.
fn cvt_timing(width: usize, height: usize) -> (u32, u32, u32, u32, u32, u32, u32, u32) {
    // Horizontal timing (all values in pixels)
    let hfp: usize = width.div_ceil(8); // front porch ≈ 1/8 of width
    let hsync: usize = width.div_ceil(16); // sync pulse ≈ 1/16 of width
    let hbp: usize = hfp * 2; // back porch ≈ 2× front porch
    let htotal = width + hfp + hsync + hbp;

    // hsync occupies [0, hsync_end); active occupies [hact_start, hact_end).
    let hsync_end: u32 = hsync as u32;
    let hact_start: u32 = (hsync + hbp) as u32;
    let hact_end: u32 = hact_start + width as u32;

    // Vertical timing (all values in lines)
    let vfp: usize = 3;
    let vsync: usize = 5;
    let vbp: usize = 23;
    let vtotal = height + vfp + vsync + vbp;

    let vsync_end: u32 = vsync as u32;
    let vact_start: u32 = (vsync + vbp) as u32;
    let vact_end: u32 = vact_start + height as u32;

    (
        htotal as u32,
        hsync_end,
        hact_start,
        hact_end,
        vtotal as u32,
        vsync_end,
        vact_start,
        vact_end,
    )
}

// ── Rk3588Display ────────────────────────────────────────────────────────────

pub struct Rk3588Display {
    width: usize,
    height: usize,
    /// Framebuffer physical base address (front buffer, scanned by VOP2).
    fb_front: usize,
    /// Back buffer base address (render target, swapped on commit).
    fb_back: usize,
}

impl Rk3588Display {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            fb_front: FRAMEBUFFER_BASE,
            fb_back: FRAMEBUFFER_BASE + FRAMEBUFFER_SIZE,
        }
    }

    /// One-time hardware bringup: enable the VOP2 global clock and VP0.
    ///
    /// Returns `Err(NativeDisplayError::InvalidMode)` if the version register
    /// does not match the expected RK3588 value, indicating that the peripheral
    /// is absent or the MMIO mapping is wrong.
    // 2026-10-29 (IEC 62304 §5.5.2): `init_hardware` keeps the uniform native-display driver entry shape; this backend programs fixed registers and reads no instance state.
    #[allow(clippy::unused_self)]
    pub fn init_hardware(&mut self) -> Result<(), NativeDisplayError> {
        let version = vop2_read(VOP2_VERSION);
        if version != VOP2_VERSION_EXPECTED {
            // Tolerate QEMU which may return 0; only hard-fail on a clearly
            // wrong non-zero value that does not match.
            if version != 0 {
                return Err(NativeDisplayError::InvalidMode);
            }
        }

        // Enable VOP2 global output (bit 0).
        let sys_ctrl = vop2_read(VOP2_SYS_CTRL);
        vop2_write(VOP2_SYS_CTRL, sys_ctrl | 0x1);

        // Commit the global enable immediately.
        vop2_write(VOP2_CFG_DONE, 1);

        Ok(())
    }

    /// Program VP0 timing registers and the Cluster 0 layer for `width × height`
    /// at 60 Hz, then commit the configuration.
    fn program_mode(&mut self, width: usize, height: usize) -> Result<(), NativeDisplayError> {
        if width == 0 || height == 0 {
            return Err(NativeDisplayError::InvalidMode);
        }

        let (htotal, hsync_end, hact_start, hact_end, vtotal, vsync_end, vact_start, vact_end) =
            cvt_timing(width, height);

        // ── VP0 timing ───────────────────────────────────────────────────────

        // VP0_CTRL: enable VP (bit 0) + scanout (bit 8).
        vop2_write(VOP2_VP0_CTRL, 0x0000_0101);

        // HTOTAL: bits[31:16] = hsync_end, bits[15:0] = htotal
        vop2_write(VOP2_VP0_HTOTAL, (hsync_end << 16) | (htotal & 0xFFFF));

        // HACT: bits[31:16] = hact_start, bits[15:0] = hact_end
        vop2_write(VOP2_VP0_HACT, (hact_start << 16) | (hact_end & 0xFFFF));

        // VTOTAL: bits[31:16] = vsync_end, bits[15:0] = vtotal
        vop2_write(VOP2_VP0_VTOTAL, (vsync_end << 16) | (vtotal & 0xFFFF));

        // VACT: bits[31:16] = vact_start, bits[15:0] = vact_end
        vop2_write(VOP2_VP0_VACT, (vact_start << 16) | (vact_end & 0xFFFF));

        // ── Cluster 0 / win0 layer ────────────────────────────────────────────

        let stride = (width * 4) as u32; // ARGB8888 → 4 bytes per pixel
        let fb_lo = (self.fb_front & 0xFFFF_FFFF) as u32;
        let fb_hi = ((self.fb_front as u64) >> 32) as u32;

        // WIN_CTRL: enable (bit 0), format = ARGB8888 (bits[9:8] = 0b00).
        vop2_write(VOP2_CLUSTER0_WIN_CTRL, 0x0000_0001);

        // Framebuffer address (split 64-bit physical address).
        vop2_write(VOP2_CLUSTER0_FB_ADDR0, fb_lo);
        vop2_write(VOP2_CLUSTER0_FB_ADDR1, fb_hi);

        // Stride in bytes per row.
        vop2_write(VOP2_CLUSTER0_WIN_STRIDE, stride);

        // WIN_SIZE: bits[31:16] = height, bits[15:0] = width.
        vop2_write(
            VOP2_CLUSTER0_WIN_SIZE,
            ((height as u32) << 16) | (width as u32 & 0xFFFF),
        );

        // DSP_POS: display at origin (x=0, y=0).
        vop2_write(VOP2_CLUSTER0_WIN_DSP_POS, 0x0000_0000);

        // Commit all pending register writes.
        vop2_write(VOP2_CFG_DONE, 1);

        self.width = width;
        self.height = height;
        CURRENT_WIDTH.store(width, Ordering::Release);
        CURRENT_HEIGHT.store(height, Ordering::Release);
        RENDER_BUF.store(1, Ordering::Release); // render to back buffer

        Ok(())
    }

    /// Swap front/back buffers: point VOP2 at the back buffer (which has the
    /// just-rendered frame) and make the old front buffer the new render target.
    fn swap_buffers(&mut self) {
        core::mem::swap(&mut self.fb_front, &mut self.fb_back);
        let fb_lo = (self.fb_front & 0xFFFF_FFFF) as u32;
        let fb_hi = ((self.fb_front as u64) >> 32) as u32;
        vop2_write(VOP2_CLUSTER0_FB_ADDR0, fb_lo);
        vop2_write(VOP2_CLUSTER0_FB_ADDR1, fb_hi);
        vop2_write(VOP2_CFG_DONE, 1);
        let idx = u8::from(self.fb_back != FRAMEBUFFER_BASE);
        RENDER_BUF.store(idx, Ordering::Release);
    }
}

impl DisplayDevice for Rk3588Display {
    fn caps(&self) -> NativeDisplayCaps {
        NativeDisplayCaps {
            max_width: 7680,
            max_height: 4320,
            accelerated: true,
        }
    }

    fn set_mode(&mut self, width: usize, height: usize) -> Result<(), NativeDisplayError> {
        let caps = self.caps();
        if width == 0 || height == 0 || width > caps.max_width || height > caps.max_height {
            return Err(NativeDisplayError::InvalidMode);
        }
        self.program_mode(width, height)
    }

    fn flush(&mut self, pixels: &[u8]) -> Result<(), NativeDisplayError> {
        let expected = self.width * self.height * 4;
        if self.width == 0 || self.height == 0 || pixels.len() != expected {
            return Err(NativeDisplayError::InvalidMode);
        }

        // Copy into the back buffer using a fast non-volatile memcpy, then
        // flush the D-cache range so the VOP2 DMA sees the updated pixels.
        unsafe {
            let dst = self.fb_back as *mut u8;
            core::ptr::copy_nonoverlapping(pixels.as_ptr(), dst, expected);
        }
        crate::arch::aarch64::flush_data_cache_range(self.fb_back, self.fb_back + expected);

        // Swap front/back: point VOP2 at the freshly written buffer.
        self.swap_buffers();

        Ok(())
    }

    fn current_width(&self) -> usize {
        self.width
    }

    fn current_height(&self) -> usize {
        self.height
    }
}

// ── Module entry point ───────────────────────────────────────────────────────

/// Return a mutable pointer to the back buffer for zero-copy rendering.
///
/// The returned pointer is valid for `width * height` u32 pixels.  After
/// rendering, call `commit_frame()` to swap buffers and flush the cache.
pub fn framebuffer_direct_ptr(width: usize, height: usize) -> Option<(*mut u32, usize)> {
    crate::drivers::vga::note_gui_plane_write();
    let w = CURRENT_WIDTH.load(Ordering::Acquire);
    let h = CURRENT_HEIGHT.load(Ordering::Acquire);
    if w != width || h != height || w == 0 {
        return None;
    }
    let idx = RENDER_BUF.load(Ordering::Acquire);
    let base = if idx == 0 {
        FRAMEBUFFER_BASE
    } else {
        FRAMEBUFFER_BASE + FRAMEBUFFER_SIZE
    };
    Some((base as *mut u32, w * h))
}

/// Flush the D-cache for the back buffer and swap front/back via VOP2.
///
/// Call this after writing pixels via `framebuffer_direct_ptr()`.
pub fn commit_frame() {
    let w = CURRENT_WIDTH.load(Ordering::Acquire);
    let h = CURRENT_HEIGHT.load(Ordering::Acquire);
    if w == 0 || h == 0 {
        return;
    }
    let idx = RENDER_BUF.load(Ordering::Acquire);
    let back = if idx == 0 {
        FRAMEBUFFER_BASE
    } else {
        FRAMEBUFFER_BASE + FRAMEBUFFER_SIZE
    };
    let size = w * h * 4;
    crate::arch::aarch64::flush_data_cache_range(back, back + size);

    // Swap: point VOP2 at the back buffer (just rendered), make old front the new render target.
    let new_front = back;
    let fb_lo = (new_front & 0xFFFF_FFFF) as u32;
    let fb_hi = ((new_front as u64) >> 32) as u32;
    vop2_write(VOP2_CLUSTER0_FB_ADDR0, fb_lo);
    vop2_write(VOP2_CLUSTER0_FB_ADDR1, fb_hi);
    vop2_write(VOP2_CFG_DONE, 1);
    RENDER_BUF.store(u8::from(idx == 0), Ordering::Release);
}

/// Wait for VOP2 to reach the vertical blanking interval.
///
/// Polls `VP0_LINE_FLAG` until the current line is past the active region
/// (i.e. in vblank).  Returns immediately if the display is not configured.
pub fn wait_vsync() {
    let h = CURRENT_HEIGHT.load(Ordering::Acquire);
    if h == 0 {
        return;
    }
    // VP0_LINE_FLAG bits[12:0] = current scanout line.
    let mut spins = 0u32;
    loop {
        let line = vop2_read(VOP2_VP0_LINE_FLAG) & 0x1FFF;
        if line as usize >= h {
            break;
        }
        spins += 1;
        if spins > 5_000_000 {
            break;
        } // safety bail
        core::hint::spin_loop();
    }
}

/// Return the current display resolution, or (0, 0) if not configured.
pub fn display_resolution() -> (usize, usize) {
    (
        CURRENT_WIDTH.load(Ordering::Acquire),
        CURRENT_HEIGHT.load(Ordering::Acquire),
    )
}

pub fn detect() -> Option<NativeDisplayState> {
    if !cfg!(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s"
    )) {
        return None;
    }

    // MMIO-free registration (no VOP2 access here): on QEMU virt the VOP2
    // window has no device behind it and any read would be a fatal
    // synchronous external abort — the same trap display_rpi fell into on
    // 2026-10-28 (test-vga-cli-rpi).  Real-board scanout bring-up lives in
    // main.rs (bring_up_native_hdmi_early / inherit_uboot_plane_for_llm).
    // Caps match Rk3588Display::caps (VOP2 is 8K-capable); the initial mode
    // is the legacy 320x200 (test-vga-cli-rk3588 "initial mode" contract) —
    // board bring-up overwrites the mode via set_native_mode_dims / the
    // handoff path immediately after vga::init.
    Some(NativeDisplayState {
        backend: NativeDisplayBackend::Rk3588,
        caps: NativeDisplayCaps {
            max_width: 7680,
            max_height: 4320,
            accelerated: true,
        },
        current_width: 320,
        current_height: 200,
    })
}
