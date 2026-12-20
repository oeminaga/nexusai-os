//! RK3588 **dw-hdmi-qp** HDMI-TX controller — 1080p60 HDMI bring-up.
//!
//! Ported from mainline `drivers/gpu/drm/bridge/synopsys/dw-hdmi-qp.c`
//! (`dw_hdmi_qp_bridge_atomic_enable` plus the AVI infoframe writer).  The hdptx
//! PHY is responsible for the TMDS clock/lane lock; this block selects HDMI/DVI
//! link mode, bypasses HDCP2, enables the video datapath, and schedules the AVI
//! + GCP packets for CEA VIC 16.
//!
//! Controller base `0xFDE8_0000`, 32-bit registers at byte offsets.
#![allow(dead_code)]

const HDMI_BASE: usize = 0xFDE8_0000;
// RK3588 SYS_GRF is at 0xFD58_C000 (DTB: rockchip,rk3588-sys-grf reg=0xfd58c000),
// NOT 0xFD58_0000. The wrong base external-aborts on read (HPD status) and the
// SET_HPD_PATH write to it silently no-ops, leaving the HPD/DDC path unrouted →
// the monitor NACKs EDID. This base feeds RK3588_GRF_SOC_STATUS1 (HPD) + SOC_CON7.
const SYS_GRF_BASE: usize = 0xFD58_C000;

const CORE_ID: usize = 0x0000;
const VER_NUMBER: usize = 0x0004;
const GLOBAL_SWRESET_REQUEST: usize = 0x0040;
const GLOBAL_SWDISABLE: usize = 0x0044;
const AVP_DATAPATH_PACKET_AUDIO_SWINIT_P: u32 = 1 << 10;
const CEC_SWDISABLE: u32 = 1 << 17;
const AVP_DATAPATH_PACKET_AUDIO_SWDISABLE: u32 = 1 << 10;
const AVP_DATAPATH_VIDEO_SWDISABLE: u32 = 1 << 6;
const CMU_STATUS: usize = 0x00b0;
const MAINUNIT_STATUS0: usize = 0x0180;
const RK3588_GRF_SOC_STATUS1: usize = 0x0384;
const RK3588_HDMI0_IHPD_PORT: u32 = 1 << 18;
// HDMI0 HPD level = GRF_SOC_STATUS1 **bit 16** — the constant and the decode
// live in the pure leaf `super::hdmi_hpd_level` (host-testable, single source
// of truth; see its header for the mainline BIT(16) + board-verified skeleton
// citations and the 2026-10-27 bit-19 regression note).
const VIDEO_INTERFACE_STATUS0: usize = 0x0814;
const AUDIO_INTERFACE_CONFIG0: usize = 0x0820;
const I2S_BPCUV_RCV_MSK: u32 = 1 << 12;
const I2S_BPCUV_RCV_DIS: u32 = 0;
const AUDIO_INTERFACE_CONTROL0: usize = 0x082c;
const AUDIO_FIFO_CLR_P: u32 = 1 << 0;
const AUDIO_INTERFACE_STATUS0: usize = 0x0834;
const VIDEO_MONITOR_STATUS0: usize = 0x0884;
const VIDEO_MONITOR_STATUS1: usize = 0x0888;
const VIDEO_MONITOR_STATUS2: usize = 0x088c;
const VIDEO_MONITOR_STATUS3: usize = 0x0890;
const HDCP2LOGIC_CONFIG0: usize = 0x08e0;
const HDCP2_BYPASS: u32 = 1 << 0;
const SCRAMB_CONFIG0: usize = 0x0960; // dw-hdmi-qp: 1 = TMDS scrambling on (>340 MHz)
const LINK_CONFIG0: usize = 0x0968;
const OPMODE_DVI: u32 = 1 << 4;
const PKTSCHED_PKT_CONFIG1: usize = 0x0a9c;
const PKTSCHED_PKT_EN: usize = 0x0aa8;
const PKTSCHED_AVI_FIELDRATE: u32 = 1 << 12;
const PKTSCHED_PKT_STATUS0: usize = 0x0ab4;
const PKTSCHED_PKT_STATUS1: usize = 0x0ab8;
const PKTSCHED_AVI_TX_EN: u32 = 1 << 13;
const PKTSCHED_GCP_TX_EN: u32 = 1 << 3;
const PKT_AVI_CONTENTS0: usize = 0x0be0;
const PKT_AVI_CONTENTS1: usize = 0x0be4;
const PKT_AVI_CONTENTS2: usize = 0x0be8;
const PKT_AVI_CONTENTS3: usize = 0x0bec;
const PKT_AVI_CONTENTS4: usize = 0x0bf0;
const PKT_AVI_CONTENTS5: usize = 0x0bf4;
const PKT_AVI_CONTENTS6: usize = 0x0bf8;
const PKT_AVI_CONTENTS7: usize = 0x0bfc;

// Controller reference-clock rate + mainunit interrupt masks. The reference
// (dwhdmiqp-core.c:1253-1255) writes these FIRST in its setup: it tells the QP
// controller the frequency of its own APB/system reference clock so its internal
// timers (TMDS-FIFO fill/drain cadence, scrambler/packet timebase) are defined.
// Left at 0 (our prior bug), the per-line FIFO re-latch phase is undefined vs the
// VOP pixel stream => window-independent horizontal SHEAR + FIFO-slip FLUTTER.
// Offsets verified against dwhdmiqp-core.h (0x80, 0x3014, 0x3024); value is the
// RK3588 vendor default ref_clk_rate (dwhdmiqp-core.c:1308).
const TIMER_BASE_CONFIG0: usize = 0x0080;
const MAINUNIT_0_INT_MASK_N: usize = 0x3014;
const MAINUNIT_1_INT_MASK_N: usize = 0x3024;
const HDMI_REF_CLK_RATE: u32 = 428_571_429;

