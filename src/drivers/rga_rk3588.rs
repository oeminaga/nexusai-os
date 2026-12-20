//! RK3588 RGA2 hardware 2D solid-fill accelerator (P0 of the video roadmap).
//!
//! Pure register math (host-testable, no `crate::` refs) lives at the top and
//! compiles on every target. The MMIO probe/fill/dispatcher is gated to
//! `target_os = "none"` (the bare-metal kernel) so this file can be `#[path]`
//! -included by the host test harness (`aarch64-apple-darwin`).
//!
//! Engine: RGA2 @ 0xFDB80000, register/slave mode, internal per-channel MMU OFF
//! => raw 32-bit physical destination addressing (FB must be < 4 GiB). Fills are
//! RGA2-exclusive on RK3588 (RGA3 has no color-fill). See the design spec
//! `docs/superpowers/specs/2026-06-15-rga2-fill-accelerator-design.md`.
#![allow(dead_code)]

// ---- pure values used by both host tests and the kernel ----
/// MODE_CTRL render_mode = rectangle/color fill (solid).
pub const RGA2_MODE_FILL: u32 = 0x2;
/// DST_INFO for an XRGB8888 framebuffer (sw_dst_fmt=1 XBGR888, no swap).
/// VERIFY on hardware (risk R3): swap to 0x0 if R/B come out swapped.
pub const RGA2_DST_INFO_XRGB8888: u32 = 0x1;
/// Below this pixel area the per-op setup costs more than the CPU loop.
pub const RGA2_MIN_FILL_AREA: u32 = 64 * 64;
/// RGA2 max output dimension (per axis).
pub const RGA2_MAX_DIM: u32 = 4096;

/// Mirror of `kernel::memory::DMA_FLOOR_PA`. This file is `#[path]`-included
/// by the host test crates, where `crate::kernel::memory` does not resolve,
/// so the shared guard cannot be referenced from the pure builders below.
/// Keep the value in sync.
const DMA_FLOOR_PA: u64 = 0x20_0000;

/// Local copy of `kernel::memory::dma_pa_assert` (see `DMA_FLOOR_PA` above).
/// RGA2 runs with its internal MMU OFF: every base register is a raw 32-bit
/// PA, so a PA below the floor DMAs into the TF-A BL31 carve-out (board
/// 2026-10-09) and a `usize as u32` truncation of a >=4 GiB pointer folds
/// down there just the same. A violation is a caller bug — panic.
#[inline]
fn dma_pa_assert(pa: u64) {
    assert!(
        pa >= DMA_FLOOR_PA && pa <= u32::MAX as u64,
        "rga2: DMA PA {pa:#x} outside [0x{DMA_FLOOR_PA:#x}, 4GiB): would corrupt the BL31 carve-out"
    );
}

/// The six destination/mode/color registers for one solid fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RgaFillRegs {
    pub mode_ctrl: u32,
    pub fg_color: u32,
    pub dst_info: u32,
    pub dst_base0: u32,
    pub dst_vir_info: u32,
    pub dst_act_info: u32,
}

/// Build the RGA2 fill registers for an already-clipped rect into a
/// physically-addressed XRGB8888 framebuffer. `stride_bytes` is the FB row
/// stride in BYTES. Callers guarantee w>=1, h>=1.
pub fn build_fill_regs(
    fb_phys: usize,
    stride_bytes: usize,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    xrgb: u32,
) -> RgaFillRegs {
    let dst = fb_phys + (y as usize) * stride_bytes + (x as usize) * 4;
    dma_pa_assert(dst as u64);
    let dst_base0 = dst as u32;
    RgaFillRegs {
        mode_ctrl: RGA2_MODE_FILL,
        // Strip the alpha/X byte: for an opaque XRGB fill the top byte is unused,
        // and on HW the 0xFF in black (0xFF000000) leaked into a visible channel
        // (rendered green). An all-zero fill writes all-zero bytes regardless of
        // RGA's channel mapping, guaranteeing black. (Colored channel order is
        // resolved separately once a colored fill is on-screen — see R3.)
        fg_color: xrgb & 0x00FF_FFFF,
        dst_info: RGA2_DST_INFO_XRGB8888,
        dst_base0,
        dst_vir_info: (stride_bytes / 4) as u32,
        dst_act_info: (h.saturating_sub(1) << 16) | w.saturating_sub(1),
    }
}

/// Whether a fill of this size is worth offloading to RGA2 (size + bounds).
pub fn should_offload(w: u32, h: u32) -> bool {
    w >= 2
        && h >= 2
        && w <= RGA2_MAX_DIM
        && h <= RGA2_MAX_DIM
        && w.saturating_mul(h) >= RGA2_MIN_FILL_AREA
}

/// The mode + source + destination registers for one opaque BITBLT (1:1 or scaled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RgaBlitRegs {
    pub mode_ctrl: u32,
    pub src_info: u32, // format + scale-mode (hscl[14:15], vscl[16:17])
    pub src_base: u32,
    pub src_vir: u32,
    pub src_act: u32, // input (source) active size
    pub src_x_factor: u32,
    pub src_y_factor: u32,
    pub src_cb: u32, // YUV Cb/UV plane base (0 for RGB)
    pub src_cr: u32, // YUV Cr plane base (0 for RGB; = UV for NV12 semi-planar)
    pub dst_info: u32,
    pub dst_base: u32,
    pub dst_vir: u32,
    pub dst_act: u32, // output (scaled) active size
}

/// MODE_CTRL for BITBLT (render=BITBLT(0), bitblt=SRC_TO_DST(0), gradient_sat bit6).
pub const RGA2_MODE_BITBLT: u32 = 0x40;
/// SRC_INFO/DST_INFO base value for a 32-bit XBGR8888 surface, no swap/csc.
/// Using the SAME format for src and dst makes a 1:1 blit a verbatim byte copy
/// (decode==encode); scaling preserves the colour space (same format, no CSC).
pub const RGA2_BLIT_INFO_XBGR8888: u32 = 0x1;

