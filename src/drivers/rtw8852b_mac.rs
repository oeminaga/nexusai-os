// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852BE (rtw89, AX gen) MAC bring-up after the firmware is running:
//! everything `rtw89_mac_init` does past `partial_init` (FWDL, owned by
//! `wifi_rtl8852be_fwdl.rs`), plus the station-port part of
//! `rtw89_mac_vif_init`.
//!
//! Ported from Linux `drivers/net/wireless/realtek/rtw89/mac.c`, `fw.c`,
//! `cam.c` (master, 2026-12) for chip RTL8852B on PCIe, quota mode SCC,
//! one station port (port 0, macid 0, band 0).  Function names keep the C
//! names; register names are the C names from `rtw89_reg.rs` (generated
//! from `reg.h`/`mac.h` by `tools/rtw89_tables_to_rust.py`).
//!
//! VERBATIM (8852B/PCIe/SCC branch of each C function):
//!   enable_bb_rf (rtw8852b_common.c), sys_init_ax (dmac/cmac/chip func_en),
//!   dle_init (SCC quota: wde_size7/ple_size6, wde_qt7, ple_qt18/qt58),
//!   hfc_init (chcfg/pubcfg/prec pcie, POH), sta_sch, mpdu_proc, sec_eng,
//!   cmac_init band 0 (scheduler, addr_cam, rx_fltr, cca, nav, spatial reuse,
//!   tmac, trxptcl, rmac incl. BA-CAM reset, cmac_com, ptcl, cmac_dma),
//!   err_imr_ctrl, set_host_rpr, dmac/cmac table init, and the H2C payloads
//!   macid_pause (v0), role_maintain, join_info (v0), addr cam (v0) and
//!   default CMAC table.
//! SIMPLIFIED (marked `SIMPLIFIED` at the site):
//!   * enable_imr_ax is skipped: no MAC interrupt handling exists yet, the
//!     driver polls.  err_imr_ctrl(true) is still written as in C.
//!   * hfc_upd_ch_info / hfc_upd_mix_info only READ back page counters for
//!     the driver's own TX accounting; they are not done here.
//!   * port_update: every step of `rtw89_mac_port_update` since
//!     2026-12-20 (until then only the port-cfg bits; beacon interval,
//!     DTIM, HIQ, TBTT, BSS colour and MBSSID were left at reset values,
//!     so the MAC's TBTT timing never followed the AP's beacon interval).
//!     Left out, and why that is the same result for one station port:
//!     `rtw89_mac_bcn_drop` (AP mode only), the 8852A-only TBTT backup,
//!     and `rtw89_mac_port_tsf_resync_all` (returns at once without an AP
//!     interface).
//!   * feat_init is a no-op on 8852B (BA-CAM V0) and is not ported.
//! Board-unverified: nothing here has run on silicon.

use super::rtw89_io::{field_prep, H2c, Io, IoExt, Timeout};
use super::rtw89_reg::*;

/// Why MAC init stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacError {
    /// `rtw89_mac_check_mac_en` failed (DMAC or CMAC0 not powered).
    NotEnabled(&'static str),
    /// A hardware poll timed out.
    Timeout(&'static str, Timeout),
    /// The firmware command path refused an H2C.
    H2c(&'static str),
    /// Quota table self-check failed (`dle_used_size` mismatch).
    BadQuota,
}

// ── names that are enums/locals in C, not in reg.h/mac.h ──
/// `XTAL_SI_XTAL_SC_XI` / `_XO` (mac.h), mask 7:0.
pub const XTAL_SI_XTAL_SC_XI: u8 = 0x04;
pub const XTAL_SI_XTAL_SC_XO: u8 = 0x05;
pub const XTAL_SI_WL_RFC_S0: u8 = 0x80;
pub const XTAL_SI_WL_RFC_S1: u8 = 0x81;
pub const RTW89_RPR_MODE_POH: u32 = 0;
const FULL_BIT_MASK: u8 = 0xff;
const TRXCFG_WAIT_CNT: u32 = 2000;
const BCN_ERLY_DEF: u32 = 160;
const BCN_ERLY_SET_DLY: u32 = 10 * 2 * 1000; // fsleep(us)
                                             // mac.c:4553-4559
const BCN_INTERVAL: u32 = 100;
const BCN_SETUP_DEF: u32 = 2;
const BCN_HOLD_DEF: u32 = 200;
const BCN_MASK_DEF: u32 = 0;
const TBTT_ERLY_DEF: u16 = 5;
const TBTT_AGG_DEF: u16 = 1;
const RTW89_R32_EA: u32 = 0xEAEA_EAEA;
const RTW89_R32_DEAD: u32 = 0xDEAD_BEEF;

// H2C class/func ids (fw.h)
pub const H2C_CAT_MAC: u8 = 1;
pub const H2C_CL_MAC_FW_OFLD: u8 = 9;
pub const H2C_FUNC_MAC_MACID_PAUSE: u8 = 0x8;
pub const H2C_CL_MAC_MEDIA_RPT: u8 = 8;
pub const H2C_FUNC_MAC_JOININFO: u8 = 0;
pub const H2C_FUNC_MAC_FWROLE_MAINTAIN: u8 = 4;
pub const H2C_CL_MAC_ADDR_CAM_UPDATE: u8 = 6;
pub const H2C_FUNC_MAC_ADDR_CAM_UPD: u8 = 0;
pub const H2C_CL_MAC_FR_EXCHG: u8 = 5;
pub const H2C_FUNC_MAC_CCTLINFO_UD: u8 = 2;
/// fw.h: `H2C_CL_FW_INFO` and its functions.
pub const H2C_CL_FW_INFO: u8 = 0;
pub const H2C_FUNC_LOG_CFG: u8 = 0;
/// fw.h `enum rtw89_fw_ofld_h2c_func` members used here.
pub const H2C_FUNC_USR_EDCA: u8 = 0x0f;
pub const H2C_FUNC_PKT_DROP: u8 = 0x1b;
pub const H2C_FUNC_CFG_BCNFLTR: u8 = 0x1e;
/// core.h `enum rtw89_pkt_drop_sel`.
pub const PKT_DROP_SEL_MACID_BE_ONCE: u8 = 0;
pub const PKT_DROP_SEL_MACID_BK_ONCE: u8 = 1;
pub const PKT_DROP_SEL_MACID_VI_ONCE: u8 = 2;
pub const PKT_DROP_SEL_MACID_VO_ONCE: u8 = 3;
pub const PKT_DROP_SEL_MACID_ALL: u8 = 4;
pub const PKT_DROP_SEL_MG0_ONCE: u8 = 5;
/// Firmware EDCA queue index (`ac_to_fw_idx`, mac80211.c): BE, BK, VI, VO.
pub const FW_AC_BE: u8 = 0;
pub const FW_AC_BK: u8 = 1;
pub const FW_AC_VI: u8 = 2;
pub const FW_AC_VO: u8 = 3;

// enums (core.h)
pub const RTW89_NET_TYPE_NO_LINK: u32 = 0;
pub const RTW89_NET_TYPE_INFRA: u32 = 2;
pub const RTW89_SELF_ROLE_CLIENT: u32 = 0;
pub const RTW89_WIFI_ROLE_STATION: u32 = 1;
pub const RTW89_ROLE_CREATE: u32 = 0;
const RTW89_ADDR_CAM_SEC_NORMAL: u32 = 2;
const ADDR_CAM_ENT_SIZE: u32 = 0x40;
const BSSID_CAM_ENT_SIZE: u32 = 0x08;
const RTW89_BSSID_MATCH_ALL: u32 = 0x3f;

fn check_dmac<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    let v = io.r32(R_AX_DMAC_FUNC_EN);
    let need = B_AX_MAC_FUNC_EN | B_AX_DMAC_FUNC_EN;
    if v == RTW89_R32_EA || v == RTW89_R32_DEAD || v & need != need {
        return Err(MacError::NotEnabled("dmac"));
    }
    Ok(())
}

fn check_cmac0<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    let v = io.r32(R_AX_CMAC_FUNC_EN);
    if v == RTW89_R32_EA || v == RTW89_R32_DEAD || v & B_AX_CMAC_EN == 0 {
        return Err(MacError::NotEnabled("cmac0"));
    }
    Ok(())
}

/// `rtw89_mac_write_xtal_si_ax`.
pub fn write_xtal_si<I: Io + ?Sized>(
    io: &mut I,
    offset: u8,
    val: u8,
    mask: u8,
) -> Result<(), MacError> {
    let v = field_prep(u32::from(offset), B_AX_WL_XTAL_SI_ADDR_MASK)
        | field_prep(u32::from(val), B_AX_WL_XTAL_SI_DATA_MASK)
        | field_prep(u32::from(mask), B_AX_WL_XTAL_SI_BITMASK_MASK)
        | field_prep(XTAL_SI_NORMAL_WRITE, B_AX_WL_XTAL_SI_MODE_MASK)
        | B_AX_WL_XTAL_SI_CMD_POLL;
    io.w32(R_AX_WLAN_XTAL_SI_CTRL, v);
    io.poll32(R_AX_WLAN_XTAL_SI_CTRL, 50, 50_000, |v| {
        v & B_AX_WL_XTAL_SI_CMD_POLL == 0
    })
    .map_err(|t| MacError::Timeout("xtal_si", t))?;
    Ok(())
}

/// `__rtw8852bx_mac_enable_bb_rf` (8852B branch).
pub fn enable_bb_rf<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    io.set8(
        R_AX_SYS_FUNC_EN,
        (B_AX_FEN_BBRSTB | B_AX_FEN_BB_GLB_RSTN) as u8,
    );
    io.mask32(R_AX_SPS_DIG_ON_CTRL0, B_AX_REG_ZCDC_H_MASK, 0x1);
    io.set32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG);
    io.clr32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG);
    io.set32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG);
    write_xtal_si(io, XTAL_SI_WL_RFC_S0, 0xC7, FULL_BIT_MASK)?;
    write_xtal_si(io, XTAL_SI_WL_RFC_S1, 0xC7, FULL_BIT_MASK)?;
    io.w8(R_AX_PHYREG_SET, PHYREG_SET_XYN_CYCLE as u8);
    Ok(())
}

/// `sys_init_ax`: dmac_func_en + cmac_func_en(0) + chip_func_en.
pub fn sys_init<I: Io + ?Sized>(io: &mut I) {
    io.w32(
        R_AX_DMAC_FUNC_EN,
        B_AX_MAC_FUNC_EN
            | B_AX_DMAC_FUNC_EN
            | B_AX_MAC_SEC_EN
            | B_AX_DISPATCHER_EN
            | B_AX_DLE_CPUIO_EN
            | B_AX_PKT_IN_EN
            | B_AX_DMAC_TBL_EN
            | B_AX_PKT_BUF_EN
            | B_AX_STA_SCH_EN
            | B_AX_TXPKT_CTRL_EN
            | B_AX_WD_RLS_EN
            | B_AX_MPDU_PROC_EN
            | B_AX_DMAC_CRPRT,
    );
    io.w32(
        R_AX_DMAC_CLK_EN,
        B_AX_MAC_SEC_CLK_EN
            | B_AX_DISPATCHER_CLK_EN
            | B_AX_DLE_CPUIO_CLK_EN
            | B_AX_PKT_IN_CLK_EN
            | B_AX_STA_SCH_CLK_EN
            | B_AX_TXPKT_CTRL_CLK_EN
            | B_AX_WD_RLS_CLK_EN
            | B_AX_BBRPT_CLK_EN,
    );
    // cmac_func_en_ax(0, true)
    io.set32(
        R_AX_CK_EN,
        B_AX_CMAC_CKEN
            | B_AX_PHYINTF_CKEN
            | B_AX_CMAC_DMA_CKEN
            | B_AX_PTCLTOP_CKEN
            | B_AX_SCHEDULER_CKEN
            | B_AX_TMAC_CKEN
            | B_AX_RMAC_CKEN,
    );
    io.set32(
        R_AX_CMAC_FUNC_EN,
        B_AX_CMAC_EN
            | B_AX_CMAC_TXEN
            | B_AX_CMAC_RXEN
            | B_AX_PHYINTF_EN
            | B_AX_CMAC_DMA_EN
            | B_AX_PTCLTOP_EN
            | B_AX_SCHEDULER_EN
            | B_AX_TMAC_EN
            | B_AX_RMAC_EN
            | B_AX_CMAC_CRPRT,
    );
    // chip_func_en_ax (885xb)
    io.set32(R_AX_SPS_DIG_ON_CTRL0, B_AX_OCP_L1_MASK);
}

// ── DLE (SCC) ──

/// `{pge_size, lnk_pge_num, unlnk_pge_num}`
pub const WDE_SIZE7: (u32, u32, u32) = (64, 510, 2);
pub const PLE_SIZE6: (u32, u32, u32) = (128, 496, 16);
/// `{hif, wcpu, pkt_in, cpu_io}` min = max for SCC (wde_qt7).
pub const WDE_QT7: [u32; 4] = [446, 48, 0, 16];
/// PLE quota order: cma0_tx, cma1_tx, c2h, h2c, wcpu, mpdu_proc, cma0_dma,
/// cma1_dma, bb_rpt, wd_rel, cpu_io (tx_rpt is 8852C only).
pub const PLE_QT18: [u32; 11] = [147, 0, 16, 20, 17, 13, 89, 0, 32, 14, 8];
pub const PLE_QT58: [u32; 11] = [147, 0, 16, 20, 157, 13, 229, 0, 172, 14, 24];
const DLE_BOUND_UNIT: u32 = 8 * 1024;
/// `dle_expected_used_size` for 8852B SCC: fifo 196608 - 98304.
pub const DLE_EXPECTED_USED: u32 = 196_608 - 98_304;

/// `dle_used_size`.
pub fn dle_used_size() -> u32 {
    WDE_SIZE7.0 * (WDE_SIZE7.1 + WDE_SIZE7.2) + PLE_SIZE6.0 * (PLE_SIZE6.1 + PLE_SIZE6.2)
}