#[derive(Clone, Copy)]
pub struct QpStatus {
    pub core_id: u32,
    pub version: u32,
    pub global_swdisable: u32,
    pub cmu_status: u32,
    pub mainunit_status0: u32,
    pub video_interface_status0: u32,
    pub audio_interface_status0: u32,
    pub video_monitor_status0: u32,
    pub video_monitor_status1: u32,
    pub video_monitor_status2: u32,
    pub video_monitor_status3: u32,
    pub link_config0: u32,
    pub pkt_en: u32,
    pub pkt_status0: u32,
    pub pkt_status1: u32,
    pub hpd_status1: u32,
}

/// One dw-hdmi-qp controller instance. 2026-12-16 (Orange Pi 5 Plus second
/// HDMI output): the RK3588 full die carries two identical controllers —
/// mainline `rk3588-base.dtsi` `hdmi0: hdmi@fde80000`, `rk3588-extra.dtsi`
/// `hdmi1: hdmi@fdea0000` — and `dw-hdmi-qp.c` programs both with the same
/// register sequence, so the sequences below take the instance. TX0 keeps the
/// exact addresses and write order of the 5B board-verified path; TX1 is
/// BOARD-UNVERIFIED.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ctl(usize);
/// HDMI TX0 (`hdmi@fde80000`).
pub const TX0: Ctl = Ctl(HDMI_BASE);
/// HDMI TX1 (`hdmi@fdea0000`, RK3588 full die only).
pub const TX1: Ctl = Ctl(0xFDEA_0000);

#[inline]
fn wb(base: usize, off: usize, val: u32) {
    unsafe { ((base + off) as *mut u32).write_volatile(val) }
}
#[inline]
fn rb(base: usize, off: usize) -> u32 {
    unsafe { ((base + off) as *const u32).read_volatile() }
}
fn modifyb(base: usize, off: usize, mask: u32, val: u32) {
    wb(base, off, (rb(base, off) & !mask) | (val & mask));
}
#[inline]
fn w(off: usize, val: u32) {
    wb(HDMI_BASE, off, val);
}
#[inline]
fn r(off: usize) -> u32 {
    rb(HDMI_BASE, off)
}

#[inline]
fn grf_r(off: usize) -> u32 {
    unsafe { ((SYS_GRF_BASE + off) as *const u32).read_volatile() }
}

/// Bring up the HDMI-TX for 1080p60 in DVI mode.
///
/// Prerequisite: the hdptx PHY is locked at 148.5 MHz and VOP2 VP0 is scanning
/// (see [`super::vop2_rk3588::set_mode_1080p60`]).
pub fn enable_dvi_1080p60() {
    super::cru_rk3588::enable_hdmitx0();
    enable_dvi_regs_only();
}

/// Bring up the HDMI-TX for 1080p60 in HDMI mode with AVI/GCP packets.
pub fn enable_hdmi_1080p60() {
    super::cru_rk3588::enable_hdmitx0();
    enable_hdmi_1080p60_regs_only();
}

/// Single bus read of the lowest controller register (`GLOBAL_SWDISABLE`,
/// offset 0x44). Used by the M1 probe to prove whether the controller's
/// register bus responds at all — if this returns, clocks/power/reset are OK
/// and any later stall is in the write sequence, not the bus.
pub fn probe_read_swdisable() -> u32 {
    r(GLOBAL_SWDISABLE)
}

pub fn read_hpd_status1() -> u32 {
    grf_r(RK3588_GRF_SOC_STATUS1)
}

/// True when the HDMI0 sink asserts HPD (GRF_SOC_STATUS1 bit 16 — the decode
/// itself lives in the pure leaf `super::hdmi_hpd_level`; bit 19 is NOT the
/// HPD level, see the dated note there).
pub fn hpd_level_int(status1: u32) -> bool {
    super::hdmi_hpd_level::hpd0_plugged(status1)
}

/// Whether the controller is currently scrambling TMDS (HDMI 2.0 rate),
/// read back from `SCRAMB_CONFIG0`. Used by the link-only hotplug re-assert on
/// an inherited (first-stage-driven) link, whose rate the kernel never learned.
pub fn link_scrambled() -> bool {
    super::hdmi_hpd_level::link_scrambled(r(SCRAMB_CONFIG0))
}

/// True when the HDMI1 sink asserts HPD: GRF_SOC_STATUS1 bit 24, mainline
/// `dw_hdmi_qp-rockchip.c` `RK3588_HDMI1_LEVEL_INT BIT(24)` (HDMI0's is bit 16,
/// read through `hdmi_hpd_level`). Only meaningful once the HDMI1 HPD pad is
/// muxed (`cru_rk3588::configure_hdmi1_tx_pins`) and SOC_CON7 bit13
/// (`RK3588_HPD_HDMI1_IO_EN_MASK`) is set. 2026-12-16, BOARD-UNVERIFIED.
pub fn hpd1_plugged() -> bool {
    grf_r(RK3588_GRF_SOC_STATUS1) & (1 << 24) != 0
}

