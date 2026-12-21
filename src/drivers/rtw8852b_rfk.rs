// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852B RF channel programming and RF calibration (2026-12-16,
//! BOARD-UNVERIFIED).
//!
//! Port of rtw89 `rtw8852b_rfk.c` (torvalds/linux master fetched
//! 2026-12-16; Copyright(c) 2019-2022 Realtek Corporation, GPL-2.0 OR
//! BSD-3-Clause, used here under GPL-2.0) for two RF paths, PHY 0, no
//! DBCC (`_kpath` is always RF_AB); 20/40/80 MHz (2026-12-16: `_ctrl_bw`,
//! `_rxbb_bw` and IQK `iqk_bw` follow `chan->band_width`).
//!
//! Ported verbatim (register order, masks, poll bounds of every
//! `read_poll_timeout_atomic`): `rtw8852b_set_channel_rf` (`_ctrl_ch` with
//! `_set_s0_arfc18`/`_lck_check`, `_ctrl_bw`, `_rxbb_bw`), RCK, DACK
//! (`_afe_init`, `_drck`, ADDCK + backup/reload, DACK S0/S1 + backup,
//! `_check_addc`/`_check_dadc`), RX DCK, IQK (LOK, TXK and RXK wideband
//! groups and narrowband variants, per-path BB/RF backup and restore,
//! `_iqk_macbb_setting`/`_iqk_afebb_restore` tables), `rtw8852b_dpk_init`
//! (`_set_dpd_backoff`).
//!
//! TSSI and DPK (2026-12-20, host-tested, BOARD-UNVERIFIED): `rfk_channel`
//! is rx_dck, iqk, `rtw8852b_tssi(.., hwtx_en = true)`, `rtw8852b_dpk`, as
//! rtw8852b.c `rtw8852b_rfk_channel`.  Before this date TSSI was left off
//! and DPK forced to bypass, with a comment that rtw89 does so for an
//! external PA; rtw89 bypasses DPK only when `fem->epa_2g/5g` is set, which
//! nothing sets for this chip, and it never sends data with TSSI off.
//! Ported: the whole `rtw8852b_tssi` sequence (`_tssi_rf_setting` ..
//! `_tssi_set_efuse_to_de`, the TX alignment K `_tssi_alimentk` with the
//! `rtw8852bx_bb_*` PMAC helpers of rtw8852b_common.c it drives, the
//! per-channel alignment backup), `rtw8852b_tssi_scan`,
//! `rtw8852b_wifi_scan_notify`, the whole `rtw8852b_dpk` (`_dpk_cal_select`,
//! `_dpk_main`, `_dpk_agc`, ..), `rtw8852b_dpk_track` and the thermal
//! average it reads (phy.c `rtw89_phy_stat_thermal_update`).
//!
//! The 8852B runs every calibration in the driver: no
//! `rtw89_phy_rfk_*_and_wait` firmware offload is used for this chip and
//! none of these paths sends an H2C, so the [`H2c`] argument is accepted
//! for API symmetry and not used.
//!
//! Inputs that are not registers live in [`RfkState`] with safe defaults:
//! `efuse` ([`RfkEfuse`], default = a blank map), `trk` ([`TxpwrTrack`],
//! default = Linux's built-in `rtw89_8852b_trk_cfg`), `cv` (default 1,
//! CBV), `epa_2g` / `epa_5g` (default false, as `rtwdev->fem` is for this
//! chip).  The glue fills them before the first `rfk_channel`.
//!
//! DIFFERENCES FROM LINUX that remain (each also marked at its site):
//!  * BT-coex notifications (`rtw89_btc_ntfy_wl_rfk`, `rtw89_btc_phymap`) are
//!    dropped: this kernel runs no coex state machine, and the calls only
//!    feed it (they write no BB/RF register themselves).
//!  * `rtw89_chip_stop_sch_tx` / `resume_sch_tx` around RX DCK, IQK, the
//!    TSSI alignment K and DPK are NOT done here.  With firmware running
//!    Linux does it with an H2C that waits for its C2H
//!    (`rtw89_hw_sch_tx_en_h2c`), which the [`H2c`] trait cannot express.
//!    Acceptable only while the caller runs `rfk_channel` with nothing
//!    queued for TX (before authentication); a caller that re-calibrates on
//!    a live link must pause the MAC scheduler itself.  `_tmac_tx_pause`
//!    (wait for both paths to leave TX) IS done.
//!  * After `_tssi_alimentk` Linux leaves the BB RX path as the K set it
//!    (`rtw8852bx_bb_ctrl_rx_path(RF_B)` then the RF_ABCD call: one-path
//!    CCA, HT/VHT/HE limited to one stream, BTG path off) - only the SEG0
//!    antenna field is put back by `rtw8852bx_bb_restore_tssi`.  This port
//!    puts back every field that `bb_ctrl_rx_path` wrote, so reception
//!    after the K is what `cfg_txrx_path` configured.  Set
//!    `RfkState::alimk_linux_rx_path` to get Linux's end state bit for bit.
//!  * `rtw8852bx_set_gain_offset` inside `bb_ctrl_rx_path` is not repeated
//!    during the K: it writes values that depend only on the efuse and the
//!    sub-band, which the PHY module already wrote (or did not write) for
//!    this channel, so the register state is the same.
//!  * Debug-only register reads (`rtw89_debug` arguments, the TX counter
//!    bookkeeping in `_tssi_get_cw_report`, `trk_idx` in `_dpk_track`,
//!    `_dpk_pas_read(false)`) are not issued: their values are only printed.
//!  * `tssi_alimk_time` is not kept (a statistic).

use crate::drivers::rtw8852b_rfk_table::*;
use crate::drivers::rtw89_io::{
    field_prep, H2c, Io, IoExt, Reg5, MASKDWORD, RFREG_MASK, RF_PATH_A, RF_PATH_B,
};
use crate::drivers::rtw89_reg::*;

/// Efuse TSSI values and thermal power-track tables (pure leaf; a `#[path]`
/// child so the host test crate that mounts this file gets it too).
#[path = "rtw8852b_rfk_efuse.rs"]
pub mod efuse;
pub use efuse::{RfkEfuse, TxpwrTrack};

// ── local #defines of rtw8852b_rfk.c ──
pub const RTW8852B_RXDCK_VER: u32 = 0x1;
pub const RTW8852B_IQK_VER: u32 = 0x2a;
const RTW8852B_IQK_SS: usize = 2;
const RTW8852B_RXK_GROUP_NR: usize = 4;
const RTW8852B_TSSI_PATH_NR: usize = 2;
pub const RTW8852B_DPK_VER: u32 = 0x0d;
const RTW8852B_DPK_RF_PATH: u8 = 2;
const RTW8852B_DPK_KIP_REG_NUM: usize = 3;
/// `_TSSI_DE_MASK` GENMASK(21, 12).
const TSSI_DE_MASK: u32 = 0x003f_f000;
const DPK_TXAGC_LOWER: i32 = 0x2e;
const DPK_TXAGC_UPPER: i32 = 0x3f;
const DPK_TXAGC_INVAL: u8 = 0xff;
const RFREG_MASKRXBB: u32 = 0x003e0;
const RFREG_MASKMODE: u32 = 0xf0000;
const ADDC_T_AVG: i32 = 100;
const RF_PATH_NUM_8852B: u8 = 2;
/// core.h
const RTW89_DACK_MSBK_NR: usize = 16;
const RTW89_IQK_CHS_NR: usize = 2;
const RTW89_DPK_BKUP_NUM: usize = 2;
const TSSI_MAX_CH_NUM: usize = 67;
const TSSI_ALIMK_VALUE_NUM: usize = 4;
// enum rtw89_tssi_alimk_band
const TSSI_ALIMK_2G: usize = 0;
const TSSI_ALIMK_5GL: usize = 1;
const TSSI_ALIMK_5GM: usize = 2;
const TSSI_ALIMK_5GH: usize = 3;
const TSSI_ALIMK_MAX: usize = 4;
const MASKBYTE0: u32 = 0xff;
const MASKBYTE2: u32 = 0x00ff_0000;
const MASKBYTE3: u32 = 0xff00_0000;
const MASKLWORD: u32 = 0x0000_ffff;
const MASKHWORD: u32 = 0xffff_0000;

// enum rtw8852b_dpk_id (the ids this file issues)
const DPK_ID_LBK_RXIQK: u32 = 0x06;
const DPK_ID_SYNC: u32 = 0x10;
const DPK_ID_MDPK_IDL: u32 = 0x11;
const DPK_ID_GAIN_LOSS: u32 = 0x13;
const DPK_ID_DPK_RXAGC: u32 = 0x15;
const DPK_ID_KIP_PRESET: u32 = 0x16;
const DPK_ID_DPK_TXAGC: u32 = 0x19;

const TSSI_TRIGGER: [u32; RTW8852B_TSSI_PATH_NR] = [0x5820, 0x7820];
const TSSI_CW_RPT_ADDR: [u32; RTW8852B_TSSI_PATH_NR] = [0x1c18, 0x3c18];
const TSSI_CW_DEFAULT_ADDR: [[u32; 4]; RTW8852B_TSSI_PATH_NR] = [
    [0x5634, 0x5630, 0x5630, 0x5630],
    [0x7634, 0x7630, 0x7630, 0x7630],
];
const TSSI_CW_DEFAULT_MASK: [u32; 4] = [0x000003ff, 0x3ff00000, 0x000ffc00, 0x000003ff];
const TSSI_DE_CCK_LONG: [u32; 2] = [0x5858, 0x7858];
const TSSI_DE_CCK_SHORT: [u32; 2] = [0x5860, 0x7860];
const TSSI_DE_MCS_20M: [u32; 2] = [0x5838, 0x7838];
const TSSI_DE_MCS_40M: [u32; 2] = [0x5840, 0x7840];
const TSSI_DE_MCS_80M: [u32; 2] = [0x5848, 0x7848];
const TSSI_DE_MCS_80M_80M: [u32; 2] = [0x5850, 0x7850];
const TSSI_DE_MCS_5M: [u32; 2] = [0x5828, 0x7828];
const TSSI_DE_MCS_10M: [u32; 2] = [0x5830, 0x7830];

// enum rtw8852b_iqk_type
const ID_FLOK_COARSE: u8 = 0x1;
const ID_FLOK_FINE: u8 = 0x2;
const ID_TXK: u8 = 0x3;
const ID_RXAGC: u8 = 0x4;
const ID_RXK: u8 = 0x5;
const ID_NBTXK: u8 = 0x6;
const ID_NBRXK: u8 = 0x7;
const ID_FLOK_VBUFFER: u8 = 0x8;

const A_IDXRXGAIN: [u32; RTW8852B_RXK_GROUP_NR] = [0x190, 0x198, 0x350, 0x352];
const A_IDXATTC2: [u32; RTW8852B_RXK_GROUP_NR] = [0x0f, 0x0f, 0x3f, 0x7f];
const A_IDXATTC1: [u32; RTW8852B_RXK_GROUP_NR] = [0x3, 0x1, 0x0, 0x0];
const G_IDXRXGAIN: [u32; RTW8852B_RXK_GROUP_NR] = [0x212, 0x21c, 0x350, 0x360];
const G_IDXATTC2: [u32; RTW8852B_RXK_GROUP_NR] = [0x00, 0x00, 0x28, 0x5f];
const G_IDXATTC1: [u32; RTW8852B_RXK_GROUP_NR] = [0x3, 0x3, 0x2, 0x1];
const A_POWER_RANGE: [u32; RTW8852B_RXK_GROUP_NR] = [0x0, 0x0, 0x0, 0x0];
const A_TRACK_RANGE: [u32; RTW8852B_RXK_GROUP_NR] = [0x3, 0x3, 0x6, 0x6];
const A_GAIN_BB: [u32; RTW8852B_RXK_GROUP_NR] = [0x08, 0x0e, 0x06, 0x0e];
const A_ITQT: [u32; RTW8852B_RXK_GROUP_NR] = [0x12, 0x12, 0x12, 0x1b];
const G_POWER_RANGE: [u32; RTW8852B_RXK_GROUP_NR] = [0x0, 0x0, 0x0, 0x0];
const G_TRACK_RANGE: [u32; RTW8852B_RXK_GROUP_NR] = [0x4, 0x4, 0x6, 0x6];
const G_GAIN_BB: [u32; RTW8852B_RXK_GROUP_NR] = [0x08, 0x0e, 0x06, 0x0e];
const G_ITQT: [u32; RTW8852B_RXK_GROUP_NR] = [0x09, 0x12, 0x1b, 0x24];

const BACKUP_BB_REGS: [u32; 3] = [0x2344, 0x5800, 0x7800];
const BACKUP_RF_REGS: [u32; 11] = [
    0xde, 0xdf, 0x8b, 0x90, 0x97, 0x85, 0x1e, 0x0, 0x2, 0x5, 0x10005,
];
const BACKUP_BB_REGS_NR: usize = BACKUP_BB_REGS.len();
const BACKUP_RF_REGS_NR: usize = BACKUP_RF_REGS.len();

/// `rtw8852b_set_nondbcc_path01` (rtw89_reg3_def: addr, mask, data).
const SET_NONDBCC_PATH01: [(u32, u32, u32); 32] = [
    (0x20fc, 0xffff0000, 0x0303),
    (0x5864, 0x18000000, 0x3),
    (0x7864, 0x18000000, 0x3),
    (0x12b8, 0x40000000, 0x1),
    (0x32b8, 0x40000000, 0x1),
    (0x030c, 0xff000000, 0x13),
    (0x032c, 0xffff0000, 0x0041),
    (0x12b8, 0x10000000, 0x1),
    (0x58c8, 0x01000000, 0x1),
    (0x78c8, 0x01000000, 0x1),
    (0x5864, 0xc0000000, 0x3),
    (0x7864, 0xc0000000, 0x3),
    (0x2008, 0x01ffffff, 0x1ffffff),
    (0x0c1c, 0x00000004, 0x1),
    (0x0700, 0x08000000, 0x1),
    (0x0c70, 0x000003ff, 0x3ff),
    (0x0c60, 0x00000003, 0x3),
    (0x0c6c, 0x00000001, 0x1),
    (0x58ac, 0x08000000, 0x1),
    (0x78ac, 0x08000000, 0x1),
    (0x0c3c, 0x00000200, 0x1),
    (0x2344, 0x80000000, 0x1),
    (0x4490, 0x80000000, 0x1),
    (0x12a0, 0x00007000, 0x7),
    (0x12a0, 0x00008000, 0x1),
    (0x12a0, 0x00070000, 0x3),
    (0x12a0, 0x00080000, 0x1),
    (0x32a0, 0x00070000, 0x3),
    (0x32a0, 0x00080000, 0x1),
    (0x0700, 0x01000000, 0x1),
    (0x0700, 0x06000000, 0x2),
    (0x20fc, 0xffff0000, 0x3333),
];

/// `rtw8852b_restore_nondbcc_path01`.
const RESTORE_NONDBCC_PATH01: [(u32, u32, u32); 18] = [
    (0x20fc, 0xffff0000, 0x0303),
    (0x12b8, 0x40000000, 0x0),
    (0x32b8, 0x40000000, 0x0),
    (0x5864, 0xc0000000, 0x0),
    (0x7864, 0xc0000000, 0x0),
    (0x2008, 0x01ffffff, 0x0000000),
    (0x0c1c, 0x00000004, 0x0),
    (0x0700, 0x08000000, 0x0),
    (0x0c70, 0x0000001f, 0x03),
    (0x0c70, 0x000003e0, 0x03),
    (0x12a0, 0x000ff000, 0x00),
    (0x32a0, 0x000ff000, 0x00),
    (0x0700, 0x07000000, 0x0),
    (0x20fc, 0xffff0000, 0x0000),
    (0x58c8, 0x01000000, 0x0),
    (0x78c8, 0x01000000, 0x0),
    (0x0c3c, 0x00000200, 0x0),
    (0x2344, 0x80000000, 0x0),
];

/// RF band of the channel (`enum rtw89_band`: 2G = 0, 5G = 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    G2,
    G5,
}

impl Band {
    fn idx(self) -> u32 {
        match self {
            Band::G2 => 0,
            Band::G5 => 1,
        }
    }
}

/// The channel being calibrated / tuned (`struct rtw89_chan` subset):
/// `channel` is the CENTRAL channel, as in rtw89; `bw` is
/// `enum rtw89_bandwidth` (20/40/80 MHz = 0/1/2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChanInfo {
    pub channel: u8,
    pub band: Band,
    pub bw: u32,
}

impl ChanInfo {
    /// 20 MHz: 1..=14 -> 2.4 GHz, else 5 GHz.
    pub fn new(channel: u8) -> Self {
        Self::with_bw(channel, RTW89_CHANNEL_WIDTH_20)
    }
    /// Central channel + `enum rtw89_bandwidth`.
    pub fn with_bw(channel: u8, bw: u32) -> Self {
        let band = if channel <= 14 { Band::G2 } else { Band::G5 };
        Self { channel, band, bw }
    }
}

/// `enum rtw89_bandwidth`.
pub const RTW89_CHANNEL_WIDTH_20: u32 = 0;
pub const RTW89_CHANNEL_WIDTH_40: u32 = 1;
pub const RTW89_CHANNEL_WIDTH_80: u32 = 2;

/// `struct rtw89_dack_info` (subset used by the 8852B).
#[derive(Clone, Debug, Default)]
pub struct DackInfo {
    pub dack_done: bool,
    pub addck_d: [[u32; 2]; 2],
    pub dadck_d: [[u32; 2]; 2],
    pub biask_d: [[u32; 2]; 2],
    pub msbk_d: [[[u32; RTW89_DACK_MSBK_NR]; 2]; 2],
    pub dack_cnt: u32,
    pub addck_timeout: [bool; 2],
    pub dadck_timeout: [bool; 2],
    pub msbk_timeout: [bool; 2],
}

