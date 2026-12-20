//! RK3588 **VOP2** (Video Output Processor v2) — VP0 mode-set for HDMI0.
//!
//! Ported from mainline `rockchip_drm_vop2.h` + U-Boot `rockchip_vop2.c`.
//! M1 target: drive **VP0 → HDMI0** at **1080p60** with **Cluster0-win0** as the
//! primary plane in **XRGB8888** (no AFBC) — matching the live config captured
//! from ubuntu-rockchip (`Cluster0-win0 ... XR24 ... route VP0→HDMI-A-1`).
//!
//! Register base `0xFDD9_0000`.  Offsets are byte offsets (reg_stride 4).  All
//! VOP2 registers are write-enable-masked at commit via `CFG_DONE`.
//!
//! ## STATUS (2026-09-29)
//! The primary-plane mode-set drives the Orange Pi 5B native HDMI console
//! (re-confirm in the TRUTH board batch). UNVERIFIED sub-paths: the
//! Cluster0 video plane (`enable_cluster0_video`, marked UART-unverified
//! below), AFBC, and every timing other than 1080p60.
#![allow(dead_code)]

const VOP2_BASE: usize = 0xFDD9_0000;
// RK3588 SYS_GRF = 0xFD58_C000 (DTB: rockchip,rk3588-sys-grf). The old 0xFD58_0000
// was a dead address: the SET_HPD_PATH (SOC_CON7) write silently no-op'd, so the
// HDMI HPD/DDC path was never routed and the monitor NACK'd EDID reads.
const SYS_GRF_BASE: usize = 0xFD58_C000;
const VOP_GRF_BASE: usize = 0xFD5A_4000;
const VO1_GRF_BASE: usize = 0xFD5A_8000;

// ── Global / SYS ────────────────────────────────────────────────────────────
const REG_CFG_DONE: usize = 0x0000;
const CFG_DONE_EN: u32 = 1 << 15;
const VERSION_INFO: usize = 0x0004;
const SYS_AUTO_GATING: usize = 0x0008;
const SYS_VAR_FREQ_CTRL: usize = 0x0038;
const RK3588_VP0_LINE_FLAG_OR_EN_SHIFT: u32 = 20;
const RK3588_VP0_ALMOST_FULL_OR_EN_SHIFT: u32 = 28;

// Display-interface enable/mux (route a VP to a connector).
const DSP_IF_EN: usize = 0x0028;
const RK3588_HDMI0_EN_SHIFT: u32 = 3; // enable HDMI0 output
const RK3588_HDMI_EDP0_MUX_SHIFT: u32 = 16; // 2-bit: which VP feeds HDMI0 (0=VP0)
const IF_MUX_MASK: u32 = 0x3;
const DSP_IF_CTRL: usize = 0x002c;
const DSP_IF_POL: usize = 0x0030;
const HDMI_EDP0_DCLK_DIV_SHIFT: u32 = 16;
const HDMI_EDP0_PIXCLK_DIV_SHIFT: u32 = 18;

const RK3588_GRF_VOP_CON2: usize = 0x0008;
const RK3588_GRF_HDMITX0_ENABLE_SHIFT: u32 = 1;
const RK3588_GRF_HDMITX0_COMPRESS_MODE_SHIFT: u32 = 2;
const RK3588_GRF_SOC_CON7: usize = 0x031c;
const RK3588_SET_HPD_PATH_MASK: u32 = 0x3 << 12;
const RK3588_GRF_VO1_CON0: usize = 0x0000;
const RK3588_GRF_VO1_CON3: usize = 0x000c;
const RK3588_GRF_VO1_CON4: usize = 0x0010;
const RK3588_GRF_VO1_CON9: usize = 0x0024;
const HDMI_SYNC_POL_MASK: u32 = 0x3;
const HDMI0_SYNC_POL_SHIFT: u32 = 5;
const RK3588_COLOR_FORMAT_MASK: u32 = 0xf;
const RK3588_COLOR_DEPTH_MASK: u32 = 0xf << 4;
const RK3588_SCLIN_MASK: u32 = 1 << 9;
const RK3588_SDAIN_MASK: u32 = 1 << 10;
const RK3588_MODE_MASK: u32 = 1 << 11;
const RK3588_COMPRESS_MODE_MASK: u32 = 1 << 12;
const RK3588_I2S_SEL_MASK: u32 = 1 << 13;
const RK3588_HDMI21_MASK: u32 = 1 << 0;
const RK3588_HDMI0_GRANT_SEL: u32 = 1 << 10;

// ── Video Port 0 (VP0) ───────────────────────────────────────────────────────
const VP0_BASE: usize = 0x0C00;
const VP_DSP_CTRL: usize = 0x00; // OUT_MODE field [3:0]
const OUT_MODE_MASK: u32 = 0xf;
const VP_DSP_STANDBY_EN: u32 = 1 << 31;
const VP_DSP_HTOTAL_HS_END: usize = 0x48; // [28:16]=htotal, [12:0]=hsync_end
const VP_DSP_HACT_ST_END: usize = 0x4c; // [28:16]=hact_st, [12:0]=hact_end
const VP_DSP_VTOTAL_VS_END: usize = 0x50;
const VP_DSP_VACT_ST_END: usize = 0x54;
const VP_DSP_BG: usize = 0x2c;
const VP_PRE_SCAN_HTIMING: usize = 0x30;
const VP_POST_DSP_HACT_INFO: usize = 0x34; // 0xC34: [28:16]=st [12:0]=end
const VP_POST_DSP_VACT_INFO: usize = 0x38; // 0xC38
                                           // VP0 post-scaler. The reset value (factor 0) blanks EVERY active pixel
                                           // downstream of the overlay mixer — including the BCSH test pattern — so it must
                                           // be programmed to identity even for a 1:1 (no-scale) path.  Ref: ub-vop2.c
                                           // vop2_post_config (POST_SCL_FACTOR_YRGB @0xC3C, POST_SCL_CTRL @0xC40).
const VP_POST_SCL_FACTOR_YRGB: usize = 0x3c; // 0xC3C
const VP_POST_SCL_CTRL: usize = 0x40; // 0xC40
                                      // scl_cal_scale2(src,dst) == ((src-1)<<12)/(dst-1) == 0x1000 when src==dst.
const POST_SCL_IDENTITY: u32 = 0x1000;
const VP_CLK_CTRL: usize = 0x0c; // 0xC0C: DCLK_CORE_DIV[1:0], DCLK_OUT_DIV[3:2]
const VP_BCSH_CTRL: usize = 0x60;
const VP_BCSH_BCS: usize = 0x64;
const VP_BCSH_H: usize = 0x68;
const VP_BCSH_COLOR: usize = 0x6c;
const BCSH_CONTRAST_SHIFT: u32 = 8;
const BCSH_SATURATION_SHIFT: u32 = 20;
const BCSH_OUT_MODE_SHIFT: u32 = 30;
const BCSH_NEUTRAL_CONTRAST: u32 = 0x100;
const BCSH_NEUTRAL_SATURATION: u32 = 0x100;
const BCSH_NEUTRAL_COS_HUE: u32 = 0x100;
const BCSH_OUT_MODE_COLOR_BAR: u32 = 2;
// ub-vop2.c vop2_bcsh_out_mode: NORMAL_VIDEO(3) passes the composited framebuffer
// through the post-processor. COLOR_BAR(2) drives the VP's internal test generator,
// which on this RGB path (no post-CSC) scans out BLACK and overrides the framebuffer.
const BCSH_OUT_MODE_NORMAL_VIDEO: u32 = 3;
const BCSH_EN: u32 = 1 << 31;
const VP_LINE_FLAG: usize = 0x70;
const LINE_FLAG_NUM_MASK: u32 = 0x1fff;

// ── Cluster0 / win0 (primary plane) ──────────────────────────────────────────
const CLUSTER0_BASE: usize = 0x1000;
const CLUSTER_WIN0_CTRL0: usize = 0x00; // enable [0], format [5:1]
const CLUSTER_WIN0_CTRL1: usize = 0x04;
const CLUSTER_WIN0_CTRL2: usize = 0x08;
const WIN_FORMAT_SHIFT: u32 = 1;
const WIN_FORMAT_MASK: u32 = 0x1f;
const CLUSTER_AXI_YRGB_ID_SHIFT: u32 = 0;
const CLUSTER_AXI_UV_ID_SHIFT: u32 = 5;
const CLUSTER0_AXI_YRGB_ID: u32 = 2;
const CLUSTER0_AXI_UV_ID: u32 = 3;
const CLUSTER_WIN0_YRGB_MST: usize = 0x10; // framebuffer base (phys)
const CLUSTER_WIN0_VIR: usize = 0x18; // stride, in 4-byte words
const CLUSTER_WIN0_ACT_INFO: usize = 0x20; // [28:16]=h-1, [12:0]=w-1
const CLUSTER_WIN0_DSP_INFO: usize = 0x24;
const CLUSTER_WIN0_DSP_ST: usize = 0x28; // display start position
const CLUSTER_WIN0_SCL_FACTOR_YRGB: usize = 0x30;
// RK3588 Cluster-window AFBC decoder registers (RK3568_CLUSTER0_WIN0_AFBCD_*,
// offsets relative to CLUSTER0_BASE). Must be cleared for a LINEAR framebuffer.
const CLUSTER_WIN0_AFBCD_ROTATE_MODE: usize = 0x54;
const CLUSTER_WIN0_AFBCD_HDR_PTR: usize = 0x58;
const CLUSTER_WIN0_AFBCD_VIR_WIDTH: usize = 0x5c;
const CLUSTER_WIN0_AFBCD_PIC_SIZE: usize = 0x60;
const CLUSTER_WIN0_AFBCD_PIC_OFFSET: usize = 0x64;
const CLUSTER_WIN0_AFBCD_DSP_OFFSET: usize = 0x68;
const CLUSTER_WIN0_AFBCD_CTRL: usize = 0x6c;
const CLUSTER_CTRL: usize = 0x100;
const CLUSTER_AFBCD_HALF_BLOCK: u32 = 1 << 7;
const CLUSTER_EN: u32 = 1 << 0;

// Esmart0 window — the AFBC-FREE window class, purpose-built for plain LINEAR
// RGB/YUV framebuffers (RK3568_ESMART0_*, offsets relative to VOP2_BASE). Used
// instead of the Cluster window for our linear XRGB8888 framebuffer: on RK3588
// the Cluster window routes a linear buffer through its AFBC decoder, which
// mis-fetches each scanline (shear) and DMA-corrupts memory. region0 enable is
// REGION0_CTRL bit0; format is bits[5:1]; the overlay binds it by its rk3588
// layer_sel_win_id (=2 for VP0).
const ESMART0_CTRL0: usize = 0x1800; // [2]=csc_mode, frm_resetn_en
const ESMART0_CTRL1: usize = 0x1804; // [8:4]=axi_yrgb_id, [16:12]=axi_uv_id
const ESMART0_REGION0_CTRL: usize = 0x1810; // region0_mst_ctl: [0]=mst_en, [5:1]=fmt
const ESMART0_REGION0_YRGB_MST: usize = 0x1814;
const ESMART0_REGION0_VIR: usize = 0x181c;
const ESMART0_REGION0_ACT_INFO: usize = 0x1820;
const ESMART0_REGION0_DSP_INFO: usize = 0x1824;
const ESMART0_REGION0_DSP_ST: usize = 0x1828; // = petabyt region0_dsp_offset
const ESMART0_REGION0_SCL_CTRL: usize = 0x1830;
const ESMART0_REGION0_SCL_FACTOR_YRGB: usize = 0x1834;
// rk3588 Esmart0 AXI read-IDs from rockchip_vop2_reg.c win_data: yrgb=0x06, uv=0x07
// → CTRL1 = (0x06<<4) | (0x07<<12) = 0x7060. The default IDs CONFLICT on rk3588
// (mainline "Set AXI id for rk3588"), starving the DMA → black. MUST be set.
// Esmart0 AXI read-IDs per the RK3588 vendor U-Boot win_data (open-rk3588 u-boot
// v2017 rk3588_win_data: Esmart0 axi_yrgb_id=0x0a, axi_uv_id=0x0b). ESMART0_CTRL1
// layout: [8:4]=axi_yrgb_id, [16:12]=axi_uv_id. (Our earlier 0x06/0x07 = 0x7060 did
// not match the vendor IDs.)
const ESMART0_CTRL1_AXI_IDS: u32 = (0x0a << 4) | (0x0b << 12); // 0xB0A0
const ESMART0_AXI_CTRL: usize = 0x1808; // [1]=axi_id (Esmart0 axi_id=0 → bit1=0)
                                        // region0 scaler datapath mode (yrgb y/x scl_mode = 1). The proven petabyt/rk
                                        // bare-metal sequence sets 0x44 even for an identity (no-scale) window; leaving
                                        // it 0 leaves the region datapath disabled → the window scans nothing (black).
const ESMART0_SCL_CTRL_IDENTITY: u32 = 0x44;
const ESMART0_LAYER_SEL_ID: u32 = 2;
/// Cluster0's layer_sel_win_id[VP0] in OVL_LAYER_SEL (rk3588 win_data). Cluster0 is
/// the full-screen primary plane used for 4K (Esmart0's smaller FIFO goes black).
const CLUSTER0_LAYER_SEL_ID: u32 = 0;

// ── Cluster power domain (RK3588) ────────────────────────────────────────────
// On RK3588 the Cluster windows live in a gated power domain. Until it is
// powered on, EVERY write to a Cluster register is dropped and reads back 0 —
// which is exactly why the bring-up showed cluster_win0_* = 0 with a blank
// screen. Ref: ub-vop2.c rk3588_vop2_power_domain_on (RMW clear PD_EN bit, then
// poll the PD status bit until the domain reports powered-up).
const SYS_PD_CTRL: usize = 0x034; // RK3588_SYS_PD_CTRL
const SYS_STATUS0: usize = 0x060; // RK3568_SYS_STATUS0
const CLUSTER0_PD_EN_BIT: u32 = 0; // RK3588_CLUSTER0_PD_EN_SHIFT (0 = powered on)
const CLUSTER0_PD_STATUS_BIT: u32 = 8; // RK3588_CLUSTER0_PD_STATUS_SHIFT (0 = on)
                                       // ESMART shared power domain (RK3588). SYS_PD_CTRL bit 7 = power-down request
                                       // (0 = powered ON); SYS_STATUS0 bit 15 = powered state (0 = on/ready). Esmart0's
                                       // vendor win_data has NO pd_id, so U-Boot never powers this for an Esmart0-only path
                                       // — the shared domain is assumed already on (via Esmart1/2/3 or the loader). A cold
                                       // bare-metal Esmart0-only bring-up MUST power it explicitly or the window can't DMA.
const ESMART_PD_EN_BIT: u32 = 7; // RK3588_ESMART_PD_EN_SHIFT
const ESMART_PD_STATUS_BIT: u32 = 15; // RK3588_ESMART_PD_STATUS_SHIFT

// ── VOP2 IOMMU (Rockchip rk_iommu) ───────────────────────────────────────────
// RK3588 dtsi: `vop_mmu: iommu@fdd97e00` with two register banks at 0xFDD9_7E00
// and 0xFDD9_7F00 — i.e. VOP2_BASE + 0x7E00 / + 0x7F00. The bare-metal driver
// feeds the window a RAW PHYSICAL framebuffer address (no page table). If a prior
// boot stage (BL31 / vendor U-Boot / a warm reboot) left this IOMMU PAGING-ENABLED,
// the VOP2 AXI master TRANSLATES that physical address through a stale/absent page
// table and fetches zeros — every window register reads back perfect yet the layer
// composites NOTHING (Cluster → black, Esmart/ARGB → transparent → VP background).
// Vendor U-Boot scans out with physical addresses and the IOMMU in BYPASS; we force
// the same here. Register offsets/commands from drivers/iommu/rockchip-iommu.c.
const VOP_MMU0: usize = 0x7E00; // bank 0 (offset from VOP2_BASE)
const VOP_MMU1: usize = 0x7F00; // bank 1
const MMU_DTE_ADDR: usize = 0x00; // directory-table base (RK_MMU_DTE_ADDR)
const MMU_STATUS: usize = 0x04; // RK_MMU_STATUS (bit0 = PAGING_ENABLED)
const MMU_COMMAND: usize = 0x08; // RK_MMU_COMMAND
const MMU_CMD_DISABLE_PAGING: u32 = 1; // → bypass (physical passthrough)
const MMU_CMD_DISABLE_STALL: u32 = 3;
const MMU_STATUS_PAGING_ENABLED: u32 = 1 << 0;
// rk_iommu commands needed to ENABLE translation with an identity page table.
const MMU_CMD_ENABLE_PAGING: u32 = 0;
const MMU_CMD_ENABLE_STALL: u32 = 2;
const MMU_CMD_ZAP_CACHE: u32 = 4;
const MMU_CMD_FORCE_RESET: u32 = 6;

/// XRGB8888 win format code (TODO: verify against ub-vop2.c format enum; the
/// rockchip VOP2 ARGB8888/XRGB8888 path is format 0).
const WIN_FMT_XRGB8888: u32 = 0;

// ── Overlay / layer mixer (composites a window onto a VP) ────────────────────
// REQUIRED: without binding Cluster0 into VP0's layer stack the plane is not
// composited even though the window + VP are configured.
const OVL_CTRL: usize = 0x0600;
const OVL_LAYER_SEL: usize = 0x0604; // 4 bits per z-layer → window/phy-id
const LAYER_SEL_MASK: u32 = 0xf;
const OVL_PORT_SEL: usize = 0x0608; // PORT_MUX [3:0]; per-layer VP at shift 16 (2b)
                                    // OVL_CTRL bit 28: commit the port-mux / layer-sel routing to the WORKING regs
                                    // immediately instead of holding it in the double-buffered shadow. The
                                    // reference sets this in vop2_initial() before setup_overlay (ub-vop2.c:3083);
                                    // without it VP0 emits valid sync but the mixer routing never reaches active.
const OVL_PORT_MUX_REG_DONE_IMD: u32 = 1 << 28;
// DSP_IF_POL(0x030) bit 28: commit the DSP_IF_EN/CTRL/POL block (HDMI mux +
// dividers + sync polarity) to the WORKING registers IMMEDIATELY, instead of
// latching from the double-buffered shadow on a VP0 CFG_DONE edge. The
// reference sets this up-front in vop2_initial (ub-vop2.c:3083-3086). Without
// it the HDMI interface commit phase relative to the live scanout is undefined
// → per-line pixel-clock phase shear + unstable commit (flutter).
const IF_CTRL_REG_DONE_IMD: u32 = 1 << 28;
const VP0_BG_MIX_CTRL: usize = 0x06e0;
// ── Window/background pixel-stream DELAY ALIGNMENT (vop2_post_config, non-vop3 path) ──
// RK3588 is NOT a vop3 SoC, so vop2_post_config takes the else-branch and ALWAYS
// programs the layer-mixer delay subsystem (ub-vop2.c rk3568_setup_win_dly:6436 +
// vop2_setup_dly_for_vp:2167). With these left at reset (0) a window's data-valid
// is misaligned against the mixer's scan position and the layer is DROPPED from the
// composite — present in every other register yet absent on screen. The vendor:
//   SMART_DLY_NUM(0x6F8)[7:0] = Esmart0 dly = win_data.dly[default] = 23 (rk3588).
//   VP0_BG_MIX_CTRL(0x6E0)[31:24] = bg_dly = pre_scan_max_dly(54) - bg_ovl_dly,
//     bg_ovl_dly = (nr_mixers - port_mux) << 1 = (7 - 0) << 1 = 14 → bg_dly = 40 (0x28)
//     for our single-layer VP0 (port_mux = 0).
const SMART_DLY_NUM: usize = 0x06f8;
const ESMART0_WIN_DLY: u32 = 23; // rk3588 Esmart0 win_data.dly[VOP2_DLY_MODE_DEFAULT]
const VP0_BG_DLY: u32 = 0x34; // petabyt dp_bg_mix_ctrl=0x34000000 (full-chain tap, port_mux=7)
/// VP0's own background delay for [`set_mode`] (2026-12-17, 5 Plus board: a
/// vertical stripe at the LEFT of a full-screen 4K camera picture, "offset
/// issue" - the picture sat a few pixels right of the active area).  The
/// vendor formula above with OUR routing: VP0 taps the full chain
/// (OVL_PORT_SEL port_mux = 7 = nr_mixers), so bg_ovl_dly = (7 - 7) << 1 = 0
/// and bg_dly = VP0's pre_scan_max_dly = 54 (mainline rk3588_vop_video_ports
/// vp0 `pre_scan_max_dly = { 76, 65, 65, 54 }`, sdr2sdr).  The 0x34 = 52
/// taken from petabyt is VP2's value (its pre_scan_max_dly is 52; petabyt
/// drives VP2), two core cycles short on VP0.  BOARD-UNVERIFIED.
const VP0_BG_DLY_SET_MODE: u32 = 54;
const PORT_MUX_MASK: u32 = 0xf;
const LAYER_SEL_PORT_SHIFT: u32 = 16;
const LAYER_SEL_PORT_MASK: u32 = 0x3;
// VP0 captured as "primary plane phy id: 0" (Cluster0-win0) — so layer0 = id 0.
const CLUSTER0_WIN0_PHY_ID: u32 = 0;

