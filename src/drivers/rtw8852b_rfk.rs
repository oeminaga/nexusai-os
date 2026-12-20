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
//! The 8852B runs every calibration in the driver: no
//! `rtw89_phy_rfk_*_and_wait` firmware offload is used for this chip, so
//! the [`H2c`] argument is accepted for API symmetry and not used.
//!
//! SIMPLIFIED (marked at each site):
//!  * BT-coex notifications (`rtw89_btc_ntfy_wl_rfk`, `rtw89_btc_phymap`) are
//!    dropped: no coex is running.
//!  * `rtw89_chip_stop_sch_tx` / `resume_sch_tx` around RX DCK / IQK are
//!    dropped: calibrations run before any TX is queued.
//!  * MCC channel-table index (`rtw8852b_mcc_get_ch_info`) is always 0: one
//!    channel context.
//!  * DPK is not run: both paths are forced to bypass (`_dpk_force_bypass`,
//!    `_dpk_onoff(.., off = true)`), as rtw89 does for an external PA.
//!  * TSSI is left OFF (`_tssi_disable` only): TX power is the fixed
//!    by-rate/limit value set by the PHY module, no closed-loop tracking.
//!  * `_dpk_track` (thermal tracking) is not ported.

use crate::drivers::rtw8852b_rfk_table::*;
use crate::drivers::rtw89_io::{H2c, Io, IoExt, MASKDWORD, RFREG_MASK, RF_PATH_A, RF_PATH_B};
use crate::drivers::rtw89_reg::*;

// ── local #defines of rtw8852b_rfk.c ──
pub const RTW8852B_RXDCK_VER: u32 = 0x1;
pub const RTW8852B_IQK_VER: u32 = 0x2a;
const RTW8852B_IQK_SS: usize = 2;
const RTW8852B_RXK_GROUP_NR: usize = 4;
const RTW8852B_DPK_RF_PATH: u8 = 2;
const ADDC_T_AVG: i32 = 100;
const RF_PATH_NUM_8852B: u8 = 2;
/// core.h
const RTW89_DACK_MSBK_NR: usize = 16;
const RTW89_IQK_CHS_NR: usize = 2;
const MASKBYTE0: u32 = 0xff;
const MASKBYTE3: u32 = 0xff00_0000;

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

/// Calibration state kept between calls (rtwdev->dack/iqk/dpk/is_tssi_mode).
#[derive(Clone, Debug, Default)]
pub struct RfkState {
    pub dack: DackInfo,
    pub iqk: IqkInfo,
    /// `dpk->dpk_gs[PHY0]` from `_set_dpd_backoff`.
    pub dpk_gs: u32,
    pub is_dpk_enable: bool,
    pub is_tssi_mode: [bool; 2],
    /// `rfk_mcc.table_idx` (always 0 here, see SIMPLIFIED).
    pub table_idx: u8,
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
    // SIMPLIFIED: rtw89_btc_ntfy_wl_rfk ONESHOT_START/STOP dropped (no coex).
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

// ─────────────────────────── DPK / TSSI ───────────────────────────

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

fn dpk_order_convert<I: Io + ?Sized>(io: &mut I) -> u32 {
    let order = io.phy_get(R_LDL_NORM, B_LDL_NORM_OP);
    0x3 >> order
}

/// `_dpk_onoff` with `bp[path][kidx].path_ok` = false (DPK never ran).
fn dpk_onoff<I: Io + ?Sized>(io: &mut I, st: &RfkState, path: u8, off: bool) {
    let kidx = 0u32; // dpk->cur_idx[path]
    let path_ok = false;
    let val = u32::from(st.is_dpk_enable && !off && path_ok);
    let order = dpk_order_convert(io);
    io.phy_mask(
        R_DPD_CH0A + (u32::from(path) << 8) + (kidx << 2),
        MASKBYTE3,
        (order << 1) | val,
    );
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
    // SIMPLIFIED: btc DACK start/stop notifications dropped.
    dac_cal(io, &mut st.dack);
    rx_dck(io, st);
}

/// `rtw8852b_rx_dck`.
pub fn rx_dck<I: Io + ?Sized>(io: &mut I, st: &mut RfkState) {
    // SIMPLIFIED: no btc notify, no stop/resume_sch_tx (nothing queued).
    wait_rx_mode(io);
    rx_dck_inner(io, st);
}

/// `rtw8852b_iqk` (both paths).
pub fn iqk<I: Io + ?Sized>(io: &mut I, st: &mut RfkState, ch: &ChanInfo) {
    // SIMPLIFIED: no btc notify, no stop/resume_sch_tx (nothing queued).
    wait_rx_mode(io);
    iqk_init(io, &mut st.iqk);
    doiqk(io, st, RF_PATH_A, ch);
    doiqk(io, st, RF_PATH_B, ch);
}

/// `rtw8852b_rfk_channel`: rx_dck, iqk, tssi, dpk.
pub fn rfk_channel<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    _h2c: &mut H,
    st: &mut RfkState,
    ch: &ChanInfo,
) {
    // SIMPLIFIED: rtw8852b_mcc_get_ch_info -> table_idx 0 (one chanctx).
    st.table_idx = 0;
    rx_dck(io, st);
    iqk(io, st, ch);
    // SIMPLIFIED: rtw8852b_tssi is replaced by `_tssi_disable` only — TSSI
    // stays off and TX power is the fixed BB value (no alignment K).
    tssi_disable(io, st);
    // SIMPLIFIED: rtw8852b_dpk is replaced by `_dpk_force_bypass`.
    wait_rx_mode(io);
    st.is_dpk_enable = true;
    for path in 0..RTW8852B_DPK_RF_PATH {
        dpk_onoff(io, st, path, true);
    }
    // SIMPLIFIED: rtw89_fw_h2c_rf_ntfy_mcc not sent (no MCC).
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
    }
    impl Mock {
        fn new() -> Self {
            Self {
                regs: HashMap::new(),
                writes: 0,
                delay: 0,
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
                _ => *self.regs.get(&a).unwrap_or(&0),
            }
        }
        fn w32(&mut self, a: u32, v: u32) {
            self.writes += 1;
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
        assert_eq!(st.is_tssi_mode, [false, false]);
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
}