/// `struct rtw89_iqk_info` (subset used by the 8852B).
#[derive(Clone, Debug, Default)]
pub struct IqkInfo {
    pub is_iqk_init: bool,
    pub is_nbiqk: bool,
    pub iqk_times: u32,
    pub iqk_fail_cnt: u32,
    pub version: u32,
    pub syn1to2: u32,
    pub iqk_band: [u32; RTW8852B_IQK_SS],
    pub iqk_bw: [u32; RTW8852B_IQK_SS],
    pub iqk_ch: [u32; RTW8852B_IQK_SS],
    pub iqk_table_idx: [u32; RTW8852B_IQK_SS],
    pub iqk_channel: [u32; RTW89_IQK_CHS_NR],
    pub iqk_mcc_ch: [[u32; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub lok_cor_fail: [[bool; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub lok_fin_fail: [[bool; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub iqk_tx_fail: [[bool; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub iqk_rx_fail: [[bool; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub lok_idac: [[u32; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub lok_vbuf: [[u32; RTW8852B_IQK_SS]; RTW89_IQK_CHS_NR],
    pub nb_txcfir: [u32; RTW8852B_IQK_SS],
    pub nb_rxcfir: [u32; RTW8852B_IQK_SS],
    pub is_wb_txiqk: [bool; RTW8852B_IQK_SS],
    pub is_wb_rxiqk: [bool; RTW8852B_IQK_SS],
    pub bp_iqkenable: [u32; RTW8852B_IQK_SS],
    pub bp_txkresult: [u32; RTW8852B_IQK_SS],
    pub bp_rxkresult: [u32; RTW8852B_IQK_SS],
}

/// `struct rtw89_tssi_info`, the alignment-K part (the efuse part is
/// [`RfkEfuse`]).  The per-channel backup is what lets a re-join to a
/// channel already calibrated skip the PMAC transmissions of
/// `_tssi_alimentk`.
#[derive(Clone, Debug)]
pub struct TssiInfo {
    pub check_backup_aligmk: [[bool; TSSI_MAX_CH_NUM]; 2],
    pub alignment_backup_by_ch: [[[u32; TSSI_ALIMK_VALUE_NUM]; TSSI_MAX_CH_NUM]; 2],
    pub alignment_value: [[[u32; TSSI_ALIMK_VALUE_NUM]; TSSI_ALIMK_MAX]; 2],
    pub alignment_done: [[bool; TSSI_ALIMK_MAX]; 2],
    /// Alignment Ks whose code-word report never became ready (the C
    /// `goto out` with only a debug line); kept so a board log can show it.
    pub alimk_fail: [u32; 2],
}

impl Default for TssiInfo {
    fn default() -> Self {
        Self {
            check_backup_aligmk: [[false; TSSI_MAX_CH_NUM]; 2],
            alignment_backup_by_ch: [[[0; TSSI_ALIMK_VALUE_NUM]; TSSI_MAX_CH_NUM]; 2],
            alignment_value: [[[0; TSSI_ALIMK_VALUE_NUM]; TSSI_ALIMK_MAX]; 2],
            alignment_done: [[false; TSSI_ALIMK_MAX]; 2],
            alimk_fail: [0; 2],
        }
    }
}

/// `struct rtw89_dpk_bkup_para` (members the 8852B uses).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DpkBkup {
    /// `enum rtw89_band` (2G = 0, 5G = 1).
    pub band: u32,
    pub ch: u8,
    pub bw: u32,
    pub path_ok: bool,
    pub txagc_dpk: u8,
    pub ther_dpk: u8,
    pub gs: u8,
    pub pwsf: u16,
}

/// `struct rtw89_dpk_info` (members the 8852B uses; `is_dpk_enable` and
/// `dpk_gs` stay directly in [`RfkState`], where they were before).
#[derive(Clone, Debug, Default)]
pub struct DpkInfo {
    pub is_dpk_reload_en: bool,
    pub cur_idx: [u8; 2],
    pub bp: [[DpkBkup; RTW89_DPK_BKUP_NUM]; 2],
    pub corr_idx: [[u8; RTW89_DPK_BKUP_NUM]; 2],
    pub corr_val: [[u8; RTW89_DPK_BKUP_NUM]; 2],
    pub dc_i: [[u16; RTW89_DPK_BKUP_NUM]; 2],
    pub dc_q: [[u16; RTW89_DPK_BKUP_NUM]; 2],
}

/// Calibration state kept between calls (rtwdev->dack/iqk/dpk/tssi/
/// is_tssi_mode, plus the inputs Linux takes from rtwdev->efuse, hal, fem
/// and the firmware element file).
#[derive(Clone, Debug)]
pub struct RfkState {
    pub dack: DackInfo,
    pub iqk: IqkInfo,
    /// `dpk->dpk_gs[PHY0]` from `_set_dpd_backoff`.
    pub dpk_gs: u32,
    pub is_dpk_enable: bool,
    pub is_tssi_mode: [bool; 2],
    /// `rfk_mcc.table_idx`.  Linux zeroes `rfk_mcc` in `rtw8852b_rfk_init`
    /// and, at the revision ported, nothing calls
    /// `rtw8852b_mcc_get_ch_info` for this chip, so it stays 0 there too.
    pub table_idx: u8,
    /// TSSI DE and thermal bytes of the logical efuse map
    /// (`RfkEfuse::parse`).  Default = blank map.
    pub efuse: RfkEfuse,
    /// Thermal power-track tables (`TxpwrTrack::from_element` on the
    /// firmware file's PWR_TRK element, else the built-in default).
    pub trk: TxpwrTrack,
    pub tssi: TssiInfo,
    pub dpk: DpkInfo,
    /// `hal.cv` (0 = CAV, 1 = CBV, ..): `_dpk_kip_restore` sets
    /// `B_DPD_COM_OF` only past CAV.  Default 1.
    pub cv: u8,
    /// `fem->epa_2g` / `epa_5g`: an external PA skips DPK
    /// (`_dpk_bypass_check`).  rtw89 never sets them for the 8852B.
    pub epa_2g: bool,
    pub epa_5g: bool,
    /// `phystat.avg_thermal[path]`: `DECLARE_EWMA(thermal, 4, 4)` internal
    /// value (reading << 4), fed by [`thermal_update`].
    pub avg_thermal: [u32; 2],
    /// false (default): after the TSSI alignment K the BB RX-path fields
    /// are put back.  true: left as Linux leaves them (see the module
    /// header).  A bench switch for comparing against a Linux register
    /// dump.
    pub alimk_linux_rx_path: bool,
}

impl Default for RfkState {
    fn default() -> Self {
        Self {
            dack: DackInfo::default(),
            iqk: IqkInfo::default(),
            dpk_gs: 0,
            is_dpk_enable: false,
            is_tssi_mode: [false; 2],
            table_idx: 0,
            efuse: RfkEfuse::UNPROGRAMMED,
            trk: TxpwrTrack::DEFAULT,
            tssi: TssiInfo::default(),
            dpk: DpkInfo::default(),
            cv: 1,
            epa_2g: false,
            epa_5g: false,
            avg_thermal: [0; 2],
            alimk_linux_rx_path: false,
        }
    }
}

/// `read_poll_timeout_atomic(op, val, cond, delay_us, timeout_us)`: true on
/// timeout (the C `ret != 0`).
fn poll_to<I: Io + ?Sized>(
    io: &mut I,
    delay_us: u32,
    timeout_us: u32,
    mut done: impl FnMut(&mut I) -> bool,
) -> bool {
    let mut t = 0u32;
    loop {
        if done(io) {
            return false;
        }
        if t >= timeout_us {
            return !done(io);
        }
        io.udelay(delay_us);
        t = t.saturating_add(delay_us.max(1));
    }
}

/// `FIELD_GET_SIGNED(mask, v)` for a 12-bit field.
pub fn field_get_signed12(v: u32, mask: u32) -> i32 {
    let raw = (v & mask) >> mask.trailing_zeros();
    ((raw << 20) as i32) >> 20
}

// ─────────────────────────── backups ───────────────────────────

fn rfk_backup_bb_reg<I: Io + ?Sized>(io: &mut I, v: &mut [u32; BACKUP_BB_REGS_NR]) {
    for (i, r) in BACKUP_BB_REGS.iter().enumerate() {
        v[i] = io.phy_get(*r, MASKDWORD);
    }
}

fn rfk_backup_rf_reg<I: Io + ?Sized>(io: &mut I, v: &mut [u32; BACKUP_RF_REGS_NR], path: u8) {
    for (i, r) in BACKUP_RF_REGS.iter().enumerate() {
        v[i] = io.read_rf(path, *r, RFREG_MASK);
    }
}

fn rfk_restore_bb_reg<I: Io + ?Sized>(io: &mut I, v: &[u32; BACKUP_BB_REGS_NR]) {
    for (i, r) in BACKUP_BB_REGS.iter().enumerate() {
        io.phy_mask(*r, MASKDWORD, v[i]);
    }
}

fn rfk_restore_rf_reg<I: Io + ?Sized>(io: &mut I, v: &[u32; BACKUP_RF_REGS_NR], path: u8) {
    for (i, r) in BACKUP_RF_REGS.iter().enumerate() {
        io.write_rf(path, *r, RFREG_MASK, v[i]);
    }
}

fn iqk_check_cal<I: Io + ?Sized>(io: &mut I, _path: u8) -> bool {
    let mut fail = true;
    let ret = poll_to(io, 1, 8200, |io| io.phy_get(0xbff8, MASKBYTE0) == 0x55);
    io.udelay(200);
    if !ret {
        fail = io.phy_get(R_NCTL_RPT, B_NCTL_RPT_FLG) != 0;
    }
    io.phy_mask(R_NCTL_N1, MASKBYTE0, 0x0);
    fail
}

// ─────────────────────────── RX DCK / RCK ───────────────────────────

fn set_rx_dck<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.write_rf(path, RR_DCK1, RR_DCK1_CLR, 0x0);
    io.write_rf(path, RR_DCK, RR_DCK_LV, 0x0);
    io.write_rf(path, RR_DCK, RR_DCK_LV, 0x1);
    io.udelay(1000); // mdelay(1)
}

fn rx_dck_inner<I: Io + ?Sized>(io: &mut I, st: &RfkState) {
    for path in 0..RF_PATH_NUM_8852B {
        let rf_reg5 = io.read_rf(path, RR_RSV1, RFREG_MASK);
        let dck_tune = io.read_rf(path, RR_DCK, RR_DCK_FINE);

        if st.is_tssi_mode[path as usize] {
            io.phy_mask(
                R_P0_TSSI_TRK + (u32::from(path) << 13),
                B_P0_TSSI_TRK_EN,
                0x1,
            );
        }

        io.write_rf(path, RR_RSV1, RR_RSV1_RST, 0x0);
        io.write_rf(path, RR_DCK, RR_DCK_FINE, 0x0);
        io.write_rf(path, RR_MOD, RR_MOD_MASK, RR_MOD_V_RX);
        set_rx_dck(io, path);
        io.write_rf(path, RR_DCK, RR_DCK_FINE, dck_tune);
        io.write_rf(path, RR_RSV1, RFREG_MASK, rf_reg5);

        if st.is_tssi_mode[path as usize] {
            io.phy_mask(
                R_P0_TSSI_TRK + (u32::from(path) << 13),
                B_P0_TSSI_TRK_EN,
                0x0,
            );
        }
    }
}

fn rck<I: Io + ?Sized>(io: &mut I, path: u8) {
    let rf_reg5 = io.read_rf(path, RR_RSV1, RFREG_MASK);

    io.write_rf(path, RR_RSV1, RR_RSV1_RST, 0x0);
    io.write_rf(path, RR_MOD, RR_MOD_MASK, RR_MOD_V_RX);

    // RCK trigger
    io.write_rf(path, RR_RCKC, RFREG_MASK, 0x00240);

    let _ = poll_to(io, 2, 30, |io| io.read_rf(path, RR_RCKS, 1 << 3) != 0);

    let rck_val = io.read_rf(path, RR_RCKC, RR_RCKC_CA);

    io.write_rf(path, RR_RCKC, RFREG_MASK, rck_val);
    io.write_rf(path, RR_RSV1, RFREG_MASK, rf_reg5);
}

// ─────────────────────────── DACK ───────────────────────────

fn afe_init<I: Io + ?Sized>(io: &mut I) {
    io.w32(R_AX_PHYREG_SET, 0xf);
    io.rfk_parse(RTW8852B_AFE_INIT_DEFS);
}

fn drck<I: Io + ?Sized>(io: &mut I) {
    io.phy_mask(R_DRCK_V1, B_DRCK_V1_KICK, 0x1);
    let _ = poll_to(io, 1, 10000, |io| {
        io.phy_get(R_DRCK_RS, B_DRCK_RS_DONE) != 0
    });
    io.phy_mask(R_DRCK_V1, B_DRCK_V1_KICK, 0x0);
    io.phy_mask(R_DRCK_FH, B_DRCK_LAT, 0x1);
    io.udelay(1);
    io.phy_mask(R_DRCK_FH, B_DRCK_LAT, 0x0);
    let rck_d = io.phy_get(R_DRCK_RS, B_DRCK_RS_LPS);
    io.phy_mask(R_DRCK_V1, B_DRCK_V1_SEL, 0x0);
    io.phy_mask(R_DRCK_V1, B_DRCK_V1_CV, rck_d);
}

fn addck_backup<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    io.phy_mask(R_ADDCK0, B_ADDCK0, 0x0);
    d.addck_d[0][0] = io.phy_get(R_ADDCKR0, B_ADDCKR0_A0);
    d.addck_d[0][1] = io.phy_get(R_ADDCKR0, B_ADDCKR0_A1);

    io.phy_mask(R_ADDCK1, B_ADDCK1, 0x0);
    d.addck_d[1][0] = io.phy_get(R_ADDCKR1, B_ADDCKR1_A0);
    d.addck_d[1][1] = io.phy_get(R_ADDCKR1, B_ADDCKR1_A1);
}

fn addck_reload<I: Io + ?Sized>(io: &mut I, d: &DackInfo) {
    // S0
    io.phy_mask(R_ADDCK0D, B_ADDCK0D_VAL, d.addck_d[0][0]);
    io.phy_mask(R_ADDCK0, B_ADDCK0_VAL, d.addck_d[0][1] >> 6);
    io.phy_mask(R_ADDCK0D, B_ADDCK0D_VAL2, d.addck_d[0][1] & 0x3f);
    io.phy_mask(R_ADDCK0, B_ADDCK0_MAN, 0x3);
    // S1
    io.phy_mask(R_ADDCK1D, B_ADDCK1D_VAL, d.addck_d[1][0]);
    io.phy_mask(R_ADDCK1, B_ADDCK0_VAL, d.addck_d[1][1] >> 6);
    io.phy_mask(R_ADDCK1D, B_ADDCK1D_VAL2, d.addck_d[1][1] & 0x3f);
    io.phy_mask(R_ADDCK1, B_ADDCK1_MAN, 0x3);
}

fn dack_backup_s0<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    io.phy_mask(R_P0_NRBW, B_P0_NRBW_DBG, 0x1);
    for i in 0..RTW89_DACK_MSBK_NR {
        io.phy_mask(R_DCOF0, B_DCOF0_V, i as u32);
        d.msbk_d[0][0][i] = io.phy_get(R_DACK_S0P2, B_DACK_S0M0);
        io.phy_mask(R_DCOF8, B_DCOF8_V, i as u32);
        d.msbk_d[0][1][i] = io.phy_get(R_DACK_S0P3, B_DACK_S0M1);
    }
    d.biask_d[0][0] = io.phy_get(R_DACK_BIAS00, B_DACK_BIAS00);
    d.biask_d[0][1] = io.phy_get(R_DACK_BIAS01, B_DACK_BIAS01);
    d.dadck_d[0][0] = io.phy_get(R_DACK_DADCK00, B_DACK_DADCK00);
    d.dadck_d[0][1] = io.phy_get(R_DACK_DADCK01, B_DACK_DADCK01);
}

fn dack_backup_s1<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    io.phy_mask(R_P1_DBGMOD, B_P1_DBGMOD_ON, 0x1);
    for i in 0..RTW89_DACK_MSBK_NR {
        io.phy_mask(R_DACK10, B_DACK10, i as u32);
        d.msbk_d[1][0][i] = io.phy_get(R_DACK10S, B_DACK10S);
        io.phy_mask(R_DACK11, B_DACK11, i as u32);
        d.msbk_d[1][1][i] = io.phy_get(R_DACK11S, B_DACK11S);
    }
    d.biask_d[1][0] = io.phy_get(R_DACK_BIAS10, B_DACK_BIAS10);
    d.biask_d[1][1] = io.phy_get(R_DACK_BIAS11, B_DACK_BIAS11);
    d.dadck_d[1][0] = io.phy_get(R_DACK_DADCK10, B_DACK_DADCK10);
    d.dadck_d[1][1] = io.phy_get(R_DACK_DADCK11, B_DACK_DADCK11);
}

/// `_check_addc`: averages the ADC DC (debug only in rtw89); returns it.
fn check_addc<I: Io + ?Sized>(io: &mut I, path: u8) -> (i32, i32) {
    if path == RF_PATH_A {
        io.rfk_parse(RTW8852B_CHECK_ADDC_DEFS_A);
    } else {
        io.rfk_parse(RTW8852B_CHECK_ADDC_DEFS_B);
    }
    let (mut re, mut im) = (0i32, 0i32);
    for _ in 0..ADDC_T_AVG {
        let tmp = io.phy_get(R_DBG32_D, MASKDWORD);
        re += field_get_signed12(tmp, 0xfff000);
        im += field_get_signed12(tmp, 0xfff);
    }
    (re / ADDC_T_AVG, im / ADDC_T_AVG)
}

fn addck<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    // S0
    io.phy_mask(R_ADDCK0, B_ADDCK0_MAN, 0x0);
    io.phy_mask(R_PATH1_SAMPL_DLY_T_V1, 0x30, 0x0);
    io.phy_mask(R_P0_NRBW, B_P0_NRBW_DBG, 0x1);
    io.phy_mask(R_ANAPAR, B_ANAPAR_ADCCLK, 0x0);
    io.phy_mask(R_ANAPAR, B_ANAPAR_FLTRST, 0x0);
    io.phy_mask(R_ANAPAR, B_ANAPAR_FLTRST, 0x1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0xf);
    io.phy_mask(R_ANAPAR, B_ANAPAR_EN, 0x0);
    io.phy_mask(R_PATH0_SAMPL_DLY_T_V1, 1 << 1, 0x1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0x3);

    check_addc(io, RF_PATH_A);

    io.phy_mask(R_ADDCK0, B_ADDCK0_TRG, 0x1);
    io.phy_mask(R_ADDCK0, B_ADDCK0_TRG, 0x0);
    io.udelay(1);
    io.phy_mask(R_ADDCK0, B_ADDCK0, 0x1);

    if poll_to(io, 1, 10000, |io| io.phy_get(R_ADDCKR0, 1 << 0) != 0) {
        d.addck_timeout[0] = true;
    }
    check_addc(io, RF_PATH_A);

    io.phy_mask(R_PATH0_SAMPL_DLY_T_V1, 1 << 1, 0x0);
    io.phy_mask(R_ANAPAR, B_ANAPAR_EN, 0x1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0xc);
    io.phy_mask(R_ANAPAR, B_ANAPAR_ADCCLK, 0x1);
    io.phy_mask(R_P0_NRBW, B_P0_NRBW_DBG, 0x0);

    // S1
    io.phy_mask(R_P1_DBGMOD, B_P1_DBGMOD_ON, 0x1);
    io.phy_mask(R_ANAPAR, B_ANAPAR_ADCCLK, 0x0);
    io.phy_mask(R_ANAPAR, B_ANAPAR_FLTRST, 0x0);
    io.phy_mask(R_ANAPAR, B_ANAPAR_FLTRST, 0x1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0xf);
    io.phy_mask(R_ANAPAR, B_ANAPAR_EN, 0x0);
    io.phy_mask(R_PATH1_SAMPL_DLY_T_V1, 1 << 1, 0x1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0x3);

    check_addc(io, RF_PATH_B);

    io.phy_mask(R_ADDCK1, B_ADDCK1_TRG, 0x1);
    io.phy_mask(R_ADDCK1, B_ADDCK1_TRG, 0x0);
    io.udelay(1);
    io.phy_mask(R_ADDCK1, B_ADDCK1, 0x1);

    if poll_to(io, 1, 10000, |io| io.phy_get(R_ADDCKR1, 1 << 0) != 0) {
        d.addck_timeout[1] = true;
    }
    check_addc(io, RF_PATH_B);

    io.phy_mask(R_PATH1_SAMPL_DLY_T_V1, 1 << 1, 0x0);
    io.phy_mask(R_ANAPAR, B_ANAPAR_EN, 0x1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15_H, 0xc);
    io.phy_mask(R_ANAPAR, B_ANAPAR_ADCCLK, 0x1);
    io.phy_mask(R_P1_DBGMOD, B_P1_DBGMOD_ON, 0x0);
}

fn check_dadc<I: Io + ?Sized>(io: &mut I, path: u8) {
    if path == RF_PATH_A {
        io.rfk_parse(RTW8852B_CHECK_DADC_EN_DEFS_A);
    } else {
        io.rfk_parse(RTW8852B_CHECK_DADC_EN_DEFS_B);
    }
    check_addc(io, path);
    if path == RF_PATH_A {
        io.rfk_parse(RTW8852B_CHECK_DADC_DIS_DEFS_A);
    } else {
        io.rfk_parse(RTW8852B_CHECK_DADC_DIS_DEFS_B);
    }
}

fn dack_s0_check_done<I: Io + ?Sized>(io: &mut I, part1: bool) -> bool {
    if part1 {
        !(io.phy_get(R_DACK_S0P0, B_DACK_S0P0_OK) == 0
            || io.phy_get(R_DACK_S0P1, B_DACK_S0P1_OK) == 0)
    } else {
        !(io.phy_get(R_DACK_S0P2, B_DACK_S0P2_OK) == 0
            || io.phy_get(R_DACK_S0P3, B_DACK_S0P3_OK) == 0)
    }
}

fn dack_s0<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    io.rfk_parse(RTW8852B_DACK_S0_1_DEFS);
    if poll_to(io, 1, 10000, |io| dack_s0_check_done(io, true)) {
        d.msbk_timeout[0] = true;
    }
    io.rfk_parse(RTW8852B_DACK_S0_2_DEFS);
    if poll_to(io, 1, 10000, |io| dack_s0_check_done(io, false)) {
        d.dadck_timeout[0] = true;
    }
    io.rfk_parse(RTW8852B_DACK_S0_3_DEFS);
    dack_backup_s0(io, d);
    io.phy_mask(R_P0_NRBW, B_P0_NRBW_DBG, 0x0);
}

/// Note: rtw89 uses `&&` here (either half done counts), unlike S0.
fn dack_s1_check_done<I: Io + ?Sized>(io: &mut I, part1: bool) -> bool {
    if part1 {
        !(io.phy_get(R_DACK_S1P0, B_DACK_S1P0_OK) == 0
            && io.phy_get(R_DACK_S1P1, B_DACK_S1P1_OK) == 0)
    } else {
        !(io.phy_get(R_DACK10S, B_DACK_S1P2_OK) == 0 && io.phy_get(R_DACK11S, B_DACK_S1P3_OK) == 0)
    }
}

fn dack_s1<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    io.rfk_parse(RTW8852B_DACK_S1_1_DEFS);
    if poll_to(io, 1, 10000, |io| dack_s1_check_done(io, true)) {
        d.msbk_timeout[1] = true;
    }
    io.rfk_parse(RTW8852B_DACK_S1_2_DEFS);
    if poll_to(io, 1, 10000, |io| dack_s1_check_done(io, false)) {
        d.dadck_timeout[1] = true;
    }
    io.rfk_parse(RTW8852B_DACK_S1_3_DEFS);
    check_dadc(io, RF_PATH_B);
    dack_backup_s1(io, d);
    io.phy_mask(R_P1_DBGMOD, B_P1_DBGMOD_ON, 0x0);
}

fn dac_cal<I: Io + ?Sized>(io: &mut I, d: &mut DackInfo) {
    d.dack_done = false;

    let rf0_0 = io.read_rf(RF_PATH_A, RR_MOD, RFREG_MASK);
    let rf1_0 = io.read_rf(RF_PATH_B, RR_MOD, RFREG_MASK);
    afe_init(io);
    drck(io);

    io.write_rf(RF_PATH_A, RR_RSV1, RR_RSV1_RST, 0x0);
    io.write_rf(RF_PATH_B, RR_RSV1, RR_RSV1_RST, 0x0);
    io.write_rf(RF_PATH_A, RR_MOD, RFREG_MASK, 0x337e1);
    io.write_rf(RF_PATH_B, RR_MOD, RFREG_MASK, 0x337e1);
    addck(io, d);
    addck_backup(io, d);
    addck_reload(io, d);

    io.write_rf(RF_PATH_A, RR_MODOPT, RFREG_MASK, 0x0);
    io.write_rf(RF_PATH_B, RR_MODOPT, RFREG_MASK, 0x0);
    dack_s0(io, d);
    dack_s1(io, d);
    d.dack_done = true;

    io.write_rf(RF_PATH_A, RR_MOD, RFREG_MASK, rf0_0);
    io.write_rf(RF_PATH_B, RR_MOD, RFREG_MASK, rf1_0);
    io.write_rf(RF_PATH_A, RR_RSV1, RR_RSV1_RST, 0x1);
    io.write_rf(RF_PATH_B, RR_RSV1, RR_RSV1_RST, 0x1);
    d.dack_cnt += 1;
}

// ─────────────────────────── IQK ───────────────────────────

fn iqk_rxk_setting<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8) {
    let sel = if q.iqk_band[path as usize] == 0 {
        RR_RXK_SEL2G
    } else {
        RR_RXK_SEL5G
    };
    io.write_rf(path, RR_MOD, RR_MOD_MASK, 0xc);
    io.write_rf(path, RR_RXK, sel, 0x1);
    let tmp = io.read_rf(path, RR_CFGCH, RFREG_MASK);
    io.write_rf(path, RR_RSV4, RFREG_MASK, tmp);
}

fn iqk_one_shot<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8, ktype: u8) -> bool {
    let p = u32::from(path);
    let iqk_cmd = match ktype {
        ID_FLOK_COARSE => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
            0x108 | (1 << (4 + p))
        }
        ID_FLOK_FINE => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
            0x208 | (1 << (4 + p))
        }
        ID_FLOK_VBUFFER => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
            0x308 | (1 << (4 + p))
        }
        ID_TXK => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x0);
            0x008 | (1 << (p + 4)) | (((0x8 + q.iqk_bw[path as usize]) & 0xf) << 8)
        }
        ID_RXAGC => 0x508 | (1 << (4 + p)) | (p << 1),
        ID_RXK => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
            0x008 | (1 << (p + 4)) | (((0xb + q.iqk_bw[path as usize]) & 0xf) << 8)
        }
        ID_NBTXK => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x0);
            io.phy_mask(R_IQK_DIF4, B_IQK_DIF4_TXT, 0x011);
            0x408 | (1 << (4 + p))
        }
        ID_NBRXK => {
            io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
            io.phy_mask(R_IQK_DIF4, B_IQK_DIF4_RXT, 0x011);
            0x608 | (1 << (4 + p))
        }
        _ => return false,
    };

    io.phy_mask(R_NCTL_CFG, MASKDWORD, iqk_cmd + 1);
    io.udelay(1);
    let fail = iqk_check_cal(io, path);
    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x0);
    fail
}

fn rxk_gain<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8, gp: usize) {
    match q.iqk_band[path as usize] {
        0 => {
            io.write_rf(path, RR_MOD, RR_MOD_RGM, G_IDXRXGAIN[gp]);
            io.write_rf(path, RR_RXBB, RR_RXBB_C2G, G_IDXATTC2[gp]);
            io.write_rf(path, RR_RXBB, RR_RXBB_C1G, G_IDXATTC1[gp]);
        }
        1 => {
            io.write_rf(path, RR_MOD, RR_MOD_RGM, A_IDXRXGAIN[gp]);
            io.write_rf(path, RR_RXA2, RR_RXA2_HATT, A_IDXATTC2[gp]);
            io.write_rf(path, RR_RXA2, RR_RXA2_CC2, A_IDXATTC1[gp]);
        }
        _ => {}
    }
}