#[derive(Copy, Clone)]
pub struct ProbeState {
    pub cfg_done: u32,
    pub version_info: u32,
    pub dsp_if_en: u32,
    pub dsp_if_ctrl: u32,
    pub dsp_if_pol: u32,
    pub vp_dsp_ctrl: u32,
    pub vp_clk_ctrl: u32,
    pub vp_htotal_hs_end: u32,
    pub vp_hact_st_end: u32,
    pub vp_vtotal_vs_end: u32,
    pub vp_vact_st_end: u32,
    pub vp_post_hact_info: u32,
    pub vp_post_vact_info: u32,
    pub cluster_win0_ctrl0: u32,
    pub cluster_win0_yrgb_mst: u32,
    pub cluster_win0_vir: u32,
    pub cluster_win0_act_info: u32,
    pub ovl_layer_sel: u32,
    pub ovl_port_sel: u32,
    pub line0: u32,
    pub line1: u32,
}

impl ProbeState {
    pub fn line_advancing(self) -> bool {
        self.line0 != self.line1
    }

    pub fn active_width(self) -> usize {
        ((self.cluster_win0_act_info & 0x1fff).saturating_add(1)) as usize
    }

    pub fn active_height(self) -> usize {
        (((self.cluster_win0_act_info >> 16) & 0x1fff).saturating_add(1)) as usize
    }
}

// ── Display timing (front/sync/back porches). Built from a hardcoded mode
// (T_1080P60) OR from a monitor's parsed EDID detailed-timing descriptor. ─────
pub struct Timing {
    pub hact: u32,
    pub hfp: u32,
    pub hsync: u32,
    pub hbp: u32,
    pub vact: u32,
    pub vfp: u32,
    pub vsync: u32,
    pub vbp: u32,
    /// RK3588 VO1_CON0 HDMI0 sync-polarity field value (bits [6:5], mask 0x3).
    /// It is an INVERT-select: bit0=hsync, bit1=vsync, each SET when that sync is
    /// NEGATIVE (mirrors mainline vop2_get_hdmi_pol on RK3588). hsync+/vsync- → 0x2.
    pub sync_pol: u32,
}

impl Timing {
    /// Build a `Timing` from an EDID detailed-timing descriptor (absolute
    /// h/v active/sync_start/sync_end/total + the parsed sync polarities) — see
    /// dw_hdmi_qp_rk3588::Dtd.
    #[allow(clippy::too_many_arguments)]
    pub fn from_dtd(
        hact: u32,
        hsync_start: u32,
        hsync_end: u32,
        htotal: u32,
        vact: u32,
        vsync_start: u32,
        vsync_end: u32,
        vtotal: u32,
        hsync_pos: bool,
        vsync_pos: bool,
    ) -> Timing {
        Timing {
            hact,
            hfp: hsync_start - hact,
            hsync: hsync_end - hsync_start,
            hbp: htotal - hsync_end,
            vact,
            vfp: vsync_start - vact,
            vsync: vsync_end - vsync_start,
            vbp: vtotal - vsync_end,
            // INVERT-select: set the bit when the sync is NEGATIVE.
            sync_pol: ((!hsync_pos) as u32) | (((!vsync_pos) as u32) << 1),
        }
    }
}
/// Pub since 2026-10-23: the HDMI hotplug re-probe (`hdmi_hotplug_rk3588`)
/// references the same hardcoded fallback timing instead of a private copy.
pub const T_1080P60: Timing = Timing {
    hact: 1920,
    hfp: 88,
    hsync: 44,
    hbp: 148,
    vact: 1080,
    vfp: 4,
    vsync: 5,
    vbp: 36,
    // CEA-861 1080p60 is hsync+/vsync+ → both bits clear.
    sync_pol: 0,
};

/// Per-VP interrupt raw status / clear (Linux rockchip_vop2_reg.h
/// `RK3568_VP_INT_RAW_STATUS(vp)` = 0xAC + vp * 0x10, `_INT_CLR` = 0xA4 +
/// vp * 0x10, hiword write-enable) and POST_BUF_EMPTY_INTR = bit 6
/// (rockchip_drm_vop2.h).  The raw bit latches whether or not the
/// interrupt is enabled.
const VP_INT_CLR0: usize = 0x00A4;
const VP_INT_RAW0: usize = 0x00AC;
const POST_BUF_EMPTY: u32 = 1 << 6;

/// Which video ports reported a post-buffer-empty (scanout underrun) since
/// the last call, as a bit mask (bit n = VP n); clears what it reports
/// (2026-12-17, diagnosing a stripe seen only during a 4K60 camera stream).
pub fn post_buf_empty_take() -> u32 {
    let mut mask = 0;
    for vp in 0..4 {
        if r(VP_INT_RAW0 + vp * 0x10) & POST_BUF_EMPTY != 0 {
            w(
                VP_INT_CLR0 + vp * 0x10,
                (POST_BUF_EMPTY << 16) | POST_BUF_EMPTY,
            );
            mask |= 1 << vp;
        }
    }
    mask
}

#[inline]
fn w(off: usize, val: u32) {
    unsafe { ((VOP2_BASE + off) as *mut u32).write_volatile(val) }
}
#[inline]
fn r(off: usize) -> u32 {
    unsafe { ((VOP2_BASE + off) as *const u32).read_volatile() }
}
#[inline]
fn grf_w(base: usize, off: usize, val: u32) {
    unsafe { ((base + off) as *mut u32).write_volatile(val) }
}
#[inline]
fn update(off: usize, mask: u32, val: u32) {
    w(off, (r(off) & !mask) | (val & mask));
}
/// HIWORD-masked write for RK3588 VOP2 control registers. On RK3588 (and later) a plain
/// write to a masked control register has NO EFFECT — the upper 16 bits are a write-enable
/// mask and must be set for the corresponding low bits to change (barebox: "for rk3588 and
/// following the write mask is needed for register writes"). `mask` selects the low-16 bits
/// to write; `val` supplies their values. This is why WIN_ENABLE (and every other masked
/// control bit) silently failed with our plain `w()`/`update()` — the window was never
/// actually enabled. Only for registers whose top 16 bits are a write-mask; NOT for full
/// 32-bit data/value registers (addresses, sizes, timing, layer_sel/port_sel, DSP_BG).
#[inline]
fn wm(off: usize, mask: u32, val: u32) {
    w(off, ((mask & 0xFFFF) << 16) | (val & mask & 0xFFFF));
}
fn grf_mask_write(base: usize, off: usize, mask: u32, shift: u32, val: u32) {
    grf_w(base, off, (mask << (shift + 16)) | ((val & mask) << shift));
}
fn grf_hiword_write(base: usize, off: usize, mask: u32, val: u32) {
    grf_w(base, off, (mask << 16) | (val & mask));
}
/// Read back the ACTIVE Esmart0 window registers (region0 ctrl/mst/vir/act/dsp).
/// Used to diagnose a black active region: confirms the window is enabled, points
/// at the framebuffer, and has the right stride/geometry for the current mode.
/// Read back overlay/mixer state to verify the opaque-blend writes landed:
/// [ovl_ctrl, ovl_layer_sel, ovl_port_sel, mix0_src_color, mix0_dst_color,
///  cluster0_mix_src_color, vp0_bg_mix_ctrl, vp_dsp_bg].
pub fn probe_esmart0() -> [u32; 9] {
    [
        r(ESMART0_REGION0_CTRL),
        r(ESMART0_REGION0_YRGB_MST),
        r(ESMART0_REGION0_VIR),
        r(ESMART0_REGION0_ACT_INFO),
        r(ESMART0_REGION0_DSP_INFO),
        r(ESMART0_REGION0_DSP_ST),
        r(ESMART0_CTRL1),            // expect 0x7060 (axi yrgb=0x06, uv=0x07)
        r(ESMART0_REGION0_SCL_CTRL), // expect 0x44 (scaler datapath on)
        r(ESMART0_CTRL0),            // expect 0x04 (csc mode)
    ]
}

/// Size the main window (Esmart0, [`set_mode_src`]) is DRAWN at while the
/// window scaler enlarges it to the screen mode: `(w << 16) | h`, 0 = drawn
/// at the mode's own size (2026-12-18, `vop2_planes::render_source`).
static PRIMARY_SRC: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// `Some((w, h))` while the main window is drawn smaller than the screen
/// mode and scaled up by the window.  Everything that places ANOTHER window
/// in screen coordinates (hardware cursor, progress bar, video overlay)
/// refuses while this is set - their callers fall back to drawing into the
/// picture - because their positions and sizes are given in picture pixels,
/// which are no longer screen pixels.  The HDMI1 clone is a 1:1 window on
/// the same buffer and needs no change: it reads the drawn size from
/// `probe_uboot_plane`.
pub fn primary_source() -> Option<(u32, u32)> {
    match PRIMARY_SRC.load(core::sync::atomic::Ordering::Acquire) {
        0 => None,
        v => Some((v >> 16, v & 0xFFFF)),
    }
}

/// Inherited plane left live by Rockchip U-Boot: its visible size, row stride
/// (pixels), and the register offset of its framebuffer-address (YRGB_MST) field.
pub struct UbootPlane {
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub yrgb_off: usize,
}

/// Find the plane Rockchip U-Boot already brought up (its boot-logo plane) by
/// scanning the 4 Cluster + 4 Esmart windows for one with its enable bit set and a
/// non-zero framebuffer. We INHERIT U-Boot's working VOP2 setup — timing, overlay
/// layer-mixer, alpha, format are all left exactly as U-Boot's `rockchip_vop2.c`
/// configured them (it is already scanning this plane to the HDMI panel). The caller
/// repoints only the framebuffer address at our buffer via [`repoint_plane_fb`].
/// Returns `None` if U-Boot handed off with no active plane on the VOP2.
///
/// Plane register geometry (byte offsets from VOP2 base):
///   Cluster n: base 0x1000 + n*0x200 — win0_ctrl0 +0x00 (enable bit0),
///              yrgb_mst +0x10, vir +0x18, dsp_info +0x24.
///   Esmart  n: base 0x1800 + n*0x200 — region0_mst_ctl +0x10 (enable bit0),
///              yrgb_mst +0x14, vir +0x1c, dsp_info +0x24.
pub fn probe_uboot_plane() -> Option<UbootPlane> {
    // Cluster0..3: standard Cluster win0 layout.
    // Skip enabled-but-tiny windows (e.g. the 64x128 GUI hardware-cursor
    // overlay) so the scan reaches the real full-screen UI plane; mirrors the
    // inherit path's plausibility floor.
    const MIN_W: usize = 320;
    const MIN_H: usize = 240;
    let mut n = 0;
    while n < 4 {
        let base = 0x1000 + n * 0x200; // Cluster n
        if r(base) & 1 != 0 && r(base + 0x10) != 0 {
            let di = r(base + 0x24);
            let width = ((di & 0xFFFF) + 1) as usize;
            let height = ((di >> 16) + 1) as usize;
            if width >= MIN_W && height >= MIN_H {
                return Some(UbootPlane {
                    width,
                    height,
                    stride: r(base + 0x18) as usize,
                    yrgb_off: base + 0x10,
                });
            }
        }
        n += 1;
    }
    // Esmart0..1 and Smart0..1 (a.k.a. Esmart2..3 on RK3588) share the 0x200
    // stride but have different register layouts. Smart0/1 are what current
    // Orange Pi 5B U-Boot uses for the boot logo, so reading them with Esmart
    // offsets produced a bogus 2160-line height and blocked zero-copy scanout.
    //
    // Try the Smart layout first, then fall back to the Esmart layout for the
    // same base so a misidentified window is still picked up safely.
    struct SmartEsmartLayout {
        base: usize,
        enable_off: usize,
        vir_off: usize,
        dsp_info_off: usize,
    }
    const SMART_LAYOUT: SmartEsmartLayout = SmartEsmartLayout {
        base: 0,
        enable_off: 0x00,
        vir_off: 0x08,
        dsp_info_off: 0x20,
    };
    const ESMART_LAYOUT: SmartEsmartLayout = SmartEsmartLayout {
        base: 0,
        enable_off: 0x10,
        vir_off: 0x1c,
        dsp_info_off: 0x24,
    };
    fn try_layout(base: usize, layout: &SmartEsmartLayout) -> Option<UbootPlane> {
        if r(base + layout.enable_off) & 1 != 0 && r(base + 0x14) != 0 {
            let di = r(base + layout.dsp_info_off);
            let width = ((di & 0xFFFF) + 1) as usize;
            let height = ((di >> 16) + 1) as usize;
            // Sanity: reject physically impossible dimensions that would come
            // from reading the wrong register (e.g. DSP_ST instead of DSP_INFO),
            // and tiny overlays like the hardware-cursor window (see MIN_W/MIN_H).
            if width >= 320 && width <= 7680 && height >= 240 && height <= 4320 {
                return Some(UbootPlane {
                    width,
                    height,
                    stride: r(base + layout.vir_off) as usize,
                    yrgb_off: base + 0x14,
                });
            }
        }
        None
    }
    let smart_esmart_bases = [0x1800usize, 0x1a00, 0x1c00, 0x1e00];
    // The demo video overlay (2026-11-21) is a large, enabled Esmart0/1
    // window; scanned before the live Smart0 it would be reported as "the UI
    // plane" and the GUI flip chain would repoint the VIDEO window at the
    // GUI's buffers.  It is never the plane to inherit: skip it.
    let video_base = VIDEO_WIN_BASE.load(HwOrdering::Acquire);
    for base in smart_esmart_bases {
        if base == video_base {
            continue;
        }
        // A scaled main window (2026-12-18): DSP_INFO is the SCREEN size, but
        // every caller sizes a buffer or a blit from this answer - the flip
        // chain, the Mali and RGA present, glaccel.  Reporting the 4K screen
        // for a 1080p buffer would have them write four times past its end.
        // Report the size the buffer is drawn at (ACT_INFO, as recorded).
        let fix = |mut p: UbootPlane| {
            if base == 0x1800 {
                if let Some((sw, sh)) = primary_source() {
                    p.width = sw as usize;
                    p.height = sh as usize;
                }
            }
            p
        };
        if let Some(p) = try_layout(base, &SMART_LAYOUT) {
            return Some(fix(p));
        }
        if let Some(p) = try_layout(base, &ESMART_LAYOUT) {
            return Some(fix(p));
        }
    }
    None
}

/// Repoint an inherited plane's framebuffer at `fb` and commit, leaving U-Boot's
/// timing / overlay / mixer / format / stride untouched. A plain address swap is the
/// same operation a normal page-flip performs, so it commits via the standard
/// VP0 cfg_done with no overlay/mixer reprogramming.
pub fn repoint_plane_fb(yrgb_off: usize, fb: usize) {
    crate::kernel::memory::dma_pa_assert(fb as u64);
    w(yrgb_off, fb as u32);
    // HDMI1 mirror (2026-12-16): the VP1 clone window scans the SAME buffer, so
    // a flip of the live plane is a flip of the clone too, in the same commit.
    // No clone active (every build but a 5 Plus with `hdmi1 on`) = one atomic
    // load, no extra MMIO — the HDMI0 path is unchanged.
    let clone = CLONE_WIN_BASE.load(HwOrdering::Acquire);
    if clone != 0 && CLONE_LIVE_YRGB.load(HwOrdering::Acquire) == yrgb_off {
        w(clone + 0x14, fb as u32);
    }
    cfg_done();
}

// ── HDMI1 mirror: a second window on VP1 scanning the live framebuffer ──────
// 2026-12-16, Orange Pi 5 Plus, BOARD-UNVERIFIED. Mainline sources:
// `rockchip_vop2_reg.c` (rk3588_set_intf_mux HDMI1 branch, rk3588_vop_win_data,
// RK3568_VP_BG_MIX_CTRL) and `rockchip_drm_vop2.h` register fields:
//   DSP_IF_EN   RK3588_SYS_DSP_INFACE_EN_HDMI1 = BIT(5),
//               RK3588_SYS_DSP_INFACE_EN_EDP_HDMI1_MUX = GENMASK(19, 18) (= VP id)
//   DSP_IF_CTRL RK3588_DSP_IF_EDP_HDMI1_DCLK_DIV = GENMASK(21, 20),
//               RK3588_DSP_IF_EDP_HDMI1_PCLK_DIV = GENMASK(22, 22)
//   VOP_GRF CON2 BIT(4) = HDMITX1 enable; VO1_GRF CON0 GENMASK(8, 7) = HDMI1
//   sync polarity (HDMI0's are BIT(1) and GENMASK(6, 5), as set_mode writes).
//   VP1 registers at 0xC00 + 1*0x100; BG_MIX_CTRL(vp) = 0x6E0 + vp*4.
// The divider VALUES copy what set_mode writes for HDMI0 (dclk 2, pclk 1 at
// 8 bpc, 148.5 MHz): the HDMI1 fields have the same meaning, the numbers are
// this project's HDMI0 choice, not read from mainline's rk3588_calc_cru_cfg.
// The clone is an Esmart window (`program_window`'s layout). Esmart0 = base
// 0x1800, layer id 2, AXI ids 0x0a/0x0b; Esmart1 = base 0x1a00, layer id 3,
// AXI ids 0x0c/0x01 (mainline win_data; NOTE `vop2_planes::layer_sel_id` gives
// Esmart1 = 6, which disagrees with mainline - this path uses mainline's ids
// via `vop2_mix_plan` and leaves the older table alone). Both use
// win_data.dly[default] = 23, in SMART_DLY_NUM [7:0] / [15:8].
static CLONE_WIN_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static CLONE_LIVE_YRGB: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// The VP1 window scans a framebuffer of its own (extended display), not the
/// console plane.
static CLONE_OWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const VP1_BASE: usize = 0x0D00;
const VP1_BG_MIX_CTRL: usize = 0x06e4;
const RK3588_HDMI1_EN_SHIFT: u32 = 5;
const RK3588_HDMI_EDP1_MUX_SHIFT: u32 = 18;
const HDMI_EDP1_DCLK_DIV_SHIFT: u32 = 20;
const HDMI_EDP1_PIXCLK_DIV_SHIFT: u32 = 22;
const RK3588_GRF_HDMITX1_ENABLE_SHIFT: u32 = 4;
const HDMI1_SYNC_POL_SHIFT: u32 = 7;
const RK3588_GRF_VO1_CON6: usize = 0x0018;
const RK3588_HPD_HDMI1_IO_EN: u32 = 1 << 13;
const RK3588_HDMI1_GRANT_SEL: u32 = 1 << 12;

/// Why the VP1 clone could not be set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneErr {
    /// No live console plane to mirror (nothing scanning on HDMI0).
    NoLivePlane,
    /// Esmart0 and Esmart1 are both taken (live plane, video overlay, enabled).
    NoFreeWindow,
    /// VP1 already composites another window - never stolen.
    Vp1Busy,
}

/// Clone window currently on VP1 (VOP2 register offset of its CTRL0), if any.
pub fn hdmi1_clone_window() -> Option<usize> {
    match CLONE_WIN_BASE.load(HwOrdering::Acquire) {
        0 => None,
        b => Some(b),
    }
}

/// HDMI1 DDC + HPD io-path in the GRFs (no VOP2 register): VO1_CON6
/// SCLIN/SDAIN/MODE/I2S_SEL (mainline `dw_hdmi_qp_rk3588_io_init` writes CON6
/// for port 1 where port 0 uses CON3), SYS_GRF SOC_CON7 `HPD_HDMI1_IO_EN`
/// BIT(13), VO1_CON9 `HDMI1_GRANT_SEL` BIT(12). Hiword-masked, touches only
/// HDMI1 bits, idempotent. Needed before the HDMI1 HPD level or EDID can be read.
pub fn init_hdmi1_ddc_hpd_path() {
    grf_hiword_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON6,
        RK3588_SCLIN_MASK | RK3588_SDAIN_MASK | RK3588_MODE_MASK | RK3588_I2S_SEL_MASK,
        RK3588_SCLIN_MASK | RK3588_SDAIN_MASK | RK3588_MODE_MASK | RK3588_I2S_SEL_MASK,
    );
    grf_hiword_write(
        SYS_GRF_BASE,
        RK3588_GRF_SOC_CON7,
        RK3588_HPD_HDMI1_IO_EN,
        RK3588_HPD_HDMI1_IO_EN,
    );
    grf_hiword_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON9,
        RK3588_HDMI1_GRANT_SEL,
        RK3588_HDMI1_GRANT_SEL,
    );
}