/// `rtw89_mac_dle_init(RTW89_QTA_SCC)`.
pub fn dle_init<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    check_dmac(io)?;
    if dle_used_size() != DLE_EXPECTED_USED {
        io.clr32(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN);
        return Err(MacError::BadQuota);
    }
    io.clr32(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN);
    io.set32(R_AX_DMAC_CLK_EN, B_AX_DLE_WDE_CLK_EN | B_AX_DLE_PLE_CLK_EN);

    // dle_mix_cfg_ax
    let mut v = io.r32(R_AX_WDE_PKTBUF_CFG);
    v = replace(v, S_AX_WDE_PAGE_SEL_64, B_AX_WDE_PAGE_SEL_MASK);
    v = replace(v, 0, B_AX_WDE_START_BOUND_MASK);
    v = replace(v, WDE_SIZE7.1, B_AX_WDE_FREE_PAGE_NUM_MASK);
    io.w32(R_AX_WDE_PKTBUF_CFG, v);
    let bound = (WDE_SIZE7.1 + WDE_SIZE7.2) * WDE_SIZE7.0 / DLE_BOUND_UNIT;
    let mut v = io.r32(R_AX_PLE_PKTBUF_CFG);
    v = replace(v, S_AX_PLE_PAGE_SEL_128, B_AX_PLE_PAGE_SEL_MASK);
    v = replace(v, bound, B_AX_PLE_START_BOUND_MASK);
    v = replace(v, PLE_SIZE6.1, B_AX_PLE_FREE_PAGE_NUM_MASK);
    io.w32(R_AX_PLE_PKTBUF_CFG, v);

    // wde_quota_cfg_ax (min == max)
    let wde_regs = [
        R_AX_WDE_QTA0_CFG,
        R_AX_WDE_QTA1_CFG,
        R_AX_WDE_QTA3_CFG,
        R_AX_WDE_QTA4_CFG,
    ];
    for (r, q) in wde_regs.iter().zip(WDE_QT7.iter()) {
        io.w32(
            *r,
            field_prep(*q, B_AX_WDE_MIN_SIZE_MASK) | field_prep(*q, B_AX_WDE_MAX_SIZE_MASK),
        );
    }
    // ple_quota_cfg_ax
    for i in 0..PLE_QT18.len() {
        io.w32(
            R_AX_PLE_QTA0_CFG + 4 * i as u32,
            field_prep(PLE_QT18[i], B_AX_PLE_MIN_SIZE_MASK)
                | field_prep(PLE_QT58[i], B_AX_PLE_MAX_SIZE_MASK),
        );
    }

    io.set32(R_AX_DMAC_FUNC_EN, B_AX_DLE_WDE_EN | B_AX_DLE_PLE_EN);
    io.poll32(R_AX_WDE_INI_STATUS, 1, 2000, |v| {
        v & WDE_MGN_INI_RDY == WDE_MGN_INI_RDY
    })
    .map_err(|t| MacError::Timeout("wde rdy", t))?;
    io.poll32(R_AX_PLE_INI_STATUS, 1, 2000, |v| {
        v & PLE_MGN_INI_RDY == PLE_MGN_INI_RDY
    })
    .map_err(|t| MacError::Timeout("ple rdy", t))?;
    Ok(())
}

fn replace(old: u32, v: u32, mask: u32) -> u32 {
    super::rtw89_io::field_replace(old, v, mask)
}

// ── HFC (PCIe, SCC) ──

/// `rtw8852b_hfc_chcfg_pcie`: `{min, max}` per DMA channel, grp 0.
pub const HFC_CHCFG: [(u32, u32); 13] = [
    (5, 341),
    (5, 341),
    (4, 342),
    (4, 342),
    (0, 0),
    (0, 0),
    (0, 0),
    (0, 0),
    (4, 342),
    (4, 342),
    (0, 0),
    (0, 0),
    (40, 0),
];
/// `dma_ch_mask`: ACH4-7, B1MG, B1HI are not used on 8852B.
pub const DMA_CH_MASK: u32 = (0xf << 4) | (1 << 10) | (1 << 11);
const PUB_GRP0: u32 = 446;
const PUB_GRP1: u32 = 0;
const PUB_MAX: u32 = 446;
const WP_THRD: u32 = 0;
/// `hfc_preccfg_pcie {ch011_prec, h2c_prec, wp_ch07, wp_ch811, ch011_full,
/// h2c_full, wp07_full, wp811_full}`
const PREC: [u32; 8] = [2, 40, 0, 0, 1, 0, 0, 0];
const RTW89_HCIFC_POH: u32 = 0;
const RTW89_DMA_H2C: usize = 12;

/// `rtw89_mac_hfc_init(reset=true, en, h2c_en)` (the reset only reloads the
/// constant tables above).
pub fn hfc_init<I: Io + ?Sized>(io: &mut I, en: bool, h2c_en: bool) -> Result<(), MacError> {
    check_dmac(io)?;
    hfc_func_en(io, false, false);
    if !en && h2c_en {
        io.w32(
            R_AX_CH_PAGE_CTRL,
            field_prep(PREC[1], B_AX_PREC_PAGE_CH12_MASK),
        );
        io.mask32(R_AX_HCI_FC_CTRL, B_AX_HCI_FC_CH12_FULL_COND_MASK, PREC[5]);
        hfc_func_en(io, en, h2c_en);
        return Ok(());
    }
    for (ch, &(min, max)) in HFC_CHCFG.iter().enumerate().take(RTW89_DMA_H2C) {
        if DMA_CH_MASK & (1 << ch) != 0 {
            continue;
        }
        // hfc_ch_cfg_chk: min <= max, max <= pub_max (all hold for the table)
        io.w32(
            R_AX_ACH0_PAGE_CTRL + ch as u32 * 4,
            field_prep(min, B_AX_MIN_PG_MASK) | field_prep(max, B_AX_MAX_PG_MASK),
        );
    }
    // hfc_pub_ctrl
    io.w32(
        R_AX_PUB_PAGE_CTRL1,
        field_prep(PUB_GRP0, B_AX_PUBPG_G0_MASK) | field_prep(PUB_GRP1, B_AX_PUBPG_G1_MASK),
    );
    io.w32(R_AX_WP_PAGE_CTRL2, field_prep(WP_THRD, B_AX_WP_THRD_MASK));
    // hfc_mix_cfg_ax
    io.w32(
        R_AX_CH_PAGE_CTRL,
        field_prep(PREC[0], B_AX_PREC_PAGE_CH011_MASK)
            | field_prep(PREC[1], B_AX_PREC_PAGE_CH12_MASK),
    );
    io.w32(
        R_AX_PUB_PAGE_CTRL2,
        field_prep(PUB_MAX, B_AX_PUBPG_ALL_MASK),
    );
    io.w32(
        R_AX_WP_PAGE_CTRL1,
        field_prep(PREC[2], B_AX_PREC_PAGE_WP_CH07_MASK)
            | field_prep(PREC[3], B_AX_PREC_PAGE_WP_CH811_MASK),
    );
    let mut v = io.r32(R_AX_HCI_FC_CTRL);
    v = replace(v, RTW89_HCIFC_POH, B_AX_HCI_FC_MODE_MASK);
    v = replace(v, PREC[4], B_AX_HCI_FC_WD_FULL_COND_MASK);
    v = replace(v, PREC[5], B_AX_HCI_FC_CH12_FULL_COND_MASK);
    v = replace(v, PREC[6], B_AX_HCI_FC_WP_CH07_FULL_COND_MASK);
    v = replace(v, PREC[7], B_AX_HCI_FC_WP_CH811_FULL_COND_MASK);
    io.w32(R_AX_HCI_FC_CTRL, v);
    if en || h2c_en {
        hfc_func_en(io, en, h2c_en);
        io.udelay(10);
    }
    // SIMPLIFIED: hfc_upd_ch_info / hfc_upd_mix_info (read-back only).
    Ok(())
}

fn hfc_func_en<I: Io + ?Sized>(io: &mut I, en: bool, h2c_en: bool) {
    let mut v = io.r32(R_AX_HCI_FC_CTRL);
    v = if en {
        v | B_AX_HCI_FC_EN
    } else {
        v & !B_AX_HCI_FC_EN
    };
    v = if h2c_en {
        v | B_AX_HCI_FC_CH12_EN
    } else {
        v & !B_AX_HCI_FC_CH12_EN
    };
    io.w32(R_AX_HCI_FC_CTRL, v);
}

/// `dmac_init_ax`: dle, (preload: not on 885xb), hfc, sta_sch, mpdu, sec.
pub fn dmac_init<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    dle_init(io)?;
    hfc_init(io, true, true)?;
    // sta_sch_init_ax
    check_dmac(io)?;
    io.set8(R_AX_SS_CTRL, B_AX_SS_EN as u8);
    io.poll32(R_AX_SS_CTRL, 1, TRXCFG_WAIT_CNT, |v| {
        v & B_AX_SS_INIT_DONE_1 != 0
    })
    .map_err(|t| MacError::Timeout("sta sch", t))?;
    io.set32(R_AX_SS_CTRL, B_AX_SS_WARM_INIT_FLG);
    io.clr32(R_AX_SS_CTRL, B_AX_SS_NONEMPTY_SS2FINFO_EN);
    // mpdu_proc_init_ax
    io.w32(R_AX_ACTION_FWD0, TRXCFG_MPDU_PROC_ACT_FRWD);
    io.w32(R_AX_TF_FWD, TRXCFG_MPDU_PROC_TF_FRWD);
    io.set32(R_AX_MPDU_PROC, B_AX_APPEND_FCS | B_AX_A_ICV_ERR);
    io.w32(R_AX_CUT_AMSDU_CTRL, TRXCFG_MPDU_PROC_CUT_CTRL);
    // sec_eng_init_ax (8852B)
    let mut v = io.r32(R_AX_SEC_ENG_CTRL);
    v |= B_AX_CLK_EN_CGCMP | B_AX_CLK_EN_WAPI | B_AX_CLK_EN_WEP_TKIP;
    v |= B_AX_SEC_TX_ENC | B_AX_SEC_RX_DEC;
    v |= B_AX_MC_DEC | B_AX_BC_DEC;
    v &= !B_AX_TX_PARTIAL_MODE;
    io.w32(R_AX_SEC_ENG_CTRL, v);
    io.set32(R_AX_SEC_MPDU_PROC, B_AX_APPEND_ICV | B_AX_APPEND_MIC);
    Ok(())
}

