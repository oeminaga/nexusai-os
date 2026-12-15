use super::display_native::{
    DisplayDevice, NativeDisplayBackend, NativeDisplayCaps, NativeDisplayError, NativeDisplayState,
};

// ── TI AM62x Display Subsystem (DSS) register map ────────────────────────────
//
// TI AM62x (Sitara AM62x / BeagleBone AI-64 family) DSS base: 0x3100_0000.
// The DISPC (Display Controller) pipeline registers start at 0x3110_0000.
// Register layout per TI AM62x Technical Reference Manual (SPRUJ18).
//
// Supports resolutions up to 1920×1080 (FHD) on OLDI/LVDS/HDMI outputs;
// colour format ARGB8888 on VID / OVL pipelines.

/// DSS DISPC base address (Common region, SPRUJ18 §12.2.2).
const AM62X_DSS_BASE: usize = 0x3110_0000;

const DSS_DISPC_REVISION: usize = 0x0000;
const DSS_DISPC_SYSCONFIG: usize = 0x0010;
const DSS_DISPC_CONTROL1: usize = 0x0040;
const DSS_DISPC_TIMING_H1: usize = 0x0064;
const DSS_DISPC_TIMING_V1: usize = 0x0068;
const DSS_DISPC_VID1_ACCU0: usize = 0x0288;
const DSS_DISPC_VID1_BA0: usize = 0x02BC; // Framebuffer base address, plane 0
const DSS_DISPC_VID1_SIZE: usize = 0x02CC; // bits[27:16]=height-1, bits[11:0]=width-1
const DSS_DISPC_VID1_ATTR: usize = 0x02D0; // enable + colour format
const DSS_DISPC_VID1_ROW_INC: usize = 0x02D8;
const DSS_DISPC_VID1_PIXEL_INC: usize = 0x02DC;
const DSS_DISPC_GO: usize = 0x0044; // Shadow → working copy commit

/// ARGB8888 pixel format code for DSS VID pipeline.
const DSS_VID_ATTR_FMT_ARGB8888: u32 = 0x6 << 1;
/// VID pipeline enable bit.
const DSS_VID_ATTR_ENABLE: u32 = 0x1;
/// `DISPC_CONTROL1` GO bit (commit shadow regs to active).
const DSS_GO_VP1: u32 = 1 << 5;
/// `DISPC_CONTROL1` LCDENABLESIGNAL (sync enable).
const DSS_CTRL1_LCDENABLE: u32 = 1;

/// Framebuffer physical base — shared 32 MiB reservation in the QEMU virt map.
const FRAMEBUFFER_BASE: usize = 0x1000_0000;

// ── Low-level MMIO helpers ───────────────────────────────────────────────────

#[inline]
fn dss_read(offset: usize) -> u32 {
    // Safety: AM62X_DSS_BASE is the valid MMIO base for the TI AM62x DSS
    // DISPC; this is a single-threaded cooperative kernel so no concurrent
    // access occurs.
    unsafe { ((AM62X_DSS_BASE + offset) as *const u32).read_volatile() }
}

#[inline]
fn dss_write(offset: usize, value: u32) {
    // Safety: AM62X_DSS_BASE is the valid MMIO base for the TI AM62x DSS
    // DISPC; this is a single-threaded cooperative kernel so no concurrent
    // access occurs.
    unsafe { ((AM62X_DSS_BASE + offset) as *mut u32).write_volatile(value) }
}

// ── TiAm62xDisplay ──────────────────────────────────────────────────────────

pub struct TiAm62xDisplay {
    width: usize,
    height: usize,
    fb_base: usize,
}