/// Put a clone of the live console plane on VP1 and route VP1 -> HDMI1 at
/// timing `t`. Prerequisites (caller, `hdmi1_rk3588`): VOP2 clocks on
/// (`cru_rk3588::enable_vop2`), dclk_vop1 parented on HDPTX1's PLL and that PLL
/// locked. The clone shows the top-left `min(live, t)` rectangle at 1:1 - no
/// scaler, so a live plane larger than `t` is cropped, a smaller one sits on the
/// black VP1 background. Everything is committed by ONE `cfg_done`.
pub fn hdmi1_clone_on(t: &Timing) -> Result<usize, CloneErr> {
    hdmi1_window_on(t, None)
}

/// A framebuffer of its own for the HDMI1 window (the extended display,
/// 2026-12-18): XRGB8888, physically contiguous, below 4 GiB.
#[derive(Clone, Copy)]
pub struct OwnFb {
    pub phys: usize,
    pub width: u32,
    pub height: u32,
    /// Row length in pixels.
    pub stride: u32,
}

/// [`hdmi1_clone_on`] with a choice of what the VP1 window scans: `None` =
/// the live console plane (mirror, follows its page flips), `Some` = a
/// framebuffer of its own (extended display; flips only by
/// [`hdmi1_window_flip`], needs no picture on HDMI0).  Same register
/// sequence either way - only the address, size and stride differ.
/// BOARD-UNVERIFIED.
pub fn hdmi1_window_on(t: &Timing, own: Option<OwnFb>) -> Result<usize, CloneErr> {
    use crate::drivers::vop2_mix_plan as plan;
    let live = probe_uboot_plane();
    if own.is_none() && live.is_none() {
        return Err(CloneErr::NoLivePlane);
    }
    if let Some(o) = own {
        crate::kernel::memory::dma_pa_assert(o.phys as u64);
    }
    // No live plane (extend only): 0 matches no candidate window.
    let live_base = live.as_ref().map_or(0, |l| l.yrgb_off & !0x1ff);
    let video_base = VIDEO_WIN_BASE.load(HwOrdering::Acquire);
    let existing = CLONE_WIN_BASE.load(HwOrdering::Acquire);
    // (base, mainline layer id, ctrl1 axi ids, dly shift in SMART_DLY_NUM)
    let candidates: [(usize, u32, u32, u32); 2] = [
        (0x1800, 2, (0x0a << 4) | (0x0b << 12), 0),
        (0x1a00, 3, (0x0c << 4) | (0x01 << 12), 8),
    ];
    let mut pick = None;
    for c in candidates {
        let enabled = r(c.0 + 0x10) & 1 != 0;
        if c.0 == live_base || c.0 == video_base || (enabled && c.0 != existing) {
            continue;
        }
        pick = Some(c);
        break;
    }
    let Some((base, layer_id, axi_ids, dly_shift)) = pick else {
        return Err(CloneErr::NoFreeWindow);
    };
    let Some((ls, ps)) = plan::plan_move(r(OVL_LAYER_SEL), r(OVL_PORT_SEL), layer_id, Some(1))
    else {
        return Err(CloneErr::Vp1Busy);
    };

    // ── VP1 timing (set_mode PHASE 2 shape, VP1 register block) ──
    let htotal = t.hact + t.hfp + t.hsync + t.hbp;
    let hact_st = t.hsync + t.hbp;
    let hact_end = hact_st + t.hact;
    let vtotal = t.vact + t.vfp + t.vsync + t.vbp;
    let vact_st = t.vsync + t.vbp;
    let vact_end = vact_st + t.vact;
    w(VP1_BASE + VP_DSP_HTOTAL_HS_END, (htotal << 16) | t.hsync);
    w(VP1_BASE + VP_DSP_HACT_ST_END, (hact_st << 16) | hact_end);
    w(VP1_BASE + VP_DSP_VTOTAL_VS_END, (vtotal << 16) | t.vsync);
    w(VP1_BASE + VP_DSP_VACT_ST_END, (vact_st << 16) | vact_end);
    w(VP1_BASE + VP_DSP_BG, 0); // black around a smaller clone
    let pre_scan = 40 + t.hact / 2 - 1;
    // 999 at 1080p (the value this path was written with) = 40 + hact / 2
    // - 1, the shape of set_mode's VP0 line; other modes scale with hact
    // (2026-12-18, HDMI1 at the monitor's own mode).
    w(VP1_BASE + VP_PRE_SCAN_HTIMING, (pre_scan << 16) | t.hsync);
    w(VP1_BASE + VP_POST_DSP_HACT_INFO, (hact_st << 16) | hact_end);
    w(VP1_BASE + VP_POST_DSP_VACT_INFO, (vact_st << 16) | vact_end);
    w(
        VP1_BASE + VP_POST_SCL_FACTOR_YRGB,
        (POST_SCL_IDENTITY << 16) | POST_SCL_IDENTITY,
    );
    w(VP1_BASE + VP_POST_SCL_CTRL, 0);
    w(VP1_BASE + VP_DSP_CTRL, 0x0000_000F); // OUT_MODE AAAA, standby off
    update(VP1_BASE + VP_CLK_CTRL, 0xf, 0x2);
    w(VP1_BASE + VP_BCSH_CTRL, 0);
    w(VP1_BASE + VP_BCSH_COLOR, 0);
    // DSP_IF_POL bit28 (immediate commit of the IF block) as an RMW: HDMI0's
    // live path wrote it already; a plain write here would clear HDMI0's bits.
    update(DSP_IF_POL, IF_CTRL_REG_DONE_IMD, IF_CTRL_REG_DONE_IMD);
    update(
        DSP_IF_CTRL,
        (0x3 << HDMI_EDP1_DCLK_DIV_SHIFT) | (0x1 << HDMI_EDP1_PIXCLK_DIV_SHIFT),
        (2 << HDMI_EDP1_DCLK_DIV_SHIFT) | (1 << HDMI_EDP1_PIXCLK_DIV_SHIFT),
    );
    update(VP1_BG_MIX_CTRL, 0xFF << 24, VP0_BG_DLY << 24);
    let line_flag = (vact_end & LINE_FLAG_NUM_MASK) | ((vact_end & LINE_FLAG_NUM_MASK) << 16);
    w(VP_LINE_FLAG + 4, line_flag); // VP1 line flag (0x70 + vp*4), irq-free

    // ── clone window (program_window's Esmart sequence) ──
    let (src_w, src_h, src_stride, fb, follow) = match (own, live.as_ref()) {
        (Some(o), _) => (o.width, o.height, o.stride, o.phys as u32, 0),
        (None, Some(l)) => (
            l.width as u32,
            l.height as u32,
            l.stride as u32,
            r(l.yrgb_off),
            l.yrgb_off,
        ),
        (None, None) => return Err(CloneErr::NoLivePlane),
    };
    let w_px = src_w.min(t.hact).max(1);
    let h_px = src_h.min(t.vact).max(1);
    w(base + 0x34, 0); // REGION0_SCL_FACTOR_YRGB
    w(base + 0x30, ESMART0_SCL_CTRL_IDENTITY);
    w(base + 0x04, axi_ids); // CTRL1
    update(base + 0x08, 1 << 1, 0); // AXI_CTRL: axi bus id 0
    w(base + 0x10, 0); // REGION0_CTRL: format 0 (XRGB8888), not yet enabled
    w(base + 0x1c, src_stride);
    w(base + 0x14, fb);
    w(base + 0x20, ((h_px - 1) << 16) | (w_px - 1));
    w(base + 0x24, ((h_px - 1) << 16) | (w_px - 1));
    w(base + 0x28, 0);
    w(base, 0); // CTRL0
    wm(base + 0x10, 1, 1); // WIN_EN (hiword-masked)
    update(
        SMART_DLY_NUM,
        0xFF << dly_shift,
        ESMART0_WIN_DLY << dly_shift,
    );

    // ── routing: window -> VP1, VP1 -> HDMI1 ──
    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD,
        OVL_PORT_MUX_REG_DONE_IMD,
    );
    w(OVL_LAYER_SEL, ls);
    w(OVL_PORT_SEL, ps);
    update(
        DSP_IF_EN,
        (1 << RK3588_HDMI1_EN_SHIFT) | (IF_MUX_MASK << RK3588_HDMI_EDP1_MUX_SHIFT),
        (1 << RK3588_HDMI1_EN_SHIFT) | (1 << RK3588_HDMI_EDP1_MUX_SHIFT),
    );
    grf_mask_write(
        VOP_GRF_BASE,
        RK3588_GRF_VOP_CON2,
        1,
        RK3588_GRF_HDMITX1_ENABLE_SHIFT,
        1,
    );
    grf_mask_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON0,
        HDMI_SYNC_POL_MASK,
        HDMI1_SYNC_POL_SHIFT,
        t.sync_pol,
    );
    init_hdmi1_ddc_hpd_path();
    grf_hiword_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON6,
        RK3588_COMPRESS_MODE_MASK | RK3588_COLOR_FORMAT_MASK | RK3588_COLOR_DEPTH_MASK,
        0,
    );
    // Extended display: `follow` = 0, so a page flip of the console plane
    // never repoints this window.
    CLONE_LIVE_YRGB.store(follow, HwOrdering::Release);
    CLONE_OWN.store(own.is_some(), HwOrdering::Release);
    CLONE_WIN_BASE.store(base, HwOrdering::Release);
    cfg_done();
    Ok(base)
}

/// Point the extended display's window at another framebuffer; live at
/// VP1's next frame boundary ([`wait_flip_latched`]`(1, ..)`).  False when
/// HDMI1 is not showing a framebuffer of its own.
pub fn hdmi1_window_flip(fb_phys: usize) -> bool {
    let base = CLONE_WIN_BASE.load(HwOrdering::Acquire);
    if base == 0 || !CLONE_OWN.load(HwOrdering::Acquire) {
        return false;
    }
    crate::kernel::memory::dma_pa_assert(fb_phys as u64);
    w(base + 0x14, fb_phys as u32);
    cfg_done();
    true
}

/// Take the VP1 clone down: window off, out of the chain, HDMI1 interface off,
/// VP1 to standby. The live plane's VP keeps its windows in order.
pub fn hdmi1_clone_off() {
    use crate::drivers::vop2_mix_plan as plan;
    let base = CLONE_WIN_BASE.swap(0, HwOrdering::AcqRel);
    CLONE_OWN.store(false, HwOrdering::Release);
    if base != 0 {
        wm(base + 0x10, 1, 0); // WIN_EN = 0
        let layer_id = if base == 0x1800 { 2 } else { 3 };
        if let Some((ls, ps)) = plan::plan_move(r(OVL_LAYER_SEL), r(OVL_PORT_SEL), layer_id, None) {
            update(
                OVL_CTRL,
                OVL_PORT_MUX_REG_DONE_IMD,
                OVL_PORT_MUX_REG_DONE_IMD,
            );
            w(OVL_LAYER_SEL, ls);
            w(OVL_PORT_SEL, ps);
        }
    }
    update(DSP_IF_EN, 1 << RK3588_HDMI1_EN_SHIFT, 0);
    w(VP1_BASE + VP_DSP_CTRL, VP_DSP_STANDBY_EN | 0xF);
    CLONE_LIVE_YRGB.store(0, HwOrdering::Release);
    cfg_done();
}

/// Two VP1 scanline samples ~a few ms apart + DSP_IF_EN, for `hdmi1 status`
/// (different samples = VP1 is scanning, i.e. dclk_vop1 runs).
pub fn hdmi1_vp1_probe() -> (u32, u32, u32) {
    let a = read_vcnt(1);
    for _ in 0..200_000 {
        core::hint::spin_loop();
    }
    (a, read_vcnt(1), r(DSP_IF_EN))
}

// ── Page-flip / frame-boundary support (GUI tear-free present, Phase 2) ──────
//
// Hardware notes (vendor U-Boot `rockchip_vop2.c` + vendor kernel
// `rockchip_drm_vop2.c`, both in .state/hdmi-ref/):
//
// * VPx_LINE_FLAG (0x70 + vp*4, SYS block) is NOT a scanline readback — it is
//   the line-flag *trigger* configuration (both halves programmed with
//   act_end; the vendor waits for the LINE_FLAG *interrupt* at act_end, it
//   never reads the register). Polling it for "line >= vact_end" would return
//   the programmed act_end forever (always true = no wait at all). The actual
//   current scanline is SYS_STATUS(vp)[28:16] (`dsp_vcnt`, vendor
//   `vop2_read_vcnt`) — see [`read_vcnt`].
// * REG_CFG_DONE readback bits [3:0] are per-VP "configuration pending"
//   status: set by a cfg_done write, cleared BY HARDWARE when that VP's shadow
//   registers latch at the next frame boundary. Vendor: `vop2_vp_done_bit_status`
//   ("when done bit is 0, current frame is take effect") polled by
//   `vop2_wait_for_fs_by_done_bit_status` — this is exactly the flip-latch
//   event a page-flip present must wait for, and it needs no IRQ plumbing.
// * RK3588 VP register blocks sit at 0xC00 + vp*0x100 (vendor U-Boot
//   `vp_offset = crtc_id * 0x100`, mainline `rk3588_vop_video_ports` .offset,
//   and the skeleton's "Vop2Post index 2 = +0xE00" all agree); the per-VP
//   SYS_STATUS/dsp_vcnt registers stride by 4 bytes from SYS_STATUS0 (petabyt
//   Vop2SysCtrl layout: status0..3 @ 0x60..0x6C).

/// Which video port (VP0..VP3) composites a given window, read from the
/// window's 2-bit SEL_PORT field in OVL_PORT_SEL (value == VP id; the same
/// encoding `setup_vp2_overlay` writes). The inherited live plane is always
/// routed to a real VP, so no "idle" case needs disambiguating here.
pub fn live_plane_vp(yrgb_off: usize) -> u8 {
    let win = live_win_from_yrgb(yrgb_off);
    ((r(OVL_PORT_SEL) >> sel_port_shift(win)) & 0x3) as u8
}

/// Current scanout line (vertical counter) of VP `vp`: SYS_STATUS(vp)[28:16]
/// (vendor `dsp_vcnt`: RK3568_SYS_STATUS0 + vp*4, mask 0x1fff, shift 16;
/// SYS_STATUS0 = 0x60 also carries the power-domain bits read in `set_mode`,
/// the fields are disjoint). Counts 0..vtotal-1 per frame; vblank (Rockchip's
/// "safe to update" point) starts at vact_end. Diagnostic only — the flip
/// protocol waits on the cfg_done latch bit, not on the scanline.
pub fn read_vcnt(vp: u8) -> u32 {
    (r(SYS_STATUS0 + (vp.min(3) as usize) * 4) >> 16) & 0x1fff
}

