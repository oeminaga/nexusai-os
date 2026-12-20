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
//!   * port_update writes only the port-cfg bits a NO_LINK/INFRA station
//!     needs (func_sw, rpt, net_type, bcn_prct, rx_sw, rx_sync, tx_sw,
//!     func_en, bcn_early); beacon interval / HIQ / TBTT / BSS colour /
//!     MBSSID setup is beacon-side and left at reset values.  func_sw does
//!     not sleep a beacon interval (the port is never enabled before here).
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
pub const XTAL_SI_WL_RFC_S0: u8 = 0x80;
pub const XTAL_SI_WL_RFC_S1: u8 = 0x81;
pub const RTW89_RPR_MODE_POH: u32 = 0;
const FULL_BIT_MASK: u8 = 0xff;
const TRXCFG_WAIT_CNT: u32 = 2000;
const BCN_ERLY_DEF: u32 = 160;
const BCN_ERLY_SET_DLY: u32 = 10 * 2 * 1000; // fsleep(us)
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

// ── station port (rtw89_mac_vif_init) ──

/// One station role: port 0, macid 0, band/phy 0.
#[derive(Debug, Clone, Copy)]
pub struct StaVif {
    pub mac_addr: [u8; 6],
    pub bssid: [u8; 6],
    pub net_type: u32,
    pub aid: u16,
}

impl StaVif {
    pub fn new(mac_addr: [u8; 6]) -> Self {
        StaVif {
            mac_addr,
            bssid: [0; 6],
            net_type: RTW89_NET_TYPE_NO_LINK,
            aid: 0,
        }
    }
}

const PORT: u32 = 0;
const MACID: u32 = 0;

/// `rtw89_mac_port_update` for port 0 (SIMPLIFIED, see module doc).
pub fn port_update<I: Io + ?Sized>(io: &mut I, vif: &StaVif) {
    let p = R_AX_PORT_CFG_P0;
    // func_sw: only when the port is already running
    if io.r32(p) & B_AX_PORT_FUNC_EN != 0 {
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
    io.set32(p, B_AX_PORT_FUNC_EN);
    io.udelay(BCN_ERLY_SET_DLY);
    io.mask32(R_AX_BCNERLYINT_CFG_P0, B_AX_BCNERLY_MASK, BCN_ERLY_DEF);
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

/// `rtw89_fw_h2c_join_info` w0 (v0 format).  `dis_conn` is the OP bit.
pub fn h2c_join_info(macid: u32, net_type: u32, dis_conn: bool) -> [u8; 4] {
    (field_prep(macid, 0xff)
        | field_prep(u32::from(dis_conn), 1 << 8)
        | field_prep(0, 1 << 9) // band
        | field_prep(0, 0xc00) // wmm
        | field_prep(0, 1 << 12) // trigger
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
        field_prep(PORT, 0x700) | field_prep(PORT, 0x3800) | field_prep(MACID, 0xff),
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
        1 | field_prep(RTW89_BSSID_MATCH_ALL, 0xfc)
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

/// `rtw89_fw_h2c_default_cmac_tbl` (AX, 8852B: 2 RF paths).
pub fn h2c_default_cmac_tbl(macid: u32) -> [u8; 68] {
    let mut w = [0u32; 17];
    w[0] = field_prep(macid, 0x7f) | (1 << 7);
    // SET_CMC_TBL_*: value in u32 word k, all-ones field mask in word k + 8.
    let mut f = |k: usize, mask: u32, v: u32| {
        w[k] |= field_prep(v, mask);
        w[k + 8] |= mask;
    };
    f(1, 1 << 21, 0); // MGQ_RPT_EN (PCIe: tx_rpt_enabled false)
    f(5, 0xe00, 0); // TXPWR_MODE [11:9]
    f(6, 0xf_0000, 3); // NTX_PATH_EN = RF_AB
    f(6, 0x30_0000, 0); // PATH_MAP_A
    f(6, 0xc0_0000, 1); // PATH_MAP_B (ntx == RF_AB)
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
        &h2c_join_info(MACID, vif.net_type, true),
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

/// Station link up (2026-12-16, BOARD-UNVERIFIED), rtw89 order:
/// `bss_info_changed` (port update + `rtw89_fw_h2c_cam` with the BSSID and
/// AID, `vif.net_type` = INFRA), then `rtw89_core_sta_link_assoc`:
/// `rtw89_fw_h2c_assoc_cmac_tbl` (`cmac` from `rtw89_sta::h2c_assoc_cmac_tbl`)
/// and `rtw89_fw_h2c_join_info` with dis_conn = false.  The RA command
/// (`rtw89_phy_ra_assoc`) follows, sent by the caller.
pub fn vif_assoc<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    vif: &StaVif,
    cmac: &[u8; 68],
) -> Result<(), MacError> {
    port_update(io, vif);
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
        cmac,
        "assoc_cmac_tbl",
    )?;
    h2c(
        h,
        H2C_CL_MAC_MEDIA_RPT,
        H2C_FUNC_MAC_JOININFO,
        false,
        true,
        &h2c_join_info(MACID, vif.net_type, false),
        "join_info",
    )
}

/// Station link down (`rtw89_core_sta_link_disassoc` / `_disconnect`):
/// join info with dis_conn, default CMAC table, port back to NO_LINK and
/// the address CAM refilled without BSSID/AID.  `vif` must already be the
/// unlinked one (`net_type` NO_LINK, `aid` 0).
pub fn vif_disconnect<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    vif: &StaVif,
) -> Result<(), MacError> {
    h2c(
        h,
        H2C_CL_MAC_MEDIA_RPT,
        H2C_FUNC_MAC_JOININFO,
        false,
        true,
        &h2c_join_info(MACID, vif.net_type, true),
        "join_info",
    )?;
    h2c(
        h,
        H2C_CL_MAC_FR_EXCHG,
        H2C_FUNC_MAC_CCTLINFO_UD,
        false,
        true,
        &h2c_default_cmac_tbl(MACID),
        "cmac_tbl",
    )?;
    port_update(io, vif);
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
        let j = u32::from_le_bytes(h2c_join_info(0, RTW89_NET_TYPE_NO_LINK, true));
        assert_eq!(j, (1 << 8) | (1 << 26));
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
    fn cmac_tbl_masks() {
        let b = h2c_default_cmac_tbl(0);
        let w = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        assert_eq!(w(0), 0x80);
        assert_eq!(w(6), (3 << 16) | (1 << 22));
        assert_eq!(w(14), 0xffff_0000);
        assert_eq!(w(9), 1 << 21);
        assert_eq!(w(13), 0xe00);
    }
}