/// `cmac_init_ax(0)` with every sub-init, band 0 only.
pub fn cmac_init<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    check_cmac0(io)?;
    // scheduler_init_ax
    io.mask32(
        R_AX_PREBKF_CFG_1,
        B_AX_SIFS_MACTXEN_T1_MASK,
        SIFS_MACTXEN_T1,
    );
    io.set32(R_AX_SCH_EXT_CTRL, B_AX_PORT_RST_TSF_ADV);
    io.clr32(R_AX_CCA_CFG_0, B_AX_BTCCA_EN);
    io.mask32(R_AX_PREBKF_CFG_0, B_AX_PREBKF_TIME_MASK, SCH_PREBKF_24US);
    // addr_cam_init_ax
    let v = io.r32(R_AX_ADDR_CAM_CTRL)
        | field_prep(0x7f, B_AX_ADDR_CAM_RANGE_MASK)
        | B_AX_ADDR_CAM_CLR
        | B_AX_ADDR_CAM_EN;
    io.w32(R_AX_ADDR_CAM_CTRL, v);
    io.poll32(R_AX_ADDR_CAM_CTRL, 1, TRXCFG_WAIT_CNT, |v| {
        v & 0xffff & B_AX_ADDR_CAM_CLR == 0
    })
    .map_err(|t| MacError::Timeout("addr cam clr", t))?;
    // rx_fltr_init_ax: MGNT/CTRL/DATA to host
    io.w32(R_AX_MGNT_FLTR, RX_FLTR_FRAME_TO_HOST);
    io.w32(R_AX_CTRL_FLTR, RX_FLTR_FRAME_TO_HOST);
    io.w32(R_AX_DATA_FLTR, RX_FLTR_FRAME_TO_HOST);
    io.w32(R_AX_RX_FLTR_OPT, DEFAULT_AX_RX_FLTR);
    io.w16(
        R_AX_PLCP_HDR_FLTR,
        (B_AX_CCK_CRC_CHK
            | B_AX_CCK_SIG_CHK
            | B_AX_LSIG_PARITY_CHK_EN
            | B_AX_SIGA_CRC_CHK
            | B_AX_VHT_SU_SIGB_CRC_CHK
            | B_AX_VHT_MU_SIGB_CRC_CHK
            | B_AX_HE_SIGB_CRC_CHK) as u16,
    );
    // cca_ctrl_init_ax
    let mut v = io.r32(R_AX_CCA_CONTROL);
    v |= B_AX_TB_CHK_BASIC_NAV
        | B_AX_TB_CHK_BTCCA
        | B_AX_TB_CHK_EDCCA
        | B_AX_TB_CHK_CCA_P20
        | B_AX_SIFS_CHK_BTCCA
        | B_AX_SIFS_CHK_CCA_P20
        | B_AX_CTN_CHK_INTRA_NAV
        | B_AX_CTN_CHK_BASIC_NAV
        | B_AX_CTN_CHK_BTCCA
        | B_AX_CTN_CHK_EDCCA
        | B_AX_CTN_CHK_CCA_S80
        | B_AX_CTN_CHK_CCA_S40
        | B_AX_CTN_CHK_CCA_S20
        | B_AX_CTN_CHK_CCA_P20;
    v &= !(B_AX_TB_CHK_TX_NAV
        | B_AX_TB_CHK_CCA_S80
        | B_AX_TB_CHK_CCA_S40
        | B_AX_TB_CHK_CCA_S20
        | B_AX_SIFS_CHK_CCA_S80
        | B_AX_SIFS_CHK_CCA_S40
        | B_AX_SIFS_CHK_CCA_S20
        | B_AX_CTN_CHK_TXNAV
        | B_AX_SIFS_CHK_EDCCA);
    io.w32(R_AX_CCA_CONTROL, v);
    // _patch_dis_resp_chk (8852B: clear)
    let nav = B_AX_RSP_CHK_TXNAV | B_AX_RSP_CHK_INTRA_NAV | B_AX_RSP_CHK_BASIC_NAV;
    let cca = B_AX_RSP_CHK_SEC_CCA_80
        | B_AX_RSP_CHK_SEC_CCA_40
        | B_AX_RSP_CHK_SEC_CCA_20
        | B_AX_RSP_CHK_BTCCA
        | B_AX_RSP_CHK_EDCCA
        | B_AX_RSP_CHK_CCA;
    io.clr32(R_AX_RSP_CHK_SIG, nav);
    io.clr32(R_AX_TRXPTCL_RESP_0, cca);
    // nav_ctrl_init_ax
    io.set32(
        R_AX_WMAC_NAV_CTL,
        B_AX_WMAC_PLCP_UP_NAV_EN | B_AX_WMAC_TF_UP_NAV_EN | B_AX_WMAC_NAV_UPPER_EN,
    );
    io.mask32(R_AX_WMAC_NAV_CTL, B_AX_WMAC_NAV_UPPER_MASK, NAV_25MS);
    // spatial_reuse_init_ax
    io.clr8(R_AX_RX_SR_CTRL, B_AX_SR_EN as u8);
    io.set8(R_AX_BSSID_SRC_CTRL, B_AX_PLCP_SRC_EN as u8);
    // tmac_init_ax
    io.clr32(R_AX_MAC_LOOPBACK, B_AX_MACLBK_EN);
    io.mask32(R_AX_TCR0, B_AX_TCR_UDF_THSD_MASK, TCR_UDF_THSD);
    io.mask32(
        R_AX_TXD_FIFO_CTRL,
        B_AX_TXDFIFO_HIGH_MCS_THRE_MASK,
        TXDFIFO_HIGH_MCS_THRE,
    );
    io.mask32(
        R_AX_TXD_FIFO_CTRL,
        B_AX_TXDFIFO_LOW_MCS_THRE_MASK,
        TXDFIFO_LOW_MCS_THRE,
    );
    // trxptcl_init_ax
    let mut v = io.r32(R_AX_TRXPTCL_RESP_0);
    v = replace(v, WMAC_SPEC_SIFS_CCK, B_AX_WMAC_SPEC_SIFS_CCK_MASK);
    v = replace(v, WMAC_SPEC_SIFS_OFDM_52B, B_AX_WMAC_SPEC_SIFS_OFDM_MASK);
    io.w32(R_AX_TRXPTCL_RESP_0, v);
    io.set32(R_AX_RXTRIG_TEST_USER_2, B_AX_RXTRIG_FCSCHK_EN);
    // rtw8852b_rrsr_cfgs
    io.mask32(R_AX_TRXPTCL_RRSR_CTL_0, B_AX_WMAC_RESP_REF_RATE_SEL, 0);
    io.mask32(R_AX_TRXPTCL_RRSR_CTL_0, B_AX_WMAC_RESP_RSC_MASK, 2);
    // rmac_init_ax
    io.mask32(
        R_AX_RESPBA_CAM_CTRL,
        B_AX_BACAM_RST_MASK,
        S_AX_BACAM_RST_ALL,
    );
    if io
        .poll32(R_AX_RESPBA_CAM_CTRL, 1, 1000, |v| {
            v & B_AX_BACAM_RST_MASK == 0
        })
        .is_err()
    {
        // C only warns ("failed to reset BA CAM") and continues.
    }
    io.set8(R_AX_RESPBA_CAM_CTRL, B_AX_SSN_SEL as u8);
    let mut v = u32::from(io.r16(R_AX_DLK_PROTECT_CTL));
    v = replace(v, 15, B_AX_RX_DLK_DATA_TIME_MASK); // TRXCFG_RMAC_DATA_TO
    v = replace(v, 32, B_AX_RX_DLK_CCA_TIME_MASK); // TRXCFG_RMAC_CCA_TO
    io.w16(R_AX_DLK_PROTECT_CTL, v as u16);
    io.mask8(R_AX_RCR, B_AX_CH_EN_MASK as u8, 0x1);
    io.mask32(
        R_AX_RX_FLTR_OPT,
        B_AX_RX_MPDU_MAX_LEN_MASK,
        rx_mpdu_max_len(),
    );
    io.clr8(R_AX_PLCP_HDR_FLTR, B_AX_VHT_SU_SIGB_CRC_CHK as u8);
    // cmac_com_init_ax
    let mut v = io.r32(R_AX_TX_SUB_CARRIER_VALUE);
    v = replace(v, 0, B_AX_TXSC_20M_MASK);
    v = replace(v, 0, B_AX_TXSC_40M_MASK);
    v = replace(v, 0, B_AX_TXSC_80M_MASK);
    io.w32(R_AX_TX_SUB_CARRIER_VALUE, v);
    io.mask32(R_AX_PTCL_RRSR1, B_AX_RRSR_RATE_EN_MASK, RRSR_OFDM_CCK_EN);
    // ptcl_init_ax (PCIe, MAC_0)
    let mut v = io.r32(R_AX_SIFS_SETTING);
    v = replace(v, S_AX_CTS2S_TH_1K, B_AX_HW_CTS2SELF_PKT_LEN_TH_MASK);
    v = replace(
        v,
        S_AX_CTS2S_TH_SEC_256B,
        B_AX_HW_CTS2SELF_PKT_LEN_TH_TWW_MASK,
    );
    v |= B_AX_HW_CTS2SELF_EN;
    io.w32(R_AX_SIFS_SETTING, v);
    let mut v = io.r32(R_AX_PTCL_FSM_MON);
    v = replace(v, S_AX_PTCL_TO_2MS, B_AX_PTCL_TX_ARB_TO_THR_MASK);
    v &= !B_AX_PTCL_TX_ARB_TO_MODE;
    io.w32(R_AX_PTCL_FSM_MON, v);
    io.set8(
        R_AX_PTCL_COMMON_SETTING_0,
        (B_AX_CMAC_TX_MODE_0 | B_AX_CMAC_TX_MODE_1) as u8,
    );
    io.clr8(
        R_AX_PTCL_COMMON_SETTING_0,
        (B_AX_PTCL_TRIGGER_SS_EN_0 | B_AX_PTCL_TRIGGER_SS_EN_1 | B_AX_PTCL_TRIGGER_SS_EN_UL) as u8,
    );
    io.mask8(
        R_AX_PTCLRPT_FULL_HDL,
        B_AX_SPE_RPT_PATH_MASK as u8,
        FWD_TO_WLCPU,
    );
    io.mask32(R_AX_AGG_LEN_VHT_0, B_AX_AMPDU_MAX_LEN_VHT_MASK, 0x3FF80);
    // cmac_dma_init_ax (885xb)
    io.clr8(R_AX_RXDMA_CTRL_0, RX_FULL_MODE as u8);
    Ok(())
}

/// rmac_init_ax: `min(c0_rx_qta, 127) * ple_pg_size`, capped at
/// RX_SPEC_MAX_LEN, in 512-byte units.  c0_rx_qta = ple min cma0_dma.
pub fn rx_mpdu_max_len() -> u32 {
    let rx_qta = PLE_QT18[6].min(127);
    (rx_qta * PLE_SIZE6.0).min(11454 + 512) / 512
}

const FWD_TO_WLCPU: u8 = 1;

/// `trx_init_ax` for 8852B PCIe SCC.
pub fn trx_init<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    dmac_init(io)?;
    cmac_init(io)?;
    // SCC quota has cma1_dma == 0: no DBCC.
    // SIMPLIFIED: enable_imr_ax(DMAC/CMAC) skipped, see module doc.
    io.w32(R_AX_DMAC_ERR_IMR, DMAC_ERR_IMR_EN);
    io.w32(R_AX_CMAC_ERR_IMR, CMAC0_ERR_IMR_EN);
    // set_host_rpr_ax (PCIe)
    io.mask32(R_AX_WDRLS_CFG, B_AX_WDRLS_MODE_MASK, RTW89_RPR_MODE_POH);
    io.set32(R_AX_RLSRPT0_CFG0, B_AX_RLSRPT0_FLTR_MAP_MASK);
    io.mask32(R_AX_RLSRPT0_CFG1, B_AX_RLSRPT0_AGGNUM_MASK, 30);
    io.mask32(R_AX_RLSRPT0_CFG1, B_AX_RLSRPT0_TO_MASK, 255);
    Ok(())
}

/// MAC part of `rtw89_mac_init` after FWDL: enable_bb_rf, sys_init,
/// trx_init.  (PCIe post-init stays with the PCIe owner.)
pub fn mac_init<I: Io + ?Sized>(io: &mut I) -> Result<(), MacError> {
    enable_bb_rf(io)?;
    sys_init(io);
    trx_init(io)
}

// ── WLAN / Bluetooth coexistence, WLAN only ──

/// `rtw89_mac_cfg_gnt` value for "WLAN owns both RF paths": GNT_WL high
/// and GNT_BT low under SOFTWARE control, RFC + BB, S0 and S1 - what
/// rtw89's coex sets while Bluetooth is off (`BTC_GNT_SW_HI` for WL,
/// `BTC_GNT_SW_LO` for BT).
pub const GNT_WL_ONLY: u32 = {
    // S0: BT ctrl 14/10, WL val 13/9, WL ctrl 12/8; S1 = the same << 16.
    let s0 = (1 << 14) | (1 << 10) | (1 << 13) | (1 << 9) | (1 << 12) | (1 << 8);
    s0 | (s0 << 16)
};

const B_AX_ENBT: u8 = 1 << 5; // R_AX_GPIO_MUXCFG
const B_AX_BTMODE_MASK: u8 = 0xc0; // R_AX_GPIO_MUXCFG, MAC_AX_BT_MODE_0_3 = 0
const B_AX_PTA_WL_TX_EN: u8 = 1 << 1; // R_AX_BTC_FUNC_EN
const B_AX_RTK_BT_ENABLE: u8 = 1 << 0; // R_AX_TDMA_MODE
const MAC_AX_RTK_RATE: u8 = 5; // R_AX_BT_COEX_CFG_5 [5:0]
const BTC_BREAK_PARAM: u32 = 0xf0ff_ffff;
const R_AX_SYS_SDIO_CTRL: u32 = 0x0070; // +3 bit 2 = B_AX_LTE_MUX_CTRL_PATH
const R_AX_GNT_VAL: u32 = 0x0054; // LTE-coex space: the grant lines as seen

/// What the last `coex_wl_only` left behind, for `wifi hw`: bit 0 = the
/// LTE-coex space answered every time, bit 1 = the path mux reads back as
/// WLAN-owned; then `R_AX_LTE_SW_CFG_1` and `R_AX_GNT_VAL` as read back.
static COEX_FLAGS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static COEX_GNT_CFG: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static COEX_GNT_VAL: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// `(flags, gnt_cfg, gnt_val)` of the last coexistence set-up.
pub fn coex_report() -> (u32, u32, u32) {
    use core::sync::atomic::Ordering::Relaxed;
    (
        COEX_FLAGS.load(Relaxed),
        COEX_GNT_CFG.load(Relaxed),
        COEX_GNT_VAL.load(Relaxed),
    )
}

/// `rtw89_mac_read_lte` / `rtw89_mac_write_lte` (indirect LTE-coex space).
fn lte_ready<I: Io + ?Sized>(io: &mut I) -> bool {
    for _ in 0..1000 {
        if io.r8(R_AX_LTE_CTRL + 3) & (1 << 5) != 0 {
            return true;
        }
        io.udelay(50);
    }
    false
}

fn read_lte<I: Io + ?Sized>(io: &mut I, offset: u32) -> Option<u32> {
    let ok = lte_ready(io);
    io.w32(R_AX_LTE_CTRL, 0x800F_0000 | offset);
    let v = io.r32(R_AX_LTE_RDATA);
    ok.then_some(v)
}

fn write_lte<I: Io + ?Sized>(io: &mut I, offset: u32, val: u32) -> bool {
    let ok = lte_ready(io);
    io.w32(R_AX_LTE_WDATA, val);
    io.w32(R_AX_LTE_CTRL, 0xC00F_0000 | offset);
    ok
}