pub fn ihpd_port(status1: u32) -> bool {
    status1 & RK3588_HDMI0_IHPD_PORT != 0
}

/// Raw register read at an arbitrary controller byte offset (M1 bring-up
/// diagnostics only). Lets the probe map which functional sub-blocks of the
/// controller respond on the APB bus vs. stall (no PREADY).
pub fn probe_reg(off: usize) -> u32 {
    r(off)
}

fn avi_words(vic: u8) -> [u32; 8] {
    let mut buffer = [0u8; 17];
    buffer[0] = 0x82; // AVI InfoFrame
    buffer[1] = 0x02; // Version 2
    buffer[2] = 0x0d; // 13-byte payload
                      // Picture aspect ratio (byte 5 bits[5:4]): 0b10 = 16:9 is only correct for the
                      // CEA 1080p VIC. For a NON-CEA mode (vic=0, e.g. native 1920x2160 which has no
                      // CEA code and an ~8:9 aspect), send "no data" (0) so the monitor relies on the
                      // actual sync timing instead of a wrong 16:9 hint — a wrong AVI VIC/aspect can
                      // make the monitor's input scaler mis-lock and wobble.
    buffer[5] = if vic == 16 { 0x20 } else { 0x00 };
    buffer[7] = vic; // CEA VIC (16 = 1920x1080p60; 0 = no CEA format / use timing)

    let mut sum = 0u8;
    for byte in &buffer[0..16] {
        sum = sum.wrapping_add(*byte);
    }
    buffer[3] = 0u8.wrapping_sub(sum);

    let mut words = [0u32; 8];
    words[0] = (buffer[1] as u32) << 8 | (buffer[2] as u32) << 16;
    let mut body = 3usize;
    for word in &mut words[1..] {
        let mut value = 0u32;
        for lane in 0..4 {
            if body < buffer.len() {
                value |= (buffer[body] as u32) << (lane * 8);
            }
            body += 1;
        }
        *word = value;
    }
    words
}

/// The controller register writes only (no CRU/clock work). Caller must have
/// already run [`super::cru_rk3588::enable_hdmitx0`].
pub fn enable_dvi_regs_only() {
    // Bypass HDCP2 so the link is not gated waiting for authentication.
    modifyb(HDMI_BASE, HDCP2LOGIC_CONFIG0, HDCP2_BYPASS, HDCP2_BYPASS);

    // DVI op-mode: valid video without HDMI infoframes/audio.
    modifyb(HDMI_BASE, LINK_CONFIG0, OPMODE_DVI, OPMODE_DVI);

    // Make sure no stale AVI/GCP packet scheduling is on (DVI sends none).
    modifyb(
        HDMI_BASE,
        PKTSCHED_PKT_EN,
        PKTSCHED_AVI_TX_EN | PKTSCHED_GCP_TX_EN,
        0,
    );
}

/// Standard Synopsys QP HDMI-mode programming for CEA 1080p60.
///
/// These writes intentionally avoid read-modify-write on deep QP sub-blocks:
/// early board bring-up proved GLOBAL reads can work while packet/link blocks
/// still hang if a clock/reset is missing. The sequence mirrors Linux's bridge
/// enable and AVI infoframe writer, plus explicit video-enable/audio-disable in
/// `GLOBAL_SWDISABLE`.
pub fn enable_hdmi_1080p60_regs_only() {
    enable_hdmi_regs_only(16, false); // 148.5 MHz < 340 → no scrambling
}

/// HDMI-mode controller programming with a caller-chosen AVI VIC. Pass 16 for
/// CEA 1080p60, or 0 for a non-CEA mode (e.g. native 1920x2160) so the AVI does
/// not falsely advertise a 1080p/16:9 format the monitor may try to lock onto.
pub fn enable_hdmi_regs_only(vic: u8, scramble: bool) {
    enable_hdmi_regs_only_on(TX0, vic, scramble)
}

pub fn enable_hdmi_regs_only_on(c: Ctl, vic: u8, scramble: bool) {
    let avi = avi_words(vic);

    // Reference dwhdmiqp-core.c:1253-1255 — establish the controller timebase
    // BEFORE anything else. Without TIMER_BASE_CONFIG0 the QP TMDS-FIFO/timer
    // cadence is undefined => per-line shear + flutter (the residual symptom).
    wb(c.0, MAINUNIT_0_INT_MASK_N, 0);
    wb(c.0, MAINUNIT_1_INT_MASK_N, 0);
    wb(c.0, TIMER_BASE_CONFIG0, HDMI_REF_CLK_RATE);

    wb(
        c.0,
        GLOBAL_SWRESET_REQUEST,
        AVP_DATAPATH_PACKET_AUDIO_SWINIT_P,
    );
    wb(
        c.0,
        GLOBAL_SWDISABLE,
        CEC_SWDISABLE | AVP_DATAPATH_PACKET_AUDIO_SWDISABLE,
    );
    wb(c.0, AUDIO_INTERFACE_CONTROL0, AUDIO_FIFO_CLR_P);
    wb(
        c.0,
        AUDIO_INTERFACE_CONFIG0,
        I2S_BPCUV_RCV_DIS & I2S_BPCUV_RCV_MSK,
    );
    wb(c.0, HDCP2LOGIC_CONFIG0, HDCP2_BYPASS);
    wb(c.0, LINK_CONFIG0, 0);
    // TMDS scrambler: ON for HDMI-2.0 rates > 340 MHz (4K@60), OFF otherwise.
    // Mirrors dw_hdmi_qp_setup's `hdmi_writel(scramble, SCRAMB_CONFIG0)`. Must
    // agree with the sink SCDC Scrambling_Enable (set in scdc_force_tmds) and the
    // PHY HIGHBR lane topology, or the link is invalid → black screen / no signal.
    wb(c.0, SCRAMB_CONFIG0, if scramble { 1 } else { 0 });
    wb(c.0, PKTSCHED_PKT_EN, 0);
    wb(c.0, PKT_AVI_CONTENTS0, avi[0]);
    wb(c.0, PKT_AVI_CONTENTS1, avi[1]);
    wb(c.0, PKT_AVI_CONTENTS2, avi[2]);
    wb(c.0, PKT_AVI_CONTENTS3, avi[3]);
    wb(c.0, PKT_AVI_CONTENTS4, avi[4]);
    wb(c.0, PKT_AVI_CONTENTS5, avi[5]);
    wb(c.0, PKT_AVI_CONTENTS6, avi[6]);
    wb(c.0, PKT_AVI_CONTENTS7, avi[7]);
    wb(c.0, PKTSCHED_PKT_CONFIG1, 0);
    wb(
        c.0,
        PKTSCHED_PKT_EN,
        PKTSCHED_AVI_TX_EN | PKTSCHED_GCP_TX_EN,
    );
}