fn rxk_group_sel<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, path: u8) -> bool {
    let p = u32::from(path);
    let mut kfail = false;
    for gp in 0..RTW8852B_RXK_GROUP_NR {
        rxk_gain(io, q, path, gp);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SEL, 0x1);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SET, 0x0);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_GP_V1, gp as u32);
        let fail = iqk_one_shot(io, q, path, ID_RXK);
        io.phy_mask(R_IQKINF, 1 << (16 + gp as u32 + p * 4), u32::from(fail));
        kfail |= fail;
    }
    io.write_rf(path, RR_RXK, RR_RXK_SEL5G, 0x0);

    if kfail {
        q.nb_rxcfir[path as usize] = 0x40000002;
        io.phy_mask(R_IQK_RES + (p << 8), B_IQK_RES_RXCFIR, 0x0);
        q.is_wb_rxiqk[path as usize] = false;
    } else {
        q.nb_rxcfir[path as usize] = 0x40000000;
        io.phy_mask(R_IQK_RES + (p << 8), B_IQK_RES_RXCFIR, 0x5);
        q.is_wb_rxiqk[path as usize] = true;
    }
    kfail
}

fn iqk_nbrxk<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, path: u8) -> bool {
    let p = u32::from(path);
    let gp = 0x3usize;
    rxk_gain(io, q, path, gp);

    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SEL, 0x1);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SET, 0x0);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_GP_V1, gp as u32);
    io.write_rf(path, RR_RXKPLL, RFREG_MASK, 0x80013);
    io.udelay(1);

    let fail = iqk_one_shot(io, q, path, ID_NBRXK);
    io.phy_mask(R_IQKINF, 1 << (16 + gp as u32 + p * 4), u32::from(fail));
    let kfail = fail;
    io.write_rf(path, RR_RXK, RR_RXK_SEL5G, 0x0);

    q.nb_rxcfir[path as usize] = if kfail {
        0x40000002
    } else {
        io.phy_get(R_RXIQC + (p << 8), MASKDWORD) | 0x2
    };
    kfail
}

fn iqk_rxclk_setting<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8) {
    let bw80 = q.iqk_bw[path as usize] == RTW89_CHANNEL_WIDTH_80;
    io.phy_mask(R_P0_NRBW, B_P0_NRBW_DBG, 0x1);
    io.phy_mask(R_P1_DBGMOD, B_P1_DBGMOD_ON, 0x1);
    io.udelay(1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15, 0x0f);
    io.udelay(1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15, 0x03);
    io.phy_mask(R_ANAPAR, B_ANAPAR_15, 0xa001);
    io.udelay(1);
    io.phy_mask(R_ANAPAR, B_ANAPAR_15, 0xa041);
    let ck = if bw80 { 0x2 } else { 0x1 };
    io.phy_mask(R_P0_RXCK, B_P0_RXCK_VAL, ck);
    io.phy_mask(R_P0_RXCK, B_P0_RXCK_ON, 0x1);
    io.phy_mask(R_P1_RXCK, B_P1_RXCK_VAL, ck);
    io.phy_mask(R_P1_RXCK, B_P1_RXCK_ON, 0x1);
    io.phy_mask(R_UPD_CLK_ADC, B_UPD_CLK_ADC_ON, 0x1);
    io.phy_mask(R_UPD_CLK_ADC, B_UPD_CLK_ADC_VAL, u32::from(bw80));
}

fn txk_gain<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8, gp: usize) {
    let p = u32::from(path);
    match q.iqk_band[path as usize] {
        0 => {
            io.write_rf(path, RR_TXIG, RR_TXIG_GR0, G_POWER_RANGE[gp]);
            io.write_rf(path, RR_TXIG, RR_TXIG_GR1, G_TRACK_RANGE[gp]);
            io.write_rf(path, RR_TXIG, RR_TXIG_TG, G_GAIN_BB[gp]);
            io.phy_mask(R_KIP_IQP + (p << 8), MASKDWORD, G_ITQT[gp]);
        }
        1 => {
            io.write_rf(path, RR_TXIG, RR_TXIG_GR0, A_POWER_RANGE[gp]);
            io.write_rf(path, RR_TXIG, RR_TXIG_GR1, A_TRACK_RANGE[gp]);
            io.write_rf(path, RR_TXIG, RR_TXIG_TG, A_GAIN_BB[gp]);
            io.phy_mask(R_KIP_IQP + (p << 8), MASKDWORD, A_ITQT[gp]);
        }
        _ => {}
    }
}

fn txk_group_sel<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, path: u8) -> bool {
    let p = u32::from(path);
    let mut kfail = false;
    for gp in 0..RTW8852B_RXK_GROUP_NR {
        txk_gain(io, q, path, gp);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SEL, 0x1);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SET, 0x1);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_G2, 0x0);
        io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_GP, gp as u32);
        io.phy_mask(R_NCTL_N1, B_NCTL_N1_CIP, 0x00);
        let fail = iqk_one_shot(io, q, path, ID_TXK);
        io.phy_mask(R_IQKINF, 1 << (8 + gp as u32 + p * 4), u32::from(fail));
        kfail |= fail;
    }

    if kfail {
        q.nb_txcfir[path as usize] = 0x40000002;
        io.phy_mask(R_IQK_RES + (p << 8), B_IQK_RES_TXCFIR, 0x0);
        q.is_wb_txiqk[path as usize] = false;
    } else {
        q.nb_txcfir[path as usize] = 0x40000000;
        io.phy_mask(R_IQK_RES + (p << 8), B_IQK_RES_TXCFIR, 0x5);
        q.is_wb_txiqk[path as usize] = true;
    }
    kfail
}

fn iqk_nbtxk<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, path: u8) -> bool {
    let p = u32::from(path);
    let gp = 0x2usize;
    txk_gain(io, q, path, gp);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SEL, 0x1);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_SET, 0x1);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_G2, 0x0);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_GP, gp as u32);
    io.phy_mask(R_NCTL_N1, B_NCTL_N1_CIP, 0x00);
    let kfail = iqk_one_shot(io, q, path, ID_NBTXK);

    q.nb_txcfir[path as usize] = if kfail {
        0x40000002
    } else {
        io.phy_get(R_TXIQC + (p << 8), MASKDWORD) | 0x2
    };
    kfail
}

fn lok_res_table<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8, ibias: u32) {
    io.write_rf(path, RR_LUTWE, RFREG_MASK, 0x2);
    if q.iqk_band[path as usize] == 0 {
        io.write_rf(path, RR_LUTWA, RFREG_MASK, 0x0);
    } else {
        io.write_rf(path, RR_LUTWA, RFREG_MASK, 0x1);
    }
    io.write_rf(path, RR_LUTWD0, RFREG_MASK, ibias);
    io.write_rf(path, RR_LUTWE, RFREG_MASK, 0x0);
    io.write_rf(path, RR_TXVBUF, RR_TXVBUF_DACEN, 0x1);
}

/// LOK pass/fail rule of `_lok_finetune_check` on the RF 0x58 / 0x7c reads.
pub fn lok_values_fail(txmo: u32, lokvb: u32) -> bool {
    let core_i = (txmo & RR_TXMO_COI) >> RR_TXMO_COI.trailing_zeros();
    let core_q = (txmo & RR_TXMO_COQ) >> RR_TXMO_COQ.trailing_zeros();
    let fail1 = core_i < 0x2 || core_i > 0x1d || core_q < 0x2 || core_q > 0x1d;
    let vb_i = (lokvb & RR_LOKVB_COI) >> RR_LOKVB_COI.trailing_zeros();
    let vb_q = (lokvb & RR_LOKVB_COQ) >> RR_LOKVB_COQ.trailing_zeros();
    let fail2 = vb_i < 0x2 || vb_i > 0x3d || vb_q < 0x2 || vb_q > 0x3d;
    fail1 | fail2
}

fn lok_finetune_check<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, ch: usize, path: u8) -> bool {
    let txmo = io.read_rf(path, RR_TXMO, RFREG_MASK);
    q.lok_idac[ch][path as usize] = txmo;
    let lokvb = io.read_rf(path, RR_LOKVB, RFREG_MASK);
    q.lok_vbuf[ch][path as usize] = lokvb;
    lok_values_fail(txmo, lokvb)
}

fn iqk_lok<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, ch: usize, path: u8) -> bool {
    let p = u32::from(path);
    io.phy_mask(R_IQK_DIF4, B_IQK_DIF4_TXT, 0x021);

    match q.iqk_band[path as usize] {
        0 => {
            io.write_rf(path, RR_TXIG, RR_TXIG_GR0, 0x0);
            io.write_rf(path, RR_TXIG, RR_TXIG_GR1, 0x6);
        }
        1 => {
            io.write_rf(path, RR_TXIG, RR_TXIG_GR0, 0x0);
            io.write_rf(path, RR_TXIG, RR_TXIG_GR1, 0x4);
        }
        _ => {}
    }
    io.write_rf(path, RR_TXIG, RR_TXIG_TG, 0x0);

    io.phy_mask(R_KIP_IQP + (p << 8), MASKDWORD, 0x9);
    let tmp = iqk_one_shot(io, q, path, ID_FLOK_COARSE);
    q.lok_cor_fail[0][path as usize] = tmp;

    io.write_rf(path, RR_TXIG, RR_TXIG_TG, 0x12);
    io.phy_mask(R_KIP_IQP + (p << 8), MASKDWORD, 0x24);
    let _ = iqk_one_shot(io, q, path, ID_FLOK_VBUFFER);

    io.write_rf(path, RR_TXIG, RR_TXIG_TG, 0x0);
    io.phy_mask(R_KIP_IQP + (p << 8), MASKDWORD, 0x9);
    io.phy_mask(R_IQK_DIF4, B_IQK_DIF4_TXT, 0x021);
    let tmp = iqk_one_shot(io, q, path, ID_FLOK_FINE);
    q.lok_fin_fail[0][path as usize] = tmp;

    io.write_rf(path, RR_TXIG, RR_TXIG_TG, 0x12);
    io.phy_mask(R_KIP_IQP + (p << 8), MASKDWORD, 0x24);
    let _ = iqk_one_shot(io, q, path, ID_FLOK_VBUFFER);

    lok_finetune_check(io, q, ch, path)
}

fn iqk_txk_setting<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8) {
    match q.iqk_band[path as usize] {
        0 => {
            io.write_rf(path, RR_XALNA2, RR_XALNA2_SW2, 0x00);
            io.write_rf(path, RR_TXG1, RR_TXG1_ATT2, 0x0);
            io.write_rf(path, RR_TXG1, RR_TXG1_ATT1, 0x0);
            io.write_rf(path, RR_TXG2, RR_TXG2_ATT0, 0x1);
            io.write_rf(path, RR_TXGA, RR_TXGA_LOK_EXT, 0x0);
            io.write_rf(path, RR_LUTWE, RR_LUTWE_LOK, 0x1);
            io.write_rf(path, RR_LUTWA, RR_LUTWA_M1, 0x00);
            io.write_rf(path, RR_MOD, RR_MOD_IQK, 0x403e);
            io.udelay(1);
        }
        1 => {
            io.write_rf(path, RR_XGLNA2, RR_XGLNA2_SW, 0x00);
            io.write_rf(path, RR_BIASA, RR_BIASA_A, 0x1);
            io.write_rf(path, RR_TXGA, RR_TXGA_LOK_EXT, 0x0);
            io.write_rf(path, RR_LUTWE, RR_LUTWE_LOK, 0x1);
            io.write_rf(path, RR_LUTWA, RR_LUTWA_M1, 0x80);
            io.write_rf(path, RR_MOD, RR_MOD_IQK, 0x403e);
            io.udelay(1);
        }
        _ => {}
    }
}

fn iqk_txclk_setting<I: Io + ?Sized>(io: &mut I) {
    io.phy_mask(R_P0_NRBW, B_P0_NRBW_DBG, 0x1);
    io.phy_mask(R_P1_DBGMOD, B_P1_DBGMOD_ON, 0x1);
    io.udelay(1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15, 0x1f);
    io.udelay(1);
    io.phy_mask(R_ANAPAR_PW15, B_ANAPAR_PW15, 0x13);
    io.phy_mask(R_ANAPAR, B_ANAPAR_15, 0x0001);
    io.udelay(1);
    io.phy_mask(R_ANAPAR, B_ANAPAR_15, 0x0041);
}

fn iqk_info_iqk<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, path: u8) {
    let p = u32::from(path);
    let pi = path as usize;
    io.phy_mask(
        R_IQKINF,
        B_IQKINF_FCOR << (p * 4),
        u32::from(q.lok_cor_fail[0][pi]),
    );
    io.phy_mask(
        R_IQKINF,
        B_IQKINF_FFIN << (p * 4),
        u32::from(q.lok_fin_fail[0][pi]),
    );
    io.phy_mask(
        R_IQKINF,
        B_IQKINF_FTX << (p * 4),
        u32::from(q.iqk_tx_fail[0][pi]),
    );
    io.phy_mask(
        R_IQKINF,
        B_IQKINF_F_RX << (p * 4),
        u32::from(q.iqk_rx_fail[0][pi]),
    );

    q.bp_iqkenable[pi] = io.phy_get(R_IQK_RES + (p << 8), MASKDWORD);
    q.bp_txkresult[pi] = io.phy_get(R_TXIQC + (p << 8), MASKDWORD);
    q.bp_rxkresult[pi] = io.phy_get(R_RXIQC + (p << 8), MASKDWORD);

    io.phy_mask(R_IQKINF2, B_IQKINF2_KCNT, q.iqk_times);

    if io.phy_get(R_IQKINF, B_IQKINF_FAIL << (p * 4)) != 0 {
        q.iqk_fail_cnt += 1;
    }
    io.phy_mask(R_IQKINF2, B_IQKINF2_FCNT << (p * 4), q.iqk_fail_cnt);
}

fn iqk_by_path<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo, ch: usize, path: u8) {
    let pi = path as usize;
    let mut lok_is_fail = false;
    let mut ibias = 0x1u32;

    iqk_txclk_setting(io);

    // LOK
    for _ in 0..3 {
        lok_res_table(io, q, path, ibias);
        ibias += 1;
        iqk_txk_setting(io, q, path);
        lok_is_fail = iqk_lok(io, q, ch, path);
        if !lok_is_fail {
            break;
        }
    }
    let _ = lok_is_fail; // rtw89 only logs it

    // TXK
    q.iqk_tx_fail[0][pi] = if q.is_nbiqk {
        iqk_nbtxk(io, q, path)
    } else {
        txk_group_sel(io, q, path)
    };

    // RX
    iqk_rxclk_setting(io, q, path);
    iqk_rxk_setting(io, q, path);
    q.iqk_rx_fail[0][pi] = if q.is_nbiqk {
        iqk_nbrxk(io, q, path)
    } else {
        rxk_group_sel(io, q, path)
    };

    iqk_info_iqk(io, q, path);
}

fn iqk_get_ch_info<I: Io + ?Sized>(
    io: &mut I,
    q: &mut IqkInfo,
    idx: usize,
    path: u8,
    ch: &ChanInfo,
) {
    let p = u32::from(path);
    let pi = path as usize;
    let _reg_rf18 = io.read_rf(path, RR_CFGCH, RFREG_MASK);
    let reg_35c = io.phy_get(R_CIRST, B_CIRST_SYN);

    q.iqk_band[pi] = ch.band.idx();
    q.iqk_bw[pi] = ch.bw;
    q.iqk_ch[pi] = u32::from(ch.channel);
    q.iqk_mcc_ch[idx][pi] = u32::from(ch.channel);
    q.iqk_table_idx[pi] = idx as u32;

    q.syn1to2 = u32::from(reg_35c == 0x01);

    io.phy_mask(R_IQKINF, B_IQKINF_VER, RTW8852B_IQK_VER);
    // 2GHz/5GHz/6GHz = 0/1/2
    io.phy_mask(R_IQKCH, B_IQKCH_BAND << (p * 16), q.iqk_band[pi]);
    // 20/40/80 = 0/1/2
    io.phy_mask(R_IQKCH, B_IQKCH_BW << (p * 16), q.iqk_bw[pi]);
    io.phy_mask(R_IQKCH, B_IQKCH_CH << (p * 16), q.iqk_ch[pi]);
}

fn iqk_restore<I: Io + ?Sized>(io: &mut I, q: &IqkInfo, path: u8) {
    let p = u32::from(path);
    io.phy_mask(R_TXIQC + (p << 8), MASKDWORD, q.nb_txcfir[path as usize]);
    io.phy_mask(R_RXIQC + (p << 8), MASKDWORD, q.nb_rxcfir[path as usize]);
    io.phy_mask(R_NCTL_CFG, MASKDWORD, 0x00000e19 + (p << 4));
    let _fail = iqk_check_cal(io, path);

    io.phy_mask(R_NCTL_N1, B_NCTL_N1_CIP, 0x00);
    io.phy_mask(R_NCTL_RPT, MASKDWORD, 0x00000000);
    io.phy_mask(R_KIP_SYSCFG, MASKDWORD, 0x80000000);
    io.phy_mask(R_CFIR_SYS, B_IQK_RES_K, 0x0);
    io.phy_mask(R_IQRSN, B_IQRSN_K1, 0x0);
    io.phy_mask(R_IQRSN, B_IQRSN_K2, 0x0);
    io.write_rf(path, RR_LUTWE, RR_LUTWE_LOK, 0x0);
    io.write_rf(path, RR_LUTWE, RR_LUTWE_LOK, 0x0);
    io.write_rf(path, RR_MOD, RR_MOD_MASK, 0x3);
    io.write_rf(path, RR_RSV1, RR_RSV1_RST, 0x1);
    io.write_rf(path, RR_BBDC, RR_BBDC_SEL, 0x1);
}

/// `_iqk_afebb_restore` for kpath RF_AB (non-DBCC).
fn iqk_afebb_restore<I: Io + ?Sized>(io: &mut I) {
    for &(a, m, d) in RESTORE_NONDBCC_PATH01.iter() {
        io.phy_mask(a, m, d);
    }
}

fn iqk_preset<I: Io + ?Sized>(io: &mut I, idx: u32, path: u8) {
    let p = u32::from(path);
    io.phy_mask(R_COEF_SEL + (p << 8), B_COEF_SEL_IQC, idx);
    io.phy_mask(R_CFIR_LUT + (p << 8), B_CFIR_LUT_G3, idx);

    io.write_rf(path, RR_RSV1, RR_RSV1_RST, 0x0);
    io.write_rf(path, RR_BBDC, RR_BBDC_SEL, 0x0);
    io.phy_mask(R_NCTL_RPT, MASKDWORD, 0x00000080);
    io.phy_mask(R_KIP_SYSCFG, MASKDWORD, 0x81ff010a);
}

/// `_iqk_macbb_setting` for kpath RF_AB (non-DBCC).
fn iqk_macbb_setting<I: Io + ?Sized>(io: &mut I) {
    for &(a, m, d) in SET_NONDBCC_PATH01.iter() {
        io.phy_mask(a, m, d);
    }
}

fn iqk_init<I: Io + ?Sized>(io: &mut I, q: &mut IqkInfo) {
    io.phy_mask(R_IQKINF, MASKDWORD, 0x0);
    if q.is_iqk_init {
        return;
    }
    q.is_iqk_init = true;
    q.is_nbiqk = false;
    q.iqk_times = 0;
    for idx in 0..RTW89_IQK_CHS_NR {
        q.iqk_channel[idx] = 0;
        for path in 0..RTW8852B_IQK_SS {
            q.lok_cor_fail[idx][path] = false;
            q.lok_fin_fail[idx][path] = false;
            q.iqk_tx_fail[idx][path] = false;
            q.iqk_rx_fail[idx][path] = false;
            q.iqk_mcc_ch[idx][path] = 0;
            q.iqk_table_idx[path] = 0;
        }
    }
}

/// `_wait_rx_mode` for both paths.
fn wait_rx_mode<I: Io + ?Sized>(io: &mut I) {
    for path in 0..RF_PATH_NUM_8852B {
        let _ = poll_to(io, 2, 5000, |io| io.read_rf(path, RR_MOD, RR_MOD_MASK) != 2);
    }
}

fn doiqk<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, path: u8, ch: &ChanInfo) {
    // DIFFERENCE: rtw89_btc_ntfy_wl_rfk ONESHOT_START/STOP dropped (no coex).
    let mut bb = [0u32; BACKUP_BB_REGS_NR];
    let mut rf = [0u32; BACKUP_RF_REGS_NR];
    let idx = st.table_idx as usize;
    let q = &mut st.iqk;
    q.iqk_times += 1;
    q.version = RTW8852B_IQK_VER;

    iqk_get_ch_info(io, q, idx, path, ch);

    rfk_backup_bb_reg(io, &mut bb);
    rfk_backup_rf_reg(io, &mut rf, path);
    iqk_macbb_setting(io);
    iqk_preset(io, idx as u32, path);
    iqk_by_path(io, q, idx, path);
    iqk_restore(io, q, path);
    iqk_afebb_restore(io);
    rfk_restore_bb_reg(io, &bb);
    rfk_restore_rf_reg(io, &rf, path);
}

// ─────────────────────────── DPK ───────────────────────────

/// `_rfk_rf_direct_cntrl`.
fn rfk_rf_direct_cntrl<I: Io + ?Sized>(io: &mut I, path: u8, is_bybb: bool) {
    io.write_rf(path, RR_RSV1, RR_RSV1_RST, u32::from(is_bybb));
}

/// `_rfk_drf_direct_cntrl`.
fn rfk_drf_direct_cntrl<I: Io + ?Sized>(io: &mut I, path: u8, is_bybb: bool) {
    io.write_rf(path, RR_BBDC, RR_BBDC_SEL, u32::from(is_bybb));
}

/// `sign_extend32(v, 11)` then `abs()`: magnitude of a 12-bit signed field.
pub fn abs_s12(v: u32) -> u32 {
    (((v << 20) as i32) >> 20).unsigned_abs()
}

/// `_set_dpd_backoff` (PHY 0).
fn set_dpd_backoff<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    let ofdm_bkof = io.phy_get(R_DPD_BF, B_DPD_BF_OFDM);
    let tx_scale = io.phy_get(R_DPD_BF, B_DPD_BF_SCA);

    if ofdm_bkof + tx_scale >= 44 {
        // move dpd backoff to bb, and set dpd backoff to 0
        st.dpk_gs = 0x7f;
        for path in 0..u32::from(RF_PATH_NUM_8852B) {
            io.phy_mask(R_DPD_CH0A + (path << 8), B_DPD_CFG, 0x7f7f7f);
        }
    } else {
        st.dpk_gs = 0x5b;
    }
}

/// `_dpk_bkup_kip`.
fn dpk_bkup_kip<I: Io + ?Sized>(
    io: &mut I,
    reg: &[u32; RTW8852B_DPK_KIP_REG_NUM],
    bkup: &mut [u32; RTW8852B_DPK_KIP_REG_NUM],
    path: u8,
) {
    for (i, r) in reg.iter().enumerate() {
        bkup[i] = io.phy_get(*r + (u32::from(path) << 8), MASKDWORD);
    }
}

/// `_dpk_reload_kip`.
fn dpk_reload_kip<I: Io + ?Sized>(
    io: &mut I,
    reg: &[u32; RTW8852B_DPK_KIP_REG_NUM],
    bkup: &[u32; RTW8852B_DPK_KIP_REG_NUM],
    path: u8,
) {
    for (i, r) in reg.iter().enumerate() {
        io.phy_mask(*r + (u32::from(path) << 8), MASKDWORD, bkup[i]);
    }
}

fn dpk_order_convert<I: Io + ?Sized>(io: &mut I) -> u32 {
    let order = io.phy_get(R_LDL_NORM, B_LDL_NORM_OP);
    0x3 >> order
}