/// Coexistence set-up for a station with NO Bluetooth host (2026-12-19,
/// BOARD-UNVERIFIED).  rtw89: `rtw89_btc_ntfy_init` ->
/// `__rtw8852bx_btc_init_cfg` (`rtw89_mac_coex_init`, RTK mode, INNER; PTA
/// break table; BT counters) and then the WLAN-only grant
/// (`rtw89_mac_cfg_gnt`).  Until this date the port ran no coex at all
/// ("no coex is running"): the PTA was never initialised and the GNT_WL /
/// GNT_BT lines of the shared RF front end were left to the hardware with
/// no Bluetooth side driving them.  Board 2026-12-19: every network is
/// heard, yet frames that need an ACK mostly get none on 2.4 AND 5 GHz
/// (`sae-no-answer`, `auth-no-answer`, rpp_fail rising) - reception fine,
/// transmission not granted is the suspected cause.
///
/// NOT ported: `btc_set_wl_pri`, the RF TRX mask table (only read while
/// GNT_WL is low, which this never lets happen), `RR_WLSEL`, and every
/// dynamic coex policy - there is no Bluetooth host in this kernel.
/// `false` = the LTE-coex space did not answer (grant not confirmed).
pub fn coex_wl_only<I: Io + ?Sized>(io: &mut I) -> bool {
    // rtw89_mac_coex_init
    io.set8(R_AX_GPIO_MUXCFG, B_AX_ENBT);
    io.set8(R_AX_BTC_FUNC_EN, B_AX_PTA_WL_TX_EN);
    io.set8(R_AX_BT_COEX_CFG_2 + 1, 1); // B_AX_GNT_BT_POLARITY >> 8
    io.set8(R_AX_CSR_MODE, (1 << 2) | (1 << 3)); // STATIS_BT_EN | WL_ACT_MSK
    io.set8(R_AX_CSR_MODE + 2, 1); // B_AX_BT_CNT_RST >> 16
    io.clr8(R_AX_TRXPTCL_RESP_0 + 3, (B_AX_RSP_CHK_BTCCA >> 24) as u8);
    let v = (io.r16(R_AX_CCA_CFG_0) | B_AX_BTCCA_EN as u16) & !(B_AX_BTCCA_BRK_TXOP_EN as u16);
    io.w16(R_AX_CCA_CFG_0, v);
    let mut ok = match read_lte(io, R_AX_LTE_SW_CFG_2) {
        Some(v) => write_lte(io, R_AX_LTE_SW_CFG_2, v & B_AX_WL_RX_CTRL),
        None => false,
    };
    // RTW89_MAC_AX_COEX_RTK_MODE
    io.clr8(R_AX_GPIO_MUXCFG, B_AX_BTMODE_MASK);
    io.set8(R_AX_TDMA_MODE, B_AX_RTK_BT_ENABLE);
    io.mask8(R_AX_BT_COEX_CFG_5, 0x3f, MAC_AX_RTK_RATE);
    // RTW89_MAC_AX_COEX_INNER
    let v = (io.r8(R_AX_GPIO_MUXCFG + 1) & !(1 << 2)) | (1 << 1);
    io.w8(R_AX_GPIO_MUXCFG + 1, v);
    // __rtw8852bx_btc_init_cfg remainder
    io.w32(R_BTC_BREAK_TABLE, BTC_BREAK_PARAM);
    // B_AX_BT_CNT_RST | B_AX_STATIS_BT_EN
    io.set32(R_AX_CSR_MODE, (1 << 16) | (1 << 2));
    // rtw89_mac_cfg_ctrl_path(wl = true), which rtw89's `_set_ant` does
    // before every grant.  Board 2026-12-19, first run WITHOUT it: the PTA
    // was on (B_AX_PTA_WL_TX_EN) while the path mux still belonged to the
    // Bluetooth side, and no transmitted frame completed at all (tx
    // mgmt=16, rpp=0, every slot busy) - worse than no coex.
    io.set8(R_AX_SYS_SDIO_CTRL + 3, 1 << 2);
    // rtw89_mac_cfg_gnt: WLAN owns both paths.
    ok &= write_lte(io, R_AX_LTE_SW_CFG_1, GNT_WL_ONLY);
    let cfg = read_lte(io, R_AX_LTE_SW_CFG_1);
    let val = read_lte(io, R_AX_GNT_VAL);
    ok &= cfg.is_some() && val.is_some();
    let owned = io.r8(R_AX_SYS_SDIO_CTRL + 3) & (1 << 2) != 0;
    {
        use core::sync::atomic::Ordering::Relaxed;
        COEX_FLAGS.store(u32::from(ok) | (u32::from(owned) << 1), Relaxed);
        COEX_GNT_CFG.store(cfg.unwrap_or(0), Relaxed);
        COEX_GNT_VAL.store(val.unwrap_or(0), Relaxed);
    }
    ok
}

/// The rest of `__rtw8852bx_btc_init_cfg` and the one grant-independent
/// part of the coex policy that still applies with no Bluetooth host
/// (2026-12-20, BOARD-UNVERIFIED).  Call after `coex_wl_only`.
///
/// - `btc_set_wl_pri(BTC_PRI_MASK_TX_RESP, true)` and `(_BEACON, true)`
///   (rtw8852b_common.c:1774-1775): WLAN's response frames (ACK, CTS,
///   Block Ack) and the beacon queue are "high priority" to the PTA, so
///   the arbiter does not hand the medium to Bluetooth in the SIFS before
///   an ACK.  Without them a response is an ordinary-priority TX request.
/// - `rtw89_mac_cfg_plt` with every protection bit clear and `PLT_EN`
///   set (`_set_bt_plut(BTC_PLT_NONE)` in coex.c is the state rtw89 holds
///   while Bluetooth is off): the packet-level TX/RX gating by the GNT
///   lines is switched to "never gate".  The reset value of the register
///   is not known to this port, hence the explicit write.
///
/// NOT here, because they are RF register writes owned by the RFK code:
/// `RR_WLSEL` = 0 on both paths and the TRX mask table
/// (`rtw8852bx_set_trx_mask`).  `btc_update_bt_cnt` is empty on the 8852B
/// ("Feature move to firmware"), so there are no BT counters to read; the
/// counter enable bits are already set by `coex_wl_only`.
pub fn coex_wl_pri<I: Io + ?Sized>(io: &mut I) {
    io.set32(R_BTC_BT_COEX_MSK_TABLE, B_BTC_PRI_MASK_TX_RESP_V1);
    io.set32(R_AX_WL_PRI_MSK, B_AX_PTA_WL_PRI_MASK_BCNQ);
    io.w16(R_AX_BT_PLT, B_AX_PLT_EN as u16);
}

/// `__rtw89_mac_update_rts_threshold` (mac.c:6326) with mac80211's default
/// (no RTS threshold set): RTS before an aggregate longer than 4080 bytes
/// or 88 * 32 us on air.  rtw89 calls it from `rtw89_core_start`.
pub fn update_rts_threshold<I: Io + ?Sized>(io: &mut I) {
    const TIME_RTS_TH: u32 = 88; // 88 * 32 us
    const LEN_RTS_TH: u32 = 4080;
    io.mask16(
        R_AX_AGG_LEN_HT_0,
        B_AX_RTS_TXTIME_TH_MASK as u16,
        (TIME_RTS_TH >> 5) as u16,
    );
    io.mask16(
        R_AX_AGG_LEN_HT_0,
        B_AX_RTS_LEN_TH_MASK as u16,
        (LEN_RTS_TH >> 4) as u16,
    );
}

/// `dle_is_txq_empty` (mac.c): every WDE/PLE queue and quota that holds a
/// frame on its way to the air reads empty.
pub fn txq_empty<I: Io + ?Sized>(io: &mut I) -> bool {
    let msk = B_AX_WDE_EMPTY_QUE_CMAC0_ALL_AC
        | B_AX_WDE_EMPTY_QUE_CMAC0_MBH
        | B_AX_WDE_EMPTY_QUE_CMAC1_MBH
        | B_AX_WDE_EMPTY_QUE_CMAC0_WMM0
        | B_AX_WDE_EMPTY_QUE_CMAC0_WMM1
        | B_AX_WDE_EMPTY_QUE_OTHERS
        | B_AX_PLE_EMPTY_QUE_DMAC_MPDU_TX
        | B_AX_PLE_EMPTY_QTA_DMAC_H2C
        | B_AX_PLE_EMPTY_QUE_DMAC_SEC_TX
        | B_AX_WDE_EMPTY_QUE_DMAC_PKTIN
        | B_AX_WDE_EMPTY_QTA_DMAC_HIF
        | B_AX_WDE_EMPTY_QTA_DMAC_WLAN_CPU
        | B_AX_WDE_EMPTY_QTA_DMAC_PKTIN
        | B_AX_WDE_EMPTY_QTA_DMAC_CPUIO
        | B_AX_PLE_EMPTY_QTA_DMAC_B0_TXPL
        | B_AX_PLE_EMPTY_QTA_DMAC_B1_TXPL
        | B_AX_PLE_EMPTY_QTA_DMAC_MPDU_TX
        | B_AX_PLE_EMPTY_QTA_DMAC_CPUIO
        | B_AX_WDE_EMPTY_QTA_DMAC_DATA_CPU
        | B_AX_PLE_EMPTY_QTA_DMAC_WLAN_CPU;
    io.r32(R_AX_DLE_EMPTY0) & msk == msk
}

/// `rtw89_mac_flush_txq`: wait (10 ms steps, 200 ms at most, as rtw89's
/// `read_poll_timeout`) until the MAC holds no frame.  `false` = still
/// not empty.
pub fn flush_txq<I: Io + ?Sized>(io: &mut I) -> bool {
    for _ in 0..20 {
        if txq_empty(io) {
            return true;
        }
        io.udelay(10_000);
    }
    txq_empty(io)
}

// ── beamformee (rtw89_mac_bf_assoc / _disassoc) ──

/// `rtw89_mac_bfee_ctrl`: answer NDP announcements (HT, VHT, HE) or not.
pub fn bfee_ctrl<I: Io + ?Sized>(io: &mut I, en: bool) {
    let m = B_AX_BFMEE_HT_NDPA_EN | B_AX_BFMEE_VHT_NDPA_EN | B_AX_BFMEE_HE_NDPA_EN;
    if en {
        io.set32(R_AX_BFMEE_RESP_OPTION, m);
    } else {
        io.clr32(R_AX_BFMEE_RESP_OPTION, m);
    }
}

/// `rtw89_mac_bf_assoc_ax` for a peer that is a beamformer:
/// `rtw89_mac_init_bfee_ax`, `rtw89_mac_set_csi_para_reg_ax` and
/// `rtw89_mac_csi_rrsc_ax` (mac.c:6742-6905).  The station advertises
/// SU beamformee in its HE / VHT capabilities (`wifi_ht::he_cap_body`);
/// until 2026-12-20 nothing set the MAC up to answer a sounding, so an AP
/// that beamforms got no CSI report (and may then steer on stale or no
/// feedback).  `ht`/`vht`/`he`: what the peer supports; `ldpc`/`stbc`/
/// `sound_dim`: as computed by `rtw89_sta::bf_peer`.  BOARD-UNVERIFIED.
#[allow(clippy::too_many_arguments)]
pub fn bf_assoc<I: Io + ?Sized>(
    io: &mut I,
    ht: bool,
    vht: bool,
    he: bool,
    ldpc: bool,
    stbc: bool,
    sound_dim: u8,
) {
    // reg.h:3256-3301
    const NDP_RX_STANDBY_TIMER: u32 = 0xff;
    const BFRP_RX_STANDBY_TIMER_KEEP: u32 = 0;
    const CSI_RRSC_BMAP: u32 = 0x2929_2911;
    const CSI_INIT_RATE: u32 = 0x3;
    // rtw89_mac_init_bfee_ax
    io.set32(R_AX_BFMER_CTRL_0, B_AX_BFMER_NDP_BFEN);
    io.w32(R_AX_TRXPTCL_RESP_CSI_RRSC, CSI_RRSC_BMAP);
    io.w32(
        R_AX_BFMEE_RESP_OPTION,
        field_prep(NDP_RX_STANDBY_TIMER, B_AX_BFMEE_NDP_RX_STANDBY_TIMER_MASK),
    );
    io.mask32(
        R_AX_BFMEE_RESP_OPTION,
        B_AX_BFMEE_BFRP_RX_STANDBY_TIMER_MASK,
        BFRP_RX_STANDBY_TIMER_KEEP,
    );
    bfee_ctrl(io, true);
    io.set32(
        R_AX_TRXPTCL_RESP_CSI_CTRL_0,
        B_AX_BFMEE_BFPARAM_SEL
            | B_AX_BFMEE_USE_NSTS
            | B_AX_BFMEE_CSI_GID_SEL
            | B_AX_BFMEE_CSI_FORCE_RETE_EN,
    );
    io.w32(
        R_AX_TRXPTCL_RESP_CSI_RATE,
        field_prep(CSI_INIT_RATE, B_AX_BFMEE_HT_CSI_RATE_MASK)
            | field_prep(CSI_INIT_RATE, B_AX_BFMEE_VHT_CSI_RATE_MASK)
            | field_prep(CSI_INIT_RATE, B_AX_BFMEE_HE_CSI_RATE_MASK),
    );
    io.set32(
        R_AX_CSIRPT_OPTION,
        B_AX_CSIPRT_VHTSU_AID_EN | B_AX_CSIPRT_HESU_AID_EN,
    );
    // rtw89_mac_set_csi_para_reg_ax: nc = min(1, dim), nr = min(3, dim),
    // ng 0, cb 1, cs 1; port 0 -> CSI_CTRL_0 low word.
    let nc = u32::from(sound_dim.min(1));
    let nr = u32::from(sound_dim.min(3));
    io.set32(R_AX_TRXPTCL_RESP_CSI_CTRL_0, B_AX_BFMEE_BFPARAM_SEL);
    let val = field_prep(nc, B_AX_BFMEE_CSIINFO0_NC_MASK)
        | field_prep(nr, B_AX_BFMEE_CSIINFO0_NR_MASK)
        | field_prep(0, B_AX_BFMEE_CSIINFO0_NG_MASK)
        | field_prep(1, B_AX_BFMEE_CSIINFO0_CB_MASK)
        | field_prep(1, B_AX_BFMEE_CSIINFO0_CS_MASK)
        | field_prep(u32::from(ldpc), B_AX_BFMEE_CSIINFO0_LDPC_EN)
        | field_prep(u32::from(stbc), B_AX_BFMEE_CSIINFO0_STBC_EN);
    io.w16(R_AX_TRXPTCL_RESP_CSI_CTRL_0, val as u16);
    // rtw89_mac_csi_rrsc_ax: enum rtw89_mac_bf_rrsc_rate bit numbers
    // (mac.h:551): 6M 0, 24M 4, HT MCS0/3/5 8/11/13, VHT 16/19/21,
    // HE 24/27/29.
    let mut rrsc = (1u32 << 0) | (1 << 4);
    if he {
        rrsc |= (1 << 24) | (1 << 27) | (1 << 29);
    }
    if vht {
        rrsc |= (1 << 16) | (1 << 19) | (1 << 21);
    }
    if ht {
        rrsc |= (1 << 8) | (1 << 11) | (1 << 13);
    }
    io.set32(R_AX_TRXPTCL_RESP_CSI_CTRL_0, B_AX_BFMEE_BFPARAM_SEL);
    io.clr32(R_AX_TRXPTCL_RESP_CSI_CTRL_0, B_AX_BFMEE_CSI_FORCE_RETE_EN);
    io.w32(R_AX_TRXPTCL_RESP_CSI_RRSC, rrsc);
}