/// Wait until VP `vp`'s pending cfg_done has latched at a frame boundary
/// (REG_CFG_DONE bit[vp] cleared by hardware). `repoint_plane_fb`'s cfg_done
/// sets the bit; the plane keeps scanning the OLD framebuffer until the latch,
/// so once this returns the previously-scanned buffer is free to be redrawn —
/// that is the whole safety property the GUI flip chain needs. Returns false
/// on timeout (dead dclk / halted VP: the bit never clears) so a stuck
/// pipeline can never hang the GUI; the timeout is measured on the architected
/// counter (CNTVCT/CNTFRQ, 24 MHz on our boards).
pub fn wait_flip_latched(vp: u8, timeout_us: u32) -> bool {
    let bit = 1u32 << vp.min(3);
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let budget = freq.saturating_mul(timeout_us as u64) / 1_000_000;
    let start = crate::arch::aarch64::counter_value();
    loop {
        if r(REG_CFG_DONE) & bit == 0 {
            return true;
        }
        if crate::arch::aarch64::counter_value().wrapping_sub(start) >= budget {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Wait for the display's frame boundary: resolves the inherited U-Boot plane
/// and its VP, then waits for that VP's cfg_done latch (see
/// [`wait_flip_latched`]). Call this right AFTER `repoint_plane_fb`: on return
/// the repoint is live and the buffer the plane scanned before is free.
///
/// Note (2026-09-25): the Phase-2 plan called for polling VP_LINE_FLAG as a
/// scanline register — on real VOP2 hardware that register is the line-flag
/// trigger *config* (never read by any reference driver), so the latch bit is
/// used instead; it IS the frame-boundary/vblank event, vendor-proven by
/// `vop2_wait_for_fs_by_done_bit_status`. With no flip pending the bit is
/// already clear and this returns immediately.
pub fn wait_vblank(timeout_us: u32) -> bool {
    let vp = match probe_uboot_plane() {
        Some(p) => live_plane_vp(p.yrgb_off),
        None => return false,
    };
    wait_flip_latched(vp, timeout_us)
}

/// Per-window params for [`program_window`]: `(region_base, ctrl1_axi_ids,
/// dly_value, dly_shift)`. Esmart0 are the proven on-silicon values (the
/// inherited-plane window). Esmart1's AXI ids + SMART_DLY_NUM byte are
/// on-silicon-iteration (the vendor win_data AXI ids are not cleanly in the
/// mainline reg.c, and the per-window dly byte layout is unconfirmed).
/// Cluster/Smart windows use a DIFFERENT register layout — deferred (return None).
fn esmart_win_params(win: crate::drivers::vop2_planes::WinId) -> Option<(usize, u32, u32, u32)> {
    use crate::drivers::vop2_planes::WinId;
    match win {
        WinId::Esmart0 => Some((ESMART0_CTRL0, ESMART0_CTRL1_AXI_IDS, ESMART0_WIN_DLY, 0)),
        // HW-ITER: Esmart1 base = Esmart0 + 0x200; AXI ids reuse Esmart0's + dly
        // byte 8 are best-effort guesses to confirm on silicon (gpu planes test).
        WinId::Esmart1 => Some((ESMART0_CTRL0 + 0x200, ESMART0_CTRL1_AXI_IDS, 20, 8)),
        _ => None, // Cluster/Smart: different layout, not wired in Layer 1.
    }
}

/// Program one VOP2 Esmart window from a `PlaneCfg`, mirroring the proven Esmart0
/// set_plane sequence (scale→axi→format→vir→mst→act/dsp→WIN_EN→dly), 1:1 (no
/// scaling). The window DSP_ST is active-region-relative (`p.x`/`p.y`); the VP
/// blanking offset is NOT added here (it lives in VP_DSP_HACT_ST_END). Returns
/// `false` for windows not yet wired (Cluster/Smart — HW-ITER). Layer 1 of the
/// standard VOP2 compositor; consumed by `vop2_commit_planes`.
pub fn program_window(p: &crate::drivers::vop2_planes::PlaneCfg) -> bool {
    let (base, axi_ids, dly, dly_shift) = match esmart_win_params(p.win) {
        Some(v) => v,
        None => return false,
    };
    program_window_at(base, axi_ids, 0, dly, dly_shift, p)
}

/// [`program_window`] for an Esmart-layout window given by its register
/// base (`p.win` is not read).
fn program_window_at(
    base: usize,
    axi_ids: u32,
    axi_bus: u32,
    dly: u32,
    dly_shift: u32,
    p: &crate::drivers::vop2_planes::PlaneCfg,
) -> bool {
    use crate::drivers::vop2_planes as planes;
    // Esmart region register offsets relative to CTRL0 base (see the const block).
    let ctrl1 = base + 0x04;
    let axi_ctrl = base + 0x08;
    let region_ctrl = base + 0x10;
    let yrgb_mst = base + 0x14;
    let vir = base + 0x1c;
    let act = base + 0x20;
    let dsp_info = base + 0x24;
    let dsp_st = base + 0x28;
    let scl_ctrl = base + 0x30;
    let scl_factor = base + 0x34;

    w(scl_factor, 0);
    w(scl_ctrl, ESMART0_SCL_CTRL_IDENTITY);
    w(ctrl1, axi_ids);
    // AXI bus of the window's fetch (bit 1).  Esmart0 / Esmart1 are on bus
    // 0, Esmart2 / Esmart3 on bus 1 with the SAME read ids as Esmart0 /
    // Esmart1: Esmart2 put on bus 0 fetches with the main window's ids and
    // the main picture went black (5 Plus, 2026-12-19).
    update(axi_ctrl, 1 << 1, (axi_bus & 1) << 1);
    if r(axi_ctrl) & (1 << 1) != (axi_bus & 1) << 1 {
        // The plain write did not take: this register wants the write mask
        // (as the window enable does).  A window on the wrong bus is never
        // switched on.
        wm(axi_ctrl, 1 << 1, (axi_bus & 1) << 1);
        if r(axi_ctrl) & (1 << 1) != (axi_bus & 1) << 1 {
            return false;
        }
    }
    // REGION0_CTRL [5:1] = format (0 = ARGB/XRGB8888); WIN_EN (bit0) set last.
    w(region_ctrl, planes::win_format_bits(p.fmt) << 1);
    w(vir, planes::vir_words(p.stride_px));
    crate::kernel::memory::dma_pa_assert(p.fb_phys);
    w(yrgb_mst, p.fb_phys as u32);
    w(act, planes::act_info(p.w, p.h));
    w(dsp_info, planes::act_info(p.w, p.h));
    w(dsp_st, planes::dsp_st(p.x, p.y));
    w(base, 0); // CTRL0
    wm(region_ctrl, 1, 1); // WIN_EN = 1 (hiword-masked — the actual enable)
                           // Delay alignment: a wrong/missing dly silently drops the layer from the mix.
    update(SMART_DLY_NUM, 0xFF << dly_shift, dly << dly_shift);
    true
}

/// Configure the VOP2 layer mixer (z-order) for a composited set of windows on
/// VP0, generalising the proven 2-layer overlay path (Esmart0 UI + Cluster0
/// video). `order[0]` is the bottom layer. Mirrors mainline
/// `vop2_setup_layer_mixer`: OVL_CTRL immediate-commit FIRST, then OVL_LAYER_SEL
/// (z-order nibbles from the pure packer, unused positions = 0x5 reserved), then
/// OVL_PORT_SEL LAST as the latch trigger with PORT0_MUX = nlayers-1 (VP0 owns N
/// layers; VP1/VP2 idle = 8; VP3 = nr_mixers = 7, terminating the cascade). For
/// nlayers=2 this reproduces the proven 0x7881 PORT_SEL exactly. Per-plane alpha
/// stays at the opaque reset default (Layer 1 composites opaque windows; blended
/// alpha is a later layer). Standard VOP2 compositor Layer 1, Task 3.
pub fn setup_layer_mixer(order: &[crate::drivers::vop2_planes::WinId]) {
    use crate::drivers::vop2_planes as planes;
    let nlayers = order.len().clamp(1, 8) as u32;

    // OVL_CTRL: immediate-commit so the routing writes latch instead of sitting
    // in shadow (mainline writes this before LAYER_SEL / PORT_SEL).
    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD | (1 << 0),
        OVL_PORT_MUX_REG_DONE_IMD,
    );

    // LAYER_SEL: z-order nibbles from the pure packer; unused z positions set to
    // 0x5 (reserved), matching the proven single/dual-layer paths.
    let mut layer_sel = planes::layer_sel(order);
    let mut z = nlayers;
    while z < 8 {
        layer_sel |= 0x5_u32 << (z * 4);
        z += 1;
    }
    w(OVL_LAYER_SEL, layer_sel);

    // PORT_SEL LAST (latch trigger): PORT0_MUX = nlayers-1; VP1/VP2 idle = 8;
    // VP3 (last) = nr_mixers = 7 (vendor U-Boot terminates the cascade).
    w(
        OVL_PORT_SEL,
        (7 << 12) | (8 << 8) | (8 << 4) | ((nlayers - 1) & 0xf),
    );
    cfg_done();
}

/// Atomically commit a z-ordered set of surfaces as composited VOP2 hardware
/// planes on VP0 (standard compositor Layer 1, Task 4). For each plane,
/// `program_window` writes its window registers; then `setup_layer_mixer` sets
/// the mixer z-order (planes sorted by `zpos` ascending = back→front) and latches
/// via `cfg_done`. Window positions are active-region-relative (the VP blanking
/// offset lives in VP_DSP_HACT_ST_END, not per-window), so no mode threading is
/// needed. Returns the number of planes actually programmed — Cluster/Smart
/// windows are not yet wired (`program_window` returns false) and are skipped.
/// Mirrors the mainline atomic-flush model (`vop2_crtc_atomic_flush` →
/// `vop2_cfg_done`).
pub fn vop2_commit_planes(planes: &[crate::drivers::vop2_planes::PlaneCfg]) -> usize {
    use crate::drivers::vop2_planes::WinId;
    let count = planes.len().min(8);
    // Sort indices by zpos ascending (back→front) — insertion sort, N ≤ 8.
    let mut idx = [0usize; 8];
    let mut i = 0;
    while i < count {
        idx[i] = i;
        i += 1;
    }
    let mut a = 1;
    while a < count {
        let key = idx[a];
        let mut b = a;
        while b > 0 && planes[idx[b - 1]].zpos > planes[key].zpos {
            idx[b] = idx[b - 1];
            b -= 1;
        }
        idx[b] = key;
        a += 1;
    }

    // Program each window; collect the ones that took, in z-order, for the mixer.
    let mut order = [WinId::Esmart0; 8];
    let mut n = 0;
    let mut k = 0;
    while k < count {
        let p = &planes[idx[k]];
        if program_window(p) {
            order[n] = p.win;
            n += 1;
        }
        k += 1;
    }
    if n > 0 {
        // setup_layer_mixer ends with cfg_done(), latching planes + mixer together.
        setup_layer_mixer(&order[..n]);
    }
    n
}

/// Disable one Esmart window (clear its WIN_EN) and latch — backs out a
/// composited overlay plane (e.g. after a `gpu planes` test) without disturbing
/// the other windows. Returns false for windows not wired in Layer 1.
pub fn disable_window(win: crate::drivers::vop2_planes::WinId) -> bool {
    let (base, _axi, _dly, _shift) = match esmart_win_params(win) {
        Some(v) => v,
        None => return false,
    };
    let region_ctrl = base + 0x10;
    wm(region_ctrl, 1, 0); // WIN_EN = 0 (hiword-masked)
    cfg_done();
    true
}

/// Raw VOP2 register read/write by offset (bring-up console `vga vop`,
/// 2026-12-16 5 Plus blue screen). Offsets are bounds-checked to the VOP2
/// window (0..0x8000, word aligned).
pub fn peek(off: usize) -> Option<u32> {
    (off < 0x8000 && off % 4 == 0).then(|| r(off))
}
/// See `peek`. Writes the value as given (callers add any hiword mask).
pub fn poke(off: usize, val: u32) -> bool {
    // Never a DMA address register (window YRGB/CBR master at block+0x14/0x18,
    // Esmart regions at +0x30 steps) nor the IOMMU banks: a poke must not be
    // able to point a display master at arbitrary memory (security review
    // 2026-12-16). Window blocks span 0x1000..0x2000.
    // ALLOWLIST (security reviews 2026-12-16): auto-gating, DSP_IF_EN,
    // SYS_PD_CTRL; the overlay/layer-mix/BG-mix block 0x600..0x700; the four
    // video-port timing/background blocks 0xC00..0x1000; Esmart0's control
    // words. Excluded on purpose: the write-back master (0x40..0x5C), every
    // window address/stride/size register and the IOMMU banks.
    let allowed = matches!(off, 0x08 | 0x28 | 0x34)
        || (0x600..0x700).contains(&off)
        || (0xC00..0x1000).contains(&off)
        || matches!(off, 0x1800 | 0x1804 | 0x1808 | 0x1810 | 0x1830);
    if allowed && off % 4 == 0 {
        w(off, val);
        true
    } else {
        false
    }
}
/// Commit shadowed VOP2 registers (`vga vop done`).
pub fn commit() {
    cfg_done();
}

/// Read the overlay routing registers: `[OVL_CTRL, OVL_LAYER_SEL, OVL_PORT_SEL]`.
pub fn dump_ovl_regs() -> [u32; 3] {
    [r(OVL_CTRL), r(OVL_LAYER_SEL), r(OVL_PORT_SEL)]
}

/// MMIO base offset (from VOP2_BASE) of any overlay window, per the RK3588
/// register map: Cluster0-3 at 0x1000 + n*0x200, then Esmart0/Esmart1/Smart0/
/// Smart1 at 0x1800/0x1A00/0x1C00/0x1E00. (The window at 0x1C00 is Smart0 — the
/// one U-Boot brings the boot logo up on, per `yrgb_off=0x1C14` in the boot log.)
pub fn win_base(win: crate::drivers::vop2_planes::WinId) -> usize {
    use crate::drivers::vop2_planes::WinId;
    match win {
        WinId::Cluster0 => 0x1000,
        WinId::Cluster1 => 0x1200,
        WinId::Cluster2 => 0x1400,
        WinId::Cluster3 => 0x1600,
        WinId::Esmart0 => 0x1800,
        WinId::Esmart1 => 0x1A00,
        WinId::Smart0 => 0x1C00,
        WinId::Smart1 => 0x1E00,
    }
}

/// Power on the RK3588 ESMART shared power domain. The Esmart windows live in a
/// separate domain from Smart/Cluster; on the inherited-U-Boot path U-Boot only
/// powered the window it used (Smart0), leaving this domain OFF — so a cold Esmart
/// window's register block is dead (writes don't stick; write-echo reads 0).
/// Clears the ESMART power-down request (SYS_PD_CTRL bit 7 -> 0 = on), waits for
/// SYS_STATUS0 bit 15 to report powered, then disables SYS auto-gating (the
/// documented "display shift / window won't composite when enabled" workaround
/// both Linux and barebox apply). RMW-only (leaves the live Smart0/Cluster domains
/// untouched). Idempotent. Mirrors `set_mode` PHASE 1a/1a-bis. Returns true if the
/// domain reported ready.
pub fn power_on_esmart_domain() -> bool {
    // Wholesale clear of all power-down requests (Cluster0..3 + ESMART), matching
    // set_mode PHASE 1a exactly. 0 = all domains ON; never powers anything OFF, so
    // the live Smart0 path is undisturbed. (An earlier RMW of just bit 7 reported
    // "ready" yet left the block dead — use the proven wholesale write.)
    w(SYS_PD_CTRL, 0);
    let mut ready = false;
    for _ in 0..1_000_000 {
        if (r(SYS_STATUS0) >> ESMART_PD_STATUS_BIT) & 1 == 0 {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    update(SYS_AUTO_GATING, 1 << 31, 0); // disable auto-gating (window-enable workaround)
    ready
}

/// Raw `(SYS_PD_CTRL, SYS_STATUS0)` for diagnostics.
pub fn dump_pd_status() -> (u32, u32) {
    (r(SYS_PD_CTRL), r(SYS_STATUS0))
}

/// Bit shift of a window's 2-bit `SEL_PORT` field in OVL_PORT_SEL[31:16] (which
/// VP the window composites to). From rockchip_drm_vop2.h: Cluster0..3 at
/// 16/18/20/22, Esmart0/1 at 24/26, Smart0/1 at 28/30 (== Esmart2/3 on RK3588).
fn sel_port_shift(win: crate::drivers::vop2_planes::WinId) -> u32 {
    use crate::drivers::vop2_planes::WinId;
    match win {
        WinId::Cluster0 => 16,
        WinId::Cluster1 => 18,
        WinId::Cluster2 => 20,
        WinId::Cluster3 => 22,
        WinId::Esmart0 => 24,
        WinId::Esmart1 => 26,
        WinId::Smart0 => 28,
        WinId::Smart1 => 30,
    }
}

/// Configure VP2's layer mixer for an ordered window stack (`wins[0]` = bottom).
/// On Orange Pi 5B the live UI (Smart0) is on VP2, so the overlay must join VP2 —
/// NOT VP0 (the earlier bug). Assumes VP0/VP1 are empty (PORT0/1_MUX = 8 in the
/// live config), so VP2's layers occupy global indices 0..n. Per the reference
/// `vop2_setup_layer_mixer`: route each window to VP2 via its SEL_PORT field,
/// place the windows at layers 0..n in OVL_LAYER_SEL, set PORT2_MUX = n-1 and
/// PORT0/1_MUX = 8, preserving VP3 + unrelated SEL_PORT bits. OVL_CTRL
/// immediate-commit latches the routing without cfg_done; window DATA registers
/// still need a `cfg_done` after `program_window`.
pub fn setup_vp2_overlay(wins: &[crate::drivers::vop2_planes::WinId]) {
    let n = wins.len().clamp(1, 6) as u32;
    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD,
        OVL_PORT_MUX_REG_DONE_IMD,
    );

    // layer_sel: layer i = wins[i] (RMW; leave layers >= n as-is).
    let mut ls = r(OVL_LAYER_SEL);
    let mut i = 0u32;
    while i < n {
        ls &= !(0xf << (i * 4));
        ls |= (wins[i as usize].layer_sel_id() & 0xf) << (i * 4);
        i += 1;
    }
    w(OVL_LAYER_SEL, ls);

    // port_sel: PORT0/1_MUX = 8 (empty), PORT2_MUX = n-1; each window -> VP2.
    let mut ps = r(OVL_PORT_SEL);
    ps &= !0xfff; // clear PORT0/1/2 mux nibbles
    ps |= 8 | (8 << 4) | ((n - 1) << 8);
    let mut i = 0usize;
    while i < wins.len() {
        let sh = sel_port_shift(wins[i]);
        ps &= !(0x3 << sh);
        ps |= 2 << sh; // route to VP2
        i += 1;
    }
    w(OVL_PORT_SEL, ps);
}

/// Add `win` as a new TOP layer on VP2 WITHOUT disturbing the existing mixer
/// configuration. Reads the current PORT2_MUX (number of active VP2 layers - 1),
/// places the cursor at the next layer index, routes only `win` to VP2, and
/// increments PORT2_MUX. This avoids the blue-screen problem caused by
/// `setup_vp2_overlay(&[live, overlay])` replacing the whole layer stack: if the
/// live plane was not at layer 0, or if U-Boot had additional idle layers in the
/// SEL_PORT fields, the simplified 2-layer setup dropped the main plane.
///
/// Returns the VP2 start mixer id (0..) so the caller can program the correct
/// per-layer alpha blend block. Returns None if there is no room.
pub fn add_vp2_overlay_top(win: crate::drivers::vop2_planes::WinId) -> Option<usize> {
    use crate::drivers::vop2_planes::WinId;
    let ls = r(OVL_LAYER_SEL);
    let ps = r(OVL_PORT_SEL);

    // PORT2_MUX is bits [11:8]; value 8 means idle/empty.
    let port2_mux = ((ps >> 8) & 0xf) as usize;
    if port2_mux == 8 {
        // VP2 has no base layer; can't add an overlay on top of nothing.
        return None;
    }
    // VP2's span starts after VP0's and VP1's (2026-12-16: the HDMI1 mirror
    // puts one layer on VP1). With VP0/VP1 idle `ofs` is 0 and this is the
    // original arithmetic unchanged.
    let ofs = {
        let s = crate::drivers::vop2_mix_plan::vp_spans(ps);
        (s[0].1 + s[1].1) as usize
    };
    if port2_mux + 1 <= ofs {
        return None;
    }
    let n = port2_mux + 1 - ofs; // current number of VP2 layers
    if n >= 6 || port2_mux + 1 > 7 {
        return None; // no free layer slot
    }
    let new_idx = ofs + n; // place overlay on top

    // If the window is already part of the VP2 layer stack, REUSE it: a
    // previous session's teardown (hwcursor_off) only disables the window and
    // leaves it routed, so the existing layer_sel/port_sel state is exactly
    // what a fresh add would program. No register writes needed — the caller
    // re-enables the window via program_window and rewrites the mixer regs.
    let win_id = win.layer_sel_id();
    let mut i = ofs;
    while i < ofs + n {
        if ((ls >> (i * 4)) & 0xf) == win_id {
            let vp0_layers = {
                let m = (ps & 0xf) as usize;
                if m == 8 {
                    0
                } else {
                    m + 1
                }
            };
            let vp1_layers = {
                let m = ((ps >> 4) & 0xf) as usize;
                if m == 8 {
                    0
                } else {
                    m + 1
                }
            };
            return Some(vp0_layers + vp1_layers);
        }
        i += 1;
    }

    let mut new_ls = ls;
    new_ls &= !(0xf << (new_idx * 4));
    new_ls |= (win_id & 0xf) << (new_idx * 4);

    let mut new_ps = ps;
    let sh = sel_port_shift(win);
    new_ps &= !(0x3 << sh);
    new_ps |= 2 << sh; // route to VP2
                       // Update only PORT2_MUX; preserve PORT0/1/3 mux and all other SEL_PORT bits.
    new_ps &= !(0xf << 8);
    new_ps |= ((new_idx as u32) & 0xf) << 8;

    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD,
        OVL_PORT_MUX_REG_DONE_IMD,
    );
    w(OVL_LAYER_SEL, new_ls);
    w(OVL_PORT_SEL, new_ps);

    // VP2 start mixer id = sum of layers assigned to VP0 and VP1.
    // PORT0_MUX/PORT1_MUX are also "layers-1"; idle (8) counts as 0 layers.
    let vp0_layers = {
        let m = (new_ps & 0xf) as usize;
        if m == 8 {
            0
        } else {
            m + 1
        }
    };
    let vp1_layers = {
        let m = ((new_ps >> 4) & 0xf) as usize;
        if m == 8 {
            0
        } else {
            m + 1
        }
    };
    Some(vp0_layers + vp1_layers)
}

// ── Alpha planes over this kernel's OWN mode (2026-12-19, Orange Pi 5 Plus) ───
//
// Owner, board 2026-12-19: the 5 Plus had no hardware pointer, and a drawing
// over a whole-screen live picture was painted into every frame by the CPU
// and lagged behind `camera stream`.  Both are planes of their own now: the
// display controller blends them over the picture and the frame path does
// nothing for them.
//
// The pointer and bar planes above join VP2, where the 5B's bootloader left
// the live plane.  [`set_mode`] routes differently: VP0 taps the WHOLE layer
// chain (`OVL_PORT_SEL` = 0x7887) with every window on VP0 and Esmart0 at
// the bottom (`OVL_LAYER_SEL` = 0x76543012), so the other windows already
// sit in the chain, disabled.  A plane here is therefore ONLY a window
// enable: no routing register is written.
//
// BOARD-UNVERIFIED, and what is taken from the reference driver from memory
// rather than from a file in this tree is marked:
// - window bases: Esmart1 = Esmart0 + 0x200, Esmart2 = + 0x400 (the 5B's
//   live "Smart0" window, proven there);
// - AXI read ids: Esmart1 0x0c / 0x01 on bus 0, Esmart2 0x0a / 0x0b on bus
//   1 (FROM MEMORY of mainline `rk3588_vop_win_data`; Esmart0's 0x0a /
//   0x0b on bus 0 is the proven value in this file).  Board 2026-12-19:
//   Esmart2 on bus 0 shared the main window's ids and the main picture
//   went black when the pointer plane came on; the bus bit is the fix,
//   itself unverified;
// - delay: 23 for every Esmart, in its own byte of SMART_DLY_NUM (bytes
//   1 and 2; the vendor formula quoted at `ESMART0_WIN_DLY`).  A wrong
//   delay drops the layer from the mix: invisible again;
// - WHICH chain position each window has is not needed: all seven layer
//   mixers get the per-pixel-alpha words while a plane is on.  A disabled
//   window takes no part in the mix whatever its mixer says (the proven
//   state of this mode: seven mixers set, one window on), and the bottom
//   layer passes through no mixer.  The opaque words come back when the
//   last plane goes off, for a later HDMI1 window.
// Either plane failing shows as "nothing there", never as a wrong main
// picture - unless a window's fetch disturbs the bus, which only the board
// can say.  `gpu cursor-test` shows the pointer plane by itself.

/// The two planes of this kernel's own mode.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum OwnPlane {
    /// The drawing over a whole-screen live picture.
    Overlay,
    /// The pointer.
    Pointer,
}

const OWN_LAYER_SEL: u32 = 0x7654_3012;
const OWN_PORT_SEL: u32 = 0x0000_7887;
/// Bit per [`OwnPlane`] that is on.
static OWN_PLANES_ON: HwAtomicU32 = HwAtomicU32::new(0);
/// Operator switch (`gpu planes own on|off`): off = no plane of this kind
/// for the boot, the software paths take over.
static OWN_PLANES_ALLOWED: HwAtomicBool = HwAtomicBool::new(true);

/// (register base, AXI ids word, AXI bus, SMART_DLY_NUM byte shift).
/// Esmart1 = ids 0x0c / 0x01 on bus 0 (the HDMI1 window's values in this
/// file); Esmart2 = Esmart0's ids 0x0a / 0x0b on bus 1.
fn own_plane_params(which: OwnPlane) -> (usize, u32, u32, u32) {
    match which {
        OwnPlane::Overlay => (ESMART0_CTRL0 + 0x200, (0x0c << 4) | (0x01 << 12), 0, 8),
        OwnPlane::Pointer => (ESMART0_CTRL0 + 0x400, (0x0a << 4) | (0x0b << 12), 1, 16),
    }
}

/// This kernel set the mode itself, drawn at the mode's size, and nothing
/// (the HDMI1 window) moved a layer since: the planes below may be used.
pub fn own_mode_routing() -> bool {
    OWN_PLANES_ALLOWED.load(HwOrdering::Acquire)
        && primary_source().is_none()
        && r(OVL_LAYER_SEL) == OWN_LAYER_SEL
        && r(OVL_PORT_SEL) == OWN_PORT_SEL
        && probe_uboot_plane().is_some_and(|p| {
            matches!(
                live_win_from_yrgb(p.yrgb_off),
                crate::drivers::vop2_planes::WinId::Esmart0
            )
        })
}

/// What `own_mode_routing` looked at, for `gpu overlay status`: (drawn at
/// half size, layer order word, port word, live window's register base or 0
/// with no live window).
pub fn own_mode_facts() -> (bool, u32, u32, usize) {
    (
        primary_source().is_some(),
        r(OVL_LAYER_SEL),
        r(OVL_PORT_SEL),
        probe_uboot_plane().map_or(0, |p| p.yrgb_off & !0x1ff),
    )
}

pub fn own_planes_allow(on: bool) {
    OWN_PLANES_ALLOWED.store(on, HwOrdering::Release);
}

pub fn own_planes_allowed() -> bool {
    OWN_PLANES_ALLOWED.load(HwOrdering::Acquire)
}

pub fn own_plane_is_on(which: OwnPlane) -> bool {
    OWN_PLANES_ON.load(HwOrdering::Acquire) & (1 << which as u32) != 0
}

fn own_mix_words(per_pixel: bool) {
    let mut mix = 0;
    while mix < 7 {
        let b = MIX0_SRC_COLOR_CTRL + mix * 0x10;
        if per_pixel {
            w(b, HWCURSOR_MIX_SRC_COLOR);
            w(b + 4, HWCURSOR_MIX_DST_COLOR);
            w(b + 8, HWCURSOR_MIX_SRC_ALPHA);
            w(b + 12, HWCURSOR_MIX_DST_ALPHA);
        } else {
            // `set_mode`'s words for an opaque layer.
            w(b, 0x00FF_01A0);
            w(b + 4, 0x00FF_0060);
            w(b + 8, 0x0000_0020);
            w(b + 12, 0x0000_0074);
        }
        mix += 1;
    }
}

/// Show an ARGB8888 buffer (straight alpha, `stride_px` pixels a row, below
/// 4 GiB, already cleaned from the cache) as `which` at (`x`, `y`).  `false`
/// = not this kernel's own mode, or the box does not fit the screen;
/// nothing is written then.
pub fn own_plane_on(
    which: OwnPlane,
    fb_phys: usize,
    x: u16,
    y: u16,
    w_px: u16,
    h_px: u16,
    stride_px: u32,
) -> bool {
    use crate::drivers::vop2_planes::{PixFmt, PlaneCfg, WinId};
    if !own_mode_routing() || fb_phys == 0 || fb_phys as u64 + 4 > 0x1_0000_0000 {
        return false;
    }
    let Some(p) = probe_uboot_plane() else {
        return false;
    };
    if u32::from(x) + u32::from(w_px) > p.width as u32
        || u32::from(y) + u32::from(h_px) > p.height as u32
        || w_px < 2
        || h_px < 1
    {
        return false;
    }
    let (base, axi_ids, axi_bus, dly_shift) = own_plane_params(which);
    power_on_esmart_domain();
    let cfg = PlaneCfg {
        win: WinId::Esmart1, // not read by `program_window_at`
        fb_phys: fb_phys as u64,
        fmt: PixFmt::Argb8888,
        x,
        y,
        w: w_px,
        h: h_px,
        stride_px,
        zpos: 1,
        alpha: 255,
    };
    if !program_window_at(base, axi_ids, axi_bus, ESMART0_WIN_DLY, dly_shift, &cfg) {
        return false;
    }
    own_mix_words(true);
    cfg_done();
    OWN_PLANES_ON.fetch_or(1 << which as u32, HwOrdering::AcqRel);
    true
}

/// Another buffer of the same shape, shown from the next frame on.
pub fn own_plane_flip(which: OwnPlane, fb_phys: usize) {
    if !own_plane_is_on(which) || fb_phys as u64 + 4 > 0x1_0000_0000 {
        return;
    }
    crate::kernel::memory::dma_pa_assert(fb_phys as u64);
    w(own_plane_params(which).0 + 0x14, fb_phys as u32);
    cfg_done();
}

/// Move the plane's top-left corner (the caller keeps it on the screen).
pub fn own_plane_move(which: OwnPlane, x: u16, y: u16) {
    if !own_plane_is_on(which) {
        return;
    }
    w(
        own_plane_params(which).0 + 0x28,
        crate::drivers::vop2_planes::dsp_st(x, y),
    );
    cfg_done();
}

pub fn own_plane_off(which: OwnPlane) {
    let bit = 1 << which as u32;
    let before = OWN_PLANES_ON.fetch_and(!bit, HwOrdering::AcqRel);
    if before & bit == 0 {
        return;
    }
    wm(own_plane_params(which).0 + 0x10, 1, 0); // WIN_EN = 0
    if before & !bit == 0 {
        own_mix_words(false);
    }
    cfg_done();
}

/// A mode-set starts from no plane: both windows off before the new timing
/// (their boxes are the OLD mode's), flags cleared.  The mode-set writes
/// the mixers and commits.
fn own_planes_reset() {
    if OWN_PLANES_ON.swap(0, HwOrdering::AcqRel) != 0 {
        wm(own_plane_params(OwnPlane::Overlay).0 + 0x10, 1, 0);
        wm(own_plane_params(OwnPlane::Pointer).0 + 0x10, 1, 0);
    }
    OVERLAY_LAYER_FRONT.store(usize::MAX, HwOrdering::Release);
    // Only a pointer that was one of these planes; the VP2 pointer of an
    // inherited mode keeps its state as before.
    if HWCURSOR_WIN.load(HwOrdering::Relaxed) == HWCURSOR_WIN_OWN {
        HWCURSOR_READY.store(false, HwOrdering::Release);
    }
}

// The overlay plane's two buffers: one shown, one being painted.  Taken
// once per size from the frame allocator (below 4 GiB: the address
// registers are 32-bit), kept for the boot.
static OVERLAY_LAYER_BUF: [core::sync::atomic::AtomicUsize; 2] = [
    core::sync::atomic::AtomicUsize::new(0),
    core::sync::atomic::AtomicUsize::new(0),
];
static OVERLAY_LAYER_CAP: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static OVERLAY_LAYER_WH: HwAtomicU32 = HwAtomicU32::new(0);
/// Index of the buffer on screen; `usize::MAX` = the plane is off.
static OVERLAY_LAYER_FRONT: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);