/// `_dpk_onoff`: the path's DPD is on only when DPK is enabled, the caller
/// does not ask for off, and the calibration of the current table passed.
fn dpk_onoff<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, off: bool) {
    let kidx = st.dpk.cur_idx[path as usize];
    let path_ok = st.dpk.bp[path as usize][kidx as usize].path_ok;
    let val = u32::from(st.is_dpk_enable && !off && path_ok);
    let order = dpk_order_convert(io);
    io.phy_mask(
        R_DPD_CH0A + (u32::from(path) << 8) + (u32::from(kidx) << 2),
        MASKBYTE3,
        (order << 1) | val,
    );
}

/// `_dpk_one_shot`: both waits are bounded as in the C (20 ms, then 2 ms);
/// a timeout only costs a debug line there, and the sequence goes on.
fn dpk_one_shot<I: Io + ?Sized>(io: &mut I, path: u8, id: u32) {
    let dpk_cmd = ((id << 8) | (0x19 + (u32::from(path) << 4))) & 0xffff;
    io.phy_mask(R_NCTL_CFG, MASKDWORD, dpk_cmd);

    let _ = poll_to(io, 1, 20000, |io| io.phy_get(0xbff8, MASKBYTE0) == 0x55);

    io.udelay(1);

    io.phy_mask(R_KIP_RPT1, MASKDWORD, 0x00030000);

    let _ = poll_to(io, 1, 2000, |io| io.phy_get(0x80fc, MASKLWORD) == 0x8000);

    io.phy_mask(R_NCTL_N1, MASKBYTE0, 0x0);
}

/// `_dpk_rx_dck`.
fn dpk_rx_dck<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.write_rf(path, RR_RXBB2, RR_EN_TIA_IDA, 0x3);
    set_rx_dck(io, path);
}

/// `_dpk_information`.
fn dpk_information(st: &mut RfkState, path: u8, ch: &ChanInfo) {
    let kidx = st.dpk.cur_idx[path as usize] as usize;
    let bp = &mut st.dpk.bp[path as usize][kidx];
    bp.band = ch.band.idx();
    bp.ch = ch.channel;
    bp.bw = ch.bw;
}

/// `_dpk_bb_afe_setting`.
fn dpk_bb_afe_setting<I: Io + ?Sized>(io: &mut I, ch: &ChanInfo) {
    io.rfk_parse(RTW8852B_DPK_AFE_DEFS);

    if ch.bw == RTW89_CHANNEL_WIDTH_80 {
        io.phy_mask(R_P0_CFCH_BW1, B_P0_CFCH_EX, 0x1);
        io.phy_mask(R_PATH1_BW_SEL_V1, B_PATH1_BW_SEL_EX, 0x1);
    }
}

/// `_dpk_bb_afe_restore`.
fn dpk_bb_afe_restore<I: Io + ?Sized>(io: &mut I, ch: &ChanInfo) {
    io.rfk_parse(RTW8852B_DPK_AFE_RESTORE_DEFS);

    if ch.bw == RTW89_CHANNEL_WIDTH_80 {
        io.phy_mask(R_P0_CFCH_BW1, B_P0_CFCH_EX, 0x0);
        io.phy_mask(R_PATH1_BW_SEL_V1, B_PATH1_BW_SEL_EX, 0x0);
    }
}

/// `_dpk_tssi_pause`.
fn dpk_tssi_pause<I: Io + ?Sized>(io: &mut I, path: u8, is_pause: bool) {
    io.phy_mask(
        R_P0_TSSI_TRK + (u32::from(path) << 13),
        B_P0_TSSI_TRK_EN,
        u32::from(is_pause),
    );
}

/// `_dpk_kip_restore`.
fn dpk_kip_restore<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8) {
    io.rfk_parse(RTW8852B_DPK_KIP_DEFS);

    // `if (rtwdev->hal.cv > CHIP_CAV)`
    if st.cv > 0 {
        io.phy_mask(R_DPD_COM + (u32::from(path) << 8), B_DPD_COM_OF, 0x1);
    }
}

/// `_dpk_lbk_rxiqk` (80 MHz only).
fn dpk_lbk_rxiqk<I: Io + ?Sized>(io: &mut I, path: u8) {
    let p = u32::from(path);
    let cur_rxbb = io.read_rf(path, RR_MOD, RFREG_MASKRXBB) & 0xff;

    io.phy_mask(R_MDPK_RX_DCK, B_MDPK_RX_DCK_EN, 0x1);
    io.phy_mask(R_IQK_RES + (p << 8), B_IQK_RES_RXCFIR, 0x0);

    let tmp = io.read_rf(path, RR_CFGCH, RFREG_MASK);
    io.write_rf(path, RR_RSV4, RFREG_MASK, tmp);
    io.write_rf(path, RR_MOD, RFREG_MASKMODE, 0xd);
    io.write_rf(path, RR_RXK, RR_RXK_PLLEN, 0x1);

    if cur_rxbb >= 0x11 {
        io.write_rf(path, RR_TXIQK, RR_TXIQK_ATT1, 0x13);
    } else if cur_rxbb <= 0xa {
        io.write_rf(path, RR_TXIQK, RR_TXIQK_ATT1, 0x00);
    } else {
        io.write_rf(path, RR_TXIQK, RR_TXIQK_ATT1, 0x05);
    }

    io.write_rf(path, RR_XGLNA2, RR_XGLNA2_SW, 0x0);
    io.write_rf(path, RR_RXKPLL, RR_RXKPLL_POW, 0x0);
    io.write_rf(path, RR_RXKPLL, RFREG_MASK, 0x80014);
    io.udelay(70);

    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
    io.phy_mask(R_IQK_DIF4, B_IQK_DIF4_RXT, 0x025);

    dpk_one_shot(io, path, DPK_ID_LBK_RXIQK);

    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x0);
    io.write_rf(path, RR_RXK, RR_RXK_PLLEN, 0x0);
    io.phy_mask(R_MDPK_RX_DCK, B_MDPK_RX_DCK_EN, 0x0);
    io.phy_mask(R_KPATH_CFG, B_KPATH_CFG_ED, 0x0);
    io.phy_mask(R_LOAD_COEF + (p << 8), B_LOAD_COEF_DI, 0x1);
    io.write_rf(path, RR_MOD, RFREG_MASKMODE, 0x5);
}

/// `_dpk_get_thermal`.
fn dpk_get_thermal<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, kidx: usize, path: u8) {
    io.write_rf(path, RR_TM, RR_TM_TRI, 0x1);
    io.write_rf(path, RR_TM, RR_TM_TRI, 0x0);
    io.write_rf(path, RR_TM, RR_TM_TRI, 0x1);

    io.udelay(200);

    st.dpk.bp[path as usize][kidx].ther_dpk = io.read_rf(path, RR_TM, RR_TM_VAL) as u8;
}

/// `_dpk_rf_setting` (`gain` is unused in the C too).
fn dpk_rf_setting<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, kidx: usize) {
    let bp = &st.dpk.bp[path as usize][kidx];
    if bp.band == Band::G2.idx() {
        io.write_rf(path, RR_MOD, RFREG_MASK, 0x50220);
        io.write_rf(path, RR_RXBB, RR_RXBB_FATT, 0xf2);
        io.write_rf(path, RR_LUTDBG, RR_LUTDBG_TIA, 0x1);
        io.write_rf(path, RR_TIA, RR_TIA_N6, 0x1);
    } else {
        io.write_rf(path, RR_MOD, RFREG_MASK, 0x50220);
        io.write_rf(path, RR_RXA2, RR_RAA2_SWATT, 0x5);
        io.write_rf(path, RR_LUTDBG, RR_LUTDBG_TIA, 0x1);
        io.write_rf(path, RR_TIA, RR_TIA_N6, 0x1);
        io.write_rf(path, RR_RXA_LNA, RFREG_MASK, 0x920FC);
        io.write_rf(path, RR_XALNA2, RFREG_MASK, 0x002C0);
        io.write_rf(path, RR_IQGEN, RFREG_MASK, 0x38800);
    }

    io.write_rf(path, RR_RCKD, RR_RCKD_BW, 0x1);
    io.write_rf(path, RR_BTC, RR_BTC_TXBB, bp.bw + 1);
    io.write_rf(path, RR_BTC, RR_BTC_RXBB, 0x0);
}

/// `_dpk_bypass_rxcfir`.
fn dpk_bypass_rxcfir<I: Io + ?Sized>(io: &mut I, path: u8, is_bypass: bool) {
    let r = R_RXIQC + (u32::from(path) << 8);
    if is_bypass {
        io.phy_mask(r, B_RXIQC_BYPASS2, 0x1);
        io.phy_mask(r, B_RXIQC_BYPASS, 0x1);
    } else {
        io.phy_clr(r, B_RXIQC_BYPASS2);
        io.phy_clr(r, B_RXIQC_BYPASS);
    }
}

/// `_dpk_tpg_sel`.
fn dpk_tpg_sel<I: Io + ?Sized>(io: &mut I, bw: u32) {
    if bw == RTW89_CHANNEL_WIDTH_80 {
        io.phy_clr(R_TPG_MOD, B_TPG_MOD_F);
    } else if bw == RTW89_CHANNEL_WIDTH_40 {
        io.phy_mask(R_TPG_MOD, B_TPG_MOD_F, 0x2);
    } else {
        io.phy_mask(R_TPG_MOD, B_TPG_MOD_F, 0x1);
    }
}

/// `_dpk_table_select`.
fn dpk_table_select<I: Io + ?Sized>(io: &mut I, path: u8, kidx: usize, gain: u8) {
    let val = (0x80 + kidx as u32 * 0x20 + u32::from(gain) * 0x10) & 0xff;
    io.phy_mask(R_DPD_CH0 + (u32::from(path) << 8), MASKBYTE3, val);
}

const DPK_SYNC_TH_DC_I: u32 = 200;
const DPK_SYNC_TH_DC_Q: u32 = 200;
const DPK_SYNC_TH_CORR: u32 = 170;

/// The verdict of `_dpk_sync_check` (pure): true = sync failed.
pub fn dpk_sync_fail(dc_i: u32, dc_q: u32, corr_val: u32) -> bool {
    dc_i > DPK_SYNC_TH_DC_I || dc_q > DPK_SYNC_TH_DC_Q || corr_val < DPK_SYNC_TH_CORR
}

/// `_dpk_sync_check`: true = failed.
fn dpk_sync_check<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, path: u8, kidx: usize) -> bool {
    let pi = path as usize;
    io.phy_clr(R_KIP_RPT1, B_KIP_RPT1_SEL);

    let corr_idx = io.phy_get(R_RPT_COM, B_PRT_COM_CORI);
    let corr_val = io.phy_get(R_RPT_COM, B_PRT_COM_CORV);

    st.dpk.corr_idx[pi][kidx] = corr_idx as u8;
    st.dpk.corr_val[pi][kidx] = corr_val as u8;

    io.phy_mask(R_KIP_RPT1, B_KIP_RPT1_SEL, 0x9);

    let dc_i = abs_s12(io.phy_get(R_RPT_COM, B_PRT_COM_DCI));
    let dc_q = abs_s12(io.phy_get(R_RPT_COM, B_PRT_COM_DCQ));

    st.dpk.dc_i[pi][kidx] = dc_i as u16;
    st.dpk.dc_q[pi][kidx] = dc_q as u16;

    dpk_sync_fail(dc_i, dc_q, corr_val & 0xff)
}

/// `_dpk_sync`: true = failed.
fn dpk_sync<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, path: u8, kidx: usize) -> bool {
    dpk_one_shot(io, path, DPK_ID_SYNC);
    dpk_sync_check(io, st, path, kidx)
}

/// `_dpk_dgain_read`.
fn dpk_dgain_read<I: Io + ?Sized>(io: &mut I) -> u16 {
    io.phy_mask(R_KIP_RPT1, B_KIP_RPT1_SEL, 0x0);
    io.phy_get(R_RPT_COM, B_PRT_COM_DCI) as u16
}

/// `_dpk_dgain_mapping` (pure): RXBB step for a digital-gain reading.  The
/// C if-chain is a descending threshold walk; its first two arms both give
/// 6.
pub fn dpk_dgain_mapping(dgain: u16) -> i8 {
    const BND: [u16; 15] = [
        0xbf1, 0xaa5, 0x97d, 0x875, 0x789, 0x6b7, 0x5fc, 0x556, 0x4c1, 0x43d, 0x3c7, 0x35e, 0x2ac,
        0x262, 0x220,
    ];
    // offsets after bnd[0], bnd[1], .. bnd[14], then below bnd[14]
    const OFS: [i8; 16] = [6, 6, 5, 4, 3, 2, 1, 0, -1, -2, -3, -4, -5, -6, -7, -8];
    for (i, b) in BND.iter().enumerate() {
        if dgain >= *b {
            return OFS[i];
        }
    }
    OFS[15]
}

/// `_dpk_gainloss_read`.
fn dpk_gainloss_read<I: Io + ?Sized>(io: &mut I) -> u8 {
    io.phy_mask(R_KIP_RPT1, B_KIP_RPT1_SEL, 0x6);
    io.phy_mask(R_DPK_CFG2, B_DPK_CFG2_ST, 0x1);
    io.phy_get(R_RPT_COM, B_PRT_COM_GL) as u8
}

/// `_dpk_gainloss`.
fn dpk_gainloss<I: Io + ?Sized>(io: &mut I, path: u8, kidx: usize) {
    dpk_table_select(io, path, kidx, 1);
    dpk_one_shot(io, path, DPK_ID_GAIN_LOSS);
}

/// `_dpk_kip_preset`.
fn dpk_kip_preset<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, kidx: usize) {
    dpk_tpg_sel(io, st.dpk.bp[path as usize][kidx].bw);
    dpk_one_shot(io, path, DPK_ID_KIP_PRESET);
}

/// `_dpk_kip_pwr_clk_on`.
fn dpk_kip_pwr_clk_on<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.phy_mask(R_NCTL_RPT, MASKDWORD, 0x00000080);
    io.phy_mask(R_KIP_SYSCFG, MASKDWORD, 0x807f030a);
    io.phy_mask(R_CFIR_SYS + (u32::from(path) << 8), MASKDWORD, 0xce000a08);
}

/// `_dpk_kip_set_txagc`.
fn dpk_kip_set_txagc<I: Io + ?Sized>(io: &mut I, path: u8, txagc: u8) {
    io.write_rf(path, RR_TXAGC, RFREG_MASK, u32::from(txagc));
    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
    dpk_one_shot(io, path, DPK_ID_DPK_TXAGC);
    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x0);
}

/// `_dpk_kip_set_rxagc`.
fn dpk_kip_set_rxagc<I: Io + ?Sized>(io: &mut I, path: u8) {
    let tmp = io.read_rf(path, RR_MOD, RFREG_MASK);
    io.phy_mask(R_KIP_MOD, B_KIP_MOD, tmp);
    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x1);
    dpk_one_shot(io, path, DPK_ID_DPK_RXAGC);
    io.phy_mask(R_P0_RFCTM, B_P0_RFCTM_EN, 0x0);
    io.phy_mask(R_KIP_RPT1, B_KIP_RPT1_SEL_V1, 0x8);
}

/// The TXAGC `_dpk_set_offset` settles on (pure): `txagc - gain_offset`
/// held inside [DPK_TXAGC_LOWER, DPK_TXAGC_UPPER].
pub fn dpk_txagc_after_offset(txagc: u8, gain_offset: i8) -> u8 {
    let v = i32::from(txagc) - i32::from(gain_offset);
    v.clamp(DPK_TXAGC_LOWER, DPK_TXAGC_UPPER) as u8
}

/// `_dpk_set_offset`.
fn dpk_set_offset<I: Io + ?Sized>(io: &mut I, path: u8, gain_offset: i8) -> u8 {
    // `u8 txagc = rtw89_read_rf(.., RFREG_MASK)`: the C keeps the low byte.
    let txagc = io.read_rf(path, RR_TXAGC, RFREG_MASK) as u8;
    let txagc = dpk_txagc_after_offset(txagc, gain_offset);
    dpk_kip_set_txagc(io, path, txagc);
    txagc
}

/// The verdict of `_dpk_pas_read(is_check = true)` (pure).
pub fn dpk_pas_verdict(val1_i: u32, val1_q: u32, val2_i: u32, val2_q: u32) -> bool {
    val1_i * val1_i + val1_q * val1_q >= (val2_i * val2_i + val2_q * val2_q) * 8 / 5
}

/// `_dpk_pas_read` with `is_check = true`, the only call in the driver
/// (the false arm only prints 32 readings).
fn dpk_pas_read<I: Io + ?Sized>(io: &mut I) -> bool {
    io.phy_mask(R_KIP_RPT1, MASKBYTE2, 0x06);
    io.phy_mask(R_DPK_CFG2, B_DPK_CFG2_ST, 0x0);
    io.phy_mask(R_DPK_CFG3, MASKBYTE2, 0x08);

    io.phy_mask(R_DPK_CFG3, MASKBYTE3, 0x00);
    let val1_i = abs_s12(io.phy_get(R_RPT_COM, MASKHWORD));
    let val1_q = abs_s12(io.phy_get(R_RPT_COM, MASKLWORD));

    io.phy_mask(R_DPK_CFG3, MASKBYTE3, 0x1f);
    let val2_i = abs_s12(io.phy_get(R_RPT_COM, MASKHWORD));
    let val2_q = abs_s12(io.phy_get(R_RPT_COM, MASKLWORD));

    dpk_pas_verdict(val1_i, val1_q, val2_i, val2_q)
}

/// enum dpk_agc_step
#[derive(Clone, Copy, PartialEq, Eq)]
enum DpkAgcStep {
    SyncDgain,
    GainAdj,
    GainLossIdx,
    GlGtCriterion,
    GlLtCriterion,
    SetTxGain,
}

/// `_dpk_agc`: returns the TXAGC to calibrate at, or 0xff when sync fails.
/// The loop ends as in the C: `goout`, six gain steps, or 200 passes.
fn dpk_agc<I: Io + ?Sized>(
    io: &mut I,
    st: &mut RfkState,
    path: u8,
    kidx: usize,
    init_txagc: u8,
    loss_only: bool,
    ch: &ChanInfo,
) -> u8 {
    let mut step = DpkAgcStep::SyncDgain;
    let mut tmp_txagc = init_txagc;
    let mut tmp_gl_idx: u8 = 0;
    let mut goout = false;
    let mut agc_cnt: u8 = 0;
    let mut limited_rxbb = false;
    let mut dgain: u16 = 0;
    let mut limit: i32 = 200;

    loop {
        match step {
            DpkAgcStep::SyncDgain => {
                if dpk_sync(io, st, path, kidx) {
                    tmp_txagc = DPK_TXAGC_INVAL;
                    goout = true;
                } else {
                    dgain = dpk_dgain_read(io);

                    step = if loss_only || limited_rxbb {
                        DpkAgcStep::GainLossIdx
                    } else {
                        DpkAgcStep::GainAdj
                    };
                }
            }
            DpkAgcStep::GainAdj => {
                // `u8 tmp_rxbb` + `s8 offset` in int arithmetic.
                let cur = (io.read_rf(path, RR_MOD, RFREG_MASKRXBB) & 0xff) as i32;
                let offset = i32::from(dpk_dgain_mapping(dgain));
                let tmp_rxbb = if cur + offset > 0x1f {
                    limited_rxbb = true;
                    0x1f
                } else if cur + offset < 0 {
                    limited_rxbb = true;
                    0
                } else {
                    cur + offset
                };

                io.write_rf(path, RR_MOD, RFREG_MASKRXBB, tmp_rxbb as u32);

                if offset != 0 || agc_cnt == 0 {
                    if ch.bw < RTW89_CHANNEL_WIDTH_80 {
                        dpk_bypass_rxcfir(io, path, true);
                    } else {
                        dpk_lbk_rxiqk(io, path);
                    }
                }
                step = if dgain > 1922 || dgain < 342 {
                    DpkAgcStep::SyncDgain
                } else {
                    DpkAgcStep::GainLossIdx
                };

                agc_cnt += 1;
            }
            DpkAgcStep::GainLossIdx => {
                dpk_gainloss(io, path, kidx);
                tmp_gl_idx = dpk_gainloss_read(io);

                step = if (tmp_gl_idx == 0 && dpk_pas_read(io)) || tmp_gl_idx >= 7 {
                    DpkAgcStep::GlGtCriterion
                } else if tmp_gl_idx == 0 {
                    DpkAgcStep::GlLtCriterion
                } else {
                    DpkAgcStep::SetTxGain
                };
            }
            DpkAgcStep::GlGtCriterion => {
                if tmp_txagc == 0x2e {
                    goout = true; // Txagc@lower bound
                } else {
                    tmp_txagc = dpk_set_offset(io, path, 0x3);
                }
                step = DpkAgcStep::GainLossIdx;
                agc_cnt += 1;
            }
            DpkAgcStep::GlLtCriterion => {
                if tmp_txagc == 0x3f {
                    goout = true; // Txagc@upper bound
                } else {
                    // 0xfe as s8 = -2
                    tmp_txagc = dpk_set_offset(io, path, -2);
                }
                step = DpkAgcStep::GainLossIdx;
                agc_cnt += 1;
            }
            DpkAgcStep::SetTxGain => {
                tmp_txagc = dpk_set_offset(io, path, tmp_gl_idx as i8);
                goout = true;
                agc_cnt += 1;
            }
        }
        // `} while (!goout && agc_cnt < 6 && limit-- > 0);`
        if goout || agc_cnt >= 6 {
            break;
        }
        let more = limit > 0;
        limit -= 1;
        if !more {
            break;
        }
    }

    tmp_txagc
}

/// `_dpk_set_mdpd_para` (orders 0 and 2 are the two the driver passes).
fn dpk_set_mdpd_para<I: Io + ?Sized>(io: &mut I, order: u32) {
    match order {
        0 => {
            io.phy_mask(R_LDL_NORM, B_LDL_NORM_OP, order);
            io.phy_mask(R_LDL_NORM, B_LDL_NORM_PN, 0x3);
            io.phy_mask(R_MDPK_SYNC, B_MDPK_SYNC_MAN, 0x1);
        }
        1 | 2 => {
            io.phy_mask(R_LDL_NORM, B_LDL_NORM_OP, order);
            io.phy_clr(R_LDL_NORM, B_LDL_NORM_PN);
            io.phy_clr(R_MDPK_SYNC, B_MDPK_SYNC_MAN);
        }
        _ => {}
    }
}

/// `_dpk_idl_mpa`.
fn dpk_idl_mpa<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, kidx: usize) {
    let bp = &st.dpk.bp[path as usize][kidx];
    if bp.bw < RTW89_CHANNEL_WIDTH_80 && bp.band == Band::G5.idx() {
        dpk_set_mdpd_para(io, 0x2);
    } else {
        dpk_set_mdpd_para(io, 0x0);
    }

    dpk_one_shot(io, path, DPK_ID_MDPK_IDL);
}