/// Per-axis scale: returns (scale_mode, factor_register_value) for `src`->`dst`.
/// NO=0 (1:1), DOWN=1, UP=2 (mainline rga-hw.c rga_cmd_set_trans_info /
/// rga_get_scaling). Downscale factor = (dst<<16)/src + 1 in the low half;
/// upscale factor = ((src-1)<<16)/(dst-1) in the high half.
fn scale_axis(src: u32, dst: u32) -> (u32, u32) {
    if src == dst {
        (0, 0)
    } else if src > dst {
        let f = (((dst as u64) << 16) / (src as u64)) as u32 + 1;
        (1, f & 0xFFFF)
    } else {
        let f = ((((src - 1) as u64) << 16) / ((dst - 1) as u64)) as u32;
        (2, (f & 0xFFFF) << 16)
    }
}

/// Like `build_blit_regs` but with explicit src/dst pixel formats (SRC_INFO /
/// DST_INFO base values). A converting/scaling blit: `src_format != dst_format`
/// engages RGA's channel/format conversion (e.g. ARGB capture -> XRGB display).
#[allow(clippy::too_many_arguments)]
pub fn build_blit_regs_fmt(
    src_format: u32,
    dst_format: u32,
    src_phys: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> RgaBlitRegs {
    let sw = (src_stride / 4) as u32; // src pitch in words
    let dw = (dst_stride / 4) as u32; // dst pitch in words
    let (hscl, x_factor) = scale_axis(src_w, dst_w);
    let (vscl, y_factor) = scale_axis(src_h, dst_h);
    dma_pa_assert(src_phys as u64);
    let dst = dst_phys + (dst_y as usize) * dst_stride + (dst_x as usize) * 4;
    dma_pa_assert(dst as u64);
    RgaBlitRegs {
        mode_ctrl: RGA2_MODE_BITBLT,
        src_info: src_format | (hscl << 14) | (vscl << 16),
        src_base: src_phys as u32,
        // pitch in vir_width[0:14] (15-bit, holds 4K); mirror low-10 into [16:25]
        // (legacy vir_stride) as mainline does.
        src_vir: (sw & 0x7FFF) | ((sw & 0x3FF) << 16),
        src_act: (src_h.saturating_sub(1) << 16) | src_w.saturating_sub(1),
        src_x_factor: x_factor,
        src_y_factor: y_factor,
        src_cb: 0,
        src_cr: 0,
        dst_info: dst_format,
        dst_base: dst as u32,
        dst_vir: dw & 0x7FFF,
        dst_act: (dst_h.saturating_sub(1) << 16) | dst_w.saturating_sub(1),
    }
}

/// Build the registers for an opaque BITBLT of a `src_w`x`src_h` 32bpp image at
/// `src_phys` (origin 0,0, row stride `src_stride` bytes) into a `dst_w`x`dst_h`
/// window at `(dst_x,dst_y)` in `dst_phys` (row stride `dst_stride` bytes). When
/// src size != dst size the RGA scaler is engaged (per-axis DOWN/UP). Callers
/// guarantee 2 <= dims <= 4096, scale ratio <= 8x/axis, and buffers < 4 GiB.
/// Verbatim same-format (XBGR8888) copy: colours preserved.
#[allow(clippy::too_many_arguments)]
pub fn build_blit_regs(
    src_phys: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> RgaBlitRegs {
    build_blit_regs_fmt(
        RGA2_BLIT_INFO_XBGR8888,
        RGA2_BLIT_INFO_XBGR8888,
        src_phys,
        src_stride,
        src_w,
        src_h,
        dst_phys,
        dst_stride,
        dst_x,
        dst_y,
        dst_w,
        dst_h,
    )
}

/// Whether `src`->`dst` is within RGA's safe scale range (<= 8x either way).
pub fn scale_ratio_ok(src: u32, dst: u32) -> bool {
    let (lo, hi) = if src < dst { (src, dst) } else { (dst, src) };
    lo >= 1 && hi <= lo.saturating_mul(8)
}

/// Whether a scaled blit of `src_w x src_h` into `dst_w x dst_h` is inside
/// what [`blit`] accepts: every side 2..=`RGA2_MAX_DIM`, at most 8x per
/// axis.  Pure, so a caller can tell "the geometry is out of range" (pick
/// another path, not a fault) from "the device refused" (2026-11-21, demo
/// video stream: a 4K stream into a pane under 480x270 is the former).
pub fn geometry_ok(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool {
    let side = |v: u32| (2..=RGA2_MAX_DIM).contains(&v);
    side(src_w)
        && side(src_h)
        && side(dst_w)
        && side(dst_h)
        && scale_ratio_ok(src_w, dst_w)
        && scale_ratio_ok(src_h, dst_h)
}

/// SRC_INFO for an NV12 (YUV420 semi-planar) source decoded BT.601 limited range:
/// format=YUV420SP(10) | csc_mode=BT601_R0(1)<<8 = 0x10A. (NV21 would add
/// UV_SWAP(4)<<4; full-range would use csc_mode BT601_R1(2), untested in mainline.)
pub const RGA2_CSC_INFO_NV12_BT601: u32 = 0x10A;

/// DST_INFO for an XRGB8888 framebuffer when RGA *encodes* RGB (e.g. CSC output):
/// XBGR8888 format(1) | RB_SWAP(1<<4) = 0x11, so the written bytes are
/// [B,G,R,X] = u32 0xXXRRGGBB, matching the VOP scanout. (The verbatim RGB blit
/// uses 0x1 because identical src/dst formats bypass the channel mapping; a CSC
/// has no source RGB to copy, so the encode order must be correct here.)
pub const RGA2_DST_INFO_XRGB8888_SWAP: u32 = 0x11;

/// SRC_INFO for a packed 24-bit RGB888 source (memory byte order [R,G,B] per
/// pixel, e.g. camera/cv2 frames): sw_src_fmt=BGR888(2) | sw_src_rb_swap(1<<4)
/// = 0x12. RGA's "BGR888" decodes byte0 as B; our input has byte0 = R, so the
/// source-side swap normalises the channels and the destination encodes with
/// NO swap (0x1) — exactly one R/B swap end to end. The 3→4 byte expansion
/// engages the format converter, so the channel mapping is NOT bypassed here
/// (unlike the verbatim 0x1/0x1 blit).  VERIFY on hardware (same risk class as
/// R3 at the top of this file): if camera frames come out R/B-swapped, move
/// the swap to the dst side (src 0x2, dst RGA2_DST_INFO_XRGB8888_SWAP).
/// Constraint: the 24-bit pitch must be word-aligned → width % 4 == 0.
pub const RGA2_SRC_INFO_RGB888: u32 = 0x12;

/// SRC_INFO for packed 24-bit B,G,R (byte0 = B: the HDMI receiver's store,
/// `hdmi_rx_rk3588::RGB888_STORE_IS_BGR`): RGA's BGR888 (2) with no source
/// swap. 0x12 showing byte0 = R correctly (board 2026-12-17, HDMI colours
/// after the CPU swap) is what makes this the right word for byte0 = B.
pub const RGA2_SRC_INFO_BGR888: u32 = 0x2;

/// Build the registers for a 1:1 packed-RGB888 -> XRGB8888 convert-blit of a
/// `w`x`h` image at `src_phys` (row stride `src_stride` bytes = w*3) into the
/// (dst_x,dst_y) window of an XRGB8888 framebuffer. Callers guarantee
/// w % 4 == 0 (word-aligned 24-bit pitch), 2..=4096 dims, buffers < 4 GiB.
pub fn build_rgb888_convert_regs(
    src_phys: usize,
    src_stride: usize,
    w: u32,
    h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
) -> RgaBlitRegs {
    build_blit_regs_fmt(
        RGA2_SRC_INFO_RGB888,
        RGA2_DST_INFO_XRGB8888,
        src_phys,
        src_stride,
        w,
        h,
        dst_phys,
        dst_stride,
        dst_x,
        dst_y,
        w,
        h,
    )
}

/// Build the registers for an NV12 -> XBGR8888 colour-convert (BT.601 limited),
/// optionally scaled. `y_phys`/`uv_phys` = luma + interleaved-chroma plane bases;
/// `src_stride` is the LUMA byte stride (= src_w for packed NV12, 4-aligned).
/// dst is RGB (dst csc = BYPASS). Callers guarantee even src dims, 4-aligned
/// width/strides, 2..=4096, ratio <= 8x, buffers < 4 GiB.
pub fn build_csc_regs(
    y_phys: usize,
    uv_phys: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> RgaBlitRegs {
    build_csc_regs_cfg(
        y_phys,
        uv_phys,
        src_stride,
        src_w,
        src_h,
        dst_phys,
        dst_stride,
        dst_x,
        dst_y,
        dst_w,
        dst_h,
        RGA2_CSC_INFO_NV12_BT601,
        RGA2_DST_INFO_XRGB8888_SWAP,
    )
}

/// Like [`build_csc_regs`] but with the two EMPIRICAL CSC knobs exposed:
/// `src_info_base` (the YUV format | csc_mode, e.g. 0x10A = YUV420SP|BT601-limited,
/// or 0x20A for BT601-full-range) and `dst_info` (the RGB encode channel map, e.g.
/// 0x11 = XBGR8888|RB_SWAP or 0x1 = no swap). The scale-factor bits are OR'd into
/// src_info on top of `src_info_base`. Used by the `rga csc-test` knob sweep to
/// determine the correct on-silicon combination (the CSC output R/B order was
/// never measured on hardware — see the hdmi-rx-to-display design spec).
#[allow(clippy::too_many_arguments)]
pub fn build_csc_regs_cfg(
    y_phys: usize,
    uv_phys: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    dst_phys: usize,
    dst_stride: usize,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
    src_info_base: u32,
    dst_info: u32,
) -> RgaBlitRegs {
    let sw = (src_stride / 4) as u32; // luma pitch in words
    let dw = (dst_stride / 4) as u32;
    let (hscl, x_factor) = scale_axis(src_w, dst_w);
    let (vscl, y_factor) = scale_axis(src_h, dst_h);
    dma_pa_assert(y_phys as u64);
    dma_pa_assert(uv_phys as u64); // programmed into both CB and CR bases
    let dst = dst_phys + (dst_y as usize) * dst_stride + (dst_x as usize) * 4;
    dma_pa_assert(dst as u64);
    RgaBlitRegs {
        mode_ctrl: RGA2_MODE_BITBLT,
        src_info: src_info_base | (hscl << 14) | (vscl << 16),
        src_base: y_phys as u32,
        src_vir: (sw & 0x7FFF) | ((sw & 0x3FF) << 16),
        src_act: (src_h.saturating_sub(1) << 16) | src_w.saturating_sub(1),
        src_x_factor: x_factor,
        src_y_factor: y_factor,
        src_cb: uv_phys as u32,
        src_cr: uv_phys as u32, // 420SP: HW ignores CR; mirror UV (mainline writes it)
        dst_info,
        dst_base: dst as u32,
        dst_vir: dw & 0x7FFF,
        dst_act: (dst_h.saturating_sub(1) << 16) | dst_w.saturating_sub(1),
    }
}

// ---------------------------------------------------------------------------
// Hardware path — kernel only (target_os = "none"). Excluded from host tests
// so the file stays `#[path]`-includable (no `crate::` refs reach the host).
// ---------------------------------------------------------------------------
#[cfg(target_os = "none")]
pub use hw::{
    bgr888_dma_scale_blit, blit, blit_scanout, blit_src_presynced, blit_submit, busy, convert_blit,
    csc_blit_nv12, csc_blit_nv12_cfg, fill_rect, init, job_gen, mark_src_synced, reset,
    rgb888_convert_blit, rgb888_scale_blit, LAST_BLIT_US, LAST_SYNC_US,
};

#[cfg(target_os = "none")]
mod hw {
    use super::*;

    const RGA2_BASE: usize = 0xFDB8_0000;

    /// RGA2 job generation (2026-12-10, live pane security review): bumped
    /// at EVERY kick (`SYS_CTRL` start, 0x000 bit0) and EVERY soft reset
    /// (`SYS_CTRL` bits 3,4).  A caller that submitted a job records the
    /// value right after its submit; "engine idle AND generation unchanged"
    /// proves its own job ran to the end - idle alone does not (another
    /// user's job or a reset can make the engine idle).  The `STATUS`
    /// register (0x00c) is read for bit0 BUSY only: this driver has no
    /// TRM-traceable error bit in it, so an error is seen only as the reset
    /// every timed-out waited job issues, which bumps the generation.
    static JOB_GEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    fn bump_job_gen() {
        JOB_GEN.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
    }

    /// Current job generation (see `JOB_GEN`).
    pub fn job_gen() -> u64 {
        JOB_GEN.load(core::sync::atomic::Ordering::Acquire)
    }

    // Register offsets (from base). See design spec Appendix A.
    const SYS_CTRL: usize = 0x000;
    const STATUS: usize = 0x00c;
    const INT: usize = 0x010;
    const MMU_CTRL0: usize = 0x014;
    const MODE_CTRL: usize = 0x100;
    const SRC_FG_COLOR: usize = 0x12c;
    const DST_INFO: usize = 0x138;
    const DST_BASE0: usize = 0x13c;
    const DST_VIR_INFO: usize = 0x148;
    const DST_ACT_INFO: usize = 0x14c;
    const ALPHA_CTRL0: usize = 0x150;
    const ALPHA_CTRL1: usize = 0x154;
    const MMU_CTRL1: usize = 0x16c;

    // BITBLT source-surface registers (mainline rga-hw.h).
    const SRC_INFO: usize = 0x104;
    const SRC_Y_RGB_BASE: usize = 0x108;
    const SRC_CB_BASE: usize = 0x10c; // YUV Cb / interleaved-UV plane
    const SRC_CR_BASE: usize = 0x110; // YUV Cr plane (ignored for 420SP)
    const SRC_VIR_INFO: usize = 0x118;
    const SRC_ACT_INFO: usize = 0x11c;
    const SRC_X_FACTOR: usize = 0x120;
    const SRC_Y_FACTOR: usize = 0x124;

    // Color-fill GRADIENT registers (mainline rga2_reg_info.h CF_GR_{A,B,G,R}).
    // In a SOLID color fill the kernel's RGA2_set_reg_color_fill ALWAYS writes
    // these (=0 for a flat fill) from msg->gr_color. We previously OMITTED them,
    // so they held stale/garbage values and the engine applied a gradient on top
    // of fg_color — the on-silicon "fill renders green regardless of color (even
    // 0x0)" bug (2026-06-20). Zeroing them = flat solid fill. (Offsets overlap
    // SRC_TR_COLOR0/1 and ROP_CTRL0/1, which are unused in solid color-fill.)
    const CF_GR_A: usize = 0x130;
    const CF_GR_B: usize = 0x134;
    const CF_GR_G: usize = 0x160;
    const CF_GR_R: usize = 0x164;

    const SYS_START: u32 = 0x01; // slave-mode operation start (SYS_CTRL bit0)
    const SYS_RESET: u32 = 0x18; // aclk+cclk soft reset (bits 3,4)
    const STATUS_BUSY: u32 = 1 << 0;
    const POLL_CAP: u32 = 2_000_000;

    /// Gate for routing fills through RGA2. Bring-up (power/clock/command/exec/
    /// coherency) and BITBLT are HW-proven. The "fill renders green regardless of
    /// color (even 0x0)" bug (2026-06-20) was ROOT-CAUSED via the mainline
    /// rga2_reg_info.c RGA2_set_reg_color_fill: a solid fill must ALSO zero the
    /// four color-fill gradient registers CF_GR_{A,B,G,R} (0x130/0x134/0x160/
    /// 0x164) — the recipe omitted them, so a stale gradient was applied over
    /// fg_color → green. fill() now writes CF_GR_*=0 (flat fill), so re-enabled.
    /// ⏳ HW-UNVERIFIED: this is the grounded experiment the deep-research flagged
    /// as highest-value; if a colored fill still mis-renders, the residual is the
    /// dst format/RB-swap (RGA2_DST_INFO_XRGB8888) — flip false to fall back to
    /// correct CPU fills. RGA BITBLT (RGA_BLIT_ENABLED) is independent.
    const RGA_FILL_ENABLED: bool = true;

    /// Blit (BITBLT) is the verbatim-color path (matching src/dst descriptors),
    /// so it is enabled by default. Flip false if a HW issue appears.
    const RGA_BLIT_ENABLED: bool = true;

    #[inline(always)]
    unsafe fn w(off: usize, val: u32) {
        ((RGA2_BASE + off) as *mut u32).write_volatile(val);
    }
    #[inline(always)]
    unsafe fn r(off: usize) -> u32 {
        ((RGA2_BASE + off) as *const u32).read_volatile()
    }

    pub struct Rga2 {
        ok: bool,
    }

    impl Rga2 {
        pub const fn new() -> Self {
            Self { ok: false }
        }

        /// Power domain on + clocks/reset + sanity read. Safe even if the domain
        /// is off (power-on confirms via PMU status before any RGA MMIO access).
        pub unsafe fn probe(&mut self) -> bool {
            self.ok = false;
            if !crate::drivers::cru_rk3588::power_on_pd_vdpu() {
                return false;
            }
            crate::drivers::cru_rk3588::reset_rga2();
            // Domain confirmed up by power_on_pd_vdpu(), so this read is safe.
            let st = r(STATUS);
            self.ok = st != 0xFFFF_FFFF;
            self.ok
        }

        pub fn available(&self) -> bool {
            self.ok
        }

        /// Submit one solid fill (register/slave mode) and poll to completion.
        pub unsafe fn fill(&self, regs: &RgaFillRegs) -> Result<(), &'static str> {
            // Wait for any prior op to finish.
            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    return Err("rga2: busy timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            w(MMU_CTRL0, 0); // physical addressing (all channels)
            w(MMU_CTRL1, 0);
            w(MODE_CTRL, regs.mode_ctrl);
            w(SRC_FG_COLOR, regs.fg_color);
            // Flat (no-gradient) solid fill: zero the four color-fill gradient
            // registers. Omitting these was the "fill is always green" bug — the
            // engine applied a stale gradient over fg_color (see CF_GR_* above).
            w(CF_GR_A, 0);
            w(CF_GR_B, 0);
            w(CF_GR_G, 0);
            w(CF_GR_R, 0);
            w(DST_INFO, regs.dst_info);
            w(DST_BASE0, regs.dst_base0);
            w(DST_VIR_INFO, regs.dst_vir_info);
            w(DST_ACT_INFO, regs.dst_act_info);
            w(ALPHA_CTRL0, 0); // opaque, no blend
            w(ALPHA_CTRL1, 0);
            w(INT, 0); // polling mode
            w(SYS_CTRL, 0x00); // clear stale start/reset
            bump_job_gen();
            w(SYS_CTRL, SYS_START); // go (slave mode)

            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    bump_job_gen();
                    w(SYS_CTRL, SYS_RESET);
                    return Err("rga2: fill timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            Ok(())
        }

        /// Submit one 1:1 opaque BITBLT (register/slave mode) and poll to done.
        pub unsafe fn blit(&self, regs: &RgaBlitRegs) -> Result<(), &'static str> {
            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    return Err("rga2: busy timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            self.start_blit(regs);

            let mut n = POLL_CAP;
            while r(STATUS) & STATUS_BUSY != 0 {
                if n == 0 {
                    bump_job_gen();
                    w(SYS_CTRL, SYS_RESET);
                    return Err("rga2: blit timeout");
                }
                n -= 1;
                core::hint::spin_loop();
            }
            Ok(())
        }

        /// True while a submitted operation is still running.
        pub unsafe fn is_busy(&self) -> bool {
            r(STATUS) & STATUS_BUSY != 0
        }

        /// Program one blit and kick it, WITHOUT waiting for completion
        /// (2026-11-21, demo video stream).  The engine runs on its own; the
        /// 4K stream fill is ~500 Mpx/s of work the GUI core must not sit
        /// and poll for while the vitals want drawing.  The caller has
        /// checked the engine is idle.  Shared with [`Self::blit`] so the
        /// waited and the submitted path program identical registers.
        pub unsafe fn start_blit(&self, regs: &RgaBlitRegs) {
            w(MMU_CTRL0, 0); // physical addressing (src + dst channels)
            w(MMU_CTRL1, 0);
            w(MODE_CTRL, regs.mode_ctrl);
            w(SRC_INFO, regs.src_info);
            w(SRC_Y_RGB_BASE, regs.src_base);
            w(SRC_CB_BASE, regs.src_cb); // YUV chroma (0 for RGB; HW ignores)
            w(SRC_CR_BASE, regs.src_cr);
            w(SRC_VIR_INFO, regs.src_vir);
            w(SRC_ACT_INFO, regs.src_act);
            w(SRC_X_FACTOR, regs.src_x_factor); // 0 = no scale; else DOWN/UP factor
            w(SRC_Y_FACTOR, regs.src_y_factor);
            w(DST_INFO, regs.dst_info);
            w(DST_BASE0, regs.dst_base);
            w(DST_VIR_INFO, regs.dst_vir);
            w(DST_ACT_INFO, regs.dst_act);
            w(ALPHA_CTRL0, 0);
            w(ALPHA_CTRL1, 0);
            w(INT, 0);
            w(SYS_CTRL, 0x00);
            bump_job_gen();
            w(SYS_CTRL, SYS_START);
        }
    }

    static mut RGA2: Rga2 = Rga2::new();

    /// True while RGA2 is running an operation (false when RGA2 is not up).
    /// Every waited entry point in this module already spins on the same
    /// status bit before it programs a new job, so a job started with
    /// [`blit_submit`] delays a GUI present blit by its remaining run time
    /// and never corrupts it.
    pub fn busy() -> bool {
        unsafe {
            let rga = &*core::ptr::addr_of!(RGA2);
            rga.available() && rga.is_busy()
        }
    }

    /// Soft-reset the engine (aclk + cclk), abandoning whatever it runs.  For
    /// the owner of a job started with [`blit_submit`] that never finished:
    /// the waited entry points reset their own timed-out job, but a submitted
    /// job has no waiter, and a busy bit left set makes every later RGA2 user
    /// spin out its whole poll budget (final review I4, 2026-11-21).
    pub fn reset() {
        unsafe {
            let rga = &*core::ptr::addr_of!(RGA2);
            if rga.available() {
                bump_job_gen();
                w(SYS_CTRL, SYS_RESET);
            }
        }
    }

    /// Start a scaled XRGB8888 blit and return at once (2026-11-21, demo
    /// video stream).  Poll [`busy`] for completion.
    ///
    /// Returns false - nothing started - when RGA2 is unavailable, when it is
    /// busy with another job (the caller drops its frame; it must not wait:
    /// it runs on the GUI core), or when the geometry is outside
    /// [`geometry_ok`].
    ///
    /// Cache: the SOURCE range is cleaned to memory here.  The DESTINATION
    /// is the caller's: the stream buffers are written only by RGA2 and
    /// read only by the VOP2 scanout, never through the CPU cache, so the
    /// per-job clean+invalidate that [`blit`] does would be pure cost (the
    /// same reasoning as [`blit_src_presynced`]).  A caller that DID write
    /// the destination from the CPU (the pillarbox bars) flushes it once.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_submit(
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED || !geometry_ok(src_w, src_h, dst_w, dst_h) {
            return false;
        }
        unsafe {
            let rga = &*core::ptr::addr_of!(RGA2);
            if !rga.available() || rga.is_busy() {
                return false;
            }
            let regs = build_blit_regs(
                src_phys, src_stride, src_w, src_h, dst_phys, dst_stride, dst_x, dst_y, dst_w,
                dst_h,
            );
            crate::arch::aarch64::flush_data_cache_range(
                src_phys,
                src_phys + (src_h as usize) * src_stride,
            );
            rga.start_blit(&regs);
            true
        }
    }

    /// Probe RGA2 once at boot (no-op if it can't be brought up).
    pub fn init() {
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            let _ = rga.probe();
        }
    }

    /// Try to fill `[x,y,w,h]` (XRGB8888) with `xrgb` via RGA2. Returns true iff
    /// the hardware handled it (caller then skips its CPU loop). `stride_bytes`
    /// is the FB row stride in BYTES.
    pub fn fill_rect(
        fb_phys: usize,
        stride_bytes: usize,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        xrgb: u32,
    ) -> bool {
        if !RGA_FILL_ENABLED {
            return false; // color-fill color source uncalibrated -> CPU path (correct)
        }
        if !should_offload(w, h) {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_fill_regs(fb_phys, stride_bytes, x, y, w, h, xrgb);
            // Coherency: RGA bypasses the CPU cache; clean+invalidate the rect's
            // rows before (no stale dirty lines) and after (CPU sees RGA output).
            let row0 = fb_phys + (y as usize) * stride_bytes;
            let span = (h as usize) * stride_bytes;
            crate::arch::aarch64::flush_data_cache_range(row0, row0 + span);
            match rga.fill(&regs) {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(row0, row0 + span);
                    true
                }
                Err(_) => false,
            }
        }
    }

    /// Try to BITBLT-copy a `w`x`h` 32bpp image from `src_phys` (origin 0,0,
    /// stride `src_stride` bytes) into `dst_phys` at `(dst_x,dst_y)` (stride
    /// `dst_stride` bytes). Returns true iff RGA2 handled it. Both buffers must
    /// be < 4 GiB physical; src and dst formats are identical (verbatim copy).
    pub fn blit(
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if src_w < 2 || src_h < 2 || dst_w < 2 || dst_h < 2 {
            return false;
        }
        if src_w > RGA2_MAX_DIM
            || src_h > RGA2_MAX_DIM
            || dst_w > RGA2_MAX_DIM
            || dst_h > RGA2_MAX_DIM
        {
            return false;
        }
        if !scale_ratio_ok(src_w, dst_w) || !scale_ratio_ok(src_h, dst_h) {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_blit_regs(
                src_phys, src_stride, src_w, src_h, dst_phys, dst_stride, dst_x, dst_y, dst_w,
                dst_h,
            );
            // Coherency: clean the SOURCE rows (CPU authored them) so RGA reads
            // current DRAM; clean+invalidate the dst window before, invalidate after.
            use core::sync::atomic::Ordering;
            let t0 = crate::drivers::timer::Timer::new().ticks();
            let src_span = (src_h as usize) * src_stride;
            let s0 = SYNCED_SRC.swap(0, Ordering::Relaxed);
            let slen = SYNCED_LEN.load(Ordering::Relaxed);
            if !(s0 != 0 && src_phys >= s0 && src_phys + src_span <= s0 + slen) {
                crate::arch::aarch64::flush_data_cache_range(src_phys, src_phys + src_span);
            }
            let drow0 = dst_phys + (dst_y as usize) * dst_stride;
            let dspan = (dst_h as usize) * dst_stride;
            crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
            let sync_us = us_since(t0);
            let t1 = crate::drivers::timer::Timer::new().ticks();
            let r = rga.blit(&regs);
            LAST_BLIT_US.store(us_since(t1), Ordering::Relaxed);
            LAST_SYNC_US.store(sync_us, Ordering::Relaxed);
            match r {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
                    true
                }
                Err(_) => false,
            }
        }
    }

    /// Like [`blit`] but SKIPS the per-call source cache-clean. The caller
    /// guarantees the source is already coherent in DRAM (e.g. a widget-cache
    /// bitmap flushed once at capture time and never CPU-written again). This
    /// removes one multi-MB cache flush from every blit — a widget-cache blit
    /// did 3 flushes over the (large) card area, ~1/3 of its ~18 ms cost.
    /// Dst coherency (clean-before / invalidate-after) is still handled here.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_src_presynced(
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if src_w < 2 || src_h < 2 || dst_w < 2 || dst_h < 2 {
            return false;
        }
        if src_w > RGA2_MAX_DIM
            || src_h > RGA2_MAX_DIM
            || dst_w > RGA2_MAX_DIM
            || dst_h > RGA2_MAX_DIM
        {
            return false;
        }
        if !scale_ratio_ok(src_w, dst_w) || !scale_ratio_ok(src_h, dst_h) {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_blit_regs(
                src_phys, src_stride, src_w, src_h, dst_phys, dst_stride, dst_x, dst_y, dst_w,
                dst_h,
            );
            // Source clean is the caller's responsibility (see doc). Only the
            // dst window needs clean-before + invalidate-after.
            let drow0 = dst_phys + (dst_y as usize) * dst_stride;
            let dspan = (dst_h as usize) * dst_stride;
            crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
            match rga.blit(&regs) {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
                    true
                }
                Err(_) => false,
            }
        }
    }

    /// Like [`blit`] but performs NO cache maintenance — the CALLER owns
    /// coherency. This is the real-time SCANOUT primitive: in a video pipeline
    /// the source is produced by a coherent/DMA producer (or cleaned once by the
    /// producer) and the destination is the scanout framebuffer, which the VOP2
    /// display controller re-DMAs from DRAM every frame (the CPU never reads it
    /// back). So the per-frame dst clean+invalidate that [`blit`] performs is pure
    /// overhead on this path — the same lesson as dropping the Mali per-frame rt
    /// invalidate (33 MB flush ~= 5 ms each). The caller MUST ensure: (a) the src
    /// is in DRAM before the engine reads it (clean it once if CPU-authored), and
    /// (b) if the CPU previously wrote the dst FB, it was cleaned at least once so
    /// no stale dirty line later evicts over the RGA output. Returns true iff
    /// RGA2 handled it. DRAM->DRAM on-device only.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_scanout(
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        crate::drivers::vga::note_gui_plane_write();
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if src_w < 2 || src_h < 2 || dst_w < 2 || dst_h < 2 {
            return false;
        }
        if src_w > RGA2_MAX_DIM
            || src_h > RGA2_MAX_DIM
            || dst_w > RGA2_MAX_DIM
            || dst_h > RGA2_MAX_DIM
        {
            return false;
        }
        if !scale_ratio_ok(src_w, dst_w) || !scale_ratio_ok(src_h, dst_h) {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_blit_regs(
                src_phys, src_stride, src_w, src_h, dst_phys, dst_stride, dst_x, dst_y, dst_w,
                dst_h,
            );
            rga.blit(&regs).is_ok()
        }
    }

    /// Try to colour-convert an NV12 (YUV420SP) source -> RGB dst via RGA2
    /// (BT.601 limited), optionally scaled. `src_stride` = LUMA byte stride
    /// (= src_w for packed NV12). Returns true iff RGA2 handled it.
    pub fn csc_blit_nv12(
        y_phys: usize,
        uv_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        csc_blit_nv12_cfg(
            y_phys,
            uv_phys,
            src_stride,
            src_w,
            src_h,
            dst_phys,
            dst_stride,
            dst_x,
            dst_y,
            dst_w,
            dst_h,
            RGA2_CSC_INFO_NV12_BT601,
            RGA2_DST_INFO_XRGB8888_SWAP,
        )
    }

    /// Like [`csc_blit_nv12`] but with the two empirical CSC knobs exposed
    /// (`src_info_base` = YUV format|csc_mode, `dst_info` = RGB encode channel
    /// map). Used by the `rga csc-test` knob sweep to pin the correct on-silicon
    /// combination before committing it as the default constant.
    #[allow(clippy::too_many_arguments)]
    pub fn csc_blit_nv12_cfg(
        y_phys: usize,
        uv_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
        src_info_base: u32,
        dst_info: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if src_w < 2 || src_h < 2 || dst_w < 2 || dst_h < 2 {
            return false;
        }
        if src_w > RGA2_MAX_DIM
            || src_h > RGA2_MAX_DIM
            || dst_w > RGA2_MAX_DIM
            || dst_h > RGA2_MAX_DIM
        {
            return false;
        }
        if (src_w & 1) != 0 || (src_h & 1) != 0 {
            return false; // NV12 4:2:0 needs even dimensions
        }
        if !scale_ratio_ok(src_w, dst_w) || !scale_ratio_ok(src_h, dst_h) {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_csc_regs_cfg(
                y_phys,
                uv_phys,
                src_stride,
                src_w,
                src_h,
                dst_phys,
                dst_stride,
                dst_x,
                dst_y,
                dst_w,
                dst_h,
                src_info_base,
                dst_info,
            );
            // Clean both source planes (Y + interleaved UV) so RGA reads current
            // DRAM; clean+invalidate the dst window before, invalidate after.
            crate::arch::aarch64::flush_data_cache_range(
                y_phys,
                y_phys + (src_h as usize) * src_stride,
            );
            crate::arch::aarch64::flush_data_cache_range(
                uv_phys,
                uv_phys + ((src_h as usize) / 2) * src_stride,
            );
            let drow0 = dst_phys + (dst_y as usize) * dst_stride;
            let dspan = (dst_h as usize) * dst_stride;
            crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
            match rga.blit(&regs) {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
                    true
                }
                Err(_) => false,
            }
        }
    }

    /// Scale + format-convert blit: src (`src_format`, W×H, stride bytes) -> dst
    /// (`dst_format`, dst_w×dst_h) at (dst_x,dst_y). For e.g. an ARGB capture ->
    /// XRGB display. Returns true iff RGA2 handled it.
    #[allow(clippy::too_many_arguments)]
    /// A source the CPU has not written since a DMA engine filled it and the
    /// range was invalidated (2026-12-10: the hardware JPEG decoder's
    /// direct output).  Its lines are clean, so `convert_blit` may skip the
    /// clean pass over it - 25 MB walked line by line per 4K camera frame.
    /// One-shot: consumed by the next `convert_blit` whose source lies
    /// inside it, and cleared by any other.
    static SYNCED_SRC: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    static SYNCED_LEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
    /// Microseconds of the last `convert_blit`: cache maintenance, and the
    /// RGA2 job itself (`camera stream` prints them).
    pub static LAST_SYNC_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    pub static LAST_BLIT_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

    pub fn mark_src_synced(addr: usize, len: usize) {
        use core::sync::atomic::Ordering;
        SYNCED_LEN.store(len, Ordering::Relaxed);
        SYNCED_SRC.store(addr, Ordering::Relaxed);
    }

    fn us_since(t0: u64) -> u32 {
        let t = crate::drivers::timer::Timer::new();
        let f = t.freq_hz().max(1);
        (t.ticks().saturating_sub(t0).saturating_mul(1_000_000) / f) as u32
    }

    pub fn convert_blit(
        src_format: u32,
        dst_format: u32,
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        convert_blit_inner(
            true, src_format, dst_format, src_phys, src_stride, src_w, src_h, dst_phys, dst_stride,
            dst_x, dst_y, dst_w, dst_h,
        )
    }

    /// Packed B,G,R written by another DMA engine (the HDMI receiver's
    /// ring) -> XRGB8888 framebuffer, scaled. No source clean: the CPU
    /// never wrote those lines (2026-12-17, 4K `camera stream`: the clean
    /// walked 25 MB a frame). False when the geometry or pitch is outside
    /// what RGA2 takes; the caller then uses the CPU path. `src_phys` may
    /// point into a row (a crop) when it stays word-aligned.
    #[allow(clippy::too_many_arguments)]
    pub fn bgr888_dma_scale_blit(
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if src_stride % 4 != 0 || src_phys % 4 != 0 || !geometry_ok(src_w, src_h, dst_w, dst_h) {
            return false;
        }
        convert_blit_inner(
            false,
            RGA2_SRC_INFO_BGR888,
            RGA2_DST_INFO_XRGB8888,
            src_phys,
            src_stride,
            src_w,
            src_h,
            dst_phys,
            dst_stride,
            dst_x,
            dst_y,
            dst_w,
            dst_h,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn convert_blit_inner(
        clean_src: bool,
        src_format: u32,
        dst_format: u32,
        src_phys: usize,
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if !RGA_BLIT_ENABLED {
            return false;
        }
        if src_w < 2
            || src_h < 2
            || dst_w < 2
            || dst_h < 2
            || dst_w > RGA2_MAX_DIM
            || dst_h > RGA2_MAX_DIM
        {
            return false;
        }
        unsafe {
            let rga = &mut *core::ptr::addr_of_mut!(RGA2);
            if !rga.available() {
                return false;
            }
            let regs = build_blit_regs_fmt(
                src_format, dst_format, src_phys, src_stride, src_w, src_h, dst_phys, dst_stride,
                dst_x, dst_y, dst_w, dst_h,
            );
            use core::sync::atomic::Ordering;
            let t0 = crate::drivers::timer::Timer::new().ticks();
            if clean_src {
                crate::arch::aarch64::flush_data_cache_range(
                    src_phys,
                    src_phys + (src_h as usize) * src_stride,
                );
            }
            let drow0 = dst_phys + (dst_y as usize) * dst_stride;
            let dspan = (dst_h as usize) * dst_stride;
            crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
            let sync_us = us_since(t0);
            let t1 = crate::drivers::timer::Timer::new().ticks();
            let r = rga.blit(&regs);
            LAST_BLIT_US.store(us_since(t1), Ordering::Relaxed);
            LAST_SYNC_US.store(sync_us, Ordering::Relaxed);
            match r {
                Ok(()) => {
                    crate::arch::aarch64::flush_data_cache_range(drow0, drow0 + dspan);
                    true
                }
                Err(_) => false,
            }
        }
    }

    /// Packed RGB888 frame -> XRGB8888 framebuffer WITH scaling (2026-12-07,
    /// camera stream: the CPU nearest-neighbour loop in
    /// `vga::draw_rgb_buffer_scaled` cost a full pass over the display per
    /// frame). Same source format and channel handling as
    /// `rgb888_convert_blit`; the destination is `dst_w` x `dst_h` at the
    /// framebuffer origin. False (caller keeps the CPU loop) when the pitch
    /// is not word-aligned, the geometry is outside RGA2's range (8x per
    /// axis) or RGA2 is unavailable. Scaled RGB888 input is
    /// BOARD-UNVERIFIED.
    #[allow(clippy::too_many_arguments)]
    pub fn rgb888_scale_blit(
        src: &[u8],
        src_stride: usize,
        src_w: u32,
        src_h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        if src_stride % 4 != 0 || !geometry_ok(src_w, src_h, dst_w, dst_h) {
            return false;
        }
        if src.len() < src_stride * (src_h as usize).saturating_sub(1) + src_w as usize * 3 {
            return false;
        }
        convert_blit(
            RGA2_SRC_INFO_RGB888,
            RGA2_DST_INFO_XRGB8888,
            src.as_ptr() as usize,
            src_stride,
            src_w,
            src_h,
            dst_phys,
            dst_stride,
            0,
            0,
            dst_w,
            dst_h,
        )
    }

    /// 1:1 packed-RGB888 → XRGB8888 convert-blit into a physically-addressed
    /// framebuffer (the draw_rgb_buffer fast path for camera/video frames).
    /// `src` is the packed frame with row stride `src_stride` bytes (>= w*3);
    /// the kernel is identity-mapped so the slice pointer IS the physical
    /// address. Returns false (caller falls back to the CPU loop) when the
    /// pitch is not word-aligned (src_stride % 4 != 0), the area is below the
    /// offload threshold, or RGA2 is unavailable.
    #[allow(clippy::too_many_arguments)]
    pub fn rgb888_convert_blit(
        src: &[u8],
        src_stride: usize,
        w: u32,
        h: u32,
        dst_phys: usize,
        dst_stride: usize,
        dst_x: u32,
        dst_y: u32,
    ) -> bool {
        if src_stride % 4 != 0 || !should_offload(w, h) {
            return false;
        }
        if src.len() < src_stride * (h as usize).saturating_sub(1) + w as usize * 3 {
            return false;
        }
        convert_blit(
            RGA2_SRC_INFO_RGB888,
            RGA2_DST_INFO_XRGB8888,
            src.as_ptr() as usize,
            src_stride,
            w,
            h,
            dst_phys,
            dst_stride,
            dst_x,
            dst_y,
            w,
            h,
        )
    }
}