// ── station port (rtw89_mac_vif_init) ──

/// One station role: port 0, macid 0, band/phy 0.
#[derive(Debug, Clone, Copy)]
pub struct StaVif {
    pub mac_addr: [u8; 6],
    pub bssid: [u8; 6],
    pub net_type: u32,
    pub aid: u16,
    /// `rtwvif_link->trigger` = `bss_conf->he_support` while associated
    /// (`rtw89_vif_type_mapping`, core.c:5715): the AP may send trigger
    /// frames.  Goes into join info (TGR) and the address CAM (TF_TRS).
    pub trigger: bool,
    /// `bss_conf->he_bss_color.color` (0 when the AP is not HE or the
    /// station logic did not supply it): port register and BSSID CAM.
    pub bss_color: u8,
    /// `bss_conf->beacon_int` in TU; 0 = not known (the port then gets
    /// `BCN_INTERVAL` 100, as rtw89).
    pub bcn_int: u16,
    /// `bss_conf->dtim_period`; 0 = not known.
    pub dtim_period: u8,
}

impl StaVif {
    pub fn new(mac_addr: [u8; 6]) -> Self {
        StaVif {
            mac_addr,
            bssid: [0; 6],
            net_type: RTW89_NET_TYPE_NO_LINK,
            aid: 0,
            trigger: false,
            bss_color: 0,
            bcn_int: 0,
            dtim_period: 0,
        }
    }
}

const PORT: u32 = 0;
const MACID: u32 = 0;

/// `rtw89_mac_port_update` for port 0, every step in rtw89's order
/// (mac.c, 2026-12-20; see the module doc for the three steps that do
/// nothing for a lone station port).
pub fn port_update<I: Io + ?Sized>(io: &mut I, vif: &StaVif) {
    let p = R_AX_PORT_CFG_P0;
    // rtw89_mac_port_cfg_func_sw: only when the port is already running.
    // rtw89 sleeps one beacon interval + 1 ms first, so the port is not
    // stopped inside a TBTT window.
    if io.r32(p) & B_AX_PORT_FUNC_EN != 0 {
        io.udelay((u32::from(vif.bcn_int) + 1) * 1000);
        io.clr32(p, B_AX_PORT_FUNC_EN | B_AX_BRK_SETUP);
        io.set32(p, B_AX_TSFTR_RST);
        io.w32(R_AX_BCN_CNT_TMR_P0, 0);
    }
    io.clr32(p, B_AX_TXBCN_RPT_EN);
    io.clr32(p, B_AX_RXBCN_RPT_EN);
    io.mask32(p, B_AX_NET_TYPE_MASK, vif.net_type);
    let linked = vif.net_type != RTW89_NET_TYPE_NO_LINK;
    let infra = vif.net_type == RTW89_NET_TYPE_INFRA;
    if linked {
        io.set32(p, B_AX_TBTT_PROHIB_EN | B_AX_BRK_SETUP);
    } else {
        io.clr32(p, B_AX_TBTT_PROHIB_EN | B_AX_BRK_SETUP);
    }
    if infra {
        io.set32(p, B_AX_RX_BSSID_FIT_EN);
        io.set32(p, B_AX_TSF_UDT_EN);
    } else {
        io.clr32(p, B_AX_RX_BSSID_FIT_EN);
        io.clr32(p, B_AX_TSF_UDT_EN);
    }
    io.clr32(p, B_AX_BCNTX_EN); // station: no beacon TX
                                // bcn_intv
    let bcn_int = if vif.bcn_int != 0 {
        u32::from(vif.bcn_int)
    } else {
        BCN_INTERVAL
    };
    io.mask32(R_AX_BCN_SPACE_CFG_P0, B_AX_BCN_SPACE_MASK, bcn_int);
    // hiq_win (0 unless AP), hiq_dtim, hiq_drop
    io.w8(R_AX_P0MB_HGQ_WINDOW_CFG_0, 0);
    io.set8(
        R_AX_MD_TSFT_STMP_CTL,
        (B_AX_UPD_HGQMD | B_AX_UPD_TIMIE) as u8,
    );
    io.mask16(
        R_AX_DTIM_CTRL_P0,
        B_AX_DTIM_NUM_MASK as u16,
        u16::from(vif.dtim_period),
    );
    let v = io.r32(R_AX_MBSSID_DROP_0);
    io.w32(
        R_AX_MBSSID_DROP_0,
        v & !field_prep(1 << PORT, B_AX_PORT_DROP_4_0_MASK) & !1,
    );
    // bcn setup / hold time, mask area, tbtt early, tbtt agg
    io.mask32(R_AX_TBTT_PROHIB_P0, B_AX_TBTT_SETUP_MASK, BCN_SETUP_DEF);
    io.mask32(R_AX_TBTT_PROHIB_P0, B_AX_TBTT_HOLD_MASK, BCN_HOLD_DEF);
    io.mask32(R_AX_BCN_AREA_P0, B_AX_BCN_MSK_AREA_MASK, BCN_MASK_DEF);
    io.mask16(
        R_AX_TBTTERLYINT_CFG_P0,
        B_AX_TBTTERLY_MASK as u16,
        TBTT_ERLY_DEF,
    );
    io.mask16(
        R_AX_TBTT_AGG_P0,
        B_AX_TBTT_AGG_NUM_MASK as u16,
        TBTT_AGG_DEF,
    );
    // bss_color, mbssid
    io.mask32(
        R_AX_PTCL_BSS_COLOR_0,
        B_AX_BSS_COLOB_AX_PORT_0_MASK,
        u32::from(vif.bss_color),
    );
    io.clr32(R_AX_MBSSID_CTRL, B_AX_P0MB_ALL_MASK);
    io.set32(p, B_AX_PORT_FUNC_EN);
    io.udelay(BCN_ERLY_SET_DLY);
    io.mask32(R_AX_BCNERLYINT_CFG_P0, B_AX_BCNERLY_MASK, BCN_ERLY_DEF);
    // bcn_psr_rpt: bssid_index 0 (a transmitted BSSID)
    io.mask32(R_AX_BCN_PSR_RPT_P0, B_AX_BCAID_P0_MASK, 0);
}

/// `rtw89_mac_dmac_tbl_init` + `rtw89_mac_cmac_tbl_init` (no secure boot).
pub fn tbl_init<I: Io + ?Sized>(io: &mut I, macid: u32) {
    for i in 0..4 {
        io.w32(
            R_AX_FILTER_MODEL_ADDR,
            DMAC_TBL_BASE_ADDR + (macid << 4) + (i << 2),
        );
        io.w32(R_AX_INDIR_ACCESS_ENTRY, 0);
    }
    io.w32(
        R_AX_FILTER_MODEL_ADDR,
        CMAC_TBL_BASE_ADDR + macid * CCTL_INFO_SIZE,
    );
    let words = [0x4, 0x400A_0004, 0, 0, 0, 0x0E43_000B, 0, 0x000B_8109];
    for (i, w) in words.iter().enumerate() {
        io.w32(R_AX_INDIR_ACCESS_ENTRY + 4 * i as u32, *w);
    }
}

fn put(buf: &mut [u8], word: usize, v: u32) {
    buf[word * 4..word * 4 + 4].copy_from_slice(&v.to_le_bytes());
}

/// `rtw89_fw_h2c_macid_pause` (v0 layout: pause_grp[4], mask_grp[4]).
pub fn h2c_macid_pause(macid: u8, pause: bool) -> [u8; 32] {
    let mut b = [0u8; 32];
    let grp = usize::from(macid >> 5);
    let set = 1u32 << (macid & 0x1f);
    put(&mut b, 4 + grp, set);
    if pause {
        put(&mut b, grp, set);
    }
    b
}

/// `rtw89_fw_h2c_role_maintain` w0.
pub fn h2c_role_maintain(macid: u32, upd_mode: u32) -> [u8; 4] {
    (field_prep(macid, 0xff)
        | field_prep(RTW89_SELF_ROLE_CLIENT, 0x300)
        | field_prep(upd_mode, 0x1c00)
        | field_prep(RTW89_WIFI_ROLE_STATION, 0x1_e000)
        | field_prep(0, 0x6_0000) // band
        | field_prep(PORT, 0x38_0000))
    .to_le_bytes()
}

/// `rtw89_fw_h2c_join_info` w0 (v0 format, fw.h RTW89_H2C_JOININFO_W0_*).
/// `dis_conn` is the OP bit; `trigger` the TGR bit (`rtwvif_link->trigger`).
pub fn h2c_join_info(macid: u32, net_type: u32, dis_conn: bool, trigger: bool) -> [u8; 4] {
    (field_prep(macid, 0xff)
        | field_prep(u32::from(dis_conn), 1 << 8)
        | field_prep(0, 1 << 9) // band
        | field_prep(0, 0xc00) // wmm
        | field_prep(u32::from(trigger), 1 << 12)
        | field_prep(PORT, 0xe0_0000)
        | field_prep(net_type, 0x300_0000)
        | field_prep(RTW89_WIFI_ROLE_STATION, 0x3c00_0000)
        | field_prep(RTW89_SELF_ROLE_CLIENT, 0xc000_0000))
    .to_le_bytes()
}

fn cam_hash(a: &[u8; 6]) -> u32 {
    u32::from(a.iter().fold(0u8, |h, b| h ^ b))
}

/// `rtw89_cam_fill_addr_cam_info` + `rtw89_cam_fill_bssid_cam_info`,
/// `rtw89_h2c_addr_cam_v0` (15 words, w0 = 0).  Entry 0, bssid cam 0.
pub fn h2c_addr_cam(vif: &StaVif) -> [u8; 60] {
    let mut b = [0u8; 60];
    let sma = &vif.mac_addr;
    let tma = &vif.bssid;
    put(&mut b, 1, field_prep(ADDR_CAM_ENT_SIZE, 0xff_0000));
    put(
        &mut b,
        2,
        1 | field_prep(vif.net_type, 0x6)
            | field_prep(cam_hash(sma), 0xff_0000)
            | field_prep(cam_hash(tma), 0xff00_0000),
    );
    put(&mut b, 3, 0);
    put(
        &mut b,
        4,
        u32::from_le_bytes([sma[0], sma[1], sma[2], sma[3]]),
    );
    put(
        &mut b,
        5,
        u32::from_le_bytes([sma[4], sma[5], tma[0], tma[1]]),
    );
    put(
        &mut b,
        6,
        u32::from_le_bytes([tma[2], tma[3], tma[4], tma[5]]),
    );
    put(
        &mut b,
        8,
        // PORT_INT 10:8, TSF_SYNC 13:11, TF_TRS 14, MACID 7:0 (cam.h
        // FWCMD_SET_ADDR_*; lsig_txop / tgt_ind / frm_tgt_ind are 0)
        field_prep(PORT, 0x700)
            | field_prep(PORT, 0x3800)
            | field_prep(u32::from(vif.trigger), 1 << 14)
            | field_prep(MACID, 0xff),
    );
    let aid = if vif.net_type == RTW89_NET_TYPE_INFRA {
        u32::from(vif.aid) & 0xfff
    } else {
        0
    };
    put(
        &mut b,
        9,
        aid | field_prep(RTW89_ADDR_CAM_SEC_NORMAL, 0x3_0000),
    );
    put(&mut b, 12, field_prep(BSSID_CAM_ENT_SIZE, 0xff_0000));
    put(
        &mut b,
        13,
        // VALID 0, BB_SEL 1 = 0, MASK 7:2, BSS_COLOR 13:8
        1 | field_prep(RTW89_BSSID_MATCH_ALL, 0xfc)
            | field_prep(u32::from(vif.bss_color), 0x3f00)
            | field_prep(u32::from(tma[0]), 0xff_0000)
            | field_prep(u32::from(tma[1]), 0xff00_0000),
    );
    put(
        &mut b,
        14,
        u32::from_le_bytes([tma[2], tma[3], tma[4], tma[5]]),
    );
    b
}

/// `hal->antenna_tx` as `__rtw89_fw_h2c_set_tx_path` reads it: 0 = not
/// set (RF_AB), else the RF path bits (1 = A, 2 = B, 3 = AB).  Set from
/// the firmware's PHY capability report (`antenna_plan`) at bring-up;
/// read by every default CMAC table sent afterwards.
static ANTENNA_TX: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
pub fn set_antenna_tx(bits: u8) {
    ANTENNA_TX.store(bits & 3, core::sync::atomic::Ordering::Relaxed);
}
pub fn antenna_tx() -> u8 {
    ANTENNA_TX.load(core::sync::atomic::Ordering::Relaxed)
}

/// `rtw89_fw_h2c_default_cmac_tbl` (AX, 8852B: 2 RF paths) with the
/// current `antenna_tx`.
pub fn h2c_default_cmac_tbl(macid: u32) -> [u8; 68] {
    h2c_default_cmac_tbl_ntx(macid, antenna_tx())
}