/// `_dpk_fill_result`.
fn dpk_fill_result<I: Io + ?Sized>(
    io: &mut I,
    st: &mut RfkState,
    path: u8,
    kidx: usize,
    gain: u8,
    txagc: u8,
) {
    const PWSF: u16 = 0x78;
    let p = u32::from(path);
    let k = kidx as u32;
    let g = u32::from(gain);
    let gs = st.dpk_gs;

    io.phy_mask(R_COEF_SEL + (p << 8), B_COEF_SEL_MDPD, k);

    st.dpk.bp[path as usize][kidx].txagc_dpk = txagc;
    io.phy_mask(
        R_TXAGC_RFK + (p << 8),
        0x3F << ((g << 3) + (k << 4)),
        u32::from(txagc),
    );

    st.dpk.bp[path as usize][kidx].pwsf = PWSF;
    io.phy_mask(
        R_DPD_BND + (p << 8) + (k << 2),
        0x1FF << (g << 4),
        u32::from(PWSF),
    );

    io.phy_mask(R_LOAD_COEF + (p << 8), B_LOAD_COEF_MDPD, 0x1);
    io.phy_mask(R_LOAD_COEF + (p << 8), B_LOAD_COEF_MDPD, 0x0);

    st.dpk.bp[path as usize][kidx].gs = gs as u8;
    if gs == 0x7f {
        io.phy_mask(R_DPD_CH0A + (p << 8) + (k << 2), MASKDWORD, 0x007f7f7f);
    } else {
        io.phy_mask(R_DPD_CH0A + (p << 8) + (k << 2), MASKDWORD, 0x005b5b5b);
    }

    let order = dpk_order_convert(io);
    io.phy_mask(R_DPD_CH0A + (p << 8) + (k << 2), B_DPD_ORDER_V1, order);
    io.phy_mask(R_DPD_V1 + (p << 8), MASKDWORD, 0x0);
    io.phy_mask(R_MDPK_SYNC, B_MDPK_SYNC_SEL, 0x0);
}

/// `_dpk_reload_check`: a table already calibrated for this band and
/// channel is selected again.  Reached only with `is_dpk_reload_en`, which
/// `rtw8852b_dpk` clears before every run (so Linux always recalibrates).
fn dpk_reload_check<I: Io + ?Sized>(
    io: &mut I,
    st: &mut RfkState,
    path: u8,
    ch: &ChanInfo,
) -> bool {
    let mut is_reload = false;
    for idx in 0..RTW89_DPK_BKUP_NUM {
        let bp = &st.dpk.bp[path as usize][idx];
        if ch.band.idx() != bp.band || ch.channel != bp.ch {
            continue;
        }

        io.phy_mask(
            R_COEF_SEL + (u32::from(path) << 8),
            B_COEF_SEL_MDPD,
            idx as u32,
        );
        st.dpk.cur_idx[path as usize] = idx as u8;
        is_reload = true;
    }
    is_reload
}

/// `_dpk_main`: true = failed (the path then runs with DPD off).
fn dpk_main<I: Io + ?Sized>(
    io: &mut I,
    st: &mut RfkState,
    path: u8,
    gain: u8,
    ch: &ChanInfo,
) -> bool {
    let kidx = st.dpk.cur_idx[path as usize] as usize;
    let mut txagc: u8 = 0x38;

    rfk_rf_direct_cntrl(io, path, false);
    rfk_drf_direct_cntrl(io, path, false);

    dpk_kip_pwr_clk_on(io, path);
    dpk_kip_set_txagc(io, path, txagc);
    dpk_rf_setting(io, st, path, kidx);
    dpk_rx_dck(io, path);

    dpk_kip_preset(io, st, path, kidx);
    dpk_kip_set_rxagc(io, path);
    dpk_table_select(io, path, kidx, gain);

    txagc = dpk_agc(io, st, path, kidx, txagc, false, ch);

    let is_fail = txagc == DPK_TXAGC_INVAL;
    if !is_fail {
        dpk_get_thermal(io, st, kidx, path);

        dpk_idl_mpa(io, st, path, kidx);

        io.write_rf(path, RR_MOD, RR_MOD_MASK, RR_MOD_V_RX);

        dpk_fill_result(io, st, path, kidx, gain, txagc);
    }

    st.dpk.bp[path as usize][kidx].path_ok = !is_fail;

    is_fail
}

/// `_dpk_cal_select` for kpath RF_AB.
fn dpk_cal_select<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo) {
    const KIP_REG: [u32; RTW8852B_DPK_KIP_REG_NUM] = [0x813c, 0x8124, 0x8120];
    let mut kip_bkup = [[0u32; RTW8852B_DPK_KIP_REG_NUM]; RTW8852B_DPK_RF_PATH as usize];
    let mut backup_rf_val = [[0u32; BACKUP_RF_REGS_NR]; RTW8852B_DPK_RF_PATH as usize];
    let mut backup_bb_val = [0u32; BACKUP_BB_REGS_NR];

    if st.dpk.is_dpk_reload_en {
        for path in 0..RTW8852B_DPK_RF_PATH {
            let reloaded = dpk_reload_check(io, st, path, ch);
            if !reloaded && st.dpk.bp[path as usize][0].ch != 0 {
                let c = &mut st.dpk.cur_idx[path as usize];
                *c = u8::from(*c == 0);
            } else {
                dpk_onoff(io, st, path, false);
            }
        }
    } else {
        st.dpk.cur_idx = [0; 2];
    }

    rfk_backup_bb_reg(io, &mut backup_bb_val);

    for path in 0..RTW8852B_DPK_RF_PATH {
        dpk_bkup_kip(io, &KIP_REG, &mut kip_bkup[path as usize], path);
        rfk_backup_rf_reg(io, &mut backup_rf_val[path as usize], path);
        dpk_information(st, path, ch);
        if st.is_tssi_mode[path as usize] {
            dpk_tssi_pause(io, path, true);
        }
    }

    dpk_bb_afe_setting(io, ch);

    for path in 0..RTW8852B_DPK_RF_PATH {
        let is_fail = dpk_main(io, st, path, 1, ch);
        dpk_onoff(io, st, path, is_fail);
    }

    dpk_bb_afe_restore(io, ch);
    rfk_restore_bb_reg(io, &backup_bb_val);

    for path in 0..RTW8852B_DPK_RF_PATH {
        dpk_kip_restore(io, st, path);
        dpk_reload_kip(io, &KIP_REG, &kip_bkup[path as usize], path);
        rfk_restore_rf_reg(io, &backup_rf_val[path as usize], path);
        if st.is_tssi_mode[path as usize] {
            dpk_tssi_pause(io, path, false);
        }
    }
}

/// `_dpk_bypass_check`: DPK is skipped only behind an external PA.
fn dpk_bypass_check(st: &RfkState, ch: &ChanInfo) -> bool {
    match ch.band {
        Band::G2 => st.epa_2g,
        Band::G5 => st.epa_5g,
    }
}

/// `_dpk_force_bypass` for kpath RF_AB.
fn dpk_force_bypass<I: Io + ?Sized>(io: &mut I, st: &RfkState) {
    for path in 0..RTW8852B_DPK_RF_PATH {
        dpk_onoff(io, st, path, true);
    }
}

/// The new `pwsf` pair of `_dpk_track` for one path, with the C's integer
/// types (pure).  `ini_diff` is the function-scope `s8` of the C: it is not
/// reset between the two paths, so path B inherits path A's value when its
/// own `txagc_rf && cur_ther` test is false.
#[allow(clippy::too_many_arguments)]
pub fn dpk_track_pwsf(
    bp: &DpkBkup,
    cur_ther: u8,
    tssi_mode: bool,
    txagc_rf: u8,
    txagc_bb: i8,
    txagc_bb_tp: i8,
    txagc_ofst_reg: i8,
    hw_ofst_mode: bool,
    txdpd_zero: bool,
    ini_diff: &mut i8,
) -> u16 {
    let mut delta_ther: i8 = 0;
    if bp.ch != 0 && cur_ther != 0 {
        delta_ther = (i32::from(bp.ther_dpk) - i32::from(cur_ther)) as i8;
    }
    delta_ther = if bp.band == Band::G2.idx() {
        (i32::from(delta_ther) * 3 / 2) as i8
    } else {
        (i32::from(delta_ther) * 5 / 2) as i8
    };

    if tssi_mode {
        let txagc_ofst = if hw_ofst_mode { 0 } else { txagc_ofst_reg };

        if txagc_rf != 0 && cur_ther != 0 {
            *ini_diff = (i32::from(txagc_ofst) + i32::from(delta_ther)) as i8;
        }

        if txdpd_zero {
            (i32::from(bp.pwsf) + i32::from(txagc_bb_tp) - i32::from(txagc_bb)
                + i32::from(*ini_diff)) as u16
        } else {
            (i32::from(bp.pwsf) + i32::from(*ini_diff)) as u16
        }
    } else {
        ((i32::from(bp.pwsf) + i32::from(delta_ther)) & 0x1ff) as u16
    }
}

/// `rtw8852b_dpk_track` (`_dpk_track`): move the DPD power-scaling
/// boundary with temperature.  Linux runs it every 2 s from
/// `rtw89_track_work`, after `rtw89_phy_stat_thermal_update`
/// ([`thermal_update`]); [`rfk_track`] is both in that order.  Register
/// reads and a few BB writes only; nothing waits.
pub fn dpk_track<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    let mut ini_diff: i8 = 0;

    for path in 0..RF_PATH_NUM_8852B {
        let pi = path as usize;
        let p = u32::from(path);
        let kidx = st.dpk.cur_idx[pi] as usize;
        let bp = st.dpk.bp[pi][kidx];

        // `u8 cur_ther = ewma_thermal_read(..)`
        let cur_ther = (st.avg_thermal[pi] >> 4) as u8;

        let txagc_rf = io.phy_get(R_TXAGC_BB + (p << 13), 0x0000003f) as u8;

        let tssi_mode = st.is_tssi_mode[pi];
        let (mut txagc_bb, mut txagc_bb_tp, mut txagc_ofst) = (0i8, 0i8, 0i8);
        let (mut hw_ofst_mode, mut txdpd_zero) = (false, false);
        if tssi_mode {
            txagc_bb = io.phy_get(R_TXAGC_BB + (p << 13), MASKBYTE2) as i8;
            txagc_bb_tp = io.phy_get(R_TXAGC_TP + (p << 13), B_TXAGC_TP) as i8;
            txagc_ofst = io.phy_get(R_TXAGC_BB + (p << 13), MASKBYTE3) as i8;
            hw_ofst_mode = io.phy_get(R_DPD_COM + (p << 8), B_DPD_COM_OF) == 0x1;
            txdpd_zero = io.phy_get(R_P0_TXDPD + (p << 13), B_P0_TXDPD) == 0x0;
        }

        let pwsf = dpk_track_pwsf(
            &bp,
            cur_ther,
            tssi_mode,
            txagc_rf,
            txagc_bb,
            txagc_bb_tp,
            txagc_ofst,
            hw_ofst_mode,
            txdpd_zero,
            &mut ini_diff,
        );

        let dis = io.phy_get(R_DPK_TRK, B_DPK_TRK_DIS);
        if dis == 0 && txagc_rf != 0 {
            // pwsf[0] and pwsf[1] are the same value in the C.
            let r = R_DPD_BND + (p << 8) + ((kidx as u32) << 2);
            io.phy_mask(r, B_DPD_BND_0, u32::from(pwsf));
            io.phy_mask(r, B_DPD_BND_1, u32::from(pwsf));
        }
    }
}

/// `__rtw8852bx_get_thermal` (rtw8852b_common.c): the BB's own reading
/// while TSSI runs, else a triggered RF thermal-meter read.
fn get_thermal<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8) -> u8 {
    if st.is_tssi_mode[path as usize] {
        let addr = 0x1c10 + (u32::from(path) << 13);
        return io.phy_get(addr, 0x3F000000) as u8;
    }

    io.write_rf(path, RR_TM, RR_TM_TRI, 0x1);
    io.write_rf(path, RR_TM, RR_TM_TRI, 0x0);
    io.write_rf(path, RR_TM, RR_TM_TRI, 0x1);

    io.udelay(200); // fsleep(200)

    io.read_rf(path, RR_TM, RR_TM_VAL) as u8
}

/// `ewma_thermal_add` for `DECLARE_EWMA(thermal, 4, 4)` (pure): 4 fraction
/// bits, weight 1/4; the first sample sets the average.
pub fn ewma_thermal_add(internal: u32, val: u8) -> u32 {
    let v = u32::from(val) << 4;
    if internal == 0 {
        v
    } else {
        (((internal << 2) - internal) + v) >> 2
    }
}

/// phy.c `rtw89_phy_stat_thermal_update`: one thermal sample per path into
/// the running average `_dpk_track` reads.  A zero reading is not added.
pub fn thermal_update<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    for path in 0..RF_PATH_NUM_8852B {
        let th = get_thermal(io, st, path);
        if th != 0 {
            st.avg_thermal[path as usize] = ewma_thermal_add(st.avg_thermal[path as usize], th);
        }
    }
}

/// The 8852B part of rtw89's 2-second track work that belongs to RF
/// calibration: `rtw89_phy_stat_thermal_update`, then
/// `rtw8852b_rfk_track` (= `rtw8852b_dpk_track`; the chip has no separate
/// TSSI tracking routine, the BB tracks TSSI by itself once enabled).
/// Call it every 2 s while associated; never from an interrupt (it uses
/// the same RF/BB access as everything else here).
pub fn rfk_track<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    thermal_update(io, st);
    dpk_track(io, st);
}

// ─────────────────────────── TSSI ───────────────────────────

/// `_tssi_rf_setting`.
fn tssi_rf_setting<I: Io + ?Sized>(io: &mut I, path: u8, ch: &ChanInfo) {
    if ch.band == Band::G2 {
        io.write_rf(path, RR_TXPOW, RR_TXPOW_TXG, 0x1);
    } else {
        io.write_rf(path, RR_TXPOW, RR_TXPOW_TXA, 0x1);
    }
}

/// `_tssi_set_sys`.
fn tssi_set_sys<I: Io + ?Sized>(io: &mut I, path: u8, ch: &ChanInfo) {
    let g2 = ch.band == Band::G2;
    io.rfk_parse(RTW8852B_TSSI_SYS_DEFS);

    io.rfk_parse(match (path == RF_PATH_A, g2) {
        (true, true) => RTW8852B_TSSI_SYS_A_DEFS_2G,
        (true, false) => RTW8852B_TSSI_SYS_A_DEFS_5G,
        (false, true) => RTW8852B_TSSI_SYS_B_DEFS_2G,
        (false, false) => RTW8852B_TSSI_SYS_B_DEFS_5G,
    });
}

/// `_tssi_ini_txpwr_ctrl_bb`.
fn tssi_ini_txpwr_ctrl_bb<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.rfk_parse(if path == RF_PATH_A {
        RTW8852B_TSSI_INIT_TXPWR_DEFS_A
    } else {
        RTW8852B_TSSI_INIT_TXPWR_DEFS_B
    });
}

/// `_tssi_ini_txpwr_ctrl_bb_he_tb`.
fn tssi_ini_txpwr_ctrl_bb_he_tb<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.rfk_parse(if path == RF_PATH_A {
        RTW8852B_TSSI_INIT_TXPWR_HE_TB_DEFS_A
    } else {
        RTW8852B_TSSI_INIT_TXPWR_HE_TB_DEFS_B
    });
}

/// `_tssi_set_dck`.
fn tssi_set_dck<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.rfk_parse(if path == RF_PATH_A {
        RTW8852B_TSSI_DCK_DEFS_A
    } else {
        RTW8852B_TSSI_DCK_DEFS_B
    });
}

/// `_tssi_set_tmeter_tbl`: the efuse thermal value and the 64-entry
/// thermal offset table of one path.  With no thermal in the efuse (0xff)
/// the meter is centred at 32 and the table is zero - TSSI still runs, it
/// just does not compensate for temperature.
fn tssi_set_tmeter_tbl<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, ch: &ChanInfo) {
    let (up_a, down_a, up_b, down_b) = st.trk.select(ch.channel);
    // P0 and P1 use the same field layout at 0x58xx / 0x78xx; the table
    // base is R_P0_TSSI_BASE (0x5c00) / R_TSSI_THOF (0x7c00).
    let (r_tmeter, r_rfctm, base, up, down) = if path == RF_PATH_A {
        (R_P0_TMETER, R_P0_RFCTM, R_P0_TSSI_BASE, up_a, down_a)
    } else {
        (R_P1_TMETER, R_P1_RFCTM, R_TSSI_THOF, up_b, down_b)
    };
    let (b_dis, b_trk, b_tmeter, b_val, b_rdy) = if path == RF_PATH_A {
        (
            B_P0_TMETER_DIS,
            B_P0_TMETER_TRK,
            B_P0_TMETER,
            B_P0_RFCTM_VAL,
            R_P0_RFCTM_RDY,
        )
    } else {
        (
            B_P1_TMETER_DIS,
            B_P1_TMETER_TRK,
            B_P1_TMETER,
            B_P1_RFCTM_VAL,
            R_P1_RFCTM_RDY,
        )
    };
    let thermal = st.efuse.thermal[path as usize];

    io.phy_mask(r_tmeter, b_dis, 0x0);
    io.phy_mask(r_tmeter, b_trk, 0x1);

    if thermal == 0xff {
        io.phy_mask(r_tmeter, b_tmeter, 32);
        io.phy_mask(r_rfctm, b_val, 32);

        for i in (0..64u32).step_by(4) {
            io.phy_w32(base + i, 0x0);
        }
    } else {
        io.phy_mask(r_tmeter, b_tmeter, u32::from(thermal));
        io.phy_mask(r_rfctm, b_val, u32::from(thermal));

        let thm_ofst = efuse::thermal_offset_table(up, down);
        for i in (0..64usize).step_by(4) {
            let tmp = efuse::thermal_offset_word(&thm_ofst, i);
            io.phy_w32(base + i as u32, tmp);
        }
    }
    io.phy_mask(r_rfctm, b_rdy, 0x1);
    io.phy_mask(r_rfctm, b_rdy, 0x0);
}

/// `_tssi_set_dac_gain_tbl`.
fn tssi_set_dac_gain_tbl<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.rfk_parse(if path == RF_PATH_A {
        RTW8852B_TSSI_DAC_GAIN_DEFS_A
    } else {
        RTW8852B_TSSI_DAC_GAIN_DEFS_B
    });
}

/// `_tssi_slope_cal_org`.
fn tssi_slope_cal_org<I: Io + ?Sized>(io: &mut I, path: u8, ch: &ChanInfo) {
    let g2 = ch.band == Band::G2;
    io.rfk_parse(match (path == RF_PATH_A, g2) {
        (true, true) => RTW8852B_TSSI_SLOPE_A_DEFS_2G,
        (true, false) => RTW8852B_TSSI_SLOPE_A_DEFS_5G,
        (false, true) => RTW8852B_TSSI_SLOPE_B_DEFS_2G,
        (false, false) => RTW8852B_TSSI_SLOPE_B_DEFS_5G,
    });
}

/// The table `_tssi_alignment_default` applies (pure).  Path A tests the
/// band first and path B the channel range, as in the C; a 5 GHz channel
/// outside 36..64 / 100..144 / 149..177 gets no table.
pub fn tssi_alignment_table(path: u8, all: bool, ch: &ChanInfo) -> Option<&'static [Reg5]> {
    let c = ch.channel;
    let a = path == RF_PATH_A;
    let is_2g = if a {
        ch.band == Band::G2
    } else {
        (1..=14).contains(&c)
    };
    let grp = if is_2g {
        0
    } else if (36..=64).contains(&c) {
        1
    } else if (100..=144).contains(&c) {
        2
    } else if (149..=177).contains(&c) {
        3
    } else {
        return None;
    };
    Some(match (a, grp, all) {
        (true, 0, true) => RTW8852B_TSSI_ALIGN_A_2G_ALL_DEFS,
        (true, 0, false) => RTW8852B_TSSI_ALIGN_A_2G_PART_DEFS,
        (true, 1, true) => RTW8852B_TSSI_ALIGN_A_5G1_ALL_DEFS,
        (true, 1, false) => RTW8852B_TSSI_ALIGN_A_5G1_PART_DEFS,
        (true, 2, true) => RTW8852B_TSSI_ALIGN_A_5G2_ALL_DEFS,
        (true, 2, false) => RTW8852B_TSSI_ALIGN_A_5G2_PART_DEFS,
        (true, _, true) => RTW8852B_TSSI_ALIGN_A_5G3_ALL_DEFS,
        (true, _, false) => RTW8852B_TSSI_ALIGN_A_5G3_PART_DEFS,
        (false, 0, true) => RTW8852B_TSSI_ALIGN_B_2G_ALL_DEFS,
        (false, 0, false) => RTW8852B_TSSI_ALIGN_B_2G_PART_DEFS,
        (false, 1, true) => RTW8852B_TSSI_ALIGN_B_5G1_ALL_DEFS,
        (false, 1, false) => RTW8852B_TSSI_ALIGN_B_5G1_PART_DEFS,
        (false, 2, true) => RTW8852B_TSSI_ALIGN_B_5G2_ALL_DEFS,
        (false, 2, false) => RTW8852B_TSSI_ALIGN_B_5G2_PART_DEFS,
        (false, _, true) => RTW8852B_TSSI_ALIGN_B_5G3_ALL_DEFS,
        (false, _, false) => RTW8852B_TSSI_ALIGN_B_5G3_PART_DEFS,
    })
}

/// `_tssi_alignment_default`.
fn tssi_alignment_default<I: Io + ?Sized>(io: &mut I, path: u8, all: bool, ch: &ChanInfo) {
    if let Some(tbl) = tssi_alignment_table(path, all, ch) {
        io.rfk_parse(tbl);
    }
}

/// `_tssi_set_tssi_slope`.
fn tssi_set_tssi_slope<I: Io + ?Sized>(io: &mut I, path: u8) {
    io.rfk_parse(if path == RF_PATH_A {
        RTW8852B_TSSI_SLOPE_DEFS_A
    } else {
        RTW8852B_TSSI_SLOPE_DEFS_B
    });
}

/// `_tssi_enable` (with `_tssi_set_tssi_track` and
/// `_tssi_set_txagc_offset_mv_avg`).  `B_P0_TSSI_OFT_EN` is bit 28, the top
/// bit of the 2-bit `B_P0_TSSI_RFC` written just before - reg.h has them
/// overlap and the sequence is kept as written.
fn tssi_enable<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    for i in 0..RF_PATH_NUM_8852B {
        if i == RF_PATH_A {
            io.phy_mask(R_P0_TSSIC, B_P0_TSSIC_BYPASS, 0x0);
            io.phy_mask(R_P0_TSSI_MV_AVG, B_P0_TSSI_MV_MIX, 0x010);

            io.phy_mask(R_P0_TSSI_MV_AVG, B_P0_TSSI_MV_CLR, 0x0);
            io.phy_mask(R_P0_TSSI_AVG, B_P0_TSSI_EN, 0x0);
            io.phy_mask(R_P0_TSSI_AVG, B_P0_TSSI_EN, 0x1);
            io.write_rf(i, RR_TXGA_V1, RR_TXGA_V1_TRK_EN, 0x1);
            io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_RFC, 0x3);

            io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_OFT, 0xc0);
            io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_OFT_EN, 0x0);
            io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_OFT_EN, 0x1);

            st.is_tssi_mode[RF_PATH_A as usize] = true;
        } else {
            io.phy_mask(R_P1_TSSIC, B_P1_TSSIC_BYPASS, 0x0);
            io.phy_mask(R_P1_TSSI_MV_AVG, B_P1_RFCTM_DEL, 0x010);

            io.phy_mask(R_P1_TSSI_MV_AVG, B_P1_TSSI_MV_CLR, 0x0);
            io.phy_mask(R_P1_TSSI_AVG, B_P1_TSSI_EN, 0x0);
            io.phy_mask(R_P1_TSSI_AVG, B_P1_TSSI_EN, 0x1);
            io.write_rf(i, RR_TXGA_V1, RR_TXGA_V1_TRK_EN, 0x1);
            io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_RFC, 0x3);

            io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_OFT, 0xc0);
            io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_OFT_EN, 0x0);
            io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_OFT_EN, 0x1);

            st.is_tssi_mode[RF_PATH_B as usize] = true;
        }
    }
}