fn overlay_layer_alloc(bytes: usize) -> Option<usize> {
    let page = crate::kernel::memory::PAGE_SIZE_4K;
    let pages = bytes.div_ceil(page).max(1);
    let addr = crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
    let end = addr.checked_add(pages * page)?;
    if end > 0x1_0000_0000 || !crate::kernel::memory::dma_pa_ok(addr as u64) {
        // SAFETY: the frames just taken, used by nobody.
        unsafe {
            crate::kernel::frame_allocator::PAGE_FRAMES.free_frames(addr, pages);
        }
        return None;
    }
    Some(addr)
}

/// The overlay plane's HIDDEN buffer for a `w` x `h` screen: `(address,
/// index)`, `w` ARGB pixels a row, all transparent the first time.  The
/// caller paints it, cleans the cache for what it wrote and calls
/// [`overlay_layer_show`] with the index.  `None` = not this kernel's own
/// mode, switched off, or no memory.
pub fn overlay_layer_hidden(w_px: usize, h_px: usize) -> Option<(usize, usize)> {
    use core::sync::atomic::Ordering::{AcqRel, Acquire, Release};
    if !own_mode_routing() || w_px == 0 || h_px == 0 || w_px > 4096 || h_px > 4096 {
        return None;
    }
    let bytes = w_px * h_px * 4;
    let wh = ((w_px as u32) << 16) | h_px as u32;
    if OVERLAY_LAYER_WH.load(Acquire) != wh || OVERLAY_LAYER_BUF[0].load(Acquire) == 0 {
        // Another size: the plane goes off first, so nothing scans a buffer
        // that is freed or cleared here.
        overlay_layer_off();
        let cap = OVERLAY_LAYER_CAP.load(Acquire);
        if bytes > cap {
            let page = crate::kernel::memory::PAGE_SIZE_4K;
            for slot in &OVERLAY_LAYER_BUF {
                let old = slot.swap(0, AcqRel);
                if old != 0 {
                    // SAFETY: frames `overlay_layer_alloc` returned for
                    // `cap` bytes; the plane is off.
                    unsafe {
                        crate::kernel::frame_allocator::PAGE_FRAMES
                            .free_frames(old, cap.div_ceil(page).max(1));
                    }
                }
            }
            OVERLAY_LAYER_CAP.store(0, Release);
            let a = overlay_layer_alloc(bytes)?;
            let Some(b) = overlay_layer_alloc(bytes) else {
                // SAFETY: the frames just taken for `bytes`.
                unsafe {
                    crate::kernel::frame_allocator::PAGE_FRAMES
                        .free_frames(a, bytes.div_ceil(page).max(1));
                }
                return None;
            };
            OVERLAY_LAYER_BUF[0].store(a, Release);
            OVERLAY_LAYER_BUF[1].store(b, Release);
            OVERLAY_LAYER_CAP.store(bytes, Release);
        }
        for slot in &OVERLAY_LAYER_BUF {
            let a = slot.load(Acquire);
            // SAFETY: `bytes` <= the frames this module owns at `a`,
            // identity mapped; the plane is off.
            unsafe {
                core::ptr::write_bytes(a as *mut u8, 0, bytes);
            }
            crate::arch::aarch64::flush_data_cache_range(a, a + bytes);
        }
        OVERLAY_LAYER_WH.store(wh, Release);
    }
    let front = OVERLAY_LAYER_FRONT.load(Acquire);
    let hidden = if front == 0 { 1 } else { 0 };
    Some((OVERLAY_LAYER_BUF[hidden].load(Acquire), hidden))
}

/// Show buffer `index` of [`overlay_layer_hidden`] from the next frame on.
pub fn overlay_layer_show(index: usize) -> bool {
    use core::sync::atomic::Ordering::{Acquire, Release};
    let (Some(slot), wh) = (OVERLAY_LAYER_BUF.get(index), OVERLAY_LAYER_WH.load(Acquire)) else {
        return false;
    };
    let fb = slot.load(Acquire);
    if fb == 0 || wh == 0 {
        return false;
    }
    let (w_px, h_px) = ((wh >> 16) as u16, (wh & 0xFFFF) as u16);
    if own_plane_is_on(OwnPlane::Overlay) {
        own_plane_flip(OwnPlane::Overlay, fb);
    } else if !own_plane_on(OwnPlane::Overlay, fb, 0, 0, w_px, h_px, u32::from(w_px)) {
        return false;
    }
    OVERLAY_LAYER_FRONT.store(index, Release);
    true
}

pub fn overlay_layer_on() -> bool {
    OVERLAY_LAYER_FRONT.load(HwOrdering::Acquire) != usize::MAX
}

pub fn overlay_layer_off() {
    own_plane_off(OwnPlane::Overlay);
    OVERLAY_LAYER_FRONT.store(usize::MAX, HwOrdering::Release);
}

// ── HW progress bar on the VP2 overlay plane (GUI HW-accel, Phase A) ──────────
use core::sync::atomic::{
    AtomicBool as HwAtomicBool, AtomicU32 as HwAtomicU32, Ordering as HwOrdering,
};
const HWBAR_FB: u64 = 0xE800_0000; // overlay buffer (reserved scanout window)
static HWBAR_READY: HwAtomicBool = HwAtomicBool::new(false);
static HWBAR_GEOM_XY: HwAtomicU32 = HwAtomicU32::new(0);
static HWBAR_GEOM_WH: HwAtomicU32 = HwAtomicU32::new(0);

/// Map a window base (`probe_uboot_plane().yrgb_off` masked to 0x200) to its WinId.
fn live_win_from_yrgb(yrgb_off: usize) -> crate::drivers::vop2_planes::WinId {
    use crate::drivers::vop2_planes::WinId;
    match yrgb_off & !0x1ff {
        0x1000 => WinId::Cluster0,
        0x1200 => WinId::Cluster1,
        0x1400 => WinId::Cluster2,
        0x1600 => WinId::Cluster3,
        0x1800 => WinId::Esmart0,
        0x1a00 => WinId::Esmart1,
        0x1c00 => WinId::Smart0,
        _ => WinId::Smart1,
    }
}

/// ONE-TIME HW bar overlay SETUP — the VOP2 reconfiguration (the part that MUST
/// NOT run inside a render loop). Call ONCE on a QUIESCENT display (e.g. before
/// the GUI render loop starts); staging window regs + `cfg_done` mid-frame
/// latches a half-written state and drops the main plane (confirmed against
/// mainline `rockchip_drm_vop2.c`: window regs are shadow, latch on cfg_done at
/// vblank). Powers the ESMART domain, routes `[live, overlay]` on VP2 (keeping
/// the live main plane via RMW), programs the overlay window at `(x,y,w,h)`,
/// clears its buffer, and issues ONE `cfg_done`. Returns false on bad geometry or
/// no live plane (caller falls back to software). After this, only `hwbar_paint`
/// is called per frame — no further cfg_done / reconfig.
pub fn hwbar_setup(x: u16, y: u16, w: u16, h: u16) -> bool {
    use crate::drivers::vop2_planes::{PixFmt, PlaneCfg, WinId};
    let w = w.max(2);
    let h = h.max(1);
    // Positions are picture pixels; under a scaled main window they are not
    // screen pixels (see `primary_source`).  The caller draws the bar itself.
    if primary_source().is_some() {
        return false;
    }
    let p = match probe_uboot_plane() {
        Some(p) => p,
        None => return false,
    };
    let sw = p.width as u32;
    let sh = p.height as u32;
    // Geometry sanity — bar must fit on-screen AND inside the overlay buffer
    // window. A bogus/oversized geometry would overrun the buffer (data abort).
    if (x as u32) >= sw
        || (y as u32) >= sh
        || (x as u32 + w as u32) > sw
        || (y as u32 + h as u32) > sh
        || (w as usize) * (h as usize) * 4 > (0xF000_0000usize - HWBAR_FB as usize)
    {
        return false;
    }
    let live_win = live_win_from_yrgb(p.yrgb_off);
    let overlay_win = if matches!(live_win, WinId::Esmart0) {
        WinId::Esmart1
    } else {
        WinId::Esmart0
    };

    power_on_esmart_domain();
    setup_vp2_overlay(&[live_win, overlay_win]);
    let cfg = PlaneCfg {
        win: overlay_win,
        fb_phys: HWBAR_FB,
        fmt: PixFmt::Xrgb8888,
        x,
        y,
        w,
        h,
        stride_px: w as u32,
        zpos: 1,
        alpha: 255,
    };
    if !program_window(&cfg) {
        return false;
    }
    // Clear the overlay buffer so nothing garbage shows before the first paint.
    let words = (w as usize) * (h as usize);
    let dst = HWBAR_FB as *mut u32;
    let mut i = 0usize;
    while i < words {
        unsafe { core::ptr::write_volatile(dst.add(i), 0) };
        i += 1;
    }
    crate::arch::aarch64::flush_data_cache_range(HWBAR_FB as usize, HWBAR_FB as usize + words * 4);
    cfg_done();
    HWBAR_GEOM_XY.store(((x as u32) << 16) | (y as u32), HwOrdering::Relaxed);
    HWBAR_GEOM_WH.store(((w as u32) << 16) | (h as u32), HwOrdering::Relaxed);
    HWBAR_READY.store(true, HwOrdering::Release);
    true
}

/// PER-FRAME HW bar PAINT — rewrites ONLY the overlay pixel buffer (track + fill
/// to `pct`%) at the geometry from `hwbar_setup`, then cache-flushes. No cfg_done,
/// no VOP2 reconfiguration: VOP2 re-DMAs the plane every scanout, so this is safe
/// to call every frame from the render loop (the proven `gpu planes anim` path).
/// Returns false if the overlay isn't set up.
pub fn hwbar_paint(pct: u32, track: u32, fill: u32) -> bool {
    if !HWBAR_READY.load(HwOrdering::Acquire) {
        return false;
    }
    let wh = HWBAR_GEOM_WH.load(HwOrdering::Relaxed);
    let w = (wh >> 16) as usize;
    let h = (wh & 0xffff) as usize;
    if w == 0 || h == 0 {
        return false;
    }
    let fill_w = (w as u32 * pct.min(100) / 100) as usize;
    let dst = HWBAR_FB as *mut u32;
    let mut row = 0usize;
    while row < h {
        let base = row * w;
        let mut cx = 0usize;
        while cx < w {
            let c = if cx < fill_w { fill } else { track };
            unsafe { core::ptr::write_volatile(dst.add(base + cx), c) };
            cx += 1;
        }
        row += 1;
    }
    crate::arch::aarch64::flush_data_cache_range(HWBAR_FB as usize, HWBAR_FB as usize + w * h * 4);
    true
}

/// Convenience: one-shot setup-if-needed + paint (used by the `gpu bar`/`anim`
/// CLI tests on a static screen). NOT for the GUI render loop — there, call
/// `hwbar_setup` once before the loop and `hwbar_paint` per frame.
pub fn hwbar(x: u16, y: u16, w: u16, h: u16, pct: u32, track: u32, fill: u32) -> bool {
    let xy = ((x as u32) << 16) | (y as u32);
    let wh = ((w.max(2) as u32) << 16) | (h.max(1) as u32);
    let need = !HWBAR_READY.load(HwOrdering::Acquire)
        || HWBAR_GEOM_XY.load(HwOrdering::Relaxed) != xy
        || HWBAR_GEOM_WH.load(HwOrdering::Relaxed) != wh;
    if need && !hwbar_setup(x, y, w, h) {
        return false;
    }
    hwbar_paint(pct, track, fill)
}

// ── HW cursor plane (industry-standard cursor overlay) ──────────────────────
// The cursor never touches the framebuffer: a small ARGB overlay window
// floats above the live plane and cursor motion is ONE shadow-register write
// (DSP_ST) + cfg_done, latched at vblank. No background save/restore, no
// recompose, no cache traffic on the 33 MB primary — and tearing/tails are
// physically impossible. Mirrors the DRM cursor-plane model on VOP2.

/// Cursor surface: top of the reserved overlay scanout window (hwbar uses
/// 0xE800_0000 at the bottom; the region extends to 0xF000_0000).
const HWCURSOR_FB: u64 = 0xEF00_0000;
/// Surface large enough for the 12×18 cursor at ui_scale ≤ 4 incl. shadow.
const HWCURSOR_W: usize = 64;
const HWCURSOR_H: usize = 128;

/// Per-pixel straight-alpha blend for the zpos-1 overlay over the opaque
/// bottom layer — register VALUES ported from mainline `vop2_parse_alpha`
/// (rockchip_drm_vop2.c) for: src_pixel_alpha_en, no global alpha, source
/// NOT premultiplied, dst premultiplied ("Cd = Cs + (1 - As) * Cd" case):
///   src_color: color_mode=NO_PRE_MUL(1)|blend=PER_PIX(1<<2)|factor=ONE(1<<5)
///              |alpha_en(1<<8)|glb_alpha=0xFF<<16            = 0x00FF_0125
///   dst_color: factor=SRC_INVERSE(3<<5)|glb_alpha=0xFF<<16   = 0x00FF_0060
///   src_alpha: blend=PER_PIX(1<<2)|factor=ONE(1<<5)          = 0x0000_0024
///   dst_alpha: blend=PER_PIX(1<<2)|cal=NO_SAT(1<<4)
///              |factor=SRC_INVERSE(3<<5)                     = 0x0000_0074
/// MIX0 register block (0x650): mixer_id 0 for VP2 (VP0/VP1 idle) + zpos 1.
const MIX0_SRC_COLOR_CTRL: usize = 0x0650;
const MIX0_DST_COLOR_CTRL: usize = 0x0654;
const MIX0_SRC_ALPHA_CTRL: usize = 0x0658;
const MIX0_DST_ALPHA_CTRL: usize = 0x065C;
const HWCURSOR_MIX_SRC_COLOR: u32 = 0x00FF_0125;
const HWCURSOR_MIX_DST_COLOR: u32 = 0x00FF_0060;
const HWCURSOR_MIX_SRC_ALPHA: u32 = 0x0000_0024;
const HWCURSOR_MIX_DST_ALPHA: u32 = 0x0000_0074;

static HWCURSOR_READY: HwAtomicBool = HwAtomicBool::new(false);
/// Screen bounds captured at setup: (sw << 16) | sh.
static HWCURSOR_SCREEN: HwAtomicU32 = HwAtomicU32::new(0);
static HWCURSOR_WIN: HwAtomicU32 = HwAtomicU32::new(0); // WinId layer_sel_id
/// `HWCURSOR_WIN` value for the pointer plane of this kernel's own mode.
const HWCURSOR_WIN_OWN: u32 = 0xFF;

/// Surface dimensions of the cursor plane (fixed).
pub fn hwcursor_dims() -> (usize, usize) {
    (HWCURSOR_W, HWCURSOR_H)
}

pub fn hwcursor_ready() -> bool {
    HWCURSOR_READY.load(HwOrdering::Acquire)
}

