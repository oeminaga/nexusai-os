//! Pure register-packing for VOP2 multi-plane atomic compositing (Compositor
//! Layer 1). No hardware/MMIO — host-testable. The MMIO programming lives in
//! `vop2_rk3588.rs`; this module computes the field VALUES a `PlaneCfg` maps to.
//!
//! Values ported from the canonical reference (NOT invented):
//! - window `layer_sel_id` table: `.state/hdmi-ref/linux/rockchip_vop2_reg.c`
//!   RK3588 `win_data` (`.phys_id`/`.layer_sel_id`): Cluster0=0, Cluster1=1,
//!   Esmart0=2, Smart0=3, Cluster2=4, Cluster3=5, Esmart1=6, Smart1=7.
//! - format field: `vop2_rk3588.rs` `WIN_FMT_XRGB8888` = 0 (ARGB/XRGB8888 path).
//! - `ACT_INFO/VIR/DSP_ST/OVL_LAYER_SEL` layout: existing `vop2_rk3588.rs` consts.
//!
//! See docs/superpowers/specs/2026-06-21-vop2-standard-compositor-design.md.

#![allow(dead_code)]

/// The 8 RK3588 VOP2 overlay windows the compositor can bind surfaces to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WinId {
    Cluster0,
    Cluster1,
    Cluster2,
    Cluster3,
    Esmart0,
    Esmart1,
    Smart0,
    Smart1,
}

impl WinId {
    /// `layer_sel_id` (the `OVL_LAYER_SEL` nibble value) for this window, from the
    /// RK3588 `win_data` table in `rockchip_vop2_reg.c`.
    pub fn layer_sel_id(self) -> u32 {
        match self {
            WinId::Cluster0 => 0,
            WinId::Cluster1 => 1,
            WinId::Esmart0 => 2,
            WinId::Smart0 => 3,
            WinId::Cluster2 => 4,
            WinId::Cluster3 => 5,
            WinId::Esmart1 => 6,
            WinId::Smart1 => 7,
        }
    }
}

/// 32-bpp pixel formats we drive (VOP2 win CTRL format field [5:1]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PixFmt {
    Xrgb8888,
    Argb8888,
}

/// The win CTRL `[5:1]` format code. Both 32-bpp ARGB/XRGB paths are format 0 on
/// RK3588 VOP2 (`vop2_rk3588.rs` `WIN_FMT_XRGB8888` = 0); the alpha-enable is a
/// separate field, so the format code is the same for both.
pub fn win_format_bits(_fmt: PixFmt) -> u32 {
    0
}

/// One surface bound to one VOP2 window for an atomic commit.
#[derive(Copy, Clone, Debug)]
pub struct PlaneCfg {
    pub win: WinId,
    pub fb_phys: u64,
    pub fmt: PixFmt,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub stride_px: u32,
    /// z-position (ascending = back→front).
    pub zpos: u8,
    /// per-plane global alpha (0..=255; 255 = opaque).
    pub alpha: u8,
}

/// `ACT_INFO` field: `[28:16]=h-1, [12:0]=w-1` (`CLUSTER_WIN0_ACT_INFO` / Esmart).
pub fn act_info(w: u16, h: u16) -> u32 {
    let w1 = u32::from(w.max(1) - 1) & 0x1FFF;
    let h1 = (u32::from(h.max(1) - 1) & 0x1FFF) << 16;
    h1 | w1
}

/// `WIN_DSP_ST` (window display start): the surface's top-left **relative to the
/// active-region origin** (NOT the total raster). `[28:16]=y, [12:0]=x`. The
/// blanking offset (`htotal - hsync_start`) is applied ONCE at the VP level
/// (`VP_DSP_HACT_ST_END`), never per-window — adding it here double-counts and
/// shifts every plane off-screen. Confirmed by mainline `vop2_plane_atomic_update`
/// (`DSP_ST = dest->y1 << 16 | dest->x1`, where `dest` is the active-relative
/// CRTC dst rect) and the proven in-tree paths (full-screen Esmart0 writes
/// `DSP_ST=0`; Cluster0 overlay writes `(dst_y<<16)|dst_x`).
pub fn dsp_st(x: u16, y: u16) -> u32 {
    let ys = (u32::from(y) & 0x1FFF) << 16;
    let xs = u32::from(x) & 0x1FFF;
    ys | xs
}