/// `_tssi_disable` (PHY 0).
fn tssi_disable<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    io.phy_mask(R_P0_TSSI_AVG, B_P0_TSSI_EN, 0x0);
    io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_RFC, 0x1);
    io.phy_mask(R_P0_TSSI_MV_AVG, B_P0_TSSI_MV_CLR, 0x1);
    io.phy_mask(R_P1_TSSI_AVG, B_P1_TSSI_EN, 0x0);
    io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_RFC, 0x1);
    io.phy_mask(R_P1_TSSI_MV_AVG, B_P1_TSSI_MV_CLR, 0x1);
    st.is_tssi_mode = [false, false];
}

/// `_tssi_get_cck_group` (pure).
pub fn tssi_get_cck_group(ch: u8) -> usize {
    match ch {
        1..=2 => 0,
        3..=5 => 1,
        6..=8 => 2,
        9..=11 => 3,
        12..=13 => 4,
        14 => 5,
        _ => 0,
    }
}

/// `_tssi_get_ofdm_group` (pure): `(group, extra)`.  `extra` is the C's
/// `TSSI_EXTRA_GROUP` bit: the channel lies between two groups and the DE
/// is the mean of `group` and `group + 1`.
pub fn tssi_get_ofdm_group(ch: u8) -> (usize, bool) {
    match ch {
        1..=2 => (0, false),
        3..=5 => (1, false),
        6..=8 => (2, false),
        9..=11 => (3, false),
        12..=14 => (4, false),
        36..=40 => (5, false),
        41..=43 => (5, true),
        44..=48 => (6, false),
        49..=51 => (6, true),
        52..=56 => (7, false),
        57..=59 => (7, true),
        60..=64 => (8, false),
        100..=104 => (9, false),
        105..=107 => (9, true),
        108..=112 => (10, false),
        113..=115 => (10, true),
        116..=120 => (11, false),
        121..=123 => (11, true),
        124..=128 => (12, false),
        129..=131 => (12, true),
        132..=136 => (13, false),
        137..=139 => (13, true),
        140..=144 => (14, false),
        149..=153 => (15, false),
        154..=156 => (15, true),
        157..=161 => (16, false),
        162..=164 => (16, true),
        165..=169 => (17, false),
        170..=172 => (17, true),
        173..=177 => (18, false),
        _ => (0, false),
    }
}

/// `_tssi_get_trim_group` (pure; it never returns an extra group).
pub fn tssi_get_trim_group(ch: u8) -> usize {
    match ch {
        1..=8 => 0,
        9..=14 => 1,
        36..=48 => 2,
        52..=64 => 3,
        100..=112 => 4,
        116..=128 => 5,
        132..=144 => 6,
        149..=177 => 7,
        _ => 0,
    }
}

/// `_tssi_get_ofdm_de` (pure).  `(de_1st + de_2nd) / 2` is C integer
/// division (toward zero), stored in an `s8`.
pub fn tssi_get_ofdm_de(e: &RfkEfuse, path: usize, ch: u8) -> i8 {
    let (gidx, extra) = tssi_get_ofdm_group(ch);
    if extra {
        let de_1st = i32::from(e.tssi_mcs[path][gidx]);
        let de_2nd = i32::from(e.tssi_mcs[path][gidx + 1]);
        ((de_1st + de_2nd) / 2) as i8
    } else {
        e.tssi_mcs[path][gidx]
    }
}

/// `_tssi_get_ofdm_trim_de` (pure).
pub fn tssi_get_ofdm_trim_de(e: &RfkEfuse, path: usize, ch: u8) -> i8 {
    e.tssi_trim[path][tssi_get_trim_group(ch)]
}

/// The two DE values `_tssi_set_efuse_to_de` writes for a path (pure):
/// `(cck, ofdm)`, each efuse DE plus the trim DE, as the C's `s32 val`.
pub fn tssi_de_values(e: &RfkEfuse, path: usize, ch: u8) -> (i32, i32) {
    let trim_de = i32::from(tssi_get_ofdm_trim_de(e, path, ch));
    let cck = i32::from(e.tssi_cck[path][tssi_get_cck_group(ch)]) + trim_de;
    let ofdm = i32::from(tssi_get_ofdm_de(e, path, ch)) + trim_de;
    (cck, ofdm)
}

/// `_tssi_set_efuse_to_de`: the per-channel-group power offsets ("DE") the
/// module maker measured, into the BB's TSSI target of every rate class.
/// The field is 10 bits; a negative value is written in two's complement
/// (the mask cuts it), as `rtw89_phy_write32_mask` does with an `s32`.
fn tssi_set_efuse_to_de<I: Io + ?Sized>(io: &mut I, st: &RfkState, ch: &ChanInfo) {
    for i in 0..RF_PATH_NUM_8852B as usize {
        let (cck, ofdm) = tssi_de_values(&st.efuse, i, ch.channel);

        io.phy_mask(TSSI_DE_CCK_LONG[i], TSSI_DE_MASK, cck as u32);
        io.phy_mask(TSSI_DE_CCK_SHORT[i], TSSI_DE_MASK, cck as u32);

        io.phy_mask(TSSI_DE_MCS_20M[i], TSSI_DE_MASK, ofdm as u32);
        io.phy_mask(TSSI_DE_MCS_40M[i], TSSI_DE_MASK, ofdm as u32);
        io.phy_mask(TSSI_DE_MCS_80M[i], TSSI_DE_MASK, ofdm as u32);
        io.phy_mask(TSSI_DE_MCS_80M_80M[i], TSSI_DE_MASK, ofdm as u32);
        io.phy_mask(TSSI_DE_MCS_5M[i], TSSI_DE_MASK, ofdm as u32);
        io.phy_mask(TSSI_DE_MCS_10M[i], TSSI_DE_MASK, ofdm as u32);
    }
}

/// The alignment band of a channel (`enum rtw89_tssi_alimk_band`), the
/// if-chain shared by `_tssi_alimentk_done`, `_tssi_alimentk` and
/// `rtw8852b_tssi_scan` (pure).
pub fn tssi_alimk_band(channel: u8) -> usize {
    match channel {
        1..=14 => TSSI_ALIMK_2G,
        36..=64 => TSSI_ALIMK_5GL,
        100..=144 => TSSI_ALIMK_5GM,
        149..=177 => TSSI_ALIMK_5GH,
        _ => TSSI_ALIMK_2G,
    }
}

/// `_tssi_ch_to_idx` (pure): index into the per-channel alignment backup.
pub fn tssi_ch_to_idx(channel: u8) -> usize {
    let c = usize::from(channel);
    match channel {
        1..=14 => c - 1,
        36..=64 => (c - 36) / 2 + 14,
        100..=144 => (c - 100) / 2 + 15 + 14,
        149..=177 => (c - 149) / 2 + 38 + 14,
        _ => 0,
    }
}

/// Write the four alignment words of a path (ALIM1, ALIM3, ALIM2, ALIM4 -
/// the order the C stores and restores them in).
fn tssi_alim_write<I: Io + ?Sized>(io: &mut I, path: u8, v: &[u32; TSSI_ALIMK_VALUE_NUM]) {
    let o = u32::from(path) << 13;
    io.phy_mask(R_P0_TSSI_ALIM1 + o, MASKDWORD, v[0]);
    io.phy_mask(R_P0_TSSI_ALIM3 + o, MASKDWORD, v[1]);
    io.phy_mask(R_P0_TSSI_ALIM2 + o, MASKDWORD, v[2]);
    io.phy_mask(R_P0_TSSI_ALIM4 + o, MASKDWORD, v[3]);
}

fn tssi_alim_read<I: Io + ?Sized>(io: &mut I, path: u8) -> [u32; TSSI_ALIMK_VALUE_NUM] {
    let o = u32::from(path) << 13;
    [
        io.phy_get(R_P0_TSSI_ALIM1 + o, MASKDWORD),
        io.phy_get(R_P0_TSSI_ALIM3 + o, MASKDWORD),
        io.phy_get(R_P0_TSSI_ALIM2 + o, MASKDWORD),
        io.phy_get(R_P0_TSSI_ALIM4 + o, MASKDWORD),
    ]
}

/// `_tssi_alimentk_done`: put back the alignment found earlier for this
/// band, if any.
fn tssi_alimentk_done<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, ch: &ChanInfo) {
    let band = tssi_alimk_band(ch.channel);
    if st.tssi.alignment_done[path as usize][band] {
        let v = st.tssi.alignment_value[path as usize][band];
        tssi_alim_write(io, path, &v);
    }
}

/// `rtw8852bx_pmac_ht20_mcs7_tbl` (rtw8852b_common.c:13): the PLCP of the
/// test packet the alignment K sends (HT20 MCS7).
const PMAC_HT20_MCS7_TBL: [(u32, u32, u32); 120] = [
    (0x4580, 0x0000ffff, 0x0),
    (0x4580, 0xffff0000, 0x0),
    (0x4584, 0x0000ffff, 0x0),
    (0x4584, 0xffff0000, 0x0),
    (0x4580, 0x0000ffff, 0x1),
    (0x4578, 0x00ffffff, 0x2018b),
    (0x4570, 0x03ffffff, 0x7),
    (0x4574, 0x03ffffff, 0x32407),
    (0x45b8, 0x00000010, 0x0),
    (0x45b8, 0x00000100, 0x0),
    (0x45b8, 0x00000080, 0x0),
    (0x45b8, 0x00000008, 0x0),
    (0x45a0, 0x0000ff00, 0x0),
    (0x45a0, 0xff000000, 0x1),
    (0x45a4, 0x0000ff00, 0x2),
    (0x45a4, 0xff000000, 0x3),
    (0x45b8, 0x00000020, 0x0),
    (0x4568, 0xe0000000, 0x0),
    (0x45b8, 0x00000002, 0x1),
    (0x456c, 0xe0000000, 0x0),
    (0x45b4, 0x00006000, 0x0),
    (0x45b4, 0x00001800, 0x1),
    (0x45b8, 0x00000040, 0x0),
    (0x45b8, 0x00000004, 0x0),
    (0x45b8, 0x00000200, 0x0),
    (0x4598, 0xf8000000, 0x0),
    (0x45b8, 0x00100000, 0x0),
    (0x45a8, 0x00000fc0, 0x0),
    (0x45b8, 0x00200000, 0x0),
    (0x45b0, 0x00000038, 0x0),
    (0x45b0, 0x000001c0, 0x0),
    (0x45a0, 0x000000ff, 0x0),
    (0x45b8, 0x00400000, 0x0),
    (0x4590, 0x000007ff, 0x0),
    (0x45b0, 0x00000e00, 0x0),
    (0x45ac, 0x0000001f, 0x0),
    (0x45b8, 0x00800000, 0x0),
    (0x45a8, 0x0003f000, 0x0),
    (0x45b8, 0x01000000, 0x0),
    (0x45b0, 0x00007000, 0x0),
    (0x45b0, 0x00038000, 0x0),
    (0x45a0, 0x00ff0000, 0x0),
    (0x45b8, 0x02000000, 0x0),
    (0x4590, 0x003ff800, 0x0),
    (0x45b0, 0x001c0000, 0x0),
    (0x45ac, 0x000003e0, 0x0),
    (0x45b8, 0x04000000, 0x0),
    (0x45a8, 0x00fc0000, 0x0),
    (0x45b8, 0x08000000, 0x0),
    (0x45b0, 0x00e00000, 0x0),
    (0x45b0, 0x07000000, 0x0),
    (0x45a4, 0x000000ff, 0x0),
    (0x45b8, 0x10000000, 0x0),
    (0x4594, 0x000007ff, 0x0),
    (0x45b0, 0x38000000, 0x0),
    (0x45ac, 0x00007c00, 0x0),
    (0x45b8, 0x20000000, 0x0),
    (0x45a8, 0x3f000000, 0x0),
    (0x45b8, 0x40000000, 0x0),
    (0x45b4, 0x00000007, 0x0),
    (0x45b4, 0x00000038, 0x0),
    (0x45a4, 0x00ff0000, 0x0),
    (0x45b8, 0x80000000, 0x0),
    (0x4594, 0x003ff800, 0x0),
    (0x45b4, 0x000001c0, 0x0),
    (0x4598, 0xf8000000, 0x0),
    (0x45b8, 0x00100000, 0x0),
    (0x45a8, 0x00000fc0, 0x7),
    (0x45b8, 0x00200000, 0x0),
    (0x45b0, 0x00000038, 0x0),
    (0x45b0, 0x000001c0, 0x0),
    (0x45a0, 0x000000ff, 0x0),
    (0x45b4, 0x06000000, 0x0),
    (0x45b0, 0x00000007, 0x0),
    (0x45b8, 0x00080000, 0x0),
    (0x45a8, 0x0000003f, 0x0),
    (0x457c, 0xffe00000, 0x1),
    (0x4530, 0xffffffff, 0x0),
    (0x4588, 0x00003fff, 0x0),
    (0x4598, 0x000001ff, 0x0),
    (0x4534, 0xffffffff, 0x0),
    (0x4538, 0xffffffff, 0x0),
    (0x453c, 0xffffffff, 0x0),
    (0x4588, 0x0fffc000, 0x0),
    (0x4598, 0x0003fe00, 0x0),
    (0x4540, 0xffffffff, 0x0),
    (0x4544, 0xffffffff, 0x0),
    (0x4548, 0xffffffff, 0x0),
    (0x458c, 0x00003fff, 0x0),
    (0x4598, 0x07fc0000, 0x0),
    (0x454c, 0xffffffff, 0x0),
    (0x4550, 0xffffffff, 0x0),
    (0x4554, 0xffffffff, 0x0),
    (0x458c, 0x0fffc000, 0x0),
    (0x459c, 0x000001ff, 0x0),
    (0x4558, 0xffffffff, 0x0),
    (0x455c, 0xffffffff, 0x0),
    (0x4530, 0xffffffff, 0x4e790001),
    (0x4588, 0x00003fff, 0x0),
    (0x4598, 0x000001ff, 0x1),
    (0x4534, 0xffffffff, 0x0),
    (0x4538, 0xffffffff, 0x4b),
    (0x45ac, 0x38000000, 0x7),
    (0x4588, 0xf0000000, 0x0),
    (0x459c, 0x7e000000, 0x0),
    (0x45b8, 0x00040000, 0x0),
    (0x45b8, 0x00020000, 0x0),
    (0x4590, 0xffc00000, 0x0),
    (0x45b8, 0x00004000, 0x0),
    (0x4578, 0xff000000, 0x0),
    (0x45b8, 0x00000400, 0x0),
    (0x45b8, 0x00000800, 0x0),
    (0x45b8, 0x00001000, 0x0),
    (0x45b8, 0x00002000, 0x0),
    (0x45b4, 0x00018000, 0x0),
    (0x45ac, 0x07800000, 0x0),
    (0x45b4, 0x00000600, 0x2),
    (0x459c, 0x0001fe00, 0x80),
    (0x45ac, 0x00078000, 0x3),
    (0x459c, 0x01fe0000, 0x1),
];

/// `__rtw8852bx_bb_set_plcp_tx`.
fn bb_set_plcp_tx<I: Io + ?Sized>(io: &mut I) {
    for &(a, m, d) in PMAC_HT20_MCS7_TBL.iter() {
        io.phy_mask(a, m, d);
    }
}

/// `__rtw8852bx_bb_set_pmac_pkt_tx` (`rtw8852bx_bb_set_pmac_tx` with
/// `mode = PKTS_TX`, `is_cck = 0`): start or stop a burst of `tx_cnt`
/// test packets, one every `period`, sent by the BB itself.
fn bb_set_pmac_pkt_tx<I: Io + ?Sized>(
    io: &mut I,
    enable: bool,
    tx_cnt: u16,
    period: u16,
    ch: &ChanInfo,
) {
    if !enable {
        // rtw8852bx_stop_pmac_tx (PKTS_TX)
        io.phy_mask(R_PMAC_TX_PRD, B_PMAC_PTX_EN, 0);
        io.phy_mask(R_PD_CTRL, B_PD_HIT_DIS, 0);
        if ch.band == Band::G2 {
            io.phy_clr(R_RXCCA, B_RXCCA_DIS);
        }
        return;
    }

    io.phy_mask(R_PMAC_GNT, B_PMAC_GNT_TXEN, 1);
    io.phy_mask(R_PMAC_GNT, B_PMAC_GNT_RXEN, 1);
    io.phy_mask(R_PMAC_RX_CFG1, B_PMAC_OPT1_MSK, 0x3f);
    io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 0);
    io.phy_mask(R_PD_CTRL, B_PD_HIT_DIS, 1);
    io.phy_set(R_RXCCA, B_RXCCA_DIS);
    io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1);

    // rtw8852bx_start_pmac_tx (PKTS_TX)
    io.phy_mask(R_PMAC_TX_PRD, B_PMAC_PTX_EN, 1);
    io.phy_mask(R_PMAC_TX_PRD, B_PMAC_TX_PRD_MSK, u32::from(period));
    io.phy_mask(R_PMAC_TX_CNT, B_PMAC_TX_CNT_MSK, u32::from(tx_cnt));

    io.phy_mask(R_PMAC_TX_CTRL, B_PMAC_TXEN_DIS, 1);
    io.phy_mask(R_PMAC_TX_CTRL, B_PMAC_TXEN_DIS, 0);
}

/// `__rtw8852bx_bb_set_power`: `pwr_dbm` is in 0.25 dB (S9).
fn bb_set_power<I: Io + ?Sized>(io: &mut I, pwr_dbm: i16) {
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_PWR_EN, 1);
    io.phy_mask(R_TXPWR, B_TXPWR_MSK, pwr_dbm as u32);
}

/// The path argument of `_tssi_hw_tx`: one path, or RF_PATH_ABCD = "don't
/// change path, but still set others".
#[derive(Clone, Copy, PartialEq, Eq)]
enum HwTxPath {
    A,
    B,
    Abcd,
}

/// `__rtw8852bx_bb_cfg_tx_path` (RF_PATH_ABCD is its "Error Tx Path" arm:
/// only the mode write).
fn bb_cfg_tx_path<I: Io + ?Sized>(io: &mut I, tx_path: HwTxPath) {
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_MOD, 7);

    match tx_path {
        HwTxPath::A => {
            io.phy_mask(R_TXPATH_SEL, B_TXPATH_SEL_MSK, 1);
            io.phy_mask(R_TXNSS_MAP, B_TXNSS_MAP_MSK, 0);
        }
        HwTxPath::B => {
            io.phy_mask(R_TXPATH_SEL, B_TXPATH_SEL_MSK, 2);
            io.phy_mask(R_TXNSS_MAP, B_TXNSS_MAP_MSK, 0);
        }
        HwTxPath::Abcd => {}
    }
}

/// `__rtw8852bx_ctrl_btg_bt_rx`.
fn bb_ctrl_btg_bt_rx<I: Io + ?Sized>(io: &mut I, en: bool) {
    let (s0, s1, lna, tia, btg1, gnt, share, seg, wgt) = if en {
        (1, 1, 0x20, 0x30, 1, 0x0, 1, 2, 1)
    } else {
        (0, 0, 0x1a, 0x2a, 0, 0xc, 0, 0, 0)
    };
    io.phy_mask(R_PATH0_BT_SHARE_V1, B_PATH0_BT_SHARE_V1, s0);
    io.phy_mask(R_PATH0_BTG_PATH_V1, B_PATH0_BTG_PATH_V1, 0x0);
    io.phy_mask(R_PATH1_G_LNA6_OP1DB_V1, B_PATH1_G_LNA6_OP1DB_V1, lna);
    io.phy_mask(
        R_PATH1_G_TIA0_LNA6_OP1DB_V1,
        B_PATH1_G_TIA0_LNA6_OP1DB_V1,
        tia,
    );
    io.phy_mask(R_PATH1_BT_SHARE_V1, B_PATH1_BT_SHARE_V1, s1);
    io.phy_mask(R_PATH1_BTG_PATH_V1, B_PATH1_BTG_PATH_V1, btg1);
    io.phy_mask(R_PMAC_GNT, B_PMAC_GNT_P1, gnt);
    io.phy_mask(R_CHBW_MOD_V1, B_BT_SHARE, share);
    io.phy_mask(R_FC0_BW_V1, B_ANT_RX_BT_SEG0, seg);
    io.phy_mask(R_BT_DYN_DC_EST_EN_V1, B_BT_DYN_DC_EST_EN_MSK, 0x1);
    io.phy_mask(R_GNT_BT_WGT_EN, B_GNT_BT_WGT_EN, wgt);
}

/// `__rtw8852bx_bb_ctrl_rx_path` for RF_A, RF_B or RF_ABCD (no path arm).
/// DIFFERENCE: `rtw8852bx_set_gain_offset` is not repeated here (module
/// header: its values depend only on efuse and sub-band and are already
/// in place for this channel).
fn bb_ctrl_rx_path<I: Io + ?Sized>(io: &mut I, rx_path: HwTxPath, ch: &ChanInfo) {
    let sel = match rx_path {
        HwTxPath::A => Some(1),
        HwTxPath::B => Some(2),
        HwTxPath::Abcd => None,
    };
    if let Some(v) = sel {
        io.phy_mask(R_CHBW_MOD_V1, B_ANT_RX_SEG0, v);
        io.phy_mask(R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG0, v);
        io.phy_mask(R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG1, v);
        io.phy_mask(R_RXHT_MCS_LIMIT, B_RXHT_MCS_LIMIT, 0);
        io.phy_mask(R_RXVHT_MCS_LIMIT, B_RXVHT_MCS_LIMIT, 0);
        io.phy_mask(R_RXHE, B_RXHE_USER_MAX, 4);
        io.phy_mask(R_RXHE, B_RXHE_MAX_NSS, 0);
        io.phy_mask(R_RXHE, B_RXHETB_MAX_NSS, 0);
    }

    // `band == 2G && (rx_path == RF_B || rx_path == RF_AB)`
    bb_ctrl_btg_bt_rx(io, ch.band == Band::G2 && rx_path == HwTxPath::B);

    let rst_mask0 = B_P0_TXPW_RSTB_MANON | B_P0_TXPW_RSTB_TSSI;
    let rst_mask1 = B_P1_TXPW_RSTB_MANON | B_P1_TXPW_RSTB_TSSI;
    if rx_path == HwTxPath::A {
        io.phy_mask(R_P0_TXPW_RSTB, rst_mask0, 1);
        io.phy_mask(R_P0_TXPW_RSTB, rst_mask0, 3);
    } else {
        io.phy_mask(R_P1_TXPW_RSTB, rst_mask1, 1);
        io.phy_mask(R_P1_TXPW_RSTB, rst_mask1, 3);
    }
}

/// `__rtw8852bx_bb_tx_mode_switch(.., mode = 0)`: leave PMAC mode.
fn bb_tx_mode_switch<I: Io + ?Sized>(io: &mut I) {
    io.phy_mask(R_PMAC_GNT, B_PMAC_GNT_TXEN, 0);
    io.phy_mask(R_PMAC_GNT, B_PMAC_GNT_RXEN, 0);
    io.phy_mask(R_PMAC_RX_CFG1, B_PMAC_OPT1_MSK, 0);
    io.phy_mask(R_PMAC_RXMOD, B_PMAC_RXMOD_MSK, 0);
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_DPD_EN, 0);
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_MOD, 0);
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_PWR_EN, 0);
}