/// The cursor surface as a CPU slice (ARGB8888, HWCURSOR_W stride). Paint the
/// cursor art here (fully-transparent background), then `hwcursor_flush()`.
pub fn hwcursor_surface() -> &'static mut [u32] {
    unsafe { core::slice::from_raw_parts_mut(HWCURSOR_FB as *mut u32, HWCURSOR_W * HWCURSOR_H) }
}

pub fn hwcursor_flush() {
    crate::arch::aarch64::flush_data_cache_range(
        HWCURSOR_FB as usize,
        HWCURSOR_FB as usize + HWCURSOR_W * HWCURSOR_H * 4,
    );
}

/// ONE-TIME cursor plane setup on a QUIESCENT display (same constraint as
/// `hwbar_setup`: staging window regs mid-frame can latch half-written state).
/// Powers the ESMART domain, routes `[live, cursor]` on VP2, programs the
/// cursor window (Esmart1, or Esmart0 if the live plane IS Esmart1) with a
/// transparent surface, enables per-pixel alpha on MIX0, and latches once.
pub fn hwcursor_setup() -> bool {
    use crate::drivers::vop2_planes::{PixFmt, PlaneCfg, WinId};
    // As `hwbar_setup`: the software cursor takes over under a scaled main
    // window (see `primary_source`).
    if primary_source().is_some() {
        return false;
    }
    let p = match probe_uboot_plane() {
        Some(p) => p,
        None => return false,
    };
    // This kernel's own mode (5 Plus): the pointer is a window enable, no
    // routing change (see `OwnPlane`).
    if own_mode_routing() {
        let surf = hwcursor_surface();
        for px in surf.iter_mut() {
            *px = 0;
        }
        hwcursor_flush();
        if !own_plane_on(
            OwnPlane::Pointer,
            HWCURSOR_FB as usize,
            0,
            0,
            HWCURSOR_W as u16,
            HWCURSOR_H as u16,
            HWCURSOR_W as u32,
        ) {
            return false;
        }
        HWCURSOR_SCREEN.store(
            ((p.width as u32) << 16) | p.height as u32,
            HwOrdering::Relaxed,
        );
        HWCURSOR_WIN.store(HWCURSOR_WIN_OWN, HwOrdering::Relaxed);
        HWCURSOR_READY.store(true, HwOrdering::Release);
        return true;
    }
    let live_win = live_win_from_yrgb(p.yrgb_off);
    // Prefer Esmart0 — the on-silicon-PROVEN overlay window (hwbar path); the
    // 5B live plane is Smart0 so Esmart0 is normally free. Esmart1's AXI/dly
    // values are still hardware-iteration guesses (a wrong dly silently drops
    // the layer from the mix = an invisible cursor), so it is only the
    // fallback when the live plane itself is Esmart0.
    let cursor_win = if matches!(live_win, WinId::Esmart0) {
        WinId::Esmart1
    } else {
        WinId::Esmart0
    };

    // Transparent surface BEFORE the window turns on.
    let surf = hwcursor_surface();
    for px in surf.iter_mut() {
        *px = 0;
    }
    hwcursor_flush();

    power_on_esmart_domain();
    // Add the cursor as a new top VP2 layer without replacing the existing
    // layer stack. Returns the VP2 start mixer id so we program the correct
    // per-layer alpha blend block.
    let start_mixer_id = match add_vp2_overlay_top(cursor_win) {
        Some(id) => id,
        None => return false,
    };
    let cfg = PlaneCfg {
        win: cursor_win,
        fb_phys: HWCURSOR_FB,
        fmt: PixFmt::Argb8888, // ARGB so the window reads per-pixel alpha.
        x: 0,
        y: 0,
        w: HWCURSOR_W as u16,
        h: HWCURSOR_H as u16,
        stride_px: HWCURSOR_W as u32,
        zpos: 1,
        alpha: 255,
    };
    if !program_window(&cfg) {
        return false;
    }
    // Per-pixel alpha for the cursor-over-background mix. The mixer for the
    // new top layer is at (start_mixer_id + layer_index - 1) * 0x10 from MIX0.
    let layer_idx = ((r(OVL_PORT_SEL) >> 8) & 0xf) as usize; // PORT2_MUX = top index
    let mix_base = MIX0_SRC_COLOR_CTRL + (start_mixer_id + layer_idx.saturating_sub(1)) * 0x10;
    w(mix_base + 0x00, HWCURSOR_MIX_SRC_COLOR);
    w(mix_base + 0x04, HWCURSOR_MIX_DST_COLOR);
    w(mix_base + 0x08, HWCURSOR_MIX_SRC_ALPHA);
    w(mix_base + 0x0C, HWCURSOR_MIX_DST_ALPHA);
    cfg_done();
    HWCURSOR_SCREEN.store(
        ((p.width as u32) << 16) | p.height as u32,
        HwOrdering::Relaxed,
    );
    HWCURSOR_WIN.store(cursor_win.layer_sel_id(), HwOrdering::Relaxed);
    HWCURSOR_READY.store(true, HwOrdering::Release);
    true
}

/// Move the cursor plane so its hotspot (surface top-left) sits at screen
/// (x, y): ONE shadow DSP_ST write + cfg_done (latched at vblank — the DRM
/// cursor-move model). The window is clamped fully on-screen; the returned
/// `(off_x, off_y)` is the intra-surface offset the cursor art must be drawn
/// at so the hotspot stays correct at the right/bottom edges (non-zero only
/// within HWCURSOR_W/H of those edges — the caller repaints then).
pub fn hwcursor_move(x: u16, y: u16) -> (u16, u16) {
    if !HWCURSOR_READY.load(HwOrdering::Acquire) {
        return (0, 0);
    }
    let scr = HWCURSOR_SCREEN.load(HwOrdering::Relaxed);
    let sw = (scr >> 16) as u16;
    let sh = (scr & 0xFFFF) as u16;
    let max_x = sw.saturating_sub(HWCURSOR_W as u16);
    let max_y = sh.saturating_sub(HWCURSOR_H as u16);
    let wx = x.min(max_x);
    let wy = y.min(max_y);
    if HWCURSOR_WIN.load(HwOrdering::Relaxed) == HWCURSOR_WIN_OWN {
        own_plane_move(OwnPlane::Pointer, wx, wy);
        return (x - wx, y - wy);
    }
    use crate::drivers::vop2_planes::WinId;
    let win = match HWCURSOR_WIN.load(HwOrdering::Relaxed) {
        2 => WinId::Esmart0,
        _ => WinId::Esmart1,
    };
    let base = match esmart_win_params(win) {
        Some((b, _, _, _)) => b,
        None => return (0, 0),
    };
    w(base + 0x28, crate::drivers::vop2_planes::dsp_st(wx, wy));
    cfg_done();
    (x - wx, y - wy)
}

/// Tear down the cursor plane (e.g. on GUI exit) and route VP2 back to the
/// single live window.
pub fn hwcursor_off() -> bool {
    use crate::drivers::vop2_planes::WinId;
    if !HWCURSOR_READY.swap(false, HwOrdering::AcqRel) {
        return false;
    }
    if HWCURSOR_WIN.load(HwOrdering::Relaxed) == HWCURSOR_WIN_OWN {
        own_plane_off(OwnPlane::Pointer);
        return true;
    }
    let win = match HWCURSOR_WIN.load(HwOrdering::Relaxed) {
        2 => WinId::Esmart0,
        _ => WinId::Esmart1,
    };
    // Minimal teardown: ONLY disable the cursor window and latch. The previous
    // `setup_vp2_overlay(&[live])` rebuild reprogrammed layer_sel/port_sel on a
    // non-quiescent display, which can latch a half-written overlay and DROP
    // THE MAIN PLANE (blue VP background after `gui` exit; same hazard the
    // hwbar setup comment documents). A disabled window contributes nothing to
    // the mix, so leaving it routed in layer_sel is harmless.
    disable_window(win);
    cfg_done();
    true
}

/// Tear down the HW bar overlay: disable the overlay window and route VP2 back to
/// the single live window. Reboot fully restores U-Boot's setup.
pub fn hwbar_off() -> bool {
    use crate::drivers::vop2_planes::WinId;
    let p = match probe_uboot_plane() {
        Some(p) => p,
        None => return false,
    };
    let live_win = live_win_from_yrgb(p.yrgb_off);
    let overlay_win = if matches!(live_win, WinId::Esmart0) {
        WinId::Esmart1
    } else {
        WinId::Esmart0
    };
    disable_window(overlay_win);
    setup_vp2_overlay(&[live_win]);
    cfg_done();
    HWBAR_READY.store(false, HwOrdering::Release);
    true
}

// ── Video overlay window (2026-11-21, demo video stream) ─────────────────────
//
// A second plane ABOVE the UI that scans a video frame buffer directly:
// zero CPU copies per frame, locked to the panel's refresh.  This is what
// makes 4K60 reachable - the GUI path (shadow buffer -> present blit) moves
// every pixel twice on the core that draws the vitals.
//
// It is an ESMART-layout window on VP2, added with `add_vp2_overlay_top`, the
// same on-silicon-proven mechanism as the hw bar and hw cursor - NOT
// `enable_cluster0_video`, which routes VP0 and would leave the 5B's live
// VP2 plane without a port (and Cluster windows scale only 4x; Esmart 8x).
// Scaling (`vop2_planes::esmart_scale`, ported from Linux) is the new part
// and is BOARD-VERIFY (gate G1, `monitor video overlay-test`).
//
// Window choice: Esmart0 when free - it is the proven overlay window - else
// Esmart1, whose AXI ids / dly byte are still hardware-iteration guesses (see
// `esmart_win_params`).  While the GUI runs, the hw cursor holds Esmart0, so
// the video normally lands on Esmart1: G1 is what proves or refutes it.
//
// Z-order: the video is added on top of the existing stack, so it also sits
// above the hw cursor.  The caller keeps the window on only while nothing -
// pointer included - is over its rectangle.
static VIDEO_WIN_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static VIDEO_ON: HwAtomicBool = HwAtomicBool::new(false);
/// VP that owns the live plane (and so the video window), for the flip latch.
static VIDEO_VP: HwAtomicU32 = HwAtomicU32::new(2);
/// Geometry last programmed: (src_w << 16 | src_h, dst_w << 16 | dst_h,
/// dst_x << 16 | dst_y) - a flip to the same geometry is one register write.
static VIDEO_GEOM: [HwAtomicU32; 3] = [
    HwAtomicU32::new(0),
    HwAtomicU32::new(0),
    HwAtomicU32::new(0),
];

fn video_pick_window(
    live: crate::drivers::vop2_planes::WinId,
) -> Option<crate::drivers::vop2_planes::WinId> {
    use crate::drivers::vop2_planes::WinId;
    // A window already chosen this boot is kept: it is already routed.
    match VIDEO_WIN_BASE.load(HwOrdering::Acquire) {
        0x1800 => return Some(WinId::Esmart0),
        0x1a00 => return Some(WinId::Esmart1),
        _ => {}
    }
    // The window the hw cursor uses - or WILL use.  The auto pointer hides
    // when idle (HWCURSOR_READY false) and `hwcursor_setup` runs again on the
    // next mouse move, always choosing "Esmart0 unless the live plane is
    // Esmart0"; a video window that took Esmart0 in between would be
    // overwritten by it.  So that window is the cursor's whether or not the
    // cursor is up right now (final review O1).
    let cursor = Some(if matches!(live, WinId::Esmart0) {
        WinId::Esmart1.layer_sel_id()
    } else {
        WinId::Esmart0.layer_sel_id()
    });
    // The hw bar takes "the Esmart the live plane is not".
    let bar = if HWBAR_READY.load(HwOrdering::Acquire) {
        Some(if matches!(live, WinId::Esmart0) {
            WinId::Esmart1.layer_sel_id()
        } else {
            WinId::Esmart0.layer_sel_id()
        })
    } else {
        None
    };
    [WinId::Esmart0, WinId::Esmart1].into_iter().find(|w| {
        let id = w.layer_sel_id();
        *w != live && Some(id) != cursor && Some(id) != bar
    })
}

/// Name of the window the video overlay uses, once chosen (diagnostics).
pub fn video_overlay_window() -> Option<&'static str> {
    match VIDEO_WIN_BASE.load(HwOrdering::Acquire) {
        0x1800 => Some("esmart0"),
        0x1a00 => Some("esmart1"),
        _ => None,
    }
}

pub fn video_overlay_on() -> bool {
    VIDEO_ON.load(HwOrdering::Acquire)
}