pub fn read_status() -> QpStatus {
    read_status_on(TX0)
}

pub fn read_status_on(c: Ctl) -> QpStatus {
    QpStatus {
        core_id: rb(c.0, CORE_ID),
        version: rb(c.0, VER_NUMBER),
        global_swdisable: rb(c.0, GLOBAL_SWDISABLE),
        cmu_status: rb(c.0, CMU_STATUS),
        mainunit_status0: rb(c.0, MAINUNIT_STATUS0),
        video_interface_status0: rb(c.0, VIDEO_INTERFACE_STATUS0),
        audio_interface_status0: rb(c.0, AUDIO_INTERFACE_STATUS0),
        video_monitor_status0: rb(c.0, VIDEO_MONITOR_STATUS0),
        video_monitor_status1: rb(c.0, VIDEO_MONITOR_STATUS1),
        video_monitor_status2: rb(c.0, VIDEO_MONITOR_STATUS2),
        video_monitor_status3: rb(c.0, VIDEO_MONITOR_STATUS3),
        link_config0: rb(c.0, LINK_CONFIG0),
        pkt_en: rb(c.0, PKTSCHED_PKT_EN),
        pkt_status0: rb(c.0, PKTSCHED_PKT_STATUS0),
        pkt_status1: rb(c.0, PKTSCHED_PKT_STATUS1),
        hpd_status1: 0xffff_ffff,
    }
}

pub fn dvi_write_stage_name(stage: u32) -> Option<&'static str> {
    match stage {
        1 => Some("GLOBAL_SWRESET_REQUEST audio datapath init"),
        2 => Some("GLOBAL_SWDISABLE video on, audio/CEC off"),
        3 => Some("AUDIO_INTERFACE_CONTROL0 FIFO clear"),
        4 => Some("AUDIO_INTERFACE_CONFIG0 bpcuv disable"),
        5 => Some("HDCP2LOGIC_CONFIG0.HDCP2_BYPASS"),
        6 => Some("LINK_CONFIG0.OPMODE_DVI"),
        7 => Some("PKTSCHED_PKT_EN disable packets"),
        8 => Some("LINK_CONFIG0 HDMI mode"),
        9 => Some("PKT_AVI_CONTENTS0 header"),
        10 => Some("PKT_AVI_CONTENTS1 checksum/aspect"),
        11 => Some("PKT_AVI_CONTENTS2 VIC 16"),
        12 => Some("PKT_AVI_CONTENTS3-7 zero"),
        13 => Some("PKTSCHED_PKT_CONFIG1 AVI field-rate clear"),
        14 => Some("PKTSCHED_PKT_EN AVI/GCP enable"),
        15 => Some("complete DVI-mode register sequence"),
        16 => Some("complete HDMI-mode AVI/GCP register sequence"),
        _ => None,
    }
}

pub fn dvi_boot_stage_count() -> u32 {
    7
}

pub fn hdmi_experiment_stage_count() -> u32 {
    16
}