/// VIR (virtual stride) in 4-byte words == pixels for 32-bpp.
pub fn vir_words(stride_px: u32) -> u32 {
    stride_px
}

/// Pack `OVL_LAYER_SEL`: 4 bits per z-position, each nibble = the window's
/// `layer_sel_id`. `order[0]` is the bottom layer (nibble 0). Positions beyond
/// `order` are left 0 (caller may OR over the reset value).
pub fn layer_sel(order: &[WinId]) -> u32 {
    let mut v = 0u32;
    let mut i = 0;
    while i < order.len() && i < 8 {
        v |= (order[i].layer_sel_id() & 0xF) << (4 * i as u32);
        i += 1;
    }
    v
}

// ── Esmart window scaling (2026-11-21, demo video stream overlay) ───────────
//
// Ported from the Linux reference, NOT invented
// (`.state/hdmi-ref/linux/rockchip_drm_vop2.c`):
// - `vop2_scale_factor()` (line 672): the 16-bit factor.
// - `vop2_setup_scale()` (line 702): the gt2/gt4 vertical pre-decimation, the
//   scale modes and the filter choice for a non-Cluster (Esmart/Smart) window.
// - `vop2_esmart_regs[]`: `SMART_REGION0_SCL_CTRL` hor mode [1:0], hor filter
//   [3:2], ver mode [5:4], ver filter [7:6]; `SMART_REGION0_SCL_FACTOR_YRGB`
//   x [15:0], y [31:16]; `SMART_REGION0_CTRL` gt2 bit 8, gt4 bit 9.
// - `rk3588_vop_win_data[]` Esmart: `max_upscale_factor` = 8,
//   `max_downscale_factor` = 8 (Cluster windows only do 4, which is why the
//   video overlay is an Esmart window: a 4K stream into a 480x270 pane is 8x).

/// `enum scale_mode` (`rockchip_drm_drv.h)`: none / up / down.
const SCALE_NONE: u32 = 0;
const SCALE_UP: u32 = 1;
const SCALE_DOWN: u32 = 2;
/// `enum vop2_scale_up_mode` / `vop2_scale_down_mode` (`rockchip_drm_vop2.h`).
const VOP2_SCALE_UP_BIL: u32 = 1;
const VOP2_SCALE_UP_BIC: u32 = 2;
const VOP2_SCALE_DOWN_BIL: u32 = 1;
/// Esmart `max_upscale_factor` / `max_downscale_factor` on RK3588.
pub const ESMART_MAX_SCALE: u32 = 8;

/// `vop2_scale_factor`: 0 when equal; `ceil(((src-1) << shift) / (dst-1)) - 1`
/// with shift 12 when shrinking and 16 when enlarging; saturates at `u16::MAX`.
pub fn scale_factor(src: u32, dst: u32) -> u16 {
    if src == dst {
        return 0;
    }
    if dst < 2 {
        return u16::MAX;
    }
    if src < 2 {
        return 0;
    }
    let shift = if src > dst { 12 } else { 16 };
    let (s, d) = (u64::from(src - 1), u64::from(dst - 1));
    let fac = (s << shift).div_ceil(d) - 1;
    if fac > u64::from(u16::MAX) {
        u16::MAX
    } else {
        fac as u16
    }
}

fn scl_mode(src: u32, dst: u32) -> u32 {
    match src.cmp(&dst) {
        core::cmp::Ordering::Less => SCALE_UP,
        core::cmp::Ordering::Greater => SCALE_DOWN,
        core::cmp::Ordering::Equal => SCALE_NONE,
    }
}