/// `rtw89_fw_h2c_default_cmac_tbl`; `antenna_tx` as `hal->antenna_tx`
/// (`__rtw89_fw_h2c_set_tx_path`: ntx = antenna_tx or RF_AB, PATH_MAP_B
/// 1 only for RF_AB).
pub fn h2c_default_cmac_tbl_ntx(macid: u32, antenna_tx: u8) -> [u8; 68] {
    let ntx = if antenna_tx == 0 {
        3
    } else {
        u32::from(antenna_tx & 3)
    };
    let map_b = u32::from(ntx == 3);
    let mut w = [0u32; 17];
    w[0] = field_prep(macid, 0x7f) | (1 << 7);
    // SET_CMC_TBL_*: value in u32 word k, all-ones field mask in word k + 8.
    let mut f = |k: usize, mask: u32, v: u32| {
        w[k] |= field_prep(v, mask);
        w[k + 8] |= mask;
    };
    f(1, 1 << 21, 0); // MGQ_RPT_EN (PCIe: tx_rpt_enabled false)
    f(5, 0xe00, 0); // TXPWR_MODE [11:9]
    f(6, 0xf_0000, ntx); // NTX_PATH_EN
    f(6, 0x30_0000, 0); // PATH_MAP_A
    f(6, 0xc0_0000, map_b); // PATH_MAP_B (1 only when ntx == RF_AB)
    f(6, 0x300_0000, 0); // PATH_MAP_C
    f(6, 0xc00_0000, 0); // PATH_MAP_D
    f(6, 0xf000_0000, 0); // ANTSEL A/B/C/D
    f(7, 0xc_0000, 0); // DOPPLER_CTRL
    f(7, 0xf00_0000, 0); // TXPWR_TOLERENCE (sic)
    let mut b = [0u8; 68];
    for (i, v) in w.iter().enumerate() {
        put(&mut b, i, *v);
    }
    b
}

/// `rtw89_fw_h2c_txpath_cmac_tbl`: CCTLINFO_UD with only the TX path
/// fields of `__rtw89_fw_h2c_set_tx_path` (TX path diversity switch).
pub fn h2c_txpath_cmac_tbl(macid: u32, antenna_tx: u8) -> [u8; 68] {
    let ntx = if antenna_tx == 0 {
        3
    } else {
        u32::from(antenna_tx & 3)
    };
    let mut w = [0u32; 17];
    w[0] = field_prep(macid, 0x7f) | (1 << 7);
    let mut f = |k: usize, mask: u32, v: u32| {
        w[k] |= field_prep(v, mask);
        w[k + 8] |= mask;
    };
    f(6, 0xf_0000, ntx);
    f(6, 0x30_0000, 0);
    f(6, 0xc0_0000, u32::from(ntx == 3));
    f(6, 0x300_0000, 0);
    f(6, 0xc00_0000, 0);
    let mut b = [0u8; 68];
    for (i, v) in w.iter().enumerate() {
        put(&mut b, i, *v);
    }
    b
}

/// Send `h2c_txpath_cmac_tbl` (H2C_CAT_MAC, FR_EXCHG, CCTLINFO_UD).
pub fn send_txpath_cmac<H: H2c + ?Sized>(
    h: &mut H,
    macid: u32,
    antenna_tx: u8,
) -> Result<(), MacError> {
    h2c(
        h,
        H2C_CL_MAC_FR_EXCHG,
        H2C_FUNC_MAC_CCTLINFO_UD,
        false,
        true,
        &h2c_txpath_cmac_tbl(macid, antenna_tx),
        "txpath_cmac",
    )
}

/// `__rtw89_phy_tx_path_div_sta_iter`'s choice from the per-path raw
/// averages (`RTW89_TX_DIV_RSSI_RAW_TH` = 2 << RSSI_FACTOR = 4): `Some`
/// path bits when one path is that much stronger, else keep the current.
pub fn tx_div_candidate(rssi_a: u8, rssi_b: u8) -> Option<u8> {
    const TH: u8 = 4;
    if rssi_a > rssi_b.saturating_add(TH) {
        Some(1)
    } else if rssi_b > rssi_a.saturating_add(TH) {
        Some(2)
    } else {
        None
    }
}

/// The firmware's PHY capability report (`RTW89_FWCMD_C2HREG_FUNC_PHY_CAP`
/// answer to `GET_FEATURE` part 0), the fields `rtw89_mac_setup_phycap_
/// part0` reads.  Added 2026-12-21: the port never asked, so it assumed
/// a 2T2R module and transmitted on two streams; Linux takes `tx_nss`,
/// `tx_ant` and `rx_ant` from this report and, for a 1T2R module, sends
/// on path B with TX path diversity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhyCap {
    pub rx_nss: u8,
    pub tx_nss: u8,
    pub tx_ant: u8,
    pub rx_ant: u8,
}

pub const C2HREG_FUNC_PHY_CAP: u32 = 3;
pub const H2CREG_FUNC_GET_FEATURE: u32 = 3;

/// `rtw89_fw_write_h2c_reg` word 0 for `GET_FEATURE` part `part`
/// (AX content_len 0: len = DIV_ROUND_UP(0 + 2, 4) = 1).
pub fn get_feature_w0(part: u8) -> u32 {
    (H2CREG_FUNC_GET_FEATURE & 0x7f) | (1 << 8) | (u32::from(part) << 16)
}

/// Decode the four C2H register words; `None` unless the answer is a PHY
/// capability report.
pub fn parse_phycap(w: [u32; 4]) -> Option<PhyCap> {
    if w[0] & 0x7f != C2HREG_FUNC_PHY_CAP {
        return None;
    }
    Some(PhyCap {
        rx_nss: (w[0] >> 16) as u8,
        tx_nss: w[1] as u8,
        tx_ant: (w[3] >> 8) as u8,
        rx_ant: (w[3] >> 16) as u8,
    })
}

/// What `rtw89_mac_setup_phycap_part0` makes of a report (chip: 2 paths,
/// 2 NSS): (tx_nss, antenna_tx bits (0 = RF_AB), TX path diversity).
pub fn antenna_plan(c: &PhyCap) -> (u8, u8, bool) {
    let tx_nss = if c.tx_nss == 0 { 2 } else { c.tx_nss.min(2) };
    let mut ant = 0u8;
    let mut div = false;
    if c.tx_ant == 1 {
        ant = 2; // RF_B
    }
    if c.tx_nss == 1 && c.tx_ant == 2 && c.rx_ant == 2 {
        ant = 2; // RF_B
        div = true;
    }
    (tx_nss, ant, div)
}

/// `rtw89_fw_msg_reg` for `GET_FEATURE` part 0 (`rtw89_mac_read_phycap`;
/// `cnv_efuse_state` is a no-op on the 8852B).  `counter` is the driver's
/// H2C register counter (`fw_info->h2c_counter`).
pub fn read_phycap<I: Io + ?Sized>(io: &mut I, counter: &mut (u8, u8)) -> Option<[u32; 4]> {
    // h2c_ctrl_reg idle: up to 5 ms in 1 ms steps.
    let mut idle = false;
    for _ in 0..6 {
        if io.r8(R_AX_H2CREG_CTRL) == 0 {
            idle = true;
            break;
        }
        io.udelay(1000);
    }
    if !idle {
        return None;
    }
    io.w32(R_AX_H2CREG_DATA0, get_feature_w0(0));
    for i in 1..4 {
        io.w32(R_AX_H2CREG_DATA0 + 4 * i, 0);
    }
    counter.0 = counter.0.wrapping_add(1);
    let a = R_AX_UDM1 + 1;
    let v = io.r8(a);
    io.w8(a, (v & !0x0f) | (counter.0 & 0x0f));
    io.w8(R_AX_H2CREG_CTRL, 1); // B_AX_H2CREG_TRIGGER
                                // c2h_ctrl_reg set: up to 1 s (RTW89_C2H_TIMEOUT) in 1 us polls;
                                // here 10 us steps.
    let mut ready = false;
    for _ in 0..100_000 {
        if io.r8(R_AX_C2HREG_CTRL) != 0 {
            ready = true;
            break;
        }
        io.udelay(10);
    }
    if !ready {
        return None;
    }
    let mut w = [0u32; 4];
    for (i, x) in w.iter_mut().enumerate() {
        *x = io.r32(R_AX_C2HREG_DATA0 + 4 * i as u32);
    }
    io.w8(R_AX_C2HREG_CTRL, 0);
    counter.1 = counter.1.wrapping_add(1);
    let v = io.r8(a);
    io.w8(a, (v & !0xf0) | ((counter.1 & 0x0f) << 4));
    Some(w)
}

fn h2c<H: H2c + ?Sized>(
    h: &mut H,
    class: u8,
    func: u8,
    rack: bool,
    dack: bool,
    p: &[u8],
    what: &'static str,
) -> Result<(), MacError> {
    h.send(H2C_CAT_MAC, class, func, rack, dack, p)
        .map_err(|_| MacError::H2c(what))
}

/// `rtw89_mac_vif_init` for one station on port 0 / macid 0.
pub fn vif_init<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    vif: &StaVif,
) -> Result<(), MacError> {
    port_update(io, vif);
    tbl_init(io, MACID);
    check_cmac0(io)?;
    h2c(
        h,
        H2C_CL_MAC_FW_OFLD,
        H2C_FUNC_MAC_MACID_PAUSE,
        true,
        false,
        &h2c_macid_pause(MACID as u8, false),
        "macid_pause",
    )?;
    h2c(
        h,
        H2C_CL_MAC_MEDIA_RPT,
        H2C_FUNC_MAC_FWROLE_MAINTAIN,
        false,
        true,
        &h2c_role_maintain(MACID, RTW89_ROLE_CREATE),
        "role_maintain",
    )?;
    h2c(
        h,
        H2C_CL_MAC_MEDIA_RPT,
        H2C_FUNC_MAC_JOININFO,
        false,
        true,
        &h2c_join_info(MACID, vif.net_type, true, vif.trigger),
        "join_info",
    )?;
    h2c(
        h,
        H2C_CL_MAC_ADDR_CAM_UPDATE,
        H2C_FUNC_MAC_ADDR_CAM_UPD,
        false,
        true,
        &h2c_addr_cam(vif),
        "addr_cam",
    )?;
    h2c(
        h,
        H2C_CL_MAC_FR_EXCHG,
        H2C_FUNC_MAC_CCTLINFO_UD,
        false,
        true,
        &h2c_default_cmac_tbl(MACID),
        "cmac_tbl",
    )
}

/// `FW_EDCA_PARAM_*` word of `____rtw89_conf_tx_edca` (mac80211.c:414):
/// TXOP limit 26:16 (32 us units), ECWmax 15:12, ECWmin 11:8, AIFS 7:0 in
/// microseconds.  `aifs = aifsn * slot + sifs` (`rtw89_aifsn_to_aifs`):
/// slot 9 us (short) or 20 us, SIFS 10 us on 2.4 GHz and 16 us on 5 GHz;
/// `ecw = ilog2(cw + 1)`.
pub fn edca_param(
    aifsn: u8,
    cw_min: u16,
    cw_max: u16,
    txop: u16,
    is_2g: bool,
    short_slot: bool,
) -> u32 {
    let ilog2 = |v: u32| 31 - v.max(1).leading_zeros();
    let slot: u32 = if short_slot { 9 } else { 20 };
    let sifs: u32 = if is_2g { 10 } else { 16 };
    let aifs = (u32::from(aifsn) * slot + sifs) & 0xff;
    field_prep(u32::from(txop), 0x7ff_0000)
        | field_prep(ilog2(u32::from(cw_max) + 1), 0xf000)
        | field_prep(ilog2(u32::from(cw_min) + 1), 0xf00)
        | aifs
}

/// `rtw89_fw_h2c_set_edca` payload (fw.c:5637, `H2C_EDCA_LEN` 12): w0 =
/// SEL 1:0 = 0, BAND bit 3 = 0, WMM bit 4 = 0, AC 6:5 (`FW_AC_*`);
/// w1 = `edca_param`.
pub fn h2c_set_edca(fw_ac: u8, param: u32) -> [u8; 12] {
    let mut b = [0u8; 12];
    put(&mut b, 0, field_prep(u32::from(fw_ac), 0x60));
    put(&mut b, 1, param);
    b
}

/// 802.11 default EDCA parameter set of a non-AP station on an OFDM PHY
/// (aCWmin 15, aCWmax 1023; IEEE 802.11-2020 Table 9-155), as mac80211's
/// `ieee80211_set_wmm_default` hands to `conf_tx` before the AP's own WMM
/// element is applied: (firmware AC, AIFSN, CWmin, CWmax, TXOP in 32 us).
pub const EDCA_DEFAULT: [(u8, u8, u16, u16, u16); 4] = [
    (FW_AC_BE, 3, 15, 1023, 0),
    (FW_AC_BK, 7, 15, 1023, 0),
    (FW_AC_VI, 2, 7, 15, 94),
    (FW_AC_VO, 2, 3, 7, 47),
];

/// `rtw89_ops_conf_tx` for one access category.  The HE MU EDCA half
/// (`____rtw89_conf_tx_mu_edca`) is not sent: it only runs when the AP's
/// MU EDCA parameter set was parsed, which the station logic does not do.
pub fn set_edca<H: H2c + ?Sized>(h: &mut H, fw_ac: u8, param: u32) -> Result<(), MacError> {
    h2c(
        h,
        H2C_CL_MAC_FW_OFLD,
        H2C_FUNC_USR_EDCA,
        false,
        true,
        &h2c_set_edca(fw_ac, param),
        "set_edca",
    )
}

/// `rtw89_fw_h2c_pkt_drop` payload (fw.c:11179, `H2C_PKT_DROP_LEN` 24):
/// w0 = SEL 7:0, MACID 15:8, BAND 23:16, PORT 31:24; w1 = MBSSID 7:0,
/// TF_TRS 15:8; w2..w5 = `macid_band_sel` (all 0 here).
pub fn h2c_pkt_drop(sel: u8, macid: u8) -> [u8; 24] {
    let mut b = [0u8; 24];
    put(
        &mut b,
        0,
        u32::from(sel) | (u32::from(macid) << 8) | (PORT << 24),
    );
    b
}

/// `rtw89_mac_pkt_drop_sta` (mac.c:7263): tell the firmware to drop what
/// it still holds for this station, one command per access category
/// (`MACID_BE_ONCE` .. `MACID_VO_ONCE`).  The dropped frames come back as
/// release reports with status `MACID_DROP`.
pub fn pkt_drop_sta<H: H2c + ?Sized>(h: &mut H) -> Result<(), MacError> {
    for sel in [
        PKT_DROP_SEL_MACID_BE_ONCE,
        PKT_DROP_SEL_MACID_BK_ONCE,
        PKT_DROP_SEL_MACID_VI_ONCE,
        PKT_DROP_SEL_MACID_VO_ONCE,
    ] {
        h2c(
            h,
            H2C_CL_MAC_FW_OFLD,
            H2C_FUNC_PKT_DROP,
            false,
            false,
            &h2c_pkt_drop(sel, MACID as u8),
            "pkt_drop",
        )?;
    }
    Ok(())
}