/// Write one HDMI-QP DVI-mode stage without first reading the target sub-block.
///
/// Early RK3588 bring-up showed that `GLOBAL_SWDISABLE` is readable, while
/// read-modify-write accesses to deeper QP blocks can stall. This helper is for
/// manual UART-breadcrumbed experiments only: callers should invoke one stage at
/// a time so a stalled MMIO write identifies the missing clock/reset domain.
pub fn write_dvi_stage_no_read(stage: u32) -> bool {
    let avi = avi_words(16);

    match stage {
        1 => w(GLOBAL_SWRESET_REQUEST, AVP_DATAPATH_PACKET_AUDIO_SWINIT_P),
        2 => w(
            GLOBAL_SWDISABLE,
            CEC_SWDISABLE | AVP_DATAPATH_PACKET_AUDIO_SWDISABLE,
        ),
        3 => w(AUDIO_INTERFACE_CONTROL0, AUDIO_FIFO_CLR_P),
        4 => w(
            AUDIO_INTERFACE_CONFIG0,
            I2S_BPCUV_RCV_DIS & I2S_BPCUV_RCV_MSK,
        ),
        5 => w(HDCP2LOGIC_CONFIG0, HDCP2_BYPASS),
        6 => w(LINK_CONFIG0, OPMODE_DVI),
        7 => w(PKTSCHED_PKT_EN, 0),
        8 => w(LINK_CONFIG0, 0),
        9 => w(PKT_AVI_CONTENTS0, avi[0]),
        10 => w(PKT_AVI_CONTENTS1, avi[1]),
        11 => w(PKT_AVI_CONTENTS2, avi[2]),
        12 => {
            w(PKT_AVI_CONTENTS3, avi[3]);
            w(PKT_AVI_CONTENTS4, avi[4]);
            w(PKT_AVI_CONTENTS5, avi[5]);
            w(PKT_AVI_CONTENTS6, avi[6]);
            w(PKT_AVI_CONTENTS7, avi[7]);
        }
        13 => w(PKTSCHED_PKT_CONFIG1, 0),
        14 => w(PKTSCHED_PKT_EN, PKTSCHED_AVI_TX_EN | PKTSCHED_GCP_TX_EN),
        15 => enable_dvi_regs_only(),
        16 => enable_hdmi_1080p60_regs_only(),
        _ => return false,
    }
    true
}

// ── EDID / DDC ───────────────────────────────────────────────────────────────
// Read the monitor's EDID over the dw-hdmi-qp I2C master and parse the preferred
// detailed-timing descriptor, so the kernel can drive the monitor's NATIVE mode
// instead of hardcoding 1080p (the root cause of the shear: this panel is native
// 1920x2160). Bare-metal poll-based port of dw_hdmi_qp_i2c_read
// (dwhdmiqp-core.c:535-589) + the VESA E-EDID DTD layout (byte 54).

const I2CM_CONTROL0: usize = 0x00ec;
const I2CM_IF_CTRL0: usize = 0x00f4; // INTERFACE_CONTROL0: SLVADDR/ADDR/WR_MASK/FM_EN
const I2CM_IF_CTRL1: usize = 0x00f8; // INTERFACE_CONTROL1: SEG_ADDR/SEG_PTR
const I2CM_FM_SCL_CONFIG0: usize = 0x00e4;
const I2CM_RDDATA_0_3: usize = 0x010c;
const MU1_INT_STATUS: usize = 0x3020;
const MU1_INT_CLEAR: usize = 0x3028;
// MAINUNIT_1_INT_MASK_N (0x3024) is reused as the per-xfer I2CM unmask.

const FIELD_ADDR: u32 = 0xff000; // byteaddr << 12
const FIELD_SLVADDR: u32 = 0xfe0; // slaveaddr << 5
const I2CM_WR_MASK: u32 = 0x1e;
const I2CM_FM_READ: u32 = 0x4; // BIT(2)
const I2CM_EXT_READ: u32 = 0x10; // BIT(4)
const I2CM_FM_EN: u32 = 0x1; // BIT(0)
const SEG_ADDR_MASK: u32 = 0x7f;
const SEG_PTR_MASK: u32 = 0x7f80;
const I2CM_OP_DONE: u32 = 0x1; // MAINUNIT_1 BIT(0)
const I2CM_NACK_RCVD: u32 = 0x4; // MAINUNIT_1 BIT(2)
const DDC_EDID_ADDR: u32 = 0x50;
const DDC_SEGMENT_ADDR: u32 = 0x30;
// SCDC (HDMI 2.0 Status & Control Data Channel) — separate I2C slave 0x54.
const I2CM_WRDATA_0_3: usize = 0x00fc; // INTERFACE_WRDATA_0_3 (0x100 is WRDATA_4_7!)
const I2CM_FM_WRITE: u32 = 0x2; // BIT(1) in WR_MASK (FM_READ is BIT(2))
const SCDC_SLAVE_ADDR: u32 = 0x54;
const SCDC_SOURCE_VERSION: u8 = 0x02; // SCDC source version (write 1 for HDMI 2.0)
const SCDC_TMDS_CONFIG: u8 = 0x20; // bit0 = Scrambling_Enable, bit1 = TMDS_Bit_Clock_Ratio (1=1/40)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdcErr {
    Timeout,
    Nack,
}

/// One-time I2C-master init (dwhdmiqp-core.c:1251-1264).
pub fn i2cm_init_hw() {
    i2cm_init_hw_on(TX0)
}

pub fn i2cm_init_hw_on(c: Ctl) {
    wb(c.0, MAINUNIT_0_INT_MASK_N, 0);
    wb(c.0, MAINUNIT_1_INT_MASK_N, 0);
    wb(c.0, TIMER_BASE_CONFIG0, HDMI_REF_CLK_RATE);
    wb(c.0, I2CM_CONTROL0, 0x01); // software reset
    wb(c.0, I2CM_FM_SCL_CONFIG0, 0x085c_085c);
    modifyb(c.0, I2CM_IF_CTRL0, I2CM_FM_EN, 0); // keep FM_EN clear
    wb(c.0, MU1_INT_CLEAR, I2CM_OP_DONE | I2CM_NACK_RCVD);
}

// HARDWARE-CRITICAL: the QP latched status (0x3020) only reflects OP_DONE/NACK
// while MAINUNIT_1_INT_MASK_N (0x3024) is unmuted; the reference unmutes per-xfer
// (dwhdmiqp-core.c:663-665) and re-mutes after (:702-703). Polling a masked
// status would hang forever.
fn i2cm_begin() {
    i2cm_begin_on(TX0)
}