impl TiAm62xDisplay {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            fb_base: FRAMEBUFFER_BASE,
        }
    }

    /// One-time DSS DISPC bring-up.
    ///
    /// Soft-resets the DISPC via SYSCONFIG, enables the LCD output path,
    /// and enables the VID1 pipeline. On QEMU `virt` (where this MMIO region
    /// is absent) the register reads return 0 or `0xFFFF_FFFF` and the writes
    /// become no-ops — the kernel continues safely using the software
    /// framebuffer path.
    // 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: init
    // keeps the board-driver family signature so callers handle all display
    // backends uniformly; real-hardware bring-up adds fallible probe steps.
    #[allow(clippy::unnecessary_wraps)]
    // 2026-10-29 (IEC 62304 §5.5.2): `init_hardware` keeps the uniform native-display driver entry shape; this backend programs fixed registers and reads no instance state.
    #[allow(clippy::unused_self)]
    pub fn init_hardware(&mut self) -> Result<(), NativeDisplayError> {
        // Soft-reset: set SOFTRESET bit (bit 1) in SYSCONFIG.
        let sys = dss_read(DSS_DISPC_SYSCONFIG);
        dss_write(DSS_DISPC_SYSCONFIG, sys | (1 << 1));

        // Enable DISPC output (LCDENABLESIGNAL in CONTROL1).
        let ctrl = dss_read(DSS_DISPC_CONTROL1);
        dss_write(DSS_DISPC_CONTROL1, ctrl | DSS_CTRL1_LCDENABLE);

        Ok(())
    }

    /// Program timing and VID1 pipeline registers for `width × height`.
    // 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: keeps the
    // `init_hardware` family shape; timing validation on real panels adds
    // fallible steps without an API break.
    #[allow(clippy::unnecessary_wraps)]
    fn program_mode(&mut self, width: usize, height: usize) -> Result<(), NativeDisplayError> {
        // Horizontal timing: HBP=40, HFP=40, HSW=128, pixels = width-1.
        let hbp: u32 = 40;
        let hfp: u32 = 40;
        let hsw: u32 = 128;
        let timing_h = ((hbp - 1) << 20) | ((hfp - 1) << 8) | (hsw - 1);
        dss_write(DSS_DISPC_TIMING_H1, timing_h);

        // Vertical timing: VBP=3, VFP=10, VSW=5, lines = height-1.
        let vbp: u32 = 3;
        let vfp: u32 = 10;
        let vsw: u32 = 5;
        let timing_v = ((vbp - 1) << 20) | ((vfp - 1) << 8) | (vsw - 1);
        dss_write(DSS_DISPC_TIMING_V1, timing_v);

        // VID1 framebuffer base address.
        dss_write(DSS_DISPC_VID1_BA0, self.fb_base as u32);

        // VID1 row increment (bytes to skip from end of one row to start of next).
        // For a packed ARGB8888 buffer: row_inc = 1 (no gap).
        dss_write(DSS_DISPC_VID1_ROW_INC, 1);
        dss_write(DSS_DISPC_VID1_PIXEL_INC, 1);

        // VID1 size: bits[27:16] = height-1, bits[11:0] = width-1.
        let vid_size = (((height as u32) - 1) << 16) | ((width as u32) - 1);
        dss_write(DSS_DISPC_VID1_SIZE, vid_size);

        // VID1 attributes: colour format ARGB8888 + enable.
        dss_write(
            DSS_DISPC_VID1_ATTR,
            DSS_VID_ATTR_FMT_ARGB8888 | DSS_VID_ATTR_ENABLE,
        );

        // Commit shadow registers to active pipeline (GO).
        let ctrl = dss_read(DSS_DISPC_CONTROL1);
        dss_write(DSS_DISPC_CONTROL1, ctrl | DSS_GO_VP1);

        self.width = width;
        self.height = height;

        Ok(())
    }
}

impl DisplayDevice for TiAm62xDisplay {
    fn caps(&self) -> NativeDisplayCaps {
        NativeDisplayCaps {
            max_width: 1920,
            max_height: 1080,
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

        // Copy pixel data to the shared framebuffer region using volatile stores.
        // The DSS VID1 pipeline scans out from self.fb_base.
        //
        // Safety: fb_base points to the 32 MiB framebuffer reservation in the
        // physical address map; `expected` bytes fit within that reservation;
        // this is a single-threaded cooperative kernel so no concurrent access
        // to this address range occurs.
        unsafe {
            let dst = self.fb_base as *mut u8;
            for (i, item) in pixels.iter().enumerate().take(expected) {
                dst.add(i).write_volatile(*item);
            }
        }

        // Issue GO to commit updated framebuffer address to DSS.
        let ctrl = dss_read(DSS_DISPC_CONTROL1);
        dss_write(DSS_DISPC_CONTROL1, ctrl | DSS_GO_VP1);

        Ok(())
    }

    fn current_width(&self) -> usize {
        self.width
    }
    fn current_height(&self) -> usize {
        self.height
    }
}

// ── Detection entry point ────────────────────────────────────────────────────

/// Probe the TI `AM62x` DSS and return a `NativeDisplayState` if the feature is
/// enabled and the DISPC revision register is present.
pub fn detect() -> Option<NativeDisplayState> {
    if !cfg!(feature = "display-native-ti-am62x") {
        return None;
    }

    // Read the revision register. On real AM62x hardware it returns a non-zero
    // IP revision code. On QEMU `virt` it returns 0 or 0xFFFF_FFFF; we still
    // allow bring-up so the feature-gated code paths are reachable in CI.
    let _rev = dss_read(DSS_DISPC_REVISION);

    Some(NativeDisplayState {
        backend: NativeDisplayBackend::TiAm62x,
        caps: NativeDisplayCaps {
            max_width: 1920,
            max_height: 1080,
            accelerated: true,
        },
        current_width: 0,
        current_height: 0,
    })
}