/// `rtw89_fw_h2c_fw_log` payload (fw.c:3141, `H2C_LOG_CFG_LEN` 12): level
/// LOUD (4) 7:0, path = BIT(RTW89_FW_LOG_LEVEL_C2H = 1) 15:8, w1 = the
/// component bitmap (0 when disabled), w2 = 0.
pub fn h2c_fw_log(enable: bool) -> [u8; 12] {
    // BIT(RTW89_FW_LOG_COMP_INIT / _TASK / _PS / _ERROR / _MLO / _SCAN):
    // the enum values are not in the reference copy this was ported from,
    // so "on" is left to whoever needs it with the values at hand.
    let _ = enable;
    let mut b = [0u8; 12];
    put(&mut b, 0, 4 | (2 << 8));
    b
}

/// `rtw89_fw_h2c_fw_log(rtwdev, false)`: what `rtw89_core_start` sends
/// with firmware logging off (the default).  It tells the firmware
/// explicitly that no log component goes out as C2H.
pub fn fw_log_off<H: H2c + ?Sized>(h: &mut H) -> Result<(), MacError> {
    h2c(
        h,
        H2C_CL_FW_INFO,
        H2C_FUNC_LOG_CFG,
        false,
        false,
        &h2c_fw_log(false),
        "fw_log",
    )
}

/// `rtw89_fw_h2c_set_bcn_fltr_cfg` word (fw.c:5792, fw.h
/// RTW89_H2C_BCNFLTR_W0_*) with rtw89's defaults: RSSI threshold -70 dBm
/// (`+ MAX_RSSI`), hysteresis 4, loss count min(60, 127) for this firmware
/// (BEACON_LOSS_COUNT_V1 from 0.29.29.15), mode 0.
///
/// NOT SENT by this port (2026-12-20).  With the filter on, the firmware
/// watches the beacons itself and reports loss / RSSI changes as C2H
/// events (`rtw89_fw_c2h` BCN_FLTR report) that mac80211 turns into
/// connection-loss and CQM events; whether it still passes every beacon
/// to the host is not something the rtw89 sources say.  The station logic
/// here detects a lost AP from the beacons it receives and handles no
/// such C2H, so turning the filter on could only take information away.
pub fn h2c_bcn_fltr(macid: u8, connect: bool) -> [u8; 4] {
    const CNT: u32 = 60;
    const HYST: u32 = 4;
    const THOLD: i32 = -70;
    let c = u32::from(connect);
    (c | (c << 1)
        | (c << 2)
        | field_prep(CNT >> 4, 0xe0)
        | field_prep(CNT & 0xf, 0xf00)
        | field_prep(HYST, 0xf000)
        | field_prep((THOLD + 110) as u32, 0xff_0000)
        | (u32::from(macid) << 24))
        .to_le_bytes()
}

fn cam<H: H2c + ?Sized>(h: &mut H, vif: &StaVif) -> Result<(), MacError> {
    h2c(
        h,
        H2C_CL_MAC_ADDR_CAM_UPDATE,
        H2C_FUNC_MAC_ADDR_CAM_UPD,
        false,
        true,
        &h2c_addr_cam(vif),
        "addr_cam",
    )
}

/// `BSS_CHANGED_BSSID` (mac80211.c:773): `rtw89_cam_bssid_changed` +
/// `rtw89_fw_h2c_cam`.  mac80211 sets the BSSID before authentication, so
/// the BSSID CAM matches the AP while the port is still NO_LINK and the
/// MAC can tell the AP's frames (A3 / A2 match) from the first exchange
/// on.  `vif.bssid` is the new BSSID, `net_type` still NO_LINK.
pub fn bssid_changed<H: H2c + ?Sized>(h: &mut H, vif: &StaVif) -> Result<(), MacError> {
    cam(h, vif)
}

/// Station link up, the H2C part of `rtw89_core_sta_link_assoc`
/// (core.c:5916) in its order, for `vif` already mapped by
/// `rtw89_vif_type_mapping(assoc = true)` (net type INFRA, `trigger`):
/// `rtw89_fw_h2c_assoc_cmac_tbl` (`cmac` from `rtw89_sta::h2c_assoc_cmac_
/// tbl`), `rtw89_fw_h2c_join_info(dis_conn = false)`, `rtw89_fw_h2c_cam`.
/// The caller follows with the RA command (`rtw89_phy_ra_assoc`), then
/// `bf_assoc`, and finishes with `vif_assoc_port` (the port update comes
/// AFTER these in rtw89: `__rtw89_ops_bss_link_assoc`).
///
/// Until 2026-12-20 the order was port update, CAM, CMAC table, join
/// info.  rtw89 tells the firmware about the link (join info) before the
/// CAM carries the AID and before the port starts filtering on the BSSID.
pub fn vif_assoc<H: H2c + ?Sized>(
    h: &mut H,
    vif: &StaVif,
    cmac: &[u8; 68],
) -> Result<(), MacError> {
    h2c(
        h,
        H2C_CL_MAC_FR_EXCHG,
        H2C_FUNC_MAC_CCTLINFO_UD,
        false,
        true,
        cmac,
        "assoc_cmac_tbl",
    )?;
    h2c(
        h,
        H2C_CL_MAC_MEDIA_RPT,
        H2C_FUNC_MAC_JOININFO,
        false,
        true,
        &h2c_join_info(MACID, vif.net_type, false, vif.trigger),
        "join_info",
    )?;
    cam(h, vif)
}

/// `__rtw89_ops_bss_link_assoc` (mac80211.c): `rtw89_mac_port_update`
/// with the associated parameters.  Its other calls: `rtw89_phy_set_bss_
/// color` is a baseband write (not here), `rtw89_chip_cfg_txpwr_ul_tb_
/// offset` belongs to the TX power code, `rtw89_mac_set_he_obss_narrow_
/// bw_ru` only acts on a radar channel with a 6 GHz AP in range, and
/// `rtw89_mac_set_he_tb` is for BE chips.
pub fn vif_assoc_port<I: Io + ?Sized>(io: &mut I, vif: &StaVif) {
    port_update(io, vif);
}

/// Station link down, `rtw89_core_sta_link_disconnect` (core.c:5796) in
/// its order: `rtw89_mac_bf_disassoc`, then for `vif` already mapped back
/// (`net_type` NO_LINK, `trigger` false; the BSSID and AID are still the
/// AP's, mac80211 clears them afterwards) `rtw89_fw_h2c_assoc_cmac_tbl`,
/// `rtw89_fw_h2c_join_info(dis_conn = true)`, `rtw89_fw_h2c_cam`.
///
/// Differences from the first port, each on purpose now:
/// - rtw89 sends the ASSOC CMAC table again here, not the default one;
///   `cmac` is the same table the association sent.
/// - rtw89 does NOT run `rtw89_mac_port_update` on disconnect; the port
///   keeps net type INFRA until the next association or `vif_unlinked`.
pub fn vif_disconnect<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    vif: &StaVif,
    cmac: &[u8; 68],
) -> Result<(), MacError> {
    bfee_ctrl(io, false);
    h2c(
        h,
        H2C_CL_MAC_FR_EXCHG,
        H2C_FUNC_MAC_CCTLINFO_UD,
        false,
        true,
        cmac,
        "assoc_cmac_tbl",
    )?;
    h2c(
        h,
        H2C_CL_MAC_MEDIA_RPT,
        H2C_FUNC_MAC_JOININFO,
        false,
        true,
        &h2c_join_info(MACID, vif.net_type, true, vif.trigger),
        "join_info",
    )?;
    cam(h, vif)
}