fn i2cm_begin_on(c: Ctl) {
    wb(c.0, MAINUNIT_1_INT_MASK_N, I2CM_OP_DONE | I2CM_NACK_RCVD);
}
fn i2cm_end() {
    i2cm_end_on(TX0)
}

fn i2cm_end_on(c: Ctl) {
    wb(c.0, MAINUNIT_1_INT_MASK_N, 0);
}

fn i2cm_poll_byte() -> Result<u8, DdcErr> {
    i2cm_poll_byte_on(TX0)
}

fn i2cm_poll_byte_on(c: Ctl) -> Result<u8, DdcErr> {
    let mut i = 0u32;
    loop {
        let s = rb(c.0, MU1_INT_STATUS) & (I2CM_OP_DONE | I2CM_NACK_RCVD);
        if s & I2CM_OP_DONE != 0 {
            let b = (rb(c.0, I2CM_RDDATA_0_3) & 0xff) as u8;
            wb(c.0, MU1_INT_CLEAR, I2CM_OP_DONE | I2CM_NACK_RCVD);
            return Ok(b);
        }
        if s & I2CM_NACK_RCVD != 0 {
            wb(c.0, MU1_INT_CLEAR, I2CM_OP_DONE | I2CM_NACK_RCVD);
            wb(c.0, I2CM_CONTROL0, 0x01); // reset I2CM on error
            return Err(DdcErr::Nack);
        }
        i += 1;
        if i > 2_000_000 {
            wb(c.0, I2CM_CONTROL0, 0x01); // reset on timeout
            return Err(DdcErr::Timeout);
        }
        core::hint::spin_loop();
    }
}

/// Read one 128-byte EDID block. Blocks 0 and 1 (the first 256 bytes) live at
/// byte offset `128*block` of the EDID slave (0x50) and are read with a plain
/// FM_READ — `I2CM_ADDR` is an 8-bit byte address (0..255), so block 1 is just
/// offset 128..255. Only blocks ≥ 2 (EDID > 256 bytes) need an E-DDC segment
/// (EXT_READ). The previous code used EXT_READ + `SEG_PTR=block<<7` for block 1,
/// which is wrong addressing (block 1 is NOT a separate segment — it is offset
/// 128 of segment 0) and NACKed on real sinks, so the CEA extension never read.
pub fn ddc_read_block(block: u8, buf: &mut [u8; 128]) -> Result<(), DdcErr> {
    ddc_read_block_on(TX0, block, buf)
}

pub fn ddc_read_block_on(c: Ctl, block: u8, buf: &mut [u8; 128]) -> Result<(), DdcErr> {
    i2cm_begin_on(c);
    let res = (|| -> Result<(), DdcErr> {
        let ext_segment = block >= 2;
        if ext_segment {
            modifyb(c.0, I2CM_IF_CTRL1, SEG_ADDR_MASK, DDC_SEGMENT_ADDR);
            modifyb(c.0, I2CM_IF_CTRL1, SEG_PTR_MASK, ((block >> 1) as u32) << 7);
        }
        modifyb(c.0, I2CM_IF_CTRL0, FIELD_SLVADDR, DDC_EDID_ADDR << 5);
        let trig = if ext_segment {
            I2CM_EXT_READ
        } else {
            I2CM_FM_READ
        };
        let base = (block as u32 & 1) * 128; // byte offset within the 256B segment
        for i in 0..128u32 {
            modifyb(c.0, I2CM_IF_CTRL0, FIELD_ADDR, (base + i) << 12);
            modifyb(c.0, I2CM_IF_CTRL0, I2CM_WR_MASK, trig);
            buf[i as usize] = i2cm_poll_byte_on(c)?;
            modifyb(c.0, I2CM_IF_CTRL0, I2CM_WR_MASK, 0);
        }
        Ok(())
    })();
    i2cm_end_on(c);
    res
}

/// Read the EDID. Block 0 (which carries the preferred detailed timing at byte
/// 54) MUST succeed; the CEA extension (block 1) is best-effort — some monitors
/// NACK the E-DDC segment read, but we don't need it for the preferred mode, so
/// a block-1 failure is NOT fatal.
pub fn ddc_read_edid(out: &mut [u8; 256]) -> Result<usize, DdcErr> {
    ddc_read_edid_on(TX0, out)
}

pub fn ddc_read_edid_on(c: Ctl, out: &mut [u8; 256]) -> Result<usize, DdcErr> {
    let mut b0 = [0u8; 128];
    ddc_read_block_on(c, 0, &mut b0)?;
    out[..128].copy_from_slice(&b0);
    if b0[126] == 0 {
        return Ok(128);
    }
    let mut b1 = [0u8; 128];
    match ddc_read_block_on(c, 1, &mut b1) {
        Ok(()) => {
            out[128..256].copy_from_slice(&b1);
            Ok(256)
        }
        Err(_) => Ok(128), // block 0 alone has the preferred DTD
    }
}

/// Read one SCDC register from the sink (I2C slave 0x54, FM_READ at `reg`).
/// `Err(Nack)` means the sink has no SCDC (HDMI 1.4 — TMDS ratio fixed at 1/10).
pub fn scdc_read(reg: u8) -> Result<u8, DdcErr> {
    scdc_read_on(TX0, reg)
}