/// Show `fb_phys` (XRGB8888, `stride_px` pixels per row) through the video
/// overlay window: the top-left `src_w x src_h` of the buffer, scaled to
/// `dst_w x dst_h` at (`dst_x`, `dst_y`) on screen (active-relative).
///
/// Returns false - and changes nothing - when there is no live plane to sit
/// on, no free Esmart window, the rectangle leaves the screen, or the scale
/// is outside the window's range.
///
/// The window registers are shadowed and latch at `cfg_done`; a set that
/// straddles a frame boundary can latch half-written and drop a plane (the
/// hazard `hwbar_setup` documents).  So the writes start right after a
/// frame boundary: the few dozen MMIO writes then land microseconds into a
/// 16 ms frame.
#[allow(clippy::too_many_arguments)]
pub fn video_overlay_show(
    fb_phys: usize,
    stride_px: u32,
    src_w: u32,
    src_h: u32,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> bool {
    use crate::drivers::vop2_planes as planes;
    // The pane rectangle is in picture pixels (see `primary_source`): the
    // caller keeps its framebuffer path.
    if primary_source().is_some() {
        return false;
    }
    let Some(p) = probe_uboot_plane() else {
        return false;
    };
    if dst_x + dst_w > p.width as u32 || dst_y + dst_h > p.height as u32 || src_w > stride_px {
        return false;
    }
    let Some(scale) = planes::esmart_scale(src_w, src_h, dst_w, dst_h) else {
        return false;
    };
    if !crate::kernel::memory::dma_pa_ok(fb_phys as u64) {
        return false;
    }
    let live_win = live_win_from_yrgb(p.yrgb_off);
    let Some(win) = video_pick_window(live_win) else {
        return false;
    };
    let Some((base, axi_ids, dly, dly_shift)) = esmart_win_params(win) else {
        return false;
    };
    let first = VIDEO_WIN_BASE.load(HwOrdering::Acquire) == 0;
    if first {
        power_on_esmart_domain();
    }
    VIDEO_VP.store(u32::from(live_plane_vp(p.yrgb_off)), HwOrdering::Relaxed);
    // Hide the window from `probe_uboot_plane` BEFORE it turns on.
    VIDEO_WIN_BASE.store(base, HwOrdering::Release);

    // Start of a frame: let any pending latch complete first.
    let _ = wait_flip_latched(live_plane_vp(p.yrgb_off), 40_000);
    if !VIDEO_ON.load(HwOrdering::Acquire) && add_vp2_overlay_top(win).is_none() {
        VIDEO_WIN_BASE.store(if first { 0 } else { base }, HwOrdering::Release);
        return false;
    }
    let region_ctrl = base + 0x10;
    w(base + 0x34, scale.factor); // SCL_FACTOR_YRGB
    w(base + 0x30, scale.scl_ctrl); // SCL_CTRL (0x44 at 1:1, the proven word)
    w(base + 0x04, axi_ids); // CTRL1
    update(base + 0x08, 1 << 1, 0); // AXI_CTRL
                                    // REGION0_CTRL is written ONCE, below, after the data registers.
    w(base + 0x1c, planes::vir_words(stride_px)); // VIR
    w(base + 0x14, fb_phys as u32); // YRGB_MST
    w(base + 0x20, planes::act_info(src_w as u16, src_h as u16)); // ACT_INFO
    w(base + 0x24, planes::act_info(dst_w as u16, dst_h as u16)); // DSP_INFO
    w(base + 0x28, planes::dsp_st(dst_x as u16, dst_y as u16)); // DSP_ST
    w(base, 0); // CTRL0
                // REGION0_CTRL in ONE masked write: WIN_EN bit 0, format [5:1] = 0
                // (XRGB8888), vertical pre-decimation gt2 bit 8 / gt4 bit 9
                // (vop2_esmart_regs).  One write, not format-then-enable: if the upper
                // half of this register turns out NOT to be a write mask on this window
                // (mainline treats it as data), a second enable-only write would clear
                // gt2/gt4 and break every 2x-or-more vertical shrink (final review O3).
                // BOARD-VERIFY (G1 steps 2-3).
    wm(
        region_ctrl,
        1 | (0x1f << 1) | (1 << 8) | (1 << 9),
        1 | (planes::win_format_bits(planes::PixFmt::Xrgb8888) << 1)
            | (u32::from(scale.gt2) << 8)
            | (u32::from(scale.gt4) << 9),
    );
    update(SMART_DLY_NUM, 0xFF << dly_shift, dly << dly_shift);
    cfg_done();
    VIDEO_GEOM[0].store((src_w << 16) | src_h, HwOrdering::Relaxed);
    VIDEO_GEOM[1].store((dst_w << 16) | dst_h, HwOrdering::Relaxed);
    VIDEO_GEOM[2].store((dst_x << 16) | dst_y, HwOrdering::Relaxed);
    VIDEO_ON.store(true, HwOrdering::Release);
    true
}

/// True when the overlay is on with exactly this geometry (the caller then
/// only flips buffers).
pub fn video_overlay_geometry_is(
    src_w: u32,
    src_h: u32,
    dst_x: u32,
    dst_y: u32,
    dst_w: u32,
    dst_h: u32,
) -> bool {
    VIDEO_ON.load(HwOrdering::Acquire)
        && VIDEO_GEOM[0].load(HwOrdering::Relaxed) == (src_w << 16) | src_h
        && VIDEO_GEOM[1].load(HwOrdering::Relaxed) == (dst_w << 16) | dst_h
        && VIDEO_GEOM[2].load(HwOrdering::Relaxed) == (dst_x << 16) | dst_y
}

/// Point the overlay at another buffer of the same geometry.  One shadow
/// write + `cfg_done`: it latches at the next frame boundary, so the buffer
/// scanned until then stays intact (the page-flip model of
/// `repoint_plane_fb`).  No-op while the overlay is off.
pub fn video_overlay_flip(fb_phys: usize) {
    if !VIDEO_ON.load(HwOrdering::Acquire) || !crate::kernel::memory::dma_pa_ok(fb_phys as u64) {
        return;
    }
    let base = VIDEO_WIN_BASE.load(HwOrdering::Acquire);
    if base == 0 {
        return;
    }
    w(base + 0x14, fb_phys as u32);
    cfg_done();
}

/// True once the last `cfg_done` has latched at a frame boundary (the VP's
/// done bit cleared by hardware - see `wait_flip_latched`).  Non-blocking.
pub fn video_overlay_flip_latched() -> bool {
    let vp = VIDEO_VP.load(HwOrdering::Relaxed).min(3);
    r(REG_CFG_DONE) & (1 << vp) == 0
}

/// Turn the overlay off.  Only the window enable is cleared; like
/// `hwcursor_off` the routing is left alone - rebuilding the layer stack on
/// a running display is what dropped the main plane before, and a disabled
/// window contributes nothing to the mix.
pub fn video_overlay_hide() {
    if !VIDEO_ON.swap(false, HwOrdering::AcqRel) {
        return;
    }
    let base = VIDEO_WIN_BASE.load(HwOrdering::Acquire);
    if base != 0 {
        wm(base + 0x10, 1, 0);
        cfg_done();
    }
}

/// Read the Esmart/Smart region registers at an arbitrary window base (works for
/// the live Smart0 window too):
/// `[region_ctrl, vir, yrgb_mst, act_info, dsp_info, dsp_st, scl_ctrl, scl_factor]`.
pub fn dump_regs_at(base: usize) -> [u32; 8] {
    [
        r(base + 0x10),
        r(base + 0x1c),
        r(base + 0x14),
        r(base + 0x20),
        r(base + 0x24),
        r(base + 0x28),
        r(base + 0x30),
        r(base + 0x34),
    ]
}

/// Windows [`scanout_pause`] switched off: bit n = Cluster n, bit 4 + n =
/// Esmart n.  0 = nothing paused.
static SCANOUT_PAUSED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Enable register (bit 0) of window `i` of the pause mask: Cluster win0
/// ctrl0 at +0x00, Esmart region0 ctrl at +0x10 (`probe_uboot_plane`).
fn scanout_win_enable_reg(i: usize) -> usize {
    if i < 4 {
        0x1000 + i * 0x200
    } else {
        0x1800 + (i - 4) * 0x200 + 0x10
    }
}

/// Stop every window from reading its framebuffer (2026-12-18, owner: "if
/// we do not use the monitor at all we need to reclaim that bandwidth").
/// A 3840x2160@60 XRGB window reads about 2 GB/s of the ~30 GB/s the model
/// decode shares with it.  Only the window enable bits change: timing, PHY
/// and link stay up, the screen shows the video port's background, and
/// [`scanout_resume`] brings the picture back at the next frame with no
/// modeset.  Returns true when at least one window was switched off by this
/// call.  The caller (`hdmi_hotplug_rk3588`) only calls with a committed
/// mode, so the VOP2 is clocked.  BOARD-UNVERIFIED.
pub fn scanout_pause() -> bool {
    use core::sync::atomic::Ordering;
    if SCANOUT_PAUSED.load(Ordering::Acquire) != 0 {
        return false;
    }
    // The extended display on HDMI1 is a screen an app draws on: in use, so
    // it keeps its picture (same rule as a foreground GUI on the main one).
    let keep = if CLONE_OWN.load(HwOrdering::Acquire) {
        CLONE_WIN_BASE.load(HwOrdering::Acquire) + 0x10
    } else {
        0
    };
    let mut mask = 0u32;
    for i in 0..8 {
        let reg = scanout_win_enable_reg(i);
        if reg == keep {
            continue;
        }
        let v = r(reg);
        if v & 1 != 0 {
            w(reg, v & !1);
            mask |= 1 << i;
        }
    }
    if mask == 0 {
        return false;
    }
    SCANOUT_PAUSED.store(mask, Ordering::Release);
    cfg_done();
    true
}

/// Switch the windows [`scanout_pause`] turned off back on.  A window that
/// something else enabled meanwhile is left as it is.
pub fn scanout_resume() -> bool {
    use core::sync::atomic::Ordering;
    let mask = SCANOUT_PAUSED.swap(0, Ordering::AcqRel);
    if mask == 0 {
        return false;
    }
    for i in 0..8 {
        if mask & (1 << i) != 0 {
            let reg = scanout_win_enable_reg(i);
            w(reg, r(reg) | 1);
        }
    }
    cfg_done();
    true
}

pub fn scanout_paused() -> bool {
    SCANOUT_PAUSED.load(core::sync::atomic::Ordering::Acquire) != 0
}

/// Latch pending VP register writes (all video ports).
pub fn cfg_done() {
    // RK3588 CFG_DONE: CFG_DONE_EN (bit15) + per-VP data bits[3:0] + their
    // write-enable bits[19:16]. Commit ALL video ports so the latch applies no
    // matter which VP owns the inherited/repointed plane. Our first-stage boot
    // drives the display on VP2 (Esmart2 -> VP2), NOT VP0; committing only VP0 left
    // the framebuffer repoint sitting in VP2's shadow, so the panel kept scanning
    // the stale (skeleton bars) address. (Matches the skeleton's VP2 cfg_done.)
    w(REG_CFG_DONE, CFG_DONE_EN | (0xF << 16) | 0xF);
}

/// Capture the VOP2 IOMMU pre-state, then force both banks into BYPASS so the
/// window's raw-physical framebuffer address is fetched 1:1. See the VOP_MMU const
/// block. This is BOTH a diagnostic (the pre-state read-back tells us, over UART on
/// the very next boot, whether paging was actually enabled — the leading hypothesis
/// for "registers correct but only the VP background composites") AND the fix. Safe
/// no-op if the IOMMU was already in bypass: DISABLE_PAGING/DISABLE_STALL on an
/// already-disabled MMU does nothing. Clocks (VOP aclk/hclk, shared by the IOMMU)
/// are already enabled by `enable_vop2()` before this runs.
fn diag_and_bypass_iommu() {
    // RECOVERY (mainline rk_iommu_enable order). The vendor U-Boot brings up the VOP2,
    // programs THIS IOMMU, then on exit zeroes the window master — but can leave the MMU
    // with PAGING still ENABLED pointing at a now-dead page table. A later window fetch
    // then issues an IOVA, the MMU walks that stale table, finds no valid translation, and
    // the AXI read STALLS forever waiting on a fault-service that a bare-metal kernel never
    // provides → HDMI blanks. This is precisely the "window enables → no signal" symptom,
    // and it is UNIQUE to our boot-via-U-Boot path (barebox/petabyt boot fresh-post-ATF, so
    // their IOMMU is pristine). A plain DISABLE_PAGING does NOT clear a wedged/stalled MMU —
    // the cure mainline uses is ENABLE_STALL → FORCE_RESET (resets ALL MMU regs) → leave
    // paging OFF (bypass) so the window's raw physical FB address passes straight to DRAM.
    const MMU_STATUS_STALL_ACTIVE: u32 = 1 << 2;
    for bank in [VOP_MMU0, VOP_MMU1] {
        // 1. Stall so the block can be safely reset.
        w(bank + MMU_COMMAND, MMU_CMD_ENABLE_STALL);
        let mut s = 0u32;
        while r(bank + MMU_STATUS) & MMU_STATUS_STALL_ACTIVE == 0 {
            s += 1;
            if s > 100_000 {
                break;
            }
            core::hint::spin_loop();
        }
        // 2. Force-reset: clears U-Boot's wedged paging + stale DTE_ADDR (reset done when
        //    DTE_ADDR reads back 0).
        w(bank + MMU_COMMAND, MMU_CMD_FORCE_RESET);
        s = 0;
        while r(bank + MMU_DTE_ADDR) != 0 {
            s += 1;
            if s > 100_000 {
                break;
            }
            core::hint::spin_loop();
        }
        // 3. Ensure paging off (bypass = physical passthrough) and release the stall.
        w(bank + MMU_COMMAND, MMU_CMD_DISABLE_PAGING);
        w(bank + MMU_COMMAND, MMU_CMD_DISABLE_STALL);
    }
    let _ = (
        MMU_STATUS_PAGING_ENABLED,
        MMU_CMD_ZAP_CACHE,
        MMU_CMD_ENABLE_PAGING,
    );
}

/// Read the VOP2 IOMMU pre-bypass state for diagnostics, then call
/// [`diag_and_bypass_iommu`] to force both banks into physical-passthrough.
///
/// Returns `(mmu0_status, mmu0_dte_addr, mmu1_status, mmu1_dte_addr)` captured
/// *before* the bypass so the caller can log them over UART. A non-zero DTE
/// address means U-Boot left paging active with a stale page table — exactly
/// the root cause of corrupted display in the probe/inherit path.
///
/// Prerequisite: VOP2 aclk/hclk must be enabled (call `cru_rk3588::enable_vop2()`
/// first). Safe no-op if the IOMMU was already in bypass.
pub fn read_and_bypass_iommu() -> (u32, u32, u32, u32) {
    let pre = (
        r(VOP_MMU0 + MMU_STATUS),
        r(VOP_MMU0 + MMU_DTE_ADDR),
        r(VOP_MMU1 + MMU_STATUS),
        r(VOP_MMU1 + MMU_DTE_ADDR),
    );
    diag_and_bypass_iommu();
    pre
}

// ── VOP2 IOMMU identity page table (rk_iommu v2) ─────────────────────────────
// Linux/Armbian ALWAYS route the VOP2 window framebuffer fetch through this IOMMU
// (the address fed to the window is an IOMMU DMA address). We previously only
// BYPASSED it — and the window never DMAd in any config. The RK3588 VOP2 AXI master
// expects the IOMMU TRANSLATING, not disabled. We build a 1:1 (identity) page table
// so the window's physical YRGB_MST address translates to itself, then ENABLE paging.
// Format (rk_iommu v2, addresses < 4 GB so the hi-address packing bits are 0):
//   DTE = (pt_phys  & 0xFFFFF000) | VALID(bit0)
//   PTE = (page_phys& 0xFFFFF000) | VALID|READABLE|WRITABLE (0x7)
//   DTE_ADDR reg = (dir_phys & 0xFFFFF000) | VALID(bit0)   (rk_mk_dte_v2)
// The IOMMU reads the page tables from DRAM directly, so they MUST be cache-flushed.
#[derive(Clone, Copy)]
#[repr(C, align(4096))]
struct IommuPage([u32; 1024]);
// Directory (1024 DTEs) + 16 level-2 page tables (1024 PTEs each = 4 MB/table → 64 MB
// of identity coverage, ample for a 4K ARGB8888 framebuffer ~33 MB). 68 KB of .bss.
static mut IOMMU_DIR: IommuPage = IommuPage([0u32; 1024]);
static mut IOMMU_PTS: [IommuPage; 16] = [IommuPage([0u32; 1024]); 16];

/// Build an identity IOMMU mapping covering `[fb_phys, fb_phys+size)` and ENABLE
/// translation on both VOP2 MMU banks. Kernel runs identity-mapped (VA==PA), so the
/// static page-table virtual addresses equal their physical addresses.
fn setup_iommu_identity(fb_phys: usize, size: usize) {
    unsafe {
        let dir = core::ptr::addr_of_mut!(IOMMU_DIR) as *mut u32;
        for i in 0..1024 {
            dir.add(i).write_volatile(0);
        }
        let start = fb_phys & !0x3f_ffff; // 4 MB align down (DTE granularity)
        let end = (fb_phys + size + 0x3f_ffff) & !0x3f_ffff;
        let mut iova = start;
        let mut n = 0usize;
        while iova < end && n < 16 {
            let pt = core::ptr::addr_of_mut!(IOMMU_PTS[n]) as *mut u32;
            for i in 0..1024 {
                let page = (iova + (i << 12)) as u32;
                pt.add(i).write_volatile((page & 0xffff_f000) | 0x7); // V|R|W
            }
            let pt_phys = pt as usize;
            let dte_idx = (iova >> 22) & 0x3ff;
            dir.add(dte_idx)
                .write_volatile(((pt_phys as u32) & 0xffff_f000) | 1);
            crate::arch::aarch64::flush_data_cache_range(pt_phys, pt_phys + 4096);
            iova += 0x40_0000; // 4 MB
            n += 1;
        }
        let dt_phys = dir as usize;
        crate::arch::aarch64::flush_data_cache_range(dt_phys, dt_phys + 4096);

        // Enable translation on both banks: stall → force-reset → DTE_ADDR → zap →
        // enable-paging → release-stall (rk_iommu_enable order).
        for bank in [VOP_MMU0, VOP_MMU1] {
            w(bank + MMU_COMMAND, MMU_CMD_ENABLE_STALL);
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }
            w(bank + MMU_COMMAND, MMU_CMD_FORCE_RESET);
            for _ in 0..200_000 {
                core::hint::spin_loop();
            }
            w(bank + MMU_DTE_ADDR, ((dt_phys as u32) & 0xffff_f000) | 1);
            w(bank + MMU_COMMAND, MMU_CMD_ZAP_CACHE);
            w(bank + MMU_COMMAND, MMU_CMD_ENABLE_PAGING);
            w(bank + MMU_COMMAND, MMU_CMD_DISABLE_STALL);
        }
        let _ = (MMU_CMD_DISABLE_PAGING, MMU_STATUS_PAGING_ENABLED);
    }
}

/// Program VP0 + Esmart0 for an arbitrary `Timing` and route VP0 → HDMI0.
///
/// `fb_phys` is the physical framebuffer base (XRGB8888, stride = t.hact*4).
/// Prerequisite: the hdptx PHY is locked at the matching pixel clock and
/// dclk_vop0 is sourced from it. The dclk dividers programmed below
/// (DCLK_CORE_DIV=2, if_pixclk_div=1, if_dclk_div=2) are the HDMI 8bpc non-DSC
/// values, which are identical for 148.5 MHz (1080p60) and 277.25 MHz (2160p60).
pub fn set_mode(t: &Timing, fb_phys: usize) {
    let _ = set_mode_src(t, fb_phys, None);
}

/// [`set_mode`] with the main window drawn at `src` (w, h) and enlarged to
/// the mode by the Esmart scaler (2026-12-18; `vop2_planes::render_source`
/// picks `src`).  The buffer at `fb_phys` is then `src.0` pixels per row.
/// Returns whether the window is scaled: `false` = drawn at the mode's size
/// (`src` was `None`, equal to the mode, or outside the scaler's range - the
/// caller must then register the buffer at the MODE's size).
/// BOARD-UNVERIFIED: the scale words are `vop2_planes::esmart_scale`, the
/// reference's `vop2_setup_scale`, which no board run has yet shown on this
/// window (the video overlay that shares them is still behind its gate G1).
pub fn set_mode_src(t: &Timing, fb_phys: usize, src: Option<(u32, u32)>) -> bool {
    own_planes_reset();
    let scaled = src.and_then(|(sw, sh)| {
        if sw == t.hact && sh == t.vact {
            return None;
        }
        let sc = crate::drivers::vop2_planes::esmart_scale(sw, sh, t.hact, t.vact)?;
        // An enlargement only: vertical pre-decimation lives in REGION0_CTRL,
        // which this path writes as the proven plain `1`.
        if sc.gt2 || sc.gt4 || sw > t.hact || sh > t.vact {
            return None;
        }
        Some((sw, sh, sc))
    });
    // ── CLEAN re-implementation following the RK3588 vendor U-Boot rockchip_vop2.c
    // enable order EXACTLY:
    //   global_initial (power domains + overlay routing)
    //     → vop2_init (VP timing + background + post-scaler + dclk)
    //       → set_plane / vop2_set_smart_win (Esmart0 window)
    //         → commit.
    // The previous hand-rolled version programmed the overlay routing AFTER the window
    // and timing, and the layer never reached VP0 (both Esmart0 and Cluster0 showed
    // only the VP background). The vendor establishes the overlay routing FIRST — that
    // is the structural difference this rewrite restores.

    // Clocks: VOP2 aclk/hclk + VP0 dclk sourced from the locked hdptx PHY (confirmed).
    super::cru_rk3588::enable_vop2();
    super::cru_rk3588::route_dclk_vop0_to_hdmiphy0();

    // ── PHASE 1a — power domains (vop2_power_domain_on). SYS_PD_CTRL bits are
    // power-DOWN requests, so 0 = powered ON. Clear all (Cluster0..3 + ESMART), then
    // wait until Cluster0 (SYS_STATUS0 bit 8) and ESMART (bit 15) report powered (0).
    w(SYS_PD_CTRL, 0);
    for _ in 0..1_000_000 {
        let s = r(SYS_STATUS0);
        if (s >> CLUSTER0_PD_STATUS_BIT) & 1 == 0 && (s >> ESMART_PD_STATUS_BIT) & 1 == 0 {
            break;
        }
        core::hint::spin_loop();
    }

    // ── PHASE 1a-bis — DISABLE SYS AUTO-GATING (SYS_AUTO_GATING_CTRL bit31). Both Linux
    // (rockchip_drm_vop2.c vop2_enable) and barebox clear this UNCONDITIONALLY at controller
    // bring-up, with the comment: "Disable auto gating, this is a workaround to avoid display
    // image shift when a window enabled." It gates an internal VOP2 clock whose failure mode
    // is tied SPECIFICALLY to enabling a window — i.e. the exact invariant here (the dclk-only
    // VP background always renders; a window's internal/AXI path never composites). We had the
    // constant but NEVER wrote it — the one step both working non-secure references take that
    // we skipped. Plain RMW (regmap_clear_bits), NOT hiword-masked.
    update(SYS_AUTO_GATING, 1 << 31, 0);

    // ── PHASE 1b — BYPASS the VOP2 IOMMU (physical passthrough), like barebox/petabyt,
    // which never touch the IOMMU and feed the window raw physical addresses. (The
    // identity-page-table path is kept but unused; with WIN_ENABLE now actually set via the
    // hiword mask, an incorrect IOMMU table would fault the fetch and blank the VOP.)
    diag_and_bypass_iommu();
    let _ = setup_iommu_identity; // retained for fallback/diagnostics

    // (The "secure grant" attempt was reverted — barebox/Linux drive the VOP2 from
    // non-secure EL1/EL2 with no SGRF, so the block was never a secure firewall.)

    // ── PHASE 1c — overlay routing FIRST, matching the vendor order (rk3568_setup_overlay
    // is called from vop2_global_initial, ub-vop2.c:3083-3097, BEFORE VP timing/window).
    // OVL_CTRL bit28 (PORT_MUX_REG_DONE_IMD) takes the port-mux/layer-sel routing OUT of
    // the cfg_done double-buffer so it commits the INSTANT it is written. Our previous
    // "route late" (phase 3b) left the routing sitting in the shadow where the single
    // VP0 cfg_done never latched it → the window was ABSENT from the mixer (whole-screen
    // background; hardware-confirmed: forced-opaque window still showed only green).
    // Arm bit28 FIRST, then write the routing so it is immediate.
    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD | 1,
        OVL_PORT_MUX_REG_DONE_IMD,
    );
    // IDENTITY layer map (petabyt vop2_init): chain position N = window phys_id N. So
    // Esmart0 (phys_id 2) sits at chain position 2; every other position holds its own
    // (disabled → transparent) window. This is the PROVEN bare-metal value — our earlier
    // hand-computed 0x6420 / port_mux=3 never composited.
    // 2026-12-16 (5 Plus blue screen, research vs Linux vop2_setup_layer_mixer):
    // Esmart0 (phys id 2) at zpos 0 = the BOTTOM layer, which Linux never runs
    // through a layer mixer - it sits straight on the VP background. Swap ids 0
    // and 2 so LAYER_SEL stays a permutation of 0..7. The identity map put
    // Esmart0 at zpos 2 behind MIX1, whose words were wrong (see below).
    w(OVL_LAYER_SEL, 0x7654_3012);
    // PORT_MUX: the ACTIVE vp taps the FULL chain (=7=nr_mixers), NOT cumulative-layers-1.
    // VP0=7 (full 8-layer chain → includes Esmart0 at pos2), VP1/VP2=8 (off), VP3=7 (last
    // slot). win-sel-port high half = 0 → all windows belong to VP0. (petabyt taps VP2=7.)
    w(OVL_PORT_SEL, 0x0000_7887);

    // ── PHASE 2 — vop2_init: VP0 timing, background, post-scaler, dclk dividers. ──
    let htotal = t.hact + t.hfp + t.hsync + t.hbp;
    let hsync_end = t.hsync;
    let hact_st = t.hsync + t.hbp;
    let hact_end = hact_st + t.hact;
    let vtotal = t.vact + t.vfp + t.vsync + t.vbp;
    let vsync_end = t.vsync;
    let vact_st = t.vsync + t.vbp;
    let vact_end = vact_st + t.vact;
    w(VP0_BASE + VP_DSP_HTOTAL_HS_END, (htotal << 16) | hsync_end);
    w(VP0_BASE + VP_DSP_HACT_ST_END, (hact_st << 16) | hact_end);
    w(VP0_BASE + VP_DSP_VTOTAL_VS_END, (vtotal << 16) | vsync_end);
    w(VP0_BASE + VP_DSP_VACT_ST_END, (vact_st << 16) | vact_end);
    // DIAGNOSTIC: encode our CurrentEL in the VP background color so we learn — in ONE
    // boot, with no UART — whether the SGRF (secure/EL3) fix is even reachable from where
    // this kernel runs. The SGRF is what the bare-metal references say is "necessary to
    // use the VOP and set up a framebuffer", but it can only be written from secure world.
    //   EL3 → 0xFFFFFFFF (white-ish): we can do the SGRF fix directly + safely.
    //   EL2 → 0x80FF0000 (green): post-ATF non-secure — SGRF out of reach; fix is in BL31.
    //   EL1 → 0x800000FF (blue): also non-secure.
    let cur_el: u64;
    unsafe {
        core::arch::asm!("mrs {}, CurrentEL", out(reg) cur_el, options(nomem, nostack));
    }
    let dsp_bg = match (cur_el >> 2) & 0x3 {
        3 => 0x80FF_FFFFu32, // EL3 (secure) → white (SAFE top byte 0x80, like the green)
        1 => 0x8000_00FF,    // EL1 → blue
        _ => 0x80FF_0000,    // EL2 (expected) → green
    };
    // 2026-12-16, 5 Plus blue screen ROOT CAUSE (hypothesis under board
    // test): VP_DSP_BG bit 31 is DSP_BG_EN - with it set the VP outputs the
    // background colour INSTEAD of the layer mix (Rockchip uses it to blank a
    // port). This EL diagnostic always set bit 31 (0x800000FF), so every
    // window, routing and mixer fix behind it showed the same solid blue; the
    // 2026-11-03 "blue after re-plug" on the 5B was this write too. The EL
    // value is still computed for the log; the register gets black, BG off.
    let _ = dsp_bg;
    w(VP0_BASE + VP_DSP_BG, 0);
    // Linux: pre_scan_dly = bg_dly + hdisplay/2 - 1, from the SAME bg_dly
    // written to VP0_BG_MIX_CTRL below (was a hard-coded 999).
    w(
        VP0_BASE + VP_PRE_SCAN_HTIMING,
        ((VP0_BG_DLY_SET_MODE + t.hact / 2 - 1) << 16) | t.hsync,
    );
    w(VP0_BASE + VP_POST_DSP_HACT_INFO, (hact_st << 16) | hact_end);
    w(VP0_BASE + VP_POST_DSP_VACT_INFO, (vact_st << 16) | vact_end);
    w(
        VP0_BASE + VP_POST_SCL_FACTOR_YRGB,
        (POST_SCL_IDENTITY << 16) | POST_SCL_IDENTITY,
    );
    w(VP0_BASE + VP_POST_SCL_CTRL, 0);
    w(VP0_BASE + VP_DSP_CTRL, 0x0000_000F); // OUT_MODE AAAA, no standby, no LUT
    update(VP0_BASE + VP_CLK_CTRL, 0xf, 0x2); // dclk dividers (HDMI 8bpc, non-DSC)
                                              // DSP_IF_POL: FULL write of ONLY bit28 (IF_CTRL_REG_DONE_IMD), placed IMMEDIATELY
                                              // before DSP_IF_CTRL (as in the proven signal-present original) so the HDMI mux +
                                              // dividers commit immediately. All other DSP_IF_POL bits stay CLEAR — the HDMI sync
                                              // polarity is routed via VO1_GRF (phase 4). (Doing this as an RMW or far from
                                              // DSP_IF_CTRL dropped the link → "no signal" despite valid VOP timing.)
    w(DSP_IF_POL, IF_CTRL_REG_DONE_IMD);
    update(
        DSP_IF_CTRL,
        (0x3 << HDMI_EDP0_DCLK_DIV_SHIFT) | (0x3 << HDMI_EDP0_PIXCLK_DIV_SHIFT),
        (2 << HDMI_EDP0_DCLK_DIV_SHIFT) | (1 << HDMI_EDP0_PIXCLK_DIV_SHIFT),
    );
    w(VP0_BASE + VP_BCSH_CTRL, 0); // BCSH bypass (RGB passthrough)
    w(VP0_BASE + VP_BCSH_COLOR, 0);

    // ── PHASE 3 — set_plane / vop2_set_smart_win: Esmart0 window, vendor write order
    // (scale → axi → format → vir → mst → act/dsp/dsp_st → WIN_EN → csc → cfg_done). ──
    // Park Cluster0 (unused on this path).
    w(CLUSTER0_BASE + CLUSTER_WIN0_CTRL0, 0);
    w(CLUSTER0_BASE + CLUSTER_CTRL, 0);
    // scale: 1:1 (src==dst), no scaling — factor 0, SCL_CTRL datapath-on/mode-NONE.
    // CONTROL registers use HIWORD-masked writes (wm) — on RK3588 a plain write to these
    // has no effect. (This is THE bug: WIN_ENABLE was never actually set, so the window
    // was disabled in every config.) The DATA registers (factor/vir/mst/act/dsp/dsp_st)
    // are full 32-bit and use plain w().
    // ISOLATION: only WIN_ENABLE uses the masked write (the one register I'm certain is
    // hiword-masked, per the vendor's vop2_mask_write(REGION0_CTRL, EN_MASK, WIN_EN, 1)).
    // Everything else is reverted to its original (signal-present) form so the only change
    // vs the green builds is that WIN_ENABLE now actually gets set.
    // 2026-12-18: a 4K-class mode may be drawn at half size (`scaled`); the
    // window then reads `src` pixels per row and the scaler fills the mode.
    // DSP_INFO below stays the mode in both cases.
    let (src_w, src_h, scl_factor, scl_ctrl) = match &scaled {
        Some((sw, sh, sc)) => (*sw, *sh, sc.factor, sc.scl_ctrl),
        None => (t.hact, t.vact, 0, ESMART0_SCL_CTRL_IDENTITY),
    };
    w(ESMART0_REGION0_SCL_FACTOR_YRGB, scl_factor);
    w(ESMART0_REGION0_SCL_CTRL, scl_ctrl);
    w(ESMART0_CTRL1, ESMART0_CTRL1_AXI_IDS);
    update(ESMART0_AXI_CTRL, 1 << 1, 0);
    w(ESMART0_REGION0_CTRL, 0);
    w(ESMART0_REGION0_VIR, src_w);
    w(ESMART0_REGION0_YRGB_MST, fb_phys as u32);
    w(ESMART0_REGION0_ACT_INFO, ((src_h - 1) << 16) | (src_w - 1));
    w(
        ESMART0_REGION0_DSP_INFO,
        ((t.vact - 1) << 16) | (t.hact - 1),
    );
    w(ESMART0_REGION0_DSP_ST, 0);
    w(ESMART0_CTRL0, 0);
    // WIN_EN = 1 as a PLAIN write. Window registers are not write-masked on
    // RK3588 (Linux: cached RMW; vendor U-Boot enables with write_mask=false);
    // the earlier wm() left bit 16 = UV_SWAP set (readback 0x10001).
    w(ESMART0_REGION0_CTRL, 1);

    // (overlay routing now done EARLY in PHASE 1c — vendor order — so the window→VP0
    // mixer assignment is live, via OVL_CTRL bit28 immediate-commit, before this point.)

    // ── PHASE 3c — layer-mixer DELAY ALIGNMENT (vop2_post_config else-branch, the
    // step the vendor ALWAYS runs on non-vop3 RK3588 and we previously omitted). With
    // the Esmart0 window delay and VP0 background-mix delay at reset (0), the window's
    // pixel stream is misaligned against the mixer scan position → the layer is dropped
    // from the composite (absent on screen despite every other register being correct).
    //   SMART_DLY_NUM[7:0] = Esmart0 dly = 23; VP0_BG_MIX_CTRL[31:24] = bg_dly = 0x28.
    update(SMART_DLY_NUM, 0xFF, ESMART0_WIN_DLY);
    update(VP0_BG_MIX_CTRL, 0xFF << 24, VP0_BG_DLY_SET_MODE << 24);

    // Layer-mix alpha. CORRECTED 2026-12-16 after the source research: the
    // alpha-control word is control [9:0] + glb_alpha [23:16] (Linux
    // rockchip_vop2_reg.c, vendor U-Boot rockchip_vop2.c); the src factor uses
    // the vop2 enum where SRC_GLOBAL = 5. The previous 0xFF00_0180 put 0xFF in
    // undefined bits 31:24 = GLOBAL blend at alpha 0, so every mixed layer
    // vanished over the VP background (the blue screen). Linux's words for an
    // opaque layer (vop2_parse_alpha): src_color 0x00FF01A0, dst_color
    // 0x00FF0060, src_alpha 0x20, dst_alpha 0x74; HDR0_SRC_COLOR_CTRL = 0.
    // Esmart0 is now the bottom layer (no mixer); these cover any layer above.
    let mut mix = 0;
    while mix < 7 {
        let b = 0x0650 + mix * 0x10;
        w(b, 0x00FF_01A0);
        w(b + 4, 0x00FF_0060);
        w(b + 8, 0x0000_0020);
        w(b + 12, 0x0000_0074);
        mix += 1;
    }
    w(0x06C0, 0); // HDR0_SRC_COLOR_CTRL

    // (No layer-MIX writes — petabyt and the vendor U-Boot both leave the layer mixers at
    // their reset values; an enabled opaque window composites correctly without them.)

    // ── PHASE 4 — finalize: HDMI io-path + sync polarity + line-flag, then ONE commit
    // at the very end (matches the proven signal-present original; a mid-sequence
    // cfg_done committing the VP before the HDMI route/finalize dropped the link). ──
    init_hdmi0_io_path();
    grf_mask_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON0,
        HDMI_SYNC_POL_MASK,
        HDMI0_SYNC_POL_SHIFT,
        t.sync_pol,
    );
    update(
        SYS_VAR_FREQ_CTRL,
        (1 << RK3588_VP0_LINE_FLAG_OR_EN_SHIFT) | (1 << RK3588_VP0_ALMOST_FULL_OR_EN_SHIFT),
        (1 << RK3588_VP0_LINE_FLAG_OR_EN_SHIFT) | (1 << RK3588_VP0_ALMOST_FULL_OR_EN_SHIFT),
    );
    let line_flag = (vact_end & LINE_FLAG_NUM_MASK) | ((vact_end & LINE_FLAG_NUM_MASK) << 16);
    update(
        VP_LINE_FLAG,
        LINE_FLAG_NUM_MASK | (LINE_FLAG_NUM_MASK << 16),
        line_flag,
    );
    PRIMARY_SRC.store(
        match &scaled {
            Some((sw, sh, _)) => (*sw << 16) | *sh,
            None => 0,
        },
        core::sync::atomic::Ordering::Release,
    );
    cfg_done();
    scaled.is_some()
}