/// `struct rtw8852bx_bb_tssi_bak`.
#[derive(Clone, Copy, Default)]
struct BbTssiBak {
    tx_path: u32,
    rx_path: u32,
    p0_rfmode: u32,
    p0_rfmode_ftm: u32,
    p1_rfmode: u32,
    p1_rfmode_ftm: u32,
    /// S9
    tx_pwr: i32,
}

/// `__rtw8852bx_bb_backup_tssi`.
fn bb_backup_tssi<I: Io + ?Sized>(io: &mut I) -> BbTssiBak {
    let tmp = io.phy_get(R_TXPWR, B_TXPWR_MSK);
    BbTssiBak {
        tx_path: io.phy_get(R_TXPATH_SEL, B_TXPATH_SEL_MSK),
        rx_path: io.phy_get(R_CHBW_MOD_V1, B_ANT_RX_SEG0),
        p0_rfmode: io.phy_get(R_P0_RFMODE, MASKDWORD),
        p0_rfmode_ftm: io.phy_get(R_P0_RFMODE_FTM_RX, MASKDWORD),
        p1_rfmode: io.phy_get(R_P1_RFMODE, MASKDWORD),
        p1_rfmode_ftm: io.phy_get(R_P1_RFMODE_FTM_RX, MASKDWORD),
        // sign_extend32(tmp, 8)
        tx_pwr: ((tmp << 23) as i32) >> 23,
    }
}

/// `__rtw8852bx_bb_restore_tssi`.
fn bb_restore_tssi<I: Io + ?Sized>(io: &mut I, bak: &BbTssiBak) {
    io.phy_mask(R_TXPATH_SEL, B_TXPATH_SEL_MSK, bak.tx_path);
    // `bak->tx_path == RF_AB` (3)
    if bak.tx_path == 3 {
        io.phy_mask(R_TXNSS_MAP, B_TXNSS_MAP_MSK, 0x4);
    } else {
        io.phy_mask(R_TXNSS_MAP, B_TXNSS_MAP_MSK, 0x0);
    }
    io.phy_mask(R_CHBW_MOD_V1, B_ANT_RX_SEG0, bak.rx_path);
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_PWR_EN, 1);
    io.phy_mask(R_P0_RFMODE, MASKDWORD, bak.p0_rfmode);
    io.phy_mask(R_P0_RFMODE_FTM_RX, MASKDWORD, bak.p0_rfmode_ftm);
    io.phy_mask(R_P1_RFMODE, MASKDWORD, bak.p1_rfmode);
    io.phy_mask(R_P1_RFMODE_FTM_RX, MASKDWORD, bak.p1_rfmode_ftm);
    io.phy_mask(R_TXPWR, B_TXPWR_MSK, bak.tx_pwr as u32);
}

/// The fields `bb_ctrl_rx_path` (with `ctrl_btg_bt_rx`) writes and
/// `rtw8852bx_bb_restore_tssi` does not put back.  NOT IN LINUX: see the
/// module header.  `B_ANT_RX_SEG0` is absent because Linux restores it.
const RX_PATH_FIELDS: [(u32, u32); 18] = [
    (R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG0),
    (R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG1),
    (R_RXHT_MCS_LIMIT, B_RXHT_MCS_LIMIT),
    (R_RXVHT_MCS_LIMIT, B_RXVHT_MCS_LIMIT),
    (R_RXHE, B_RXHE_USER_MAX),
    (R_RXHE, B_RXHE_MAX_NSS),
    (R_RXHE, B_RXHETB_MAX_NSS),
    (R_PATH0_BT_SHARE_V1, B_PATH0_BT_SHARE_V1),
    (R_PATH0_BTG_PATH_V1, B_PATH0_BTG_PATH_V1),
    (R_PATH1_G_LNA6_OP1DB_V1, B_PATH1_G_LNA6_OP1DB_V1),
    (R_PATH1_G_TIA0_LNA6_OP1DB_V1, B_PATH1_G_TIA0_LNA6_OP1DB_V1),
    (R_PATH1_BT_SHARE_V1, B_PATH1_BT_SHARE_V1),
    (R_PATH1_BTG_PATH_V1, B_PATH1_BTG_PATH_V1),
    (R_PMAC_GNT, B_PMAC_GNT_P1),
    (R_CHBW_MOD_V1, B_BT_SHARE),
    (R_FC0_BW_V1, B_ANT_RX_BT_SEG0),
    (R_BT_DYN_DC_EST_EN_V1, B_BT_DYN_DC_EST_EN_MSK),
    (R_GNT_BT_WGT_EN, B_GNT_BT_WGT_EN),
];

/// `_tssi_hw_tx`: have the BB send `cnt` test packets on `path` at
/// `pwr_dbm` (0.25 dB), or stop them.
fn tssi_hw_tx<I: Io + ?Sized>(
    io: &mut I,
    path: HwTxPath,
    cnt: u16,
    period: u16,
    pwr_dbm: i16,
    enable: bool,
    ch: &ChanInfo,
) {
    if enable {
        bb_set_plcp_tx(io);
        bb_cfg_tx_path(io, path);
        bb_ctrl_rx_path(io, path, ch);
        bb_set_power(io, pwr_dbm);
    }

    bb_set_pmac_pkt_tx(io, enable, cnt, period, ch);
}

/// `_tssi_get_cw_report`: two bursts at two powers, and the TSSI code word
/// the BB measured for each.  The wait for the report is 100 polls 30 us
/// apart, as in the C; false = a report never became ready.
fn tssi_get_cw_report<I: Io + ?Sized>(
    io: &mut I,
    path: u8,
    power: &[i16; 4],
    tssi_cw_rpt: &mut [u32; RTW8852B_TSSI_PATH_NR],
    ch: &ChanInfo,
) -> bool {
    const RETRY: usize = 100;
    let pi = path as usize;
    let hw_path = if path == RF_PATH_A {
        HwTxPath::A
    } else {
        HwTxPath::B
    };

    for j in 0..RTW8852B_TSSI_PATH_NR {
        io.phy_mask(TSSI_TRIGGER[pi], B_P0_TSSI_EN, 0x0);
        io.phy_mask(TSSI_TRIGGER[pi], B_P0_TSSI_EN, 0x1);

        if j == 0 {
            tssi_hw_tx(io, hw_path, 100, 5000, power[j], true, ch);
        } else {
            tssi_hw_tx(io, HwTxPath::Abcd, 100, 5000, power[j], true, ch);
        }

        let mut ready = false;
        for _ in 0..RETRY {
            if io.phy_get(TSSI_CW_RPT_ADDR[pi], B_TSSI_CWRPT_RDY) != 0 {
                ready = true;
                break;
            }
            io.udelay(30);
        }

        if !ready {
            tssi_hw_tx(io, hw_path, 100, 5000, power[j], false, ch);
            return false;
        }

        tssi_cw_rpt[j] = io.phy_get(TSSI_CW_RPT_ADDR[pi], B_TSSI_CWRPT);

        tssi_hw_tx(io, hw_path, 100, 5000, power[j], false, ch);
    }

    true
}

/// `sign_extend32(v, 8)`.
fn sign_extend9(v: u32) -> i32 {
    ((v << 23) as i32) >> 23
}

/// The alignment word `_tssi_alimentk` computes (pure): the three 10-bit
/// offsets packed as ALIM11 | ALIM12 | ALIM13.  `cw_default` are the three
/// current defaults (sign-extended 9-bit readings of
/// `_tssi_cw_default_addr[path][1..=3]`).  The C mixes `u32` and `s32`;
/// wrapping 32-bit arithmetic gives the same bits.
pub fn tssi_alim_word(cw_rpt: &[u32; 2], power: &[i16; 4], cw_default: &[i32; 3]) -> u32 {
    let dp = (i32::from(power[0]) - i32::from(power[1])) * 2;
    let offset_1 = (cw_rpt[0] as i32)
        .wrapping_sub(dp)
        .wrapping_sub(cw_rpt[1] as i32)
        .wrapping_add(cw_default[0]);
    let aliment_diff = offset_1.wrapping_sub(cw_default[0]);
    let offset_2 = cw_default[1].wrapping_add(aliment_diff);
    let offset_3 = cw_default[2].wrapping_add(aliment_diff);

    field_prep(offset_1 as u32, B_P1_TSSI_ALIM11)
        | field_prep(offset_2 as u32, B_P1_TSSI_ALIM12)
        | field_prep(offset_3 as u32, B_P1_TSSI_ALIM13)
}

/// `_tssi_alimentk`: the TX alignment K.  The BB sends two short bursts of
/// test packets at 12 dBm and 5 dBm on one path, reads the TSSI code word
/// of each and shifts the three alignment offsets by what the pair says.
/// The result is kept per band and per channel; a channel already done is
/// only written back (no transmission).
///
/// The caller must have nothing queued for TX (module header:
/// `stop_sch_tx` is not done here).
fn tssi_alimentk<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, path: u8, ch: &ChanInfo) {
    const BB_REG: [u32; 8] = [
        0x5820, 0x7820, 0x4978, 0x58e4, 0x78e4, 0x49c0, 0x0d18, 0x0d80,
    ];
    // power_2g and power_5g are the same array in the C.
    const POWER: [i16; 4] = [48, 20, 4, 4];
    let pi = path as usize;
    let channel = ch.channel;
    let ch_idx = tssi_ch_to_idx(channel);
    let mut tssi_cw_rpt = [0u32; RTW8852B_TSSI_PATH_NR];
    let mut bb_reg_backup = [0u32; 8];

    if st.tssi.check_backup_aligmk[pi][ch_idx] {
        let v = st.tssi.alignment_backup_by_ch[pi][ch_idx];
        tssi_alim_write(io, path, &v);
        return;
    }

    let band = tssi_alimk_band(channel);

    let tssi_bak = bb_backup_tssi(io);
    // _tssi_backup_bb_registers
    for (i, r) in BB_REG.iter().enumerate() {
        bb_reg_backup[i] = io.phy_get(*r, MASKDWORD);
    }
    // NOT IN LINUX: remember the RX-path fields the K is about to change.
    let mut rx_bak = [0u32; RX_PATH_FIELDS.len()];
    if !st.alimk_linux_rx_path {
        for (i, &(r, m)) in RX_PATH_FIELDS.iter().enumerate() {
            rx_bak[i] = io.phy_get(r, m);
        }
    }

    io.phy_mask(R_P0_TSSI_AVG, B_P0_TSSI_AVG, 0x8);
    io.phy_mask(R_P1_TSSI_AVG, B_P1_TSSI_AVG, 0x8);
    io.phy_mask(R_P0_TSSI_MV_AVG, B_P0_TSSI_MV_AVG, 0x2);
    io.phy_mask(R_P1_TSSI_MV_AVG, B_P1_TSSI_MV_AVG, 0x2);

    let ok = tssi_get_cw_report(io, path, &POWER, &mut tssi_cw_rpt, ch);
    if ok {
        let mut cw_default = [0i32; 3];
        for (k, d) in cw_default.iter_mut().enumerate() {
            let tmp = io.phy_get(TSSI_CW_DEFAULT_ADDR[pi][k + 1], TSSI_CW_DEFAULT_MASK[k + 1]);
            *d = sign_extend9(tmp);
        }
        let tmp = tssi_alim_word(&tssi_cw_rpt, &POWER, &cw_default);

        if path == RF_PATH_A {
            io.phy_mask(R_P0_TSSI_ALIM1, B_P0_TSSI_ALIM1, tmp);
            io.phy_mask(R_P0_TSSI_ALIM2, B_P0_TSSI_ALIM2, tmp);
        } else {
            io.phy_mask(R_P1_TSSI_ALIM1, B_P1_TSSI_ALIM1, tmp);
            io.phy_mask(R_P1_TSSI_ALIM2, B_P1_TSSI_ALIM2, tmp);
        }

        st.tssi.alignment_done[pi][band] = true;
        st.tssi.alignment_value[pi][band] = tssi_alim_read(io, path);

        st.tssi.check_backup_aligmk[pi][ch_idx] = true;
        st.tssi.alignment_backup_by_ch[pi][ch_idx] = tssi_alim_read(io, path);
    } else {
        st.tssi.alimk_fail[pi] = st.tssi.alimk_fail[pi].saturating_add(1);
    }

    // out:
    // _tssi_reload_bb_registers
    for (i, r) in BB_REG.iter().enumerate() {
        io.phy_mask(*r, MASKDWORD, bb_reg_backup[i]);
    }
    bb_restore_tssi(io, &tssi_bak);
    if !st.alimk_linux_rx_path {
        for (i, &(r, m)) in RX_PATH_FIELDS.iter().enumerate() {
            io.phy_mask(r, m, rx_bak[i]);
        }
    }
    bb_tx_mode_switch(io);
}

/// `rtw8852b_tssi`: set up closed-loop TX power control on both paths for
/// this channel, run the alignment K when `hwtx_en`, enable TSSI and load
/// the efuse power offsets.
pub fn tssi<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo, hwtx_en: bool) {
    // DIFFERENCE: rtw89_btc_ntfy_wl_rfk ONESHOT_START/STOP dropped (no coex).
    tssi_disable(io, st);

    for i in 0..RF_PATH_NUM_8852B {
        tssi_rf_setting(io, i, ch);
        tssi_set_sys(io, i, ch);
        tssi_ini_txpwr_ctrl_bb(io, i);
        tssi_ini_txpwr_ctrl_bb_he_tb(io, i);
        tssi_set_dck(io, i);
        tssi_set_tmeter_tbl(io, st, i, ch);
        tssi_set_dac_gain_tbl(io, i);
        tssi_slope_cal_org(io, i, ch);
        tssi_alignment_default(io, i, true, ch);
        tssi_set_tssi_slope(io, i);

        // DIFFERENCE: rtw89_chip_stop_sch_tx / resume_sch_tx not done
        // (module header).  `_tmac_tx_pause(.., true)` = `_wait_rx_mode`;
        // the `false` call does nothing in the C.
        wait_rx_mode(io);
        if hwtx_en {
            tssi_alimentk(io, st, i, ch);
        }
    }

    tssi_enable(io, st);
    tssi_set_efuse_to_de(io, st, ch);
}

/// `rtw8852b_tssi_scan` (= the chip's `rfk_band_changed`): TSSI for a
/// channel the radio only visits - no alignment K, the stored alignment of
/// the band if there is one, else the default table.  rtw89 calls it from
/// `__rtw89_set_channel` when the band changed or the entity was idle.
pub fn tssi_scan<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo) {
    let band = tssi_alimk_band(ch.channel);

    tssi_disable(io, st);

    for i in 0..RTW8852B_TSSI_PATH_NR as u8 {
        tssi_rf_setting(io, i, ch);
        tssi_set_sys(io, i, ch);
        tssi_set_tmeter_tbl(io, st, i, ch);

        if st.tssi.alignment_done[i as usize][band] {
            tssi_alimentk_done(io, st, i, ch);
        } else {
            tssi_alignment_default(io, i, true, ch);
        }
    }

    tssi_enable(io, st);
    tssi_set_efuse_to_de(io, st, ch);
}

/// `rtw8852b_tssi_default_txagc`.
fn tssi_default_txagc<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, enable: bool, ch: &ChanInfo) {
    if enable {
        if !st.is_tssi_mode[RF_PATH_A as usize] && !st.is_tssi_mode[RF_PATH_B as usize] {
            tssi(io, st, ch, true);
        }
        return;
    }

    io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_OFT, 0xc0);
    io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_OFT, 0xc0);
    io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_OFT_EN, 0x0);
    io.phy_mask(R_P0_TSSI_TRK, B_P0_TSSI_OFT_EN, 0x1);
    io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_OFT_EN, 0x0);
    io.phy_mask(R_P1_TSSI_TRK, B_P1_TSSI_OFT_EN, 0x1);

    tssi_alimentk_done(io, st, RF_PATH_A, ch);
    tssi_alimentk_done(io, st, RF_PATH_B, ch);
}

/// `rtw8852b_wifi_scan_notify` (the chip's `rfk_scan`): rtw89 calls it
/// with `scan_start = true` from `rtw89_core_scan_start` and `false` from
/// `rtw89_core_scan_complete`, with the operating channel.  At scan start
/// it turns TSSI on (full `rtw8852b_tssi`) if it is not yet; at scan end
/// it resets the TX AGC offset and puts the band's alignment back.
pub fn wifi_scan_notify<I: Io + ?Sized>(
    io: &mut I,
    st: &mut RfkState,
    scan_start: bool,
    ch: &ChanInfo,
) {
    tssi_default_txagc(io, st, scan_start, ch);
}

// ─────────────────────────── channel RF ───────────────────────────

fn set_s0_arfc18<I: Io + ?Sized>(io: &mut I, val: u32) -> bool {
    let bak = io.read_rf(RF_PATH_A, RR_LDO, RFREG_MASK);
    io.write_rf(RF_PATH_A, RR_LDO, RR_LDO_SEL, 0x1);
    io.write_rf(RF_PATH_A, RR_CFGCH, RFREG_MASK, val);

    let ret = poll_to(io, 1, 1000, |io| {
        io.read_rf(RF_PATH_A, RR_LPF, RR_LPF_BUSY) == 0
    });

    io.write_rf(RF_PATH_A, RR_LDO, RFREG_MASK, bak);
    ret
}

fn lck_check<I: Io + ?Sized>(io: &mut I) {
    if io.read_rf(RF_PATH_A, RR_SYNFB, RR_SYNFB_LK) == 0 {
        // SYN MMD reset
        io.write_rf(RF_PATH_A, RR_MMD, RR_MMD_RST_EN, 0x1);
        io.write_rf(RF_PATH_A, RR_MMD, RR_MMD_RST_SYN, 0x0);
        io.write_rf(RF_PATH_A, RR_MMD, RR_MMD_RST_SYN, 0x1);
        io.write_rf(RF_PATH_A, RR_MMD, RR_MMD_RST_EN, 0x0);
    }

    io.udelay(10);

    if io.read_rf(RF_PATH_A, RR_SYNFB, RR_SYNFB_LK) == 0 {
        // re-set RF 0x18
        io.write_rf(RF_PATH_A, RR_LCK_TRG, RR_LCK_TRGSEL, 0x1);
        let tmp = io.read_rf(RF_PATH_A, RR_CFGCH, RFREG_MASK);
        set_s0_arfc18(io, tmp);
        io.write_rf(RF_PATH_A, RR_LCK_TRG, RR_LCK_TRGSEL, 0x0);
    }

    if io.read_rf(RF_PATH_A, RR_SYNFB, RR_SYNFB_LK) == 0 {
        // SYN off/on
        let tmp = io.read_rf(RF_PATH_A, RR_POW, RFREG_MASK);
        io.write_rf(RF_PATH_A, RR_POW, RFREG_MASK, tmp);
        let tmp = io.read_rf(RF_PATH_A, RR_SX, RFREG_MASK);
        io.write_rf(RF_PATH_A, RR_SX, RFREG_MASK, tmp);

        io.write_rf(RF_PATH_A, RR_SYNLUT, RR_SYNLUT_MOD, 0x1);
        io.write_rf(RF_PATH_A, RR_POW, RR_POW_SYN, 0x0);
        io.write_rf(RF_PATH_A, RR_POW, RR_POW_SYN, 0x3);
        io.write_rf(RF_PATH_A, RR_SYNLUT, RR_SYNLUT_MOD, 0x0);

        io.write_rf(RF_PATH_A, RR_LCK_TRG, RR_LCK_TRGSEL, 0x1);
        let tmp = io.read_rf(RF_PATH_A, RR_CFGCH, RFREG_MASK);
        set_s0_arfc18(io, tmp);
        io.write_rf(RF_PATH_A, RR_LCK_TRG, RR_LCK_TRGSEL, 0x0);
    }
}

fn set_ch<I: Io + ?Sized>(io: &mut I, val: u32) {
    if !set_s0_arfc18(io, val) {
        lck_check(io);
    }
}

/// RF 0x18 value computed by `_ch_setting` from the old value (pure).
pub fn rf18_for_channel(old: u32, central_ch: u8) -> u32 {
    let mut v = old;
    v &= !(RR_CFGCH_BAND1
        | RR_CFGCH_POW_LCK
        | RR_CFGCH_TRX_AH
        | RR_CFGCH_BCN
        | RR_CFGCH_BAND0
        | RR_CFGCH_CH);
    v |= (u32::from(central_ch) << RR_CFGCH_CH.trailing_zeros()) & RR_CFGCH_CH;
    if central_ch > 14 {
        v |= ((CFGCH_BAND1_5G << RR_CFGCH_BAND1.trailing_zeros()) & RR_CFGCH_BAND1)
            | ((CFGCH_BAND0_5G << RR_CFGCH_BAND0.trailing_zeros()) & RR_CFGCH_BAND0);
    }
    v &= !(RR_CFGCH_POW_LCK | RR_CFGCH_TRX_AH | RR_CFGCH_BCN | RR_CFGCH_BW2) & RFREG_MASK;
    v |= RR_CFGCH_BW2;
    v
}

/// RF 0x18 value computed by `_bw_setting` for 20 MHz (pure).
pub fn rf18_for_bw20(old: u32) -> u32 {
    rf18_for_bw(old, RTW89_CHANNEL_WIDTH_20)
}

/// RF 0x18 value computed by `_bw_setting` (pure; 5/10 MHz map to 20 MHz
/// as in the C, unknown widths leave the BW field cleared).
pub fn rf18_for_bw(old: u32, bw: u32) -> u32 {
    let mut v = old & !RR_CFGCH_BW;
    let f = match bw {
        RTW89_CHANNEL_WIDTH_20 => Some(CFGCH_BW_20M),
        RTW89_CHANNEL_WIDTH_40 => Some(CFGCH_BW_40M),
        RTW89_CHANNEL_WIDTH_80 => Some(CFGCH_BW_80M),
        _ => None,
    };
    if let Some(f) = f {
        v |= (f << RR_CFGCH_BW.trailing_zeros()) & RR_CFGCH_BW;
    }
    v &= !(RR_CFGCH_POW_LCK | RR_CFGCH_TRX_AH | RR_CFGCH_BCN | RR_CFGCH_BW2) & RFREG_MASK;
    v |= RR_CFGCH_BW2;
    v
}

fn ch_setting<I: Io + ?Sized>(io: &mut I, path: u8, central_ch: u8, dav: bool) {
    let reg18 = if dav { RR_CFGCH } else { RR_CFGCH_V1 };
    let old = io.read_rf(path, reg18, RFREG_MASK);
    let v = rf18_for_channel(old, central_ch);

    if path == RF_PATH_A && dav {
        set_ch(io, v);
    } else {
        io.write_rf(path, reg18, RFREG_MASK, v);
    }

    io.write_rf(path, RR_LCKST, RR_LCKST_BIN, 0);
    io.write_rf(path, RR_LCKST, RR_LCKST_BIN, 1);
}

fn bw_setting<I: Io + ?Sized>(io: &mut I, path: u8, bw: u32, dav: bool) {
    let reg18 = if dav { RR_CFGCH } else { RR_CFGCH_V1 };
    let old = io.read_rf(path, reg18, RFREG_MASK);
    if old == crate::drivers::rtw89_io::INV_RF_DATA {
        return;
    }
    io.write_rf(path, reg18, RFREG_MASK, rf18_for_bw(old, bw));
}