pub fn scdc_read_on(c: Ctl, reg: u8) -> Result<u8, DdcErr> {
    i2cm_begin_on(c);
    let res = (|| -> Result<u8, DdcErr> {
        modifyb(c.0, I2CM_IF_CTRL0, FIELD_SLVADDR, SCDC_SLAVE_ADDR << 5);
        modifyb(c.0, I2CM_IF_CTRL0, FIELD_ADDR, (reg as u32) << 12);
        modifyb(c.0, I2CM_IF_CTRL0, I2CM_WR_MASK, I2CM_FM_READ);
        let v = i2cm_poll_byte_on(c)?;
        modifyb(c.0, I2CM_IF_CTRL0, I2CM_WR_MASK, 0);
        Ok(v)
    })();
    i2cm_end_on(c);
    res
}

/// Write one SCDC register (I2C slave 0x54). Mirrors dw_hdmi_i2c_write: load
/// WRDATA, set the register address in ADDR, trigger FM_WRITE, wait OP_DONE.
pub fn scdc_write(reg: u8, val: u8) -> Result<(), DdcErr> {
    scdc_write_on(TX0, reg, val)
}

pub fn scdc_write_on(c: Ctl, reg: u8, val: u8) -> Result<(), DdcErr> {
    i2cm_begin_on(c);
    let res = (|| -> Result<(), DdcErr> {
        modifyb(c.0, I2CM_IF_CTRL0, FIELD_SLVADDR, SCDC_SLAVE_ADDR << 5);
        wb(c.0, I2CM_WRDATA_0_3, val as u32);
        modifyb(c.0, I2CM_IF_CTRL0, FIELD_ADDR, (reg as u32) << 12);
        modifyb(c.0, I2CM_IF_CTRL0, I2CM_WR_MASK, I2CM_FM_WRITE);
        i2cm_poll_byte_on(c)?; // waits OP_DONE/NACK; RDDATA is don't-care for a write
        modifyb(c.0, I2CM_IF_CTRL0, I2CM_WR_MASK, 0);
        Ok(())
    })();
    i2cm_end_on(c);
    res
}

/// SCDC TMDS-config state captured around the force-low write.
pub struct ScdcTmds {
    pub supported: bool,
    pub before: u8,
    pub after: u8,
    /// Result of the SCDC_TMDS_CONFIG write: 0 = OK, 1 = NACK, 2 = timeout.
    pub wr: u8,
}

/// For a ≤340 MHz TMDS mode, force the sink's SCDC TMDS_Bit_Clock_Ratio to 1/10
/// and Scrambling off (SCDC_TMDS_CONFIG = 0x00) — exactly as mainline
/// dw_hdmi_qp_setup does when `mtmdsclock ≤ HDMI14_MAX_TMDSCLK` (≤340 MHz).
///
/// A sink left in the 1/40 high-clock-ratio state by a prior >340 MHz (4K@60)
/// mode recovers our 277.25 MHz TMDS at the wrong character-clock ratio → the
/// active pixels slip a constant fraction per line and the sink PLL never cleanly
/// locks → precisely the crawling/wobbling shear. This is a SINK-side register,
/// invisible to any VOP2/PHY register comparison. No-op (`supported=false`) when
/// the sink NACKs SCDC (HDMI 1.4: the ratio is fixed at 1/10 in hardware).
pub fn scdc_force_tmds(highbr: bool) -> ScdcTmds {
    scdc_force_tmds_on(TX0, highbr)
}

pub fn scdc_force_tmds_on(c: Ctl, highbr: bool) -> ScdcTmds {
    // Make sure the I2C master is initialised (the modeset may have reset blocks).
    i2cm_init_hw_on(c);
    match scdc_read_on(c, SCDC_TMDS_CONFIG) {
        Ok(before) => {
            let target = if highbr { 0x03 } else { 0x00 };
            if highbr {
                // HDMI 2.0 (>340 MHz, e.g. 4K@60): announce source SCDC v1, then
                // set TMDS_Bit_Clock_Ratio=1/40 (bit1) + Scrambling_Enable (bit0).
                // Must agree with SCRAMB_CONFIG0=1 and the PHY HIGHBR lanes.
                let _ = scdc_write_on(c, SCDC_SOURCE_VERSION, 1);
            }
            let wr = match scdc_write_on(c, SCDC_TMDS_CONFIG, target) {
                Ok(()) => 0u8,
                Err(DdcErr::Nack) => 1,
                Err(DdcErr::Timeout) => 2,
            };
            let after = scdc_read_on(c, SCDC_TMDS_CONFIG).unwrap_or(0xff);
            ScdcTmds {
                supported: true,
                before,
                after,
                wr,
            }
        }
        Err(_) => ScdcTmds {
            supported: false,
            before: 0,
            after: 0,
            wr: 2,
        },
    }
}

/// Sink HDMI capability class, derived from the CEA-861 extension VSDBs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdmiVersion {
    /// No HDMI VSDB → DVI / HDMI 1.0–1.2: TMDS ≤ 165 MHz, no scrambling/SCDC.
    Dvi,
    /// HDMI LLC VSDB present (OUI 00-0C-03) → HDMI 1.3/1.4: TMDS ≤ 340 MHz, no
    /// scrambling (1/10 ratio fixed in hardware).
    Hdmi14,
    /// HDMI-Forum HF-VSDB present (OUI C4-5D-D8) → HDMI 2.0+: TMDS up to 600 MHz,
    /// scrambling + 1/40 ratio above 340 MHz (gated on SCDC_Present).
    Hdmi20,
}