/// Enable Cluster0 as a real-time VIDEO overlay plane on z-layer 1 — composited ON
/// TOP of the Esmart0 UI plane (z0) that [`set_mode`] set up. Cluster windows are
/// RK3588's high-bandwidth pipelines (AFBC-capable) and are the correct plane for
/// streaming 4K video. This path uses a LINEAR decoded-frame buffer (`fb_phys`,
/// XRGB8888, stride = `w`*4). `(dst_x, dst_y)` positions the frame inside the VP
/// active region (active-relative; 0,0 = top-left, matching the Esmart0 plane); a
/// sub-region size shows the UI around a windowed video, full-size covers it. The UI
/// keeps rendering on z0. Call from the video pipeline on stream start; pair with
/// [`disable_cluster0_video`] on stop.
///
/// NOTE: the Cluster window's scanout was the BLACK-screen path before we moved the
/// primary plane to Esmart0; this video path is UART-unverified until the Esmart0 UI
/// is confirmed on hardware. AFBC (compressed video) is a later optimisation — set
/// CLUSTER_WIN0_AFBCD_* + CLUSTER_CTRL bit1 then.
pub fn enable_cluster0_video(fb_phys: usize, width: u32, height: u32, dst_x: u32, dst_y: u32) {
    // Cluster0-win0: linear, AFBC decoder bypassed.
    w(CLUSTER0_BASE + CLUSTER_WIN0_CTRL1, 0);
    w(
        CLUSTER0_BASE + CLUSTER_WIN0_CTRL2,
        (CLUSTER0_AXI_YRGB_ID << CLUSTER_AXI_YRGB_ID_SHIFT)
            | (CLUSTER0_AXI_UV_ID << CLUSTER_AXI_UV_ID_SHIFT),
    );
    w(CLUSTER0_BASE + CLUSTER_WIN0_AFBCD_CTRL, 0);
    w(CLUSTER0_BASE + CLUSTER_WIN0_SCL_FACTOR_YRGB, 0);
    crate::kernel::memory::dma_pa_assert(fb_phys as u64);
    w(CLUSTER0_BASE + CLUSTER_WIN0_YRGB_MST, fb_phys as u32);
    w(CLUSTER0_BASE + CLUSTER_WIN0_VIR, width); // stride in 4-byte words
    w(
        CLUSTER0_BASE + CLUSTER_WIN0_ACT_INFO,
        ((height - 1) << 16) | (width - 1),
    );
    w(
        CLUSTER0_BASE + CLUSTER_WIN0_DSP_INFO,
        ((height - 1) << 16) | (width - 1),
    );
    w(CLUSTER0_BASE + CLUSTER_WIN0_DSP_ST, (dst_y << 16) | dst_x);
    w(
        CLUSTER0_BASE + CLUSTER_WIN0_CTRL0,
        (WIN_FMT_XRGB8888 << WIN_FORMAT_SHIFT) | 0x1, // win_en + format
    );
    w(CLUSTER0_BASE + CLUSTER_CTRL, 0x1); // cluster_enable, afbc_enable=0

    // Cluster0 internal mix (win0 → layer stack), opaque GLOBAL alpha.
    const CLUSTER0_MIX: usize = 0x0610;
    w(CLUSTER0_MIX, 0x00FF_01A0);
    w(CLUSTER0_MIX + 4, 0x00FF_0060);
    w(CLUSTER0_MIX + 8, 0x0000_0020);
    w(CLUSTER0_MIX + 12, 0x0000_0074);

    // Overlay → VP0 now drives TWO z-layers: z0 = Esmart0 (UI, id 2), z1 = Cluster0
    // (video, id 0). Same mainline ordering as set_mode (vop2_setup_layer_mixer):
    // OVL_CTRL (immediate-commit) FIRST, then LAYER_SEL + the z1 mix, then PORT_SEL
    // LAST as the trigger — so the routing writes latch instead of sitting in shadow.
    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD | (1 << 0),
        OVL_PORT_MUX_REG_DONE_IMD,
    );

    // LAYER_SEL: z0=Esmart0(2), z1=Cluster0(0); unused z2..z7 = 0x5 (reserved).
    let mut layer_sel =
        (ESMART0_LAYER_SEL_ID & LAYER_SEL_MASK) | ((CLUSTER0_LAYER_SEL_ID & LAYER_SEL_MASK) << 4);
    let mut z = 2;
    while z < 8 {
        layer_sel |= 0x5 << (z * 4);
        z += 1;
    }
    w(OVL_LAYER_SEL, layer_sel); // 0x55555502

    // Layer-mix for z1 (Cluster video over z0 UI). The mix cell for a layer at
    // zpos=1 on VP0 is at offset (mixer_id + zpos - 1)*0x10 = 0 → MIX0 @ 0x650,
    // NOT MIX1 @ 0x660 (mainline vop2_setup_alpha). Opaque premultiplied GLOBAL
    // alpha (glb_alpha=0xFF, factor=SRC_FAC_ALPHA_SRC_GLOBAL=4) per vop2_parse_alpha;
    // these are the bit-layout-correct words (the earlier 0x00FF01A0 set decoded to
    // factor_mode=5, which is reserved/invalid).
    const MIX0_SRC_COLOR_CTRL: usize = 0x0650;
    w(MIX0_SRC_COLOR_CTRL, 0xFF00_0180); // src_color_ctrl
    w(MIX0_SRC_COLOR_CTRL + 4, 0xFF00_0060); // dst_color_ctrl
    w(MIX0_SRC_COLOR_CTRL + 8, 0x0000_0020); // src_alpha_ctrl
    w(MIX0_SRC_COLOR_CTRL + 12, 0x0000_0078); // dst_alpha_ctrl

    // PORT_SEL LAST: PORT0_MUX = nlayers-1 = 1 (VP0 owns 2 layers); VP1/VP2 = 8;
    // VP3 (last) = nr_mixers = 7 (vendor U-Boot terminates the cascade). → 0x7881.
    w(OVL_PORT_SEL, (7 << 12) | (8 << 8) | (8 << 4) | (1 << 0)); // 0x7881
    cfg_done();
}

/// Stop the Cluster0 video overlay and return VP0 to the single Esmart0 UI plane.
pub fn disable_cluster0_video() {
    w(CLUSTER0_BASE + CLUSTER_WIN0_CTRL0, 0);
    w(CLUSTER0_BASE + CLUSTER_CTRL, 0);
    // Back to one z-layer: z0 = Esmart0 (id 2), VP0 = 1 layer. Mainline ordering:
    // OVL_CTRL (immediate-commit) first, LAYER_SEL, PORT_SEL last (trigger).
    update(
        OVL_CTRL,
        OVL_PORT_MUX_REG_DONE_IMD | (1 << 0),
        OVL_PORT_MUX_REG_DONE_IMD,
    );
    let mut layer_sel = ESMART0_LAYER_SEL_ID & LAYER_SEL_MASK; // z0 → 2
    let mut z = 1;
    while z < 8 {
        layer_sel |= 0x5 << (z * 4);
        z += 1;
    }
    w(OVL_LAYER_SEL, layer_sel); // 0x55555552
    w(OVL_PORT_SEL, (7 << 12) | (8 << 8) | (8 << 4) | (0 << 0)); // 0x7880 (VP3=nr_mixers=7)
    cfg_done();
}

/// Wire VP0 → HDMI0 and the HDMI0 DDC/HPD io-path. These are rate- and
/// timing-INDEPENDENT routing writes (VP→HDMI mux, HDMITX0 enable, sync-pol via
/// VO1_GRF, DDC SCLIN/SDAIN, SOC_CON7 SET_HPD_PATH, VO1 GRANT_SEL, HDMI2.1 off,
/// compress/color format). Call this BEFORE the EDID read in the single-pass
/// bring-up so the DDC/I2C master can reach the monitor (which needs SCLIN/SDAIN
/// and the HPD path live) without first committing any VP timing. [`set_mode`]
/// also calls it as part of a full modeset; it is idempotent.
/// DDC + HPD routing ONLY (VO1_GRF SCLIN/SDAIN + SOC_CON7 SET_HPD_PATH +
/// VO1_CON9 grant) — no VOP2 register, no DSP_IF_EN mux, no sync polarity or
/// colour-format writes. Split out 2026-11-03 for the hotplug poller on an
/// INHERITED scanout: the full [`init_hdmi0_io_path`] forces the HDMI0 mux to
/// VP0, which re-routes the panel away from whatever video port U-Boot / the
/// skeleton is actually driving. Hiword-masked GRF writes, idempotent.
pub fn init_hdmi0_ddc_hpd_path() {
    grf_hiword_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON3,
        RK3588_SCLIN_MASK | RK3588_SDAIN_MASK | RK3588_MODE_MASK | RK3588_I2S_SEL_MASK,
        RK3588_SCLIN_MASK | RK3588_SDAIN_MASK | RK3588_MODE_MASK | RK3588_I2S_SEL_MASK,
    );
    grf_hiword_write(
        SYS_GRF_BASE,
        RK3588_GRF_SOC_CON7,
        RK3588_SET_HPD_PATH_MASK,
        RK3588_SET_HPD_PATH_MASK,
    );
    grf_hiword_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON9,
        RK3588_HDMI0_GRANT_SEL,
        RK3588_HDMI0_GRANT_SEL,
    );
}

pub fn init_hdmi0_io_path() {
    // Route VP0 → HDMI0: enable HDMI0, mux = VP0 (0).
    update(
        DSP_IF_EN,
        (1 << RK3588_HDMI0_EN_SHIFT) | (IF_MUX_MASK << RK3588_HDMI_EDP0_MUX_SHIFT),
        (1 << RK3588_HDMI0_EN_SHIFT) | (0 << RK3588_HDMI_EDP0_MUX_SHIFT),
    );
    grf_mask_write(
        VOP_GRF_BASE,
        RK3588_GRF_VOP_CON2,
        1,
        RK3588_GRF_HDMITX0_COMPRESS_MODE_SHIFT,
        0,
    );
    grf_mask_write(
        VOP_GRF_BASE,
        RK3588_GRF_VOP_CON2,
        1,
        RK3588_GRF_HDMITX0_ENABLE_SHIFT,
        1,
    );
    grf_mask_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON0,
        HDMI_SYNC_POL_MASK,
        HDMI0_SYNC_POL_SHIFT,
        0,
    );
    init_hdmi0_ddc_hpd_path();
    grf_hiword_write(VO1_GRF_BASE, RK3588_GRF_VO1_CON4, RK3588_HDMI21_MASK, 0);
    grf_hiword_write(
        VO1_GRF_BASE,
        RK3588_GRF_VO1_CON3,
        RK3588_COMPRESS_MODE_MASK | RK3588_COLOR_FORMAT_MASK | RK3588_COLOR_DEPTH_MASK,
        0,
    );
}

/// Convenience wrapper: drive the fixed CEA-861 1080p60 mode (fallback when no
/// EDID is readable).
pub fn set_mode_1080p60(fb_phys: usize) {
    set_mode(&T_1080P60, fb_phys);
}

/// Read back the RK3588 VOP2 state programmed by [`set_mode`].
pub fn probe_state_1080p60() -> ProbeState {
    let line0 = r(VP_LINE_FLAG);
    for _ in 0..400_000 {
        core::hint::spin_loop();
    }
    let line1 = r(VP_LINE_FLAG);

    ProbeState {
        cfg_done: r(REG_CFG_DONE),
        version_info: r(VERSION_INFO),
        dsp_if_en: r(DSP_IF_EN),
        dsp_if_ctrl: r(DSP_IF_CTRL),
        dsp_if_pol: r(DSP_IF_POL),
        vp_dsp_ctrl: r(VP0_BASE + VP_DSP_CTRL),
        vp_clk_ctrl: r(VP0_BASE + VP_CLK_CTRL),
        vp_htotal_hs_end: r(VP0_BASE + VP_DSP_HTOTAL_HS_END),
        vp_hact_st_end: r(VP0_BASE + VP_DSP_HACT_ST_END),
        vp_vtotal_vs_end: r(VP0_BASE + VP_DSP_VTOTAL_VS_END),
        vp_vact_st_end: r(VP0_BASE + VP_DSP_VACT_ST_END),
        vp_post_hact_info: r(VP0_BASE + VP_POST_DSP_HACT_INFO),
        vp_post_vact_info: r(VP0_BASE + VP_POST_DSP_VACT_INFO),
        cluster_win0_ctrl0: r(CLUSTER0_BASE + CLUSTER_WIN0_CTRL0),
        cluster_win0_yrgb_mst: r(CLUSTER0_BASE + CLUSTER_WIN0_YRGB_MST),
        cluster_win0_vir: r(CLUSTER0_BASE + CLUSTER_WIN0_VIR),
        cluster_win0_act_info: r(CLUSTER0_BASE + CLUSTER_WIN0_ACT_INFO),
        ovl_layer_sel: r(OVL_LAYER_SEL),
        ovl_port_sel: r(OVL_PORT_SEL),
        line0,
        line1,
    }
}