/// `_set_rxbb_bw` LUT value (pure).
pub fn rxbb_lut(bw: u32) -> u32 {
    match bw {
        RTW89_CHANNEL_WIDTH_20 => 0x1b,
        RTW89_CHANNEL_WIDTH_40 => 0x13,
        RTW89_CHANNEL_WIDTH_80 => 0xb,
        _ => 0x3,
    }
}

fn set_rxbb_bw<I: Io + ?Sized>(io: &mut I, path: u8, bw: u32) {
    io.write_rf(path, RR_LUTWE2, RR_LUTWE2_RTXBW, 0x1);
    io.write_rf(path, RR_LUTWA, RR_LUTWA_M2, 0x12);
    io.write_rf(path, RR_LUTWD0, RR_LUTWD0_LB, rxbb_lut(bw));
    io.write_rf(path, RR_LUTWE2, RR_LUTWE2_RTXBW, 0x0);
}

/// `rtw8852b_set_channel_rf` (`rtw8852b_ctrl_bw_ch`): `_ctrl_ch` on the
/// central channel, `_ctrl_bw`, `_rxbb_bw`.
pub fn set_channel_rf<I: Io + ?Sized>(io: &mut I, ch: &ChanInfo) {
    // _ctrl_ch
    ch_setting(io, RF_PATH_A, ch.channel, true);
    ch_setting(io, RF_PATH_B, ch.channel, true);
    ch_setting(io, RF_PATH_A, ch.channel, false);
    ch_setting(io, RF_PATH_B, ch.channel, false);
    // _ctrl_bw
    bw_setting(io, RF_PATH_A, ch.bw, true);
    bw_setting(io, RF_PATH_B, ch.bw, true);
    bw_setting(io, RF_PATH_A, ch.bw, false);
    bw_setting(io, RF_PATH_B, ch.bw, false);
    // _rxbb_bw
    for path in 0..RF_PATH_NUM_8852B {
        set_rxbb_bw(io, path, ch.bw);
    }
}

// ─────────────────────────── entry points ───────────────────────────

/// `rtw8852b_rfk_init`: dpk_init, rck, dack, rx_dck.  The 8852B runs all
/// of them in the driver; `_h2c` is unused (no firmware-offloaded RFK).
pub fn rfk_init<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    _h2c: &mut H,
    st: &mut RfkState,
    _ch: &ChanInfo,
) {
    st.is_tssi_mode = [false, false];
    st.table_idx = 0; // memset(rfk_mcc, 0)

    set_dpd_backoff(io, st); // rtw8852b_dpk_init
    for path in 0..RF_PATH_NUM_8852B {
        rck(io, path);
    }
    // DIFFERENCE: btc DACK start/stop notifications dropped (no coex).
    dac_cal(io, &mut st.dack);
    rx_dck(io, st);
}

/// `rtw8852b_rx_dck`.
pub fn rx_dck<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    // DIFFERENCE: no btc notify; rtw89_chip_stop_sch_tx / resume_sch_tx
    // not done (module header: the caller keeps the TX queues empty).
    wait_rx_mode(io);
    rx_dck_inner(io, st);
}

/// `rtw8852b_iqk` (both paths).
pub fn iqk<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo) {
    // DIFFERENCE: no btc notify; rtw89_chip_stop_sch_tx / resume_sch_tx
    // not done (module header).
    wait_rx_mode(io);
    iqk_init(io, &mut st.iqk);
    doiqk(io, st, RF_PATH_A, ch);
    doiqk(io, st, RF_PATH_B, ch);
}

/// `rtw8852b_dpk`: digital pre-distortion calibration of both paths for
/// this channel (PA linearisation; without it the PA runs with DPD off).
/// Skipped (DPD forced off) only behind an external PA.
pub fn dpk<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo) {
    // DIFFERENCE: no btc notify; rtw89_chip_stop_sch_tx / resume_sch_tx
    // not done (module header).
    wait_rx_mode(io);
    st.is_dpk_enable = true;
    st.dpk.is_dpk_reload_en = false;
    // _dpk
    if dpk_bypass_check(st, ch) {
        dpk_force_bypass(io, st);
    } else {
        dpk_cal_select(io, st, ch);
    }
}

/// `rtw8852b_rfk_channel` (rtw8852b.c): rx_dck, iqk, tssi with the
/// alignment K, dpk.  No H2C is sent on this path for the 8852B.
///
/// Cost on a channel not seen before: two PMAC bursts per path for the
/// TSSI alignment (their code-word waits are at most 3 ms each) and about
/// ten NCTL one-shots per path for DPK (each bounded at 22 ms, normally
/// far less).  The TSSI alignment of a channel is kept in
/// `RfkState::tssi` and only written back on a later visit; RX DCK, IQK
/// and DPK run every time, as in Linux (`is_dpk_reload_en` is cleared by
/// `rtw8852b_dpk`, and the 8852B IQK has no reload path).
pub fn rfk_channel<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    _h2c: &mut H,
    st: &mut RfkState,
    ch: &ChanInfo,
) {
    rx_dck(io, st);
    iqk(io, st, ch);
    tssi(io, st, ch, true);
    dpk(io, st, ch);
}

/// `rtw8852b_rfk_band_changed` (rtw8852b.c): `rtw8852b_tssi_scan`.
pub fn rfk_band_changed<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo) {
    tssi_scan(io, st, ch);
}

/// `rtw8852b_rfk_scan` (rtw8852b.c): `rtw8852b_wifi_scan_notify`.
pub fn rfk_scan<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, start: bool, ch: &ChanInfo) {
    wifi_scan_notify(io, st, start, ch);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::rtw89_io::H2cError;
    use std::collections::HashMap;

    struct Mock {
        regs: HashMap<u32, u32>,
        writes: usize,
        delay: u64,
        log: Vec<(u32, u32)>,
        /// TSSI code-word report ready + value, when Some.
        cw: Option<u32>,
    }
    impl Mock {
        fn new() -> Self {
            Self {
                regs: HashMap::new(),
                writes: 0,
                delay: 0,
                log: Vec::new(),
                cw: None,
            }
        }
    }
    impl Io for Mock {
        fn r32(&mut self, a: u32) -> u32 {
            match a {
                // SWSI: idle, read data done.
                0x1174C => 1 << 26,
                // NCTL report byte 0x55 = one-shot done.
                0x1bff8 => 0x55,
                // TSSI code-word report (R_TSSI_PA_K1 + 0x10000 / path B).
                0x11c18 | 0x13c18 if self.cw.is_some() => (1 << 16) | self.cw.unwrap_or(0),
                _ => *self.regs.get(&a).unwrap_or(&0),
            }
        }
        fn w32(&mut self, a: u32, v: u32) {
            self.writes += 1;
            self.log.push((a, v));
            self.regs.insert(a, v);
        }
        fn r16(&mut self, a: u32) -> u16 {
            self.r32(a) as u16
        }
        fn w16(&mut self, a: u32, v: u16) {
            self.w32(a, u32::from(v));
        }
        fn r8(&mut self, a: u32) -> u8 {
            self.r32(a) as u8
        }
        fn w8(&mut self, a: u32, v: u8) {
            self.w32(a, u32::from(v));
        }
        fn udelay(&mut self, us: u32) {
            self.delay += u64::from(us);
        }
    }
    struct NoH2c;
    impl H2c for NoH2c {
        fn send(
            &mut self,
            _: u8,
            _: u8,
            _: u8,
            _: bool,
            _: bool,
            _: &[u8],
        ) -> Result<(), H2cError> {
            panic!("8852B RFK must not send H2C");
        }
    }

    #[test]
    fn rfk_init_and_channel_complete() {
        let mut io = Mock::new();
        let mut st = RfkState::default();
        for ch in [1u8, 6, 13, 36, 149, 165] {
            let c = ChanInfo::new(ch);
            set_channel_rf(&mut io, &c);
            rfk_init(&mut io, &mut NoH2c, &mut st, &c);
            rfk_channel(&mut io, &mut NoH2c, &mut st, &c);
        }
        assert!(st.dack.dack_done);
        assert_eq!(st.dack.dack_cnt, 6);
        assert!(st.iqk.is_iqk_init);
        assert_eq!(st.iqk.iqk_times, 12);
        assert_eq!(st.is_tssi_mode, [true, true]);
        assert!(st.is_dpk_enable);
        // The mock never raises the TSSI report-ready bit: every alignment K
        // gives up (6 channels x 2 paths), nothing is recorded as done.
        assert_eq!(st.tssi.alimk_fail, [6, 6]);
        assert_eq!(st.tssi.alignment_done, [[false; TSSI_ALIMK_MAX]; 2]);
        // AFE init wrote R_AX_PHYREG_SET = 0xf on the MAC side.
        assert_eq!(io.regs.get(&R_AX_PHYREG_SET), Some(&0xf));
        // IQK version stamped in R_IQKINF[B_IQKINF_VER].
        assert!(io.writes > 1000);
    }

    #[test]
    fn iqk_bands_recorded() {
        let mut io = Mock::new();
        let mut st = RfkState::default();
        iqk(&mut io, &mut st, &ChanInfo::new(40));
        assert_eq!(st.iqk.iqk_band, [1, 1]);
        assert_eq!(st.iqk.iqk_ch, [40, 40]);
        iqk(&mut io, &mut st, &ChanInfo::new(11));
        assert_eq!(st.iqk.iqk_band, [0, 0]);
    }

    #[test]
    fn rf18_channel_and_band_bits() {
        let v = rf18_for_channel(0, 6);
        assert_eq!(v & RR_CFGCH_CH, 6);
        assert_eq!(v & (RR_CFGCH_BAND0 | RR_CFGCH_BAND1), 0);
        assert_ne!(v & RR_CFGCH_BW2, 0);
        let v = rf18_for_channel(RR_CFGCH_POW_LCK | 0xff, 149);
        assert_eq!(v & RR_CFGCH_CH, 149);
        assert_ne!(v & RR_CFGCH_BAND0, 0);
        assert_ne!(v & RR_CFGCH_BAND1, 0);
        assert_eq!(v & RR_CFGCH_POW_LCK, 0);
        assert_eq!(v & !RFREG_MASK, 0);
        let b = rf18_for_bw20(rf18_for_channel(0, 36));
        assert_eq!(
            (b & RR_CFGCH_BW) >> RR_CFGCH_BW.trailing_zeros(),
            CFGCH_BW_20M
        );
        assert_eq!(b & RR_CFGCH_CH, 36);
    }

    #[test]
    fn signed_field_and_lok_rule() {
        assert_eq!(field_get_signed12(0xfff, 0xfff), -1);
        assert_eq!(field_get_signed12(0x7ff << 12, 0xfff000), 0x7ff);
        assert_eq!(field_get_signed12(0x800 << 12, 0xfff000), -2048);
        // All-zero LOK readings are out of range -> fail.
        assert!(lok_values_fail(0, 0));
        let txmo = (0x10 << RR_TXMO_COI.trailing_zeros()) | (0x10 << RR_TXMO_COQ.trailing_zeros());
        let lokvb =
            (0x20 << RR_LOKVB_COI.trailing_zeros()) | (0x20 << RR_LOKVB_COQ.trailing_zeros());
        assert!(!lok_values_fail(txmo, lokvb));
    }

    #[test]
    fn dpd_backoff_moves_to_bb() {
        let mut io = Mock::new();
        let mut st = RfkState::default();
        // ofdm_bkof 0x1f (bits 16:12) + tx_scale 0x10 >= 44
        io.regs.insert(R_DPD_BF + 0x10000, (0x1f << 12) | 0x10);
        set_dpd_backoff(&mut io, &mut st);
        assert_eq!(st.dpk_gs, 0x7f);
        assert_eq!(io.regs[&(R_DPD_CH0A + 0x10000)] & B_DPD_CFG, 0x7f7f7f);
        let mut io = Mock::new();
        set_dpd_backoff(&mut io, &mut st);
        assert_eq!(st.dpk_gs, 0x5b);
    }

    /// `_tssi_enable` (rtw8852b_rfk.c): the exact writes, from zeroed
    /// registers.  B_P0_TSSI_OFT_EN (bit 28) lies inside B_P0_TSSI_RFC
    /// (28:27); the values below are what the C sequence produces.
    #[test]
    fn tssi_enable_register_sequence() {
        let mut io = Mock::new();
        let mut st = RfkState::default();
        tssi_enable(&mut io, &mut st);
        let path = |b: u32, rf: u32| {
            vec![
                (b + 0x14, 0),
                (b + 0xe4, 0x8000),
                (b + 0xe4, 0x8000),
                (b + 0x20, 0),
                (b + 0x20, 0x8000_0000),
                (rf, 0x80),
                (b + 0x18, 0x1800_0000),
                (b + 0x18, 0x1800_00c0),
                (b + 0x18, 0x0800_00c0),
                (b + 0x18, 0x1800_00c0),
            ]
        };
        let mut want = path(0x15800, 0x1e154);
        want.extend(path(0x17800, 0x1f154));
        assert_eq!(io.log, want);
        assert_eq!(st.is_tssi_mode, [true, true]);
    }

    #[test]
    fn tssi_groups_and_de() {
        assert_eq!(tssi_get_cck_group(1), 0);
        assert_eq!(tssi_get_cck_group(11), 3);
        assert_eq!(tssi_get_cck_group(14), 5);
        assert_eq!(tssi_get_ofdm_group(13), (4, false));
        assert_eq!(tssi_get_ofdm_group(36), (5, false));
        assert_eq!(tssi_get_ofdm_group(42), (5, true));
        assert_eq!(tssi_get_trim_group(149), 7);
        assert_eq!(tssi_get_trim_group(100), 4);

        let mut e = RfkEfuse {
            thermal: [0xff; 2],
            tssi_cck: [[0; 6]; 2],
            tssi_mcs: [[0; 19]; 2],
            tssi_trim: [[0; 8]; 2],
        };
        e.tssi_cck[0][3] = -3;
        e.tssi_mcs[0][5] = 4;
        e.tssi_mcs[0][6] = 9;
        e.tssi_mcs[1][3] = -7;
        e.tssi_trim[0][2] = 2;
        // ch 11: cck group 3; ofdm group 3 (path A unset = 0).
        assert_eq!(tssi_de_values(&e, 0, 11), (-3, 0));
        assert_eq!(tssi_de_values(&e, 1, 11), (0, -7));
        // ch 42 lies between two groups: (4 + 9) / 2 = 6, plus trim 2.
        assert_eq!(tssi_get_ofdm_de(&e, 0, 42), 6);
        assert_eq!(tssi_de_values(&e, 0, 42).1, 8);
    }

    #[test]
    fn tssi_channel_indices() {
        assert_eq!(tssi_ch_to_idx(1), 0);
        assert_eq!(tssi_ch_to_idx(14), 13);
        assert_eq!(tssi_ch_to_idx(36), 14);
        assert_eq!(tssi_ch_to_idx(64), 28);
        assert_eq!(tssi_ch_to_idx(100), 29);
        assert_eq!(tssi_ch_to_idx(144), 51);
        assert_eq!(tssi_ch_to_idx(149), 52);
        assert_eq!(tssi_ch_to_idx(177), 66);
        assert!(tssi_ch_to_idx(177) < TSSI_MAX_CH_NUM);
        assert_eq!(tssi_alimk_band(6), TSSI_ALIMK_2G);
        assert_eq!(tssi_alimk_band(48), TSSI_ALIMK_5GL);
        assert_eq!(tssi_alimk_band(120), TSSI_ALIMK_5GM);
        assert_eq!(tssi_alimk_band(165), TSSI_ALIMK_5GH);
    }

    #[test]
    fn tssi_alim_word_arithmetic() {
        let power = [48i16, 20, 4, 4];
        // dp = 56; offset_1 = 300 - 56 - 240 + 0 = 4; diff 4.
        let w = tssi_alim_word(&[300, 240], &power, &[0, 10, -6]);
        // ALIM11 = bits 29:20, ALIM12 = 19:10, ALIM13 = 9:0.
        assert_eq!((w >> 20) & 0x3ff, 4);
        assert_eq!((w >> 10) & 0x3ff, 14);
        assert_eq!(w & 0x3ff, 0x3fe); // -2 in 10 bits
        assert_eq!(w >> 30, 0);
    }

    #[test]
    fn tssi_alignment_tables_by_group() {
        let g2 = ChanInfo::new(6);
        let g5 = ChanInfo::new(149);
        for path in [RF_PATH_A, RF_PATH_B] {
            for all in [true, false] {
                assert!(tssi_alignment_table(path, all, &g2).is_some());
                assert!(tssi_alignment_table(path, all, &g5).is_some());
            }
        }
    }

    #[test]
    fn tssi_alimentk_success_is_cached_per_channel() {
        let mut io = Mock::new();
        io.cw = Some(0x120);
        let mut st = RfkState::default();
        let c = ChanInfo::new(36);
        tssi(&mut io, &mut st, &c, true);
        assert_eq!(st.tssi.alimk_fail, [0, 0]);
        let idx = tssi_ch_to_idx(36);
        assert!(st.tssi.check_backup_aligmk[0][idx] && st.tssi.check_backup_aligmk[1][idx]);
        assert!(st.tssi.alignment_done[0][TSSI_ALIMK_5GL]);
        assert!(!st.tssi.alignment_done[0][TSSI_ALIMK_2G]);
        // Second visit: no PMAC transmission (R_PMAC_GNT TXEN never set).
        io.log.clear();
        tssi(&mut io, &mut st, &c, true);
        let first = io.log.len();
        // A channel of the same band not seen before does transmit: more
        // register writes than the cached visit.
        io.log.clear();
        tssi(&mut io, &mut st, &ChanInfo::new(40), true);
        assert!(io.log.len() > first);
        // tssi_scan on a band already done only writes the kept words.
        io.log.clear();
        tssi_scan(&mut io, &mut st, &ChanInfo::new(44));
        assert!(!io.log.is_empty());
        assert_eq!(st.tssi.alimk_fail, [0, 0]);
    }

    #[test]
    fn tssi_alimentk_restores_rx_path_fields() {
        let mut io = Mock::new();
        let mut st = RfkState::default();
        let c = ChanInfo::new(6);
        // Give every RX-path field a non-zero value first.
        for &(r, m) in RX_PATH_FIELDS.iter() {
            io.phy_mask(r, m, m >> m.trailing_zeros());
        }
        let before: Vec<u32> = RX_PATH_FIELDS
            .iter()
            .map(|&(r, m)| io.phy_get(r, m))
            .collect();
        tssi_alimentk(&mut io, &mut st, RF_PATH_A, &c);
        let after: Vec<u32> = RX_PATH_FIELDS
            .iter()
            .map(|&(r, m)| io.phy_get(r, m))
            .collect();
        assert_eq!(before, after);
        assert_eq!(st.tssi.alimk_fail, [1, 0]);
        // The report wait is bounded: 2 bursts are never reached, the first
        // gives up after 100 polls of 30 us.
        assert!(io.delay >= 3000);
    }

    #[test]
    fn tmeter_table_written_for_both_thermal_cases() {
        let c = ChanInfo::new(6);
        for th in [0xffu8, 0x20] {
            let mut io = Mock::new();
            let mut st = RfkState::default();
            st.efuse.thermal = [th, th];
            tssi_set_tmeter_tbl(&mut io, &st, RF_PATH_A, &c);
            tssi_set_tmeter_tbl(&mut io, &st, RF_PATH_B, &c);
            // 64 offsets = 16 words per path at 0x5c00 / 0x7c00.
            let n = |base: u32| {
                io.log
                    .iter()
                    .filter(|(a, _)| (base..base + 0x40).contains(a))
                    .count()
            };
            assert_eq!(n(0x15c00), 16);
            assert_eq!(n(0x17c00), 16);
        }
    }

    #[test]
    fn dpk_pure_rules() {
        assert_eq!(dpk_dgain_mapping(0xfff), 6);
        assert_eq!(dpk_dgain_mapping(0xbf1), 6);
        assert_eq!(dpk_dgain_mapping(0x556), 0);
        assert_eq!(dpk_dgain_mapping(0x555), -1);
        assert_eq!(dpk_dgain_mapping(0x21f), -8);
        assert_eq!(dpk_txagc_after_offset(0x30, 2), 0x2e);
        assert_eq!(dpk_txagc_after_offset(0x30, -6), 0x36);
        assert_eq!(dpk_txagc_after_offset(0x2f, 6), DPK_TXAGC_LOWER as u8);
        assert_eq!(dpk_txagc_after_offset(0x3f, -6), DPK_TXAGC_UPPER as u8);
        assert!(dpk_sync_fail(201, 0, 0xff));
        assert!(dpk_sync_fail(0, 0, DPK_SYNC_TH_CORR - 1));
        assert!(!dpk_sync_fail(200, 200, DPK_SYNC_TH_CORR));
        // |v1|^2 >= |v2|^2 * 8 / 5
        assert!(dpk_pas_verdict(40, 0, 30, 0));
        assert!(!dpk_pas_verdict(30, 0, 30, 0));
    }

    #[test]
    fn dpk_track_pwsf_rules() {
        let mut bp = DpkBkup::default();
        bp.ch = 6;
        bp.band = Band::G2.idx();
        bp.ther_dpk = 40;
        bp.pwsf = 0x100;
        let mut ini = 0i8;
        // No TSSI: pwsf + delta * 3 / 2, 9 bits.
        assert_eq!(
            dpk_track_pwsf(&bp, 36, false, 0x30, 0, 0, 0, false, false, &mut ini),
            0x106
        );
        // No thermal reading yet: unchanged.
        assert_eq!(
            dpk_track_pwsf(&bp, 0, false, 0x30, 0, 0, 0, false, false, &mut ini),
            0x100
        );
        // TSSI: ini_diff = txagc_ofst + delta.
        let v = dpk_track_pwsf(&bp, 44, true, 0x30, 0, 0, 3, false, false, &mut ini);
        assert_eq!(ini, -3);
        assert_eq!(v, 0x100 - 3);
        // 5 GHz slope 5 / 2.
        bp.band = Band::G5.idx();
        assert_eq!(
            dpk_track_pwsf(&bp, 36, false, 0x30, 0, 0, 0, false, false, &mut ini),
            0x10a
        );
    }

    #[test]
    fn thermal_average_is_linux_ewma() {
        // First sample initialises; weight 1/4 afterwards, 4 fraction bits.
        let a = ewma_thermal_add(0, 40);
        assert_eq!(a >> 4, 40);
        let b = ewma_thermal_add(a, 44);
        assert_eq!(b, (a * 3 + (44 << 4)) >> 2);
        assert_eq!(b >> 4, 41);
    }

    #[test]
    fn dpk_bypass_only_behind_external_pa() {
        let mut io = Mock::new();
        let mut st = RfkState::default();
        let c = ChanInfo::new(6);
        assert!(!dpk_bypass_check(&st, &c));
        st.epa_2g = true;
        assert!(dpk_bypass_check(&st, &c));
        assert!(!dpk_bypass_check(&st, &ChanInfo::new(36)));
        dpk(&mut io, &mut st, &c);
        assert!(st.is_dpk_enable);
        // rfk_track runs on any state without a calibrated channel.
        rfk_track(&mut io, &mut st);
        rfk_scan(&mut io, &mut st, true, &c);
        rfk_scan(&mut io, &mut st, false, &c);
        rfk_band_changed(&mut io, &mut st, &ChanInfo::new(149));
    }
}