/// Sink HDMI capabilities parsed from the EDID CEA-861 extension block.
#[derive(Debug, Clone, Copy)]
pub struct HdmiCaps {
    pub version: HdmiVersion,
    /// Sink's maximum TMDS clock in kHz (limits which modes we may drive).
    pub max_tmds_khz: u32,
    /// Sink advertises SCDC (the real "scrambling/1-40 ratio allowed" flag).
    pub scdc_present: bool,
    /// A CEA-861 extension block was found and parsed (false ⇒ caps are inferred).
    pub has_cea_ext: bool,
}

/// Parse the sink's HDMI version + limits from the EDID CEA-861 extension (block 1).
///
/// Walks the CEA Data-Block Collection for the two Vendor-Specific Data Blocks:
///   * HDMI LLC VSDB, IEEE OUI 00-0C-03 → HDMI 1.4+; byte 7 = Max_TMDS_Clock/5MHz.
///   * HDMI-Forum HF-VSDB, IEEE OUI C4-5D-D8 → HDMI 2.0+; byte 5 =
///     Max_TMDS_Character_Rate/5MHz, byte 6 bit7 = SCDC_Present.
/// Neither block present (or no CEA extension) ⇒ DVI / HDMI 1.0, capped at the
/// 165 MHz DVI single-link TMDS limit with no scrambling. The OUI bytes are stored
/// little-endian in the VSDB body, so 00-0C-03 reads back as 0x000C03.
pub fn parse_hdmi_caps(edid: &[u8; 256]) -> HdmiCaps {
    // 2026-12-17: the walk lives in the pure leaf `edid_modes::sink_caps`
    // (host-tested), which also reads the HF-SCDB (extended tag 0x79).
    let c = super::edid_modes::sink_caps(edid);
    HdmiCaps {
        version: match c.version {
            20 => HdmiVersion::Hdmi20,
            14 => HdmiVersion::Hdmi14,
            _ => HdmiVersion::Dvi,
        },
        max_tmds_khz: c.max_tmds_khz,
        scdc_present: c.scdc_present,
        has_cea_ext: c.has_cea_ext,
    }
}

/// Parsed detailed-timing descriptor.
#[derive(Debug, Clone, Copy)]
pub struct Dtd {
    pub pixclk_khz: u32,
    pub hact: u32,
    pub htotal: u32,
    pub hsync_start: u32,
    pub hsync_end: u32,
    pub vact: u32,
    pub vtotal: u32,
    pub vsync_start: u32,
    pub vsync_end: u32,
    /// DTD sync polarity (from the features byte, offset 17). For digital separate
    /// sync these are the real H/V sync polarities the panel expects.
    pub hsync_pos: bool,
    pub vsync_pos: bool,
}

/// Parse the preferred (first) detailed-timing descriptor at EDID byte 54
/// (VESA E-EDID: the first DTD is the preferred/native timing).
pub fn edid_preferred_dtd(edid: &[u8; 128]) -> Option<Dtd> {
    if edid[0..8] != [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00] {
        return None;
    }
    let b = 54usize;
    let pclk10 = (edid[b] as u32) | ((edid[b + 1] as u32) << 8);
    if pclk10 == 0 {
        return None; // monitor descriptor, not a DTD
    }
    let hact = (edid[b + 2] as u32) | (((edid[b + 4] as u32) >> 4) << 8);
    let hblank = (edid[b + 3] as u32) | (((edid[b + 4] as u32) & 0xf) << 8);
    let vact = (edid[b + 5] as u32) | (((edid[b + 7] as u32) >> 4) << 8);
    let vblank = (edid[b + 6] as u32) | (((edid[b + 7] as u32) & 0xf) << 8);
    let hfp = (edid[b + 8] as u32) | (((edid[b + 11] as u32) >> 6) << 8);
    let hsw = (edid[b + 9] as u32) | ((((edid[b + 11] as u32) >> 4) & 0x3) << 8);
    let vfp = ((edid[b + 10] as u32) >> 4) | ((((edid[b + 11] as u32) >> 2) & 0x3) << 4);
    let vsw = ((edid[b + 10] as u32) & 0xf) | (((edid[b + 11] as u32) & 0x3) << 4);
    // Features/flags byte (DTD offset 17). For "digital separate sync"
    // (bits[4:3]==0b11): bit 2 = vsync polarity (1=positive), bit 1 = hsync
    // polarity (1=positive). The HDMI sync polarity MUST be driven from this — a
    // wrong vsync edge makes the monitor's sync separator lock to the wrong edge
    // and the recovered frame boundary slowly crawls (the residual moving shear).
    let flags = edid[b + 17] as u32;
    let digital_separate = (flags >> 3) & 0x3 == 0x3;
    let (hsync_pos, vsync_pos) = if digital_separate {
        ((flags >> 1) & 1 == 1, (flags >> 2) & 1 == 1)
    } else {
        // Non-digital-separate sync is not expected for an HDMI DTD; fall back to
        // CVT-RB-typical hsync+/vsync- so we still drive a sane polarity.
        (true, false)
    };
    Some(Dtd {
        pixclk_khz: pclk10 * 10,
        hact,
        htotal: hact + hblank,
        hsync_start: hact + hfp,
        hsync_end: hact + hfp + hsw,
        vact,
        vtotal: vact + vblank,
        vsync_start: vact + vfp,
        vsync_end: vact + vfp + vsw,
        hsync_pos,
        vsync_pos,
    })
}