/// Smaller picture the main window is DRAWN at when the screen mode is a
/// 4K-class one (2026-12-18, owner decision "keep 4k and scale from 1080p").
/// Board, Orange Pi 5 Plus, same prompt: dense decode 18.2-18.5 tok/s with a
/// 3840x2160@60 scanout, 18.8 at 30 Hz, 19.0 at 1920x1080 - the scanout's
/// DRAM traffic (about 2 GB/s for 4K60 XRGB) competes with the
/// bandwidth-bound part of every token.  The monitor keeps its mode; the
/// window reads a half-size buffer and the Esmart scaler doubles it.
/// `None` = draw at the mode's own size: any mode below 3840x2160, an odd
/// side, or a pair [`esmart_scale`] would refuse.  Exactly half per axis,
/// never another ratio: a 2x enlargement keeps every drawn pixel a whole
/// 2x2 block's worth of picture.
pub fn render_source(mode_w: u32, mode_h: u32) -> Option<(u32, u32)> {
    if mode_w < 3840 || mode_h < 2160 || mode_w & 1 != 0 || mode_h & 1 != 0 {
        return None;
    }
    let (w, h) = (mode_w / 2, mode_h / 2);
    esmart_scale(w, h, mode_w, mode_h).map(|_| (w, h))
}

/// Register values that scale an Esmart window from `src` to `dst`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EsmartScale {
    /// `SMART_REGION0_SCL_CTRL` (0x44 for 1:1 - the proven identity word).
    pub scl_ctrl: u32,
    /// `SMART_REGION0_SCL_FACTOR_YRGB`: y factor << 16 | x factor.
    pub factor: u32,
    /// Vertical pre-decimation by 2 / by 4 (`SMART_REGION0_CTRL` bits 8 / 9).
    pub gt2: bool,
    pub gt4: bool,
}

/// `vop2_setup_scale` for an RGB Esmart window.  `None` when the request is
/// outside what the window can do: a side below 2 px, more than 8x either
/// way, or an odd display width while shrinking horizontally (the reference
/// silently widens it by one; a caller that wants a pixel-exact pane must
/// pass an even width instead).
pub fn esmart_scale(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Option<EsmartScale> {
    if src_w < 2 || src_h < 2 || dst_w < 2 || dst_h < 2 {
        return None;
    }
    let within = |a: u32, b: u32| a <= b.saturating_mul(ESMART_MAX_SCALE);
    if !within(src_w, dst_w)
        || !within(dst_w, src_w)
        || !within(src_h, dst_h)
        || !within(dst_h, src_h)
    {
        return None;
    }
    let hor = scl_mode(src_w, dst_w);
    if hor == SCALE_DOWN && dst_w & 1 != 0 {
        return None;
    }
    let (mut gt2, mut gt4, mut vsrc) = (false, false, src_h);
    if src_h >= 4 * dst_h {
        gt4 = true;
        vsrc >>= 2;
    } else if src_h >= 2 * dst_h {
        gt2 = true;
        vsrc >>= 1;
    }
    let ver = scl_mode(vsrc, dst_h);
    let hfilter = if hor == SCALE_UP {
        VOP2_SCALE_UP_BIC
    } else {
        VOP2_SCALE_DOWN_BIL
    };
    let vfilter = if ver == SCALE_UP {
        VOP2_SCALE_UP_BIL
    } else {
        VOP2_SCALE_DOWN_BIL
    };
    let fx = scale_factor(src_w, dst_w);
    let fy = scale_factor(vsrc, dst_h);
    if fx == u16::MAX || fy == u16::MAX {
        return None;
    }
    Some(EsmartScale {
        scl_ctrl: hor | (hfilter << 2) | (ver << 4) | (vfilter << 6),
        factor: (u32::from(fy) << 16) | u32::from(fx),
        gt2,
        gt4,
    })
}