/// After the disconnect, what mac80211 does next for a station interface
/// that goes idle: `BSS_CHANGED_BSSID` with the zero BSSID (CAM update)
/// and, NOT in rtw89 at this point, a port update to NO_LINK.  rtw89
/// leaves the port at INFRA with BSSID filtering on until the next
/// `rtw89_mac_port_update`; a station that scans next would then have its
/// probe responses and other APs' beacons filtered by the stale BSSID
/// match unless the RX filter is opened for the scan, which rtw89's scan
/// path does and this port's `scan_filter` may not fully mirror.  So the
/// port is returned to NO_LINK here - one step more than rtw89.
/// `vif` = the unlinked one (zero BSSID, AID 0, NO_LINK).
pub fn vif_unlinked<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    vif: &StaVif,
) -> Result<(), MacError> {
    port_update(io, vif);
    cam(h, vif)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_self_check() {
        assert_eq!(dle_used_size(), DLE_EXPECTED_USED);
        assert_eq!((510 + 2) * 64 / DLE_BOUND_UNIT, 4);
        assert_eq!(rx_mpdu_max_len(), 22);
    }

    #[test]
    fn macid_pause_layout() {
        let b = h2c_macid_pause(0, false);
        assert_eq!(&b[16..20], &1u32.to_le_bytes());
        assert!(b[..16].iter().all(|&x| x == 0));
        let b = h2c_macid_pause(33, true);
        assert_eq!(&b[4..8], &2u32.to_le_bytes());
        assert_eq!(&b[20..24], &2u32.to_le_bytes());
    }

    #[test]
    fn join_and_role() {
        let j = u32::from_le_bytes(h2c_join_info(0, RTW89_NET_TYPE_NO_LINK, true, false));
        assert_eq!(j, (1 << 8) | (1 << 26));
        // associated to an HE AP: OP 0, TGR BIT(12), NET_TYPE 25:24 = 2,
        // WIFI_ROLE 29:26 = 1
        let j = u32::from_le_bytes(h2c_join_info(0, RTW89_NET_TYPE_INFRA, false, true));
        assert_eq!(j, (1 << 12) | (2 << 24) | (1 << 26));
        let r = u32::from_le_bytes(h2c_role_maintain(3, 0));
        assert_eq!(r, 3 | (1 << 13));
    }

    #[test]
    fn gnt_wl_only_value() {
        // rtw89 B_AX_GNT_{WL,BT}_{RFC,BB}_S{0,1}_SW_{VAL,CTRL}: WL val +
        // ctrl and BT ctrl set, BT val clear, both paths.
        assert_eq!(GNT_WL_ONLY, 0x7700_7700);
    }

    #[test]
    fn addr_cam_fields() {
        let mut v = StaVif::new([0x00, 0xe0, 0x4c, 0x88, 0x52, 0xb0]);
        v.bssid = [1, 2, 3, 4, 5, 6];
        let b = h2c_addr_cam(&v);
        let w = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        assert_eq!(w(0), 0);
        assert_eq!(w(1), 0x40 << 16);
        let sh = 0x00 ^ 0xe0 ^ 0x4c ^ 0x88 ^ 0x52 ^ 0xb0;
        let th = 1 ^ 2 ^ 3 ^ 4 ^ 5 ^ 6;
        assert_eq!(w(2), 1 | (sh << 16) | (th << 24));
        assert_eq!(w(4), 0x884c_e000);
        assert_eq!(w(5), 0x0201_b052);
        assert_eq!(w(9), 2 << 16);
        assert_eq!(w(12), 8 << 16);
        assert_eq!(w(13), 1 | (0x3f << 2) | (1 << 16) | (2 << 24));
    }

    #[test]
    fn cmac_tbl_follows_antenna_tx() {
        let w6 = |b: [u8; 68]| u32::from_le_bytes([b[24], b[25], b[26], b[27]]);
        assert_eq!(w6(h2c_default_cmac_tbl_ntx(0, 0)), (3 << 16) | (1 << 22));
        assert_eq!(w6(h2c_default_cmac_tbl_ntx(0, 3)), (3 << 16) | (1 << 22));
        assert_eq!(w6(h2c_default_cmac_tbl_ntx(0, 2)), 2 << 16);
        assert_eq!(w6(h2c_default_cmac_tbl_ntx(0, 1)), 1 << 16);
    }

    #[test]
    fn txpath_cmac_and_diversity_choice() {
        let b = h2c_txpath_cmac_tbl(0, 1);
        let w = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        assert_eq!(w(0), 0x80);
        assert_eq!(w(6), 1 << 16);
        assert_eq!(w(14), 0x0fff_0000);
        assert_eq!(tx_div_candidate(100, 80), Some(1));
        assert_eq!(tx_div_candidate(80, 100), Some(2));
        assert_eq!(tx_div_candidate(100, 97), None);
    }

    #[test]
    fn phycap_report_and_linux_antenna_plan() {
        assert_eq!(get_feature_w0(0), 0x103);
        // func 3, rx_nss 2; tx_nss 2; ant tx 2 rx 2.
        let c = parse_phycap([3 | (2 << 16), 2, 0, (2 << 8) | (2 << 16)]).unwrap();
        assert_eq!(
            c,
            PhyCap {
                rx_nss: 2,
                tx_nss: 2,
                tx_ant: 2,
                rx_ant: 2
            }
        );
        assert_eq!(antenna_plan(&c), (2, 0, false));
        // 1T2R: path B with diversity.
        let c1 = PhyCap {
            rx_nss: 2,
            tx_nss: 1,
            tx_ant: 2,
            rx_ant: 2,
        };
        assert_eq!(antenna_plan(&c1), (1, 2, true));
        // One transmit antenna: path B, no diversity.
        let c2 = PhyCap {
            rx_nss: 2,
            tx_nss: 1,
            tx_ant: 1,
            rx_ant: 2,
        };
        assert_eq!(antenna_plan(&c2), (1, 2, false));
        // Zero = "not said": chip values.
        assert_eq!(antenna_plan(&PhyCap::default()), (2, 0, false));
        assert!(parse_phycap([1, 0, 0, 0]).is_none());
    }

    #[test]
    fn cmac_tbl_masks() {
        let b = h2c_default_cmac_tbl(0);
        let w = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        assert_eq!(w(0), 0x80);
        assert_eq!(w(6), (3 << 16) | (1 << 22));
        assert_eq!(w(14), 0xffff_0000);
        assert_eq!(w(9), 1 << 21);
        assert_eq!(w(13), 0xe00);
    }

    /// Byte-addressed register file + H2C recorder for the port / coex /
    /// H2C-order tests.
    #[derive(Default)]
    struct Regs {
        m: std::collections::BTreeMap<u32, u8>,
        slept_us: u64,
        sent: std::vec::Vec<(u8, u8, bool, bool, std::vec::Vec<u8>)>,
    }
    impl Io for Regs {
        fn r32(&mut self, a: u32) -> u32 {
            u32::from(self.r16(a)) | (u32::from(self.r16(a + 2)) << 16)
        }
        fn w32(&mut self, a: u32, v: u32) {
            self.w16(a, v as u16);
            self.w16(a + 2, (v >> 16) as u16);
        }
        fn r16(&mut self, a: u32) -> u16 {
            u16::from(self.r8(a)) | (u16::from(self.r8(a + 1)) << 8)
        }
        fn w16(&mut self, a: u32, v: u16) {
            self.w8(a, v as u8);
            self.w8(a + 1, (v >> 8) as u8);
        }
        fn r8(&mut self, a: u32) -> u8 {
            self.m.get(&a).copied().unwrap_or(0)
        }
        fn w8(&mut self, a: u32, v: u8) {
            self.m.insert(a, v);
        }
        fn udelay(&mut self, us: u32) {
            self.slept_us += u64::from(us);
        }
    }
    impl H2c for Regs {
        fn send(
            &mut self,
            _cat: u8,
            class: u8,
            func: u8,
            rack: bool,
            dack: bool,
            p: &[u8],
        ) -> Result<(), super::super::rtw89_io::H2cError> {
            self.sent.push((class, func, rack, dack, p.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn port_update_writes_every_rtw89_step() {
        let mut r = Regs::default();
        let mut v = StaVif::new([2, 0, 0, 0, 0, 1]);
        // reset-like junk in the fields the function must overwrite
        r.w32(R_AX_MBSSID_CTRL, 0xffff_ffff);
        r.w32(R_AX_MBSSID_DROP_0, 0x001f_0001);
        port_update(&mut r, &v);
        // NO_LINK: port on, no BSSID filter, no TSF update, 100 TU default
        let cfg = r.r32(R_AX_PORT_CFG_P0);
        assert_ne!(cfg & B_AX_PORT_FUNC_EN, 0);
        assert_eq!(
            cfg & (B_AX_RX_BSSID_FIT_EN | B_AX_TSF_UDT_EN | B_AX_TBTT_PROHIB_EN),
            0
        );
        assert_eq!(r.r32(R_AX_BCN_SPACE_CFG_P0) & B_AX_BCN_SPACE_MASK, 100);
        assert_eq!(r.r32(R_AX_MBSSID_CTRL), 0xff00_0001);
        // PORT_DROP bit of port 0 (BIT(16)) and BIT(0) cleared
        assert_eq!(r.r32(R_AX_MBSSID_DROP_0), 0x001e_0000);
        assert_eq!(r.r32(R_AX_TBTT_PROHIB_P0), 2 | (200 << 16));
        assert_eq!(r.r16(R_AX_TBTTERLYINT_CFG_P0), 5);
        assert_eq!(r.r16(R_AX_TBTT_AGG_P0), 1 << 8);
        assert_eq!(r.r32(R_AX_BCNERLYINT_CFG_P0) & B_AX_BCNERLY_MASK, 160);
        assert_eq!(r.r8(R_AX_MD_TSFT_STMP_CTL) & 3, 3);
        // the port was off: no beacon-interval sleep, only the 20 ms one
        assert_eq!(r.slept_us, 20_000);
        // associated: BSSID filter, TSF sync, the AP's interval / DTIM /
        // colour; the port is running, so one interval + 1 ms first
        v.net_type = RTW89_NET_TYPE_INFRA;
        v.bcn_int = 200;
        v.dtim_period = 3;
        v.bss_color = 0x2a;
        r.slept_us = 0;
        port_update(&mut r, &v);
        let cfg = r.r32(R_AX_PORT_CFG_P0);
        let want = B_AX_PORT_FUNC_EN
            | B_AX_RX_BSSID_FIT_EN
            | B_AX_TSF_UDT_EN
            | B_AX_TBTT_PROHIB_EN
            | B_AX_BRK_SETUP;
        assert_eq!(cfg & want, want);
        assert_eq!(cfg & B_AX_BCNTX_EN, 0);
        assert_eq!(field_get_test(cfg, B_AX_NET_TYPE_MASK), 2);
        assert_eq!(r.r32(R_AX_BCN_SPACE_CFG_P0) & B_AX_BCN_SPACE_MASK, 200);
        assert_eq!(r.r16(R_AX_DTIM_CTRL_P0), 3 << 8);
        assert_eq!(r.r32(R_AX_PTCL_BSS_COLOR_0) & 0x3f, 0x2a);
        assert_eq!(r.slept_us, 201_000 + 20_000);
    }

    fn field_get_test(v: u32, mask: u32) -> u32 {
        (v & mask) >> mask.trailing_zeros()
    }

    #[test]
    fn rts_threshold_and_coex_priority() {
        let mut r = Regs::default();
        r.w32(R_AX_AGG_LEN_HT_0, 0xabcd_0000);
        update_rts_threshold(&mut r);
        // B_AX_RTS_TXTIME_TH_MASK GENMASK(15,8) = 88 >> 5, B_AX_RTS_LEN_TH_
        // MASK GENMASK(7,0) = 4080 >> 4; the upper half untouched
        assert_eq!(r.r32(R_AX_AGG_LEN_HT_0), 0xabcd_0000 | (2 << 8) | 255);
        coex_wl_pri(&mut r);
        assert_eq!(r.r32(R_BTC_BT_COEX_MSK_TABLE), 1 << 3);
        assert_eq!(r.r32(R_AX_WL_PRI_MSK), 1 << 8);
        // B_AX_PLT_EN BIT(8), no TX/RX protection bit
        assert_eq!(r.r16(R_AX_BT_PLT), 0x100);
    }

    #[test]
    fn edca_and_pkt_drop_layouts() {
        // BE on 5 GHz, short slot: AIFS = 3 * 9 + 16 = 43, ECW 4 / 10
        let p = edca_param(3, 15, 1023, 0, false, true);
        assert_eq!(p, (10 << 12) | (4 << 8) | 43);
        // VO on 2.4 GHz, long slot: 2 * 20 + 10 = 50, ECW 2 / 3, TXOP 47
        let p = edca_param(2, 3, 7, 47, true, false);
        assert_eq!(p, (47 << 16) | (3 << 12) | (2 << 8) | 50);
        let b = h2c_set_edca(FW_AC_VO, p);
        // RTW89_SET_EDCA_AC GENMASK(6,5); SEL / BAND / WMM 0
        assert_eq!(&b[0..4], &(3u32 << 5).to_le_bytes());
        assert_eq!(&b[4..8], &p.to_le_bytes());
        assert_eq!(&b[8..12], &[0; 4]);
        // pkt drop: SEL 7:0, MACID 15:8, BAND 23:16, PORT 31:24
        let d = h2c_pkt_drop(PKT_DROP_SEL_MACID_VI_ONCE, 5);
        assert_eq!(&d[0..4], &(2u32 | (5 << 8)).to_le_bytes());
        assert!(d[4..].iter().all(|&x| x == 0));
        let mut r = Regs::default();
        pkt_drop_sta(&mut r).unwrap();
        assert_eq!(r.sent.len(), 4);
        for (i, c) in r.sent.iter().enumerate() {
            assert_eq!((c.0, c.1, c.2, c.3), (9, 0x1b, false, false));
            assert_eq!(c.4[0], i as u8);
        }
        // fw log off: LEVEL 7:0 = LOUD (4), PATH 15:8 = BIT(1), no component
        assert_eq!(h2c_fw_log(false), [4, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // beacon filter word: MON_RSSI 0, MON_BCN 1, MON_EN 2, LOSS_CNT_H3
        // 7:5 = 60 >> 4, L4 11:8 = 60 & 15, HYST 15:12 = 4, THRESHOLD
        // 23:16 = -70 + 110, MAC_ID 31:24
        assert_eq!(
            u32::from_le_bytes(h2c_bcn_fltr(1, true)),
            7 | (3 << 5) | (12 << 8) | (4 << 12) | (40 << 16) | (1 << 24)
        );
    }

    #[test]
    fn link_up_and_down_follow_rtw89_order() {
        let mut r = Regs::default();
        let mut v = StaVif::new([2, 0, 0, 0, 0, 1]);
        v.bssid = [1, 2, 3, 4, 5, 6];
        // BSS_CHANGED_BSSID: one CAM update, NO_LINK, no AID
        bssid_changed(&mut r, &v).unwrap();
        assert_eq!(r.sent.len(), 1);
        assert_eq!((r.sent[0].0, r.sent[0].1), (6, 0));
        v.net_type = RTW89_NET_TYPE_INFRA;
        v.aid = 7;
        v.trigger = true;
        v.bss_color = 9;
        let cmac = [0x55u8; 68];
        r.sent.clear();
        vif_assoc(&mut r, &v, &cmac).unwrap();
        // assoc_cmac_tbl (class 5 func 2), join_info (8, 0), cam (6, 0)
        let order: std::vec::Vec<(u8, u8)> = r.sent.iter().map(|c| (c.0, c.1)).collect();
        assert_eq!(order, [(5, 2), (8, 0), (6, 0)]);
        assert!(r.sent.iter().all(|c| !c.2 && c.3));
        let cam = &r.sent[2].4;
        let w = |i: usize| u32::from_le_bytes(cam[i * 4..i * 4 + 4].try_into().unwrap());
        // W8 TF_TRS BIT(14); W9 AID; W13 BSS colour 13:8
        assert_eq!(w(8), 1 << 14);
        assert_eq!(w(9) & 0xfff, 7);
        assert_eq!((w(13) >> 8) & 0x3f, 9);
        // down: bfee off, assoc cmac again, join with dis_conn, cam
        let mut io = Regs::default();
        io.w32(R_AX_BFMEE_RESP_OPTION, 0xff00_0007);
        v.net_type = RTW89_NET_TYPE_NO_LINK;
        v.trigger = false;
        r.sent.clear();
        vif_disconnect(&mut io, &mut r, &v, &cmac).unwrap();
        assert_eq!(io.r32(R_AX_BFMEE_RESP_OPTION), 0xff00_0000);
        let order: std::vec::Vec<(u8, u8)> = r.sent.iter().map(|c| (c.0, c.1)).collect();
        assert_eq!(order, [(5, 2), (8, 0), (6, 0)]);
        assert_eq!(r.sent[0].4, cmac);
        let j = u32::from_le_bytes(r.sent[1].4[..4].try_into().unwrap());
        assert_eq!(j, (1 << 8) | (1 << 26));
        // AID no longer written once the port is NO_LINK
        let cam = &r.sent[2].4;
        assert_eq!(
            u32::from_le_bytes(cam[36..40].try_into().unwrap()) & 0xfff,
            0
        );
    }

    #[test]
    fn beamformee_setup() {
        let mut r = Regs::default();
        bf_assoc(&mut r, true, true, true, true, false, 1);
        assert_eq!(
            r.r32(R_AX_BFMER_CTRL_0) & B_AX_BFMER_NDP_BFEN,
            B_AX_BFMER_NDP_BFEN
        );
        // NDP standby 0xff at 31:24, BFRP keep (0) at 23:20, three NDPA bits
        assert_eq!(r.r32(R_AX_BFMEE_RESP_OPTION), 0xff00_0007);
        assert_eq!(r.r32(R_AX_TRXPTCL_RESP_CSI_RATE), 0x0003_0303);
        // 6M | 24M | HT 0/3/5 | VHT 0/3/5 | HE 0/3/5
        assert_eq!(r.r32(R_AX_TRXPTCL_RESP_CSI_RRSC), 0x2929_2911);
        let c = r.r32(R_AX_TRXPTCL_RESP_CSI_CTRL_0);
        // NC 2:0 = 1, NR 5:3 = 1, NG 7:6 = 0, CB 9:8 = 1, CS 11:10 = 1,
        // LDPC BIT(12), STBC BIT(13) = 0
        assert_eq!(c & 0xffff, 1 | (1 << 3) | (1 << 8) | (1 << 10) | (1 << 12));
        assert_ne!(c & B_AX_BFMEE_BFPARAM_SEL, 0);
        assert_eq!(c & B_AX_BFMEE_CSI_FORCE_RETE_EN, 0);
        assert_ne!(c & (B_AX_BFMEE_USE_NSTS | B_AX_BFMEE_CSI_GID_SEL), 0);
        // an HT-only beamformer: only the HT report rates
        let mut r = Regs::default();
        bf_assoc(&mut r, true, false, false, true, true, 3);
        assert_eq!(r.r32(R_AX_TRXPTCL_RESP_CSI_RRSC), 0x0000_2911);
        assert_eq!(r.r32(R_AX_TRXPTCL_RESP_CSI_CTRL_0) & 0x3f, 1 | (3 << 3));
        bfee_ctrl(&mut r, false);
        assert_eq!(r.r32(R_AX_BFMEE_RESP_OPTION) & 7, 0);
    }

    #[test]
    fn txq_empty_needs_every_bit() {
        let mut r = Regs::default();
        assert!(!txq_empty(&mut r));
        assert!(!flush_txq(&mut r));
        assert_eq!(r.slept_us, 200_000);
        r.w32(R_AX_DLE_EMPTY0, 0xffff_ffff);
        assert!(flush_txq(&mut r));
    }
}
