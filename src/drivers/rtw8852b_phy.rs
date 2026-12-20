// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852BE PHY bring-up: BB/RF register tables from the firmware
//! elements, BB/RF init, `set_channel` (20 MHz, 2.4 GHz 1-13 and 5 GHz
//! 36-165) and the RF calibrations.  The public surface the Wi-Fi driver
//! calls is:
//!
//! ```text
//! mac_init(io, h2c, mac)                    -> MAC after FWDL + station port
//! phy_init(io, h2c, tables, rfe, cv, st)    -> BB/RF tables, dm_init subset
//! set_channel(io, h2c, ch, st)              -> MAC+BB+RF retune, then rf_calibrate
//! rf_calibrate(io, h2c, ch, st)             -> rx_dck + iqk (+ TSSI off, DPK bypass)
//! ```
//!
//! Ported from Linux rtw89 master (2026-12): `phy.c` (`rtw89_phy_init_reg`,
//! `config_bb_reg`, `config_rf_reg_v1`, `rf_reg_store`/`config_rf_reg_fw`,
//! `preinit_rf_nctl_ax`, `init_rf_nctl`, `rtw89_encode_chan_idx`,
//! `set_txpwr_byrate/limit` layout), `rtw8852b.c` (`bb_reset`,
//! `bb_reset_en`, `set_channel`, `set_channel_help`, `tssi_cont_en`,
//! `adc_en`) and `rtw8852b_common.c` (`set_channel_mac`, `set_channel_bb`
//! with `ctrl_sco_cck`/`ctrl_ch`/`ctrl_bw`/`ctrl_cck_en`/`5m_mask`/
//! `bb_reset_all`, `set_gain_error`, `set_rxsc_rpl_comp`, `bb_sethw`,
//! `init_txpwr_unit`, `set_txpwr_ref`, `cfg_txrx_path`, `ctrl_btg_bt_rx`).
//! The headline/condition walk itself lives in `rtw8852b_elm::walk`.
//!
//! SIMPLIFIED (each marked at the site):
//!   * BB gain: the RTL8852B firmware file carries no BB_GAIN element, so —
//!     exactly as Linux does with that file — every gain-error / RPL offset
//!     is 0 and is written as 0.  The efuse RX gain offsets
//!     (`set_gain_offset`) are not parsed, which is the `!comp_valid &&
//!     !offset_valid` path of the C (no writes).
//!   * TX power: TSSI is off (see `rtw8852b_rfk`).  `phy_init` writes a
//!     FIXED power (every by-rate entry `FIXED_TXPWR_QDBM`, every limit /
//!     RU limit `FIXED_LIMIT_QDBM`, offsets 0); since 2026-12-16 the radio
//!     then calls `set_txpwr` with the firmware's by-rate and regulatory
//!     limit tables (`rtw8852b_txpwr`) after init and on every tune, and
//!     the fixed values stay only when those tables cannot be built.  No
//!     SAR.  Power trim from the efuse (`power_trim`) is not applied.
//!   * dm_init keeps only bb_sethw, nctl, rfk_init, set_txpwr_ctrl and
//!     cfg_txrx_path.  DIG / CFO / EDCCA / env monitor / antdiv are dynamic
//!     tracking loops the driver does not run yet.
//!   * set_channel_help does not stop/resume the MAC TX scheduler (no
//!     queued TX at retune time) — it still gates PPDU status, ADC, TSSI
//!     continuous mode and BB reset like the C.
//!   * AFE element (`init_bb_afe`) is not parsed (BE-generation element).
//! Board-unverified.

use alloc::vec::Vec;

use super::rtw8852b_elm::{self as elm, PhyTable, Tables};
use super::rtw8852b_mac::{self as mac, MacError, StaVif};
use super::rtw8852b_rfk::{self as rfk, ChanInfo, RfkState};
use super::rtw8852b_txpwr as txpwr;
use super::rtw89_io::{field_prep, H2c, Io, IoExt, RFREG_MASK, RF_PATH_A, RF_PATH_B};
use super::rtw89_reg::*;

/// Why PHY bring-up or a channel change stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhyError {
    Mac(MacError),
    /// A required table element is absent from the firmware file.
    MissingTable(&'static str),
    /// `rtw89_phy_init_reg`: no headline for (rfe, cv), or no branch.
    BadTable(&'static str),
    /// Channel not in 1..=13 or the 5 GHz 20 MHz list 36..=165.
    BadChannel(u8),
    /// An RF-register H2C page was refused.
    H2c,
}

impl From<MacError> for PhyError {
    fn from(e: MacError) -> Self {
        PhyError::Mac(e)
    }
}

const BYPASS_CR_DATA: u32 = 0xbabe_cafe;
const H2C_CAT_OUTSRC: u8 = 2;
const H2C_CL_OUTSRC_RF_REG_A: u8 = 8;
const H2C_CL_OUTSRC_RF_REG_B: u8 = 9;
const RTW89_H2C_RF_PAGE_SIZE: usize = 500;
const RTW89_H2C_RF_PAGE_NUM: usize = 3;

/// SIMPLIFIED fixed TX power, 1/4 dBm units (AX txpwr factor 2): 12 dBm.
pub const FIXED_TXPWR_QDBM: i8 = 48;
/// SIMPLIFIED fixed limit, 1/4 dBm: 15 dBm.
pub const FIXED_LIMIT_QDBM: i8 = 60;

fn mdelay<I: Io + ?Sized>(io: &mut I, ms: u32) {
    for _ in 0..ms {
        io.udelay(1000);
    }
}

/// Delay pseudo-address of `config_bb_reg`/`config_rf_reg`, in µs.
pub fn table_delay_us(addr: u32) -> Option<u32> {
    match addr {
        0xfe => Some(50_000),
        0xfd => Some(5_000),
        0xfc => Some(1_000),
        0xfb => Some(50),
        0xfa => Some(5),
        0xf9 => Some(1),
        _ => None,
    }
}

fn delay_us<I: Io + ?Sized>(io: &mut I, us: u32) {
    if us >= 1000 {
        mdelay(io, us / 1000);
    } else {
        io.udelay(us);
    }
}

/// `rtw89_phy_config_bb_reg` (PHY_0).
fn config_bb_reg<I: Io + ?Sized>(io: &mut I, addr: u32, data: u32) {
    if let Some(us) = table_delay_us(addr) {
        delay_us(io, us);
    } else if data != BYPASS_CR_DATA {
        io.phy_w32(addr, data);
    }
}

fn walk_bb<I: Io + ?Sized>(
    io: &mut I,
    t: &PhyTable<'_>,
    rfe: u8,
    cv: u8,
    what: &'static str,
) -> Result<(), PhyError> {
    elm::walk(t, rfe, cv, |a, d| config_bb_reg(io, a, d)).map_err(|_| PhyError::BadTable(what))
}

/// The RF-register store (`rtw89_fw_h2c_rf_reg_info`): `(addr << 20) | data`
/// words in up to three 500-word pages.
pub struct RfRegStore {
    words: Vec<u32>,
    overflow: bool,
}

impl RfRegStore {
    pub fn new() -> Self {
        Self {
            words: Vec::new(),
            overflow: false,
        }
    }
    /// `rtw89_phy_cofig_rf_reg_store`.
    pub fn store(&mut self, addr: u32, data: u32) {
        if self.words.len() >= RTW89_H2C_RF_PAGE_SIZE * RTW89_H2C_RF_PAGE_NUM {
            self.overflow = true; // C: warn "RF parameters exceed size"
            return;
        }
        self.words.push((addr << 20) | data);
    }
    pub fn len(&self) -> usize {
        self.words.len()
    }
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
    /// Page `i` as the little-endian H2C payload.
    pub fn page(&self, i: usize) -> Vec<u8> {
        let lo = i * RTW89_H2C_RF_PAGE_SIZE;
        let hi = (lo + RTW89_H2C_RF_PAGE_SIZE).min(self.words.len());
        let mut b = Vec::with_capacity((hi - lo) * 4);
        for w in &self.words[lo..hi] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b
    }
    pub fn n_pages(&self) -> usize {
        self.words.len().div_ceil(RTW89_H2C_RF_PAGE_SIZE)
    }
}

impl Default for RfRegStore {
    fn default() -> Self {
        Self::new()
    }
}

/// `rtw89_phy_config_rf_reg_v1`.
fn config_rf_reg_v1<I: Io + ?Sized>(
    io: &mut I,
    path: u8,
    addr: u32,
    data: u32,
    st: &mut RfRegStore,
) {
    if addr == 0xfe {
        mdelay(io, 50);
        return;
    }
    io.write_rf(path, addr, RFREG_MASK, data);
    if addr < 0x100 {
        return;
    }
    st.store(addr, data);
}

/// `rtw89_phy_config_rf_reg_fw`.
fn config_rf_reg_fw<H: H2c + ?Sized>(h: &mut H, path: u8, st: &RfRegStore) -> Result<(), PhyError> {
    if st.overflow {
        return Err(PhyError::BadTable("rf reg h2c overflow"));
    }
    let class = if path == RF_PATH_A {
        H2C_CL_OUTSRC_RF_REG_A
    } else {
        H2C_CL_OUTSRC_RF_REG_B
    };
    for p in 0..st.n_pages() {
        h.send(H2C_CAT_OUTSRC, class, p as u8, false, false, &st.page(p))
            .map_err(|_| PhyError::H2c)?;
    }
    Ok(())
}

// ── BB helpers (rtw8852b.c / rtw8852b_common.c) ──

/// `__rtw8852bx_bb_reset_all`.
fn bb_reset_all<I: Io + ?Sized>(io: &mut I) {
    io.phy_mask(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0x7);
    io.phy_mask(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0x7);
    io.udelay(1);
    io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1);
    io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 0);
    io.phy_mask(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0x0);
    io.phy_mask(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0x0);
    io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1);
}

/// `rtw8852b_bb_reset`.
pub fn bb_reset<I: Io + ?Sized>(io: &mut I) {
    io.phy_set(R_P0_TXPW_RSTB, B_P0_TXPW_RSTB_MANON);
    io.phy_set(R_P0_TSSI_TRK, B_P0_TSSI_TRK_EN);
    io.phy_set(R_P1_TXPW_RSTB, B_P1_TXPW_RSTB_MANON);
    io.phy_set(R_P1_TSSI_TRK, B_P1_TSSI_TRK_EN);
    bb_reset_all(io);
    io.phy_clr(R_P0_TXPW_RSTB, B_P0_TXPW_RSTB_MANON);
    io.phy_clr(R_P0_TSSI_TRK, B_P0_TSSI_TRK_EN);
    io.phy_clr(R_P1_TXPW_RSTB, B_P1_TXPW_RSTB_MANON);
    io.phy_clr(R_P1_TSSI_TRK, B_P1_TSSI_TRK_EN);
}

/// `rtw8852b_bb_reset_en`.
fn bb_reset_en<I: Io + ?Sized>(io: &mut I, is_2g: bool, en: bool) {
    if en {
        io.phy_mask(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0x0);
        io.phy_mask(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0x0);
        io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 1);
        if is_2g {
            io.phy_mask(R_RXCCA, B_RXCCA_DIS, 0x0);
        }
        io.phy_mask(R_PD_CTRL, B_PD_HIT_DIS, 0x0);
    } else {
        io.phy_mask(R_RXCCA, B_RXCCA_DIS, 0x1);
        io.phy_mask(R_PD_CTRL, B_PD_HIT_DIS, 0x1);
        io.phy_mask(R_S0_HW_SI_DIS, B_S0_HW_SI_DIS_W_R_TRIG, 0x7);
        io.phy_mask(R_S1_HW_SI_DIS, B_S1_HW_SI_DIS_W_R_TRIG, 0x7);
        io.udelay(1);
        io.phy_mask(R_RSTB_ASYNC, B_RSTB_ASYNC_ALL, 0);
    }
}

/// `rtw8852b_tssi_cont_en` on both paths (no DBCC).
fn tssi_cont_en<I: Io + ?Sized>(io: &mut I, en: bool) {
    let v = if en { 0 } else { 1 };
    for (rst, trk) in [
        (R_P0_TXPW_RSTB, R_P0_TSSI_TRK),
        (R_P1_TXPW_RSTB, R_P1_TSSI_TRK),
    ] {
        io.phy_mask(rst, B_P0_TXPW_RSTB_MANON, v);
        io.phy_mask(trk, B_P0_TSSI_TRK_EN, v);
    }
}

/// `rtw8852b_adc_en`.
fn adc_en<I: Io + ?Sized>(io: &mut I, en: bool) {
    io.phy_mask(R_ADC_FIFO, B_ADC_FIFO_RST, if en { 0x0 } else { 0xf });
}

/// `rtw89_mac_cfg_ppdu_status_ax` (MAC_0).
pub fn cfg_ppdu_status<I: Io + ?Sized>(io: &mut I, enable: bool) {
    if !enable {
        io.clr32(R_AX_PPDU_STAT, B_AX_PPDU_STAT_RPT_EN);
        return;
    }
    io.w32(
        R_AX_PPDU_STAT,
        B_AX_PPDU_STAT_RPT_EN
            | B_AX_APP_MAC_INFO_RPT
            | B_AX_APP_PLCP_HDR_RPT
            | B_AX_PPDU_STAT_RPT_CRC32,
    );
    io.mask32(R_AX_HW_RPT_FWD, B_AX_FWD_PPDU_STAT_MASK, 1); // RTW89_PRPT_DEST_HOST
}

// ── channel ──

/// Channels this port accepts (20 MHz only).
pub fn channel_valid(ch: u8) -> bool {
    matches!(ch, 1..=13)
        || matches!(ch, 36 | 40 | 44 | 48 | 52 | 56 | 60 | 64)
        || (100..=144).contains(&ch) && ch % 4 == 0
        || matches!(ch, 149 | 153 | 157 | 161 | 165)
}

/// `rtw89_encode_chan_idx` (2 GHz / 5 GHz).
pub fn encode_chan_idx(ch: u8) -> u8 {
    const BASE: [u8; 6] = [1, 0xff, 36, 100, 132, 149];
    if ch <= 14 {
        return ch & 0xf; // base idx 0
    }
    let mut idx = 5usize;
    while idx >= 2 {
        if ch >= BASE[idx] {
            return ((idx as u8) << 4) | (((ch - BASE[idx]) >> 1) & 0xf);
        }
        idx -= 1;
    }
    0
}

/// `rtw8852bx_sco_mapping`.
pub fn sco_mapping(central_ch: u8) -> u8 {
    match central_ch {
        1 => 109,
        2..=6 => 108,
        7..=10 => 107,
        11..=14 => 106,
        36 | 38 => 51,
        40..=58 => 50,
        60..=64 => 49,
        100 | 102 => 48,
        104..=126 => 47,
        128..=151 => 46,
        153..=177 => 45,
        _ => 0,
    }
}

const SCO_BARKER_TH: [u32; 14] = [
    0x1cfea, 0x1d0e1, 0x1d1d7, 0x1d2cd, 0x1d3c3, 0x1d4b9, 0x1d5b0, 0x1d6a6, 0x1d79c, 0x1d892,
    0x1d988, 0x1da7f, 0x1db75, 0x1ddc4,
];
const SCO_CCK_TH: [u32; 14] = [
    0x27de3, 0x27f35, 0x28088, 0x281da, 0x2832d, 0x2847f, 0x285d2, 0x28724, 0x28877, 0x289c9,
    0x28b1c, 0x28c6e, 0x28dc1, 0x290ed,
];

/// `bb_gain_lna` / `bb_gain_tia`: (gain_g[A,B], gain_a[A,B], mask).
const BB_GAIN_REGS: [([u32; 2], [u32; 2], u32); 9] = [
    ([0x4678, 0x475C], [0x45DC, 0x4740], 0x00ff_0000),
    ([0x4678, 0x475C], [0x45DC, 0x4740], 0xff00_0000),
    ([0x467C, 0x4760], [0x4660, 0x4744], 0x0000_00ff),
    ([0x467C, 0x4760], [0x4660, 0x4744], 0x0000_ff00),
    ([0x467C, 0x4760], [0x4660, 0x4744], 0x00ff_0000),
    ([0x467C, 0x4760], [0x4660, 0x4744], 0xff00_0000),
    ([0x4680, 0x4764], [0x4664, 0x4748], 0x0000_00ff),
    // TIA
    ([0x4680, 0x4764], [0x4664, 0x4748], 0x00ff_0000),
    ([0x4680, 0x4764], [0x4664, 0x4748], 0xff00_0000),
];

/// `enum rtw89_sc_offset` values used by the 8852B.
pub const RTW89_SC_DONT_CARE: u8 = 0;
pub const RTW89_SC_20_UPPER: u8 = 1;
pub const RTW89_SC_20_LOWER: u8 = 2;
pub const RTW89_SC_20_UPMOST: u8 = 3;
pub const RTW89_SC_20_LOWEST: u8 = 4;

/// `struct rtw89_chan` subset (built like `rtw89_chan_create`): `channel`
/// is the CENTRAL channel, `primary` the 20 MHz primary, `bw` is
/// `enum rtw89_bandwidth` (20/40/80 = 0/1/2), `pri_ch_idx` the
/// `rtw89_get_primary_chan_idx` result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chan {
    pub channel: u8,
    pub primary: u8,
    pub bw: u32,
    pub pri_ch_idx: u8,
}

/// `ieee80211_channel_to_frequency` for 2.4 / 5 GHz (MHz).
pub fn chan_to_freq(ch: u8) -> u32 {
    match ch {
        14 => 2484,
        1..=13 => 2407 + 5 * u32::from(ch),
        _ => 5000 + 5 * u32::from(ch),
    }
}

/// `rtw89_get_primary_chan_idx`.
pub fn primary_chan_idx(bw: u32, center_freq: u32, primary_freq: u32) -> u8 {
    match bw {
        rfk::RTW89_CHANNEL_WIDTH_40 => {
            if primary_freq > center_freq {
                RTW89_SC_20_UPPER
            } else {
                RTW89_SC_20_LOWER
            }
        }
        rfk::RTW89_CHANNEL_WIDTH_80 => {
            if primary_freq > center_freq {
                let off = (primary_freq - center_freq - 10) / 20;
                RTW89_SC_20_UPPER + (off * 2) as u8
            } else {
                let off = (center_freq - primary_freq - 10) / 20;
                RTW89_SC_20_LOWER + (off * 2) as u8
            }
        }
        _ => RTW89_SC_DONT_CARE,
    }
}

impl Chan {
    /// `rtw89_chan_create` (2.4 / 5 GHz).
    pub fn new(center: u8, primary: u8, bw: u32) -> Self {
        Self {
            channel: center,
            primary,
            bw,
            pri_ch_idx: primary_chan_idx(bw, chan_to_freq(center), chan_to_freq(primary)),
        }
    }
    /// 20 MHz on `ch`.
    pub fn bw20(ch: u8) -> Self {
        Self::new(ch, ch, rfk::RTW89_CHANNEL_WIDTH_20)
    }
    pub fn is_2g(&self) -> bool {
        self.channel <= 14
    }
    /// The RF view (`ChanInfo` keeps the central channel, as rtw89).
    pub fn rf(&self) -> ChanInfo {
        ChanInfo::with_bw(self.channel, self.bw)
    }
    /// Width in MHz.
    pub fn mhz(&self) -> u32 {
        20 << self.bw
    }
}

/// `rtw89_phy_get_txsc` (no 160 MHz here).
pub fn get_txsc(chan: &Chan, dbw: u32) -> u8 {
    let cbw = chan.bw;
    let pri = chan.primary;
    let c = chan.channel;
    if cbw == dbw || cbw == rfk::RTW89_CHANNEL_WIDTH_20 {
        return 0;
    }
    match cbw {
        rfk::RTW89_CHANNEL_WIDTH_40 => {
            if pri > c {
                1
            } else {
                2
            }
        }
        rfk::RTW89_CHANNEL_WIDTH_80 => {
            if dbw == rfk::RTW89_CHANNEL_WIDTH_20 {
                if pri > c {
                    (pri - c) >> 1
                } else {
                    ((c - pri) >> 1) + 1
                }
            } else if pri > c {
                9
            } else {
                10
            }
        }
        _ => 0,
    }
}

/// A (central, primary, width) triple this port accepts: the primary is
/// a valid 20 MHz channel and the central channel is where the 802.11
/// channelization puts it (40 MHz: primary +-2, 5 GHz pairs 36/40 ...
/// 157/161, 2.4 GHz centre 3..=11; 80 MHz: 5 GHz centres
/// 42/58/106/122/138/155 with the primary inside the block).
pub fn chan_valid(c: &Chan) -> bool {
    if !channel_valid(c.primary) {
        return false;
    }
    match c.bw {
        rfk::RTW89_CHANNEL_WIDTH_20 => c.channel == c.primary,
        rfk::RTW89_CHANNEL_WIDTH_40 => {
            if c.channel.abs_diff(c.primary) != 2 {
                return false;
            }
            if c.primary <= 14 {
                (3..=11).contains(&c.channel)
            } else {
                let lo = c.channel - 2;
                channel_valid(lo) && channel_valid(lo + 4) && (lo / 4) % 2 == 1
            }
        }
        rfk::RTW89_CHANNEL_WIDTH_80 => {
            matches!(c.channel, 42 | 58 | 106 | 122 | 138 | 155)
                && c.primary + 6 >= c.channel
                && c.primary <= c.channel + 6
        }
        _ => false,
    }
}

/// `__rtw8852bx_set_channel_mac` (MAC_0).
fn set_channel_mac<I: Io + ?Sized>(io: &mut I, chan: &Chan) {
    let mut txsc20 = 0u8;
    let mut txsc40 = 0u8;
    match chan.bw {
        rfk::RTW89_CHANNEL_WIDTH_80 => {
            txsc40 = get_txsc(chan, rfk::RTW89_CHANNEL_WIDTH_40);
            txsc20 = get_txsc(chan, rfk::RTW89_CHANNEL_WIDTH_20);
        }
        rfk::RTW89_CHANNEL_WIDTH_40 => {
            txsc20 = get_txsc(chan, rfk::RTW89_CHANNEL_WIDTH_20);
        }
        _ => {}
    }
    match chan.bw {
        rfk::RTW89_CHANNEL_WIDTH_80 => {
            io.mask8(R_AX_WMAC_RFMOD, B_AX_WMAC_RFMOD_MASK as u8, 1 << 1);
            io.w32(R_AX_TX_SUB_CARRIER_VALUE, u32::from(txsc20 | (txsc40 << 4)));
        }
        rfk::RTW89_CHANNEL_WIDTH_40 => {
            io.mask8(R_AX_WMAC_RFMOD, B_AX_WMAC_RFMOD_MASK as u8, 1 << 0);
            io.w32(R_AX_TX_SUB_CARRIER_VALUE, u32::from(txsc20));
        }
        _ => {
            io.clr8(R_AX_WMAC_RFMOD, B_AX_WMAC_RFMOD_MASK as u8);
            io.w32(R_AX_TX_SUB_CARRIER_VALUE, 0);
        }
    }
    if chan.channel > 14 {
        io.clr8(R_AX_TXRATE_CHK, B_AX_BAND_MODE as u8);
        io.set8(
            R_AX_TXRATE_CHK,
            (B_AX_CHECK_CCK_EN | B_AX_RTS_LIMIT_IN_OFDM6) as u8,
        );
    } else {
        io.set8(R_AX_TXRATE_CHK, B_AX_BAND_MODE as u8);
        io.clr8(
            R_AX_TXRATE_CHK,
            (B_AX_CHECK_CCK_EN | B_AX_RTS_LIMIT_IN_OFDM6) as u8,
        );
    }
}

/// `rtw8852b_bw_setting` (adc / wbadc selects; 20/40/80 share values).
fn bw_setting_adc<I: Io + ?Sized>(io: &mut I) {
    for (adc, wbadc) in [(0xC0EC, 0xC0E4), (0xC1EC, 0xC1E4)] {
        io.phy_mask(adc, 0x6000, 0x0);
        io.phy_mask(wbadc, 0x30, 0x2);
    }
}

/// `rtw8852bx_ctrl_bw`.
fn ctrl_bw<I: Io + ?Sized>(io: &mut I, pri_ch: u8, bw: u32) {
    let rx_path_0 = io.phy_get(R_CHBW_MOD_V1, B_ANT_RX_SEG0);
    match bw {
        rfk::RTW89_CHANNEL_WIDTH_40 => {
            io.phy_mask(R_FC0_BW_V1, B_FC0_BW_SET, 0x1);
            io.phy_mask(R_CHBW_MOD_V1, B_CHBW_MOD_SBW, 0x0);
            io.phy_mask(R_CHBW_MOD_V1, B_CHBW_MOD_PRICH, u32::from(pri_ch));
            io.phy_mask(R_P0_RFMODE_ORI_RX, B_P0_RFMODE_ORI_RX_ALL, 0x333);
            io.phy_mask(R_P1_RFMODE_ORI_RX, B_P1_RFMODE_ORI_RX_ALL, 0x333);
            // CCK primary channel
            io.phy_mask(R_RXSC, B_RXSC_EN, u32::from(pri_ch == RTW89_SC_20_UPPER));
        }
        rfk::RTW89_CHANNEL_WIDTH_80 => {
            io.phy_mask(R_FC0_BW_V1, B_FC0_BW_SET, 0x2);
            io.phy_mask(R_CHBW_MOD_V1, B_CHBW_MOD_SBW, 0x0);
            io.phy_mask(R_CHBW_MOD_V1, B_CHBW_MOD_PRICH, u32::from(pri_ch));
            io.phy_mask(R_P0_RFMODE_ORI_RX, B_P0_RFMODE_ORI_RX_ALL, 0x333);
            io.phy_mask(R_P1_RFMODE_ORI_RX, B_P1_RFMODE_ORI_RX_ALL, 0x333);
        }
        _ => {
            io.phy_mask(R_FC0_BW_V1, B_FC0_BW_SET, 0x0);
            io.phy_mask(R_CHBW_MOD_V1, B_CHBW_MOD_SBW, 0x0);
            io.phy_mask(R_CHBW_MOD_V1, B_CHBW_MOD_PRICH, 0x0);
            io.phy_mask(R_P0_RFMODE_ORI_RX, B_P0_RFMODE_ORI_RX_ALL, 0x333);
            io.phy_mask(R_P1_RFMODE_ORI_RX, B_P1_RFMODE_ORI_RX_ALL, 0x333);
        }
    }
    bw_setting_adc(io);
    if rx_path_0 == 0x1 {
        io.phy_mask(R_P1_RFMODE_ORI_RX, B_P1_RFMODE_ORI_RX_ALL, 0x111);
    } else if rx_path_0 == 0x2 {
        io.phy_mask(R_P0_RFMODE_ORI_RX, B_P0_RFMODE_ORI_RX_ALL, 0x111);
    }
}

/// `rtw8852bx_5m_mask`.
fn mask_5m<I: Io + ?Sized>(io: &mut I, chan: &Chan) {
    let pri = chan.pri_ch_idx;
    let (en, low) = match chan.bw {
        rfk::RTW89_CHANNEL_WIDTH_40 => (true, pri == RTW89_SC_20_LOWER),
        rfk::RTW89_CHANNEL_WIDTH_80 => (
            pri == RTW89_SC_20_UPMOST || pri == RTW89_SC_20_LOWEST,
            pri == RTW89_SC_20_LOWEST,
        ),
        _ => (false, false),
    };
    if !en {
        io.phy_mask(R_PATH0_5MDET_V1, B_PATH0_5MDET_EN, 0x0);
        io.phy_mask(R_PATH1_5MDET_V1, B_PATH1_5MDET_EN, 0x0);
        io.phy_mask(R_ASSIGN_SBD_OPT_V1, B_ASSIGN_SBD_OPT_EN_V1, 0x0);
        return;
    }
    let (sb2, sb0) = if low { (0x0, 0x1) } else { (0x1, 0x0) };
    io.phy_mask(R_PATH0_5MDET_V1, B_PATH0_5MDET_TH, 0x4);
    io.phy_mask(R_PATH0_5MDET_V1, B_PATH0_5MDET_EN, 0x1);
    io.phy_mask(R_PATH0_5MDET_V1, B_PATH0_5MDET_SB2, sb2);
    io.phy_mask(R_PATH0_5MDET_V1, B_PATH0_5MDET_SB0, sb0);
    io.phy_mask(R_PATH1_5MDET_V1, B_PATH1_5MDET_TH, 0x4);
    io.phy_mask(R_PATH1_5MDET_V1, B_PATH1_5MDET_EN, 0x1);
    io.phy_mask(R_PATH1_5MDET_V1, B_PATH1_5MDET_SB2, sb2);
    io.phy_mask(R_PATH1_5MDET_V1, B_PATH1_5MDET_SB0, sb0);
    io.phy_mask(R_ASSIGN_SBD_OPT_V1, B_ASSIGN_SBD_OPT_EN_V1, 0x1);
}

/// `__rtw8852bx_set_channel_bb`.
fn set_channel_bb<I: Io + ?Sized>(io: &mut I, chan: &Chan) {
    let central = chan.channel;
    let is_2g = chan.is_2g();
    if is_2g {
        // rtw8852bx_ctrl_sco_cck(primary_channel)
        let e = usize::from(chan.primary - 1);
        io.phy_mask(R_RXSCOBC, B_RXSCOBC_TH, SCO_BARKER_TH[e]);
        io.phy_mask(R_RXSCOCCK, B_RXSCOCCK_TH, SCO_CCK_TH[e]);
    }
    // rtw8852bx_ctrl_ch (central channel)
    let sel = u32::from(is_2g);
    io.phy_mask(R_PATH0_BAND_SEL_V1, B_PATH0_BAND_SEL_MSK_V1, sel);
    io.phy_mask(R_PATH1_BAND_SEL_V1, B_PATH1_BAND_SEL_MSK_V1, sel);
    io.phy_mask(R_FC0_BW_V1, B_FC0_BW_INV, u32::from(sco_mapping(central)));
    let fir: [u32; 8] = if central == 14 {
        [
            0x3b13ff, 0x1c42de, 0xfdb0ad, 0xf60f6e, 0xfd8f92, 0x2d011, 0x1c02c, 0xfff00a,
        ]
    } else {
        [
            0x3d23ff, 0x29b354, 0xfc1c8, 0xfdb053, 0xf86f9a, 0xfaef92, 0xfe5fcc, 0xffdff5,
        ]
    };
    let fir_regs = [
        (R_TXFIR0, B_TXFIR_C01),
        (R_TXFIR2, B_TXFIR_C23),
        (R_TXFIR4, B_TXFIR_C45),
        (R_TXFIR6, B_TXFIR_C67),
        (R_TXFIR8, B_TXFIR_C89),
        (R_TXFIRA, B_TXFIR_CAB),
        (R_TXFIRC, B_TXFIR_CCD),
        (R_TXFIRE, B_TXFIR_CEF),
    ];
    for ((r, m), v) in fir_regs.iter().zip(fir.iter()) {
        io.phy_mask(*r, *m, *v);
    }
    // set_gain_error, both paths: SIMPLIFIED to the no-BB_GAIN-element
    // values (all 0), which is what Linux writes with this firmware file.
    for path in 0..2 {
        for (g, a, mask) in BB_GAIN_REGS {
            io.phy_mask(if is_2g { g[path] } else { a[path] }, mask, 0);
        }
    }
    // set_gain_offset: efuse gain not parsed -> no writes (C !valid path).
    // set_rxsc_rpl_comp with zero RPL offsets.
    io.phy_mask(R_P0_RPL1, B_P0_RPL1_MASK, 0);
    io.phy_mask(R_P1_RPL1, B_P0_RPL1_MASK, 0);
    io.phy_w32(R_P0_RPL2, 0);
    io.phy_w32(R_P1_RPL2, 0);
    io.phy_w32(R_P0_RPL3, 0);
    io.phy_w32(R_P1_RPL3, 0);
    ctrl_bw(io, chan.pri_ch_idx, chan.bw);
    // rtw8852bx_ctrl_cck_en
    io.phy_mask(R_UPD_CLK_ADC, B_ENABLE_CCK, u32::from(is_2g));
    io.phy_mask(R_RXCCA, B_RXCCA_DIS, u32::from(!is_2g));
    if !is_2g {
        io.phy_mask(R_PATH0_BT_SHARE_V1, B_PATH0_BT_SHARE_V1, 0x0);
        io.phy_mask(R_PATH0_BTG_PATH_V1, B_PATH0_BTG_PATH_V1, 0x0);
        io.phy_mask(R_PATH1_BT_SHARE_V1, B_PATH1_BT_SHARE_V1, 0x0);
        io.phy_mask(R_PATH1_BTG_PATH_V1, B_PATH1_BTG_PATH_V1, 0x0);
        io.phy_mask(R_CHBW_MOD_V1, B_BT_SHARE, 0x0);
        io.phy_mask(R_FC0_BW_V1, B_ANT_RX_BT_SEG0, 0x0);
        io.phy_mask(R_BT_DYN_DC_EST_EN_V1, B_BT_DYN_DC_EST_EN_MSK, 0x0);
        io.phy_mask(R_GNT_BT_WGT_EN, B_GNT_BT_WGT_EN, 0x0);
    }
    io.phy_mask(
        R_MAC_PIN_SEL,
        B_CH_IDX_SEG0,
        u32::from(encode_chan_idx(chan.primary)),
    );
    mask_5m(io, chan);
    // bb_set_pop: only in monitor mode.
    bb_reset_all(io);
}

/// `rtw8852b_set_channel` wrapped in `rtw8852b_set_channel_help`
/// enter/exit (`rtw89_set_channel` order).  Does not calibrate.  20 MHz.
pub fn set_channel_only<I: Io + ?Sized>(io: &mut I, ch: u8) -> Result<(), PhyError> {
    set_chan_only(io, &Chan::bw20(ch))
}

/// [`set_channel_only`] for any width.
pub fn set_chan_only<I: Io + ?Sized>(io: &mut I, chan: &Chan) -> Result<(), PhyError> {
    if !chan_valid(chan) {
        return Err(PhyError::BadChannel(chan.primary));
    }
    let is_2g = chan.is_2g();
    // enter. SIMPLIFIED: no stop_sch_tx (nothing queued).
    cfg_ppdu_status(io, false);
    tssi_cont_en(io, false);
    adc_en(io, false);
    io.udelay(40);
    bb_reset_en(io, is_2g, false);

    set_channel_mac(io, chan);
    set_channel_bb(io, chan);
    rfk::set_channel_rf(io, &chan.rf());

    // exit
    cfg_ppdu_status(io, true);
    adc_en(io, true);
    tssi_cont_en(io, true);
    bb_reset_en(io, is_2g, true);
    Ok(())
}

/// Retune and run the per-channel calibrations (`rtw89_set_channel` +
/// `rtw8852b_rfk_channel`).  20 MHz.
pub fn set_channel<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    ch: u8,
    st: &mut RfkState,
) -> Result<(), PhyError> {
    set_chan(io, h, &Chan::bw20(ch), st)
}

/// [`set_channel`] for any width: retune, then `rtw8852b_rfk_channel`
/// (rx_dck + iqk with `iqk_bw` = the new width), as rtw89 runs on every
/// chanctx change.
pub fn set_chan<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    chan: &Chan,
    st: &mut RfkState,
) -> Result<(), PhyError> {
    set_chan_only(io, chan)?;
    rfk::rfk_channel(io, h, st, &chan.rf());
    Ok(())
}

/// `rtw8852b_rfk_channel` on a 20 MHz channel.
pub fn rf_calibrate<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    ch: u8,
    st: &mut RfkState,
) {
    rfk::rfk_channel(io, h, st, &ChanInfo::new(ch));
}

// ── TX power (SIMPLIFIED fixed power) ──

fn pack4(v: i8) -> u32 {
    let b = v as u8;
    u32::from_le_bytes([b, b, b, b])
}

/// Words written from `R_AX_PWR_BY_RATE` by `set_txpwr_byrate_ax` on a
/// 2-path chip: nss0 CCK 4 + OFDM 8 + MCS 12 + HEDCM 4, nss1 MCS 12 +
/// HEDCM 4 = 44 entries.
pub const BYRATE_WORDS: u32 = 44 / 4;
/// `RTW89_TXPWR_LMT_PAGE_SIZE_AX` (40) x 2 paths, in words.
pub const LMT_WORDS: u32 = 2 * 40 / 4;
/// `RTW89_TXPWR_LMT_RU_PAGE_SIZE_AX` (24) x 2 paths, in words.
pub const LMT_RU_WORDS: u32 = 2 * 24 / 4;

/// Fixed-power replacement of `rtw8852bx_set_txpwr` (byrate, limit,
/// limit_ru; offsets and tx shape left at reset).
pub fn set_txpwr_fixed<I: Io + ?Sized>(io: &mut I) {
    for i in 0..BYRATE_WORDS {
        io.w32(R_AX_PWR_BY_RATE + 4 * i, pack4(FIXED_TXPWR_QDBM));
    }
    for i in 0..LMT_WORDS {
        io.w32(R_AX_PWR_LMT + 4 * i, pack4(FIXED_LIMIT_QDBM));
    }
    for i in 0..LMT_RU_WORDS {
        io.w32(R_AX_PWR_RU_LMT + 4 * i, pack4(FIXED_LIMIT_QDBM));
    }
}

/// `__rtw8852bx_set_txpwr` from the firmware's tables (2026-12-16,
/// BOARD-UNVERIFIED): by-rate, rate offsets, limit and RU limit pages for
/// the channel and the regulation in `t` (`rtw8852b_txpwr`).  rtw89 runs
/// it on every channel change.  Tx shape and the SAR path difference are
/// not written (SIMPLIFIED, see `rtw8852b_txpwr`).
pub fn set_txpwr<I: Io + ?Sized>(io: &mut I, t: &txpwr::Tables, c: &Chan) {
    let band = if c.is_2g() {
        txpwr::BAND_2G
    } else {
        txpwr::BAND_5G
    };
    for (i, w) in t.byrate_words(band).iter().enumerate() {
        io.w32(R_AX_PWR_BY_RATE + 4 * i as u32, *w);
    }
    io.mask32(R_AX_PWR_RATE_OFST_CTRL, 0xF_FFFF, t.offset_value(band));
    let (lmt, ru) = t.limit_words(band, c.bw as u8, c.channel, c.primary);
    for (i, w) in lmt.iter().enumerate() {
        io.w32(R_AX_PWR_LMT + 4 * i as u32, *w);
    }
    for (i, w) in ru.iter().enumerate() {
        io.w32(R_AX_PWR_RU_LMT + 4 * i as u32, *w);
    }
}

/// `__rtw8852bx_init_txpwr_unit` (PHY_0) incl. `set_txpwr_ul_tb_offset(0)`.
fn init_txpwr_unit<I: Io + ?Sized>(io: &mut I) {
    io.w32(R_AX_PWR_UL_CTRL2, 0x0776_3333);
    io.w32(R_AX_PWR_COEXT_CTRL, 0x01eb_f000);
    io.w32(R_AX_PWR_UL_CTRL0, 0x0002_f8ff);
    io.set32(R_AX_PWR_UL_TB_CTRL, B_AX_PWR_UL_TB_CTRL_EN);
    io.mask32(R_AX_PWR_UL_TB_1T, B_AX_PWR_UL_TB_1T_MASK, 0);
    // max(0 - 3, -16) = -3, written as a two's-complement field
    io.mask32(R_AX_PWR_UL_TB_2T, B_AX_PWR_UL_TB_2T_MASK, (-3i32) as u32);
}

/// `rtw8852bx_bb_cal_txpwr_ref`.
pub fn cal_txpwr_ref(r#ref: i16, pwr_ofst_decrease: u16) -> u32 {
    const TSSI_16DBM_CW: i32 = 0x12c;
    const BASE_CW_0DB: i32 = 0x27;
    let pwr_s10_3 = (i32::from(r#ref) << 1) + (BASE_CW_0DB << 3) - i32::from(pwr_ofst_decrease);
    let pwr_s10_3 = pwr_s10_3 as u16;
    let bb_pwr_cw = u32::from(pwr_s10_3 & 0x7);
    let rf_pwr_cw = i32::from((pwr_s10_3 >> 3) & 0x3f).clamp(15, 63) as u32;
    let pwr_cw = (rf_pwr_cw << 3) | bb_pwr_cw;
    let tssi_ofst_cw =
        (TSSI_16DBM_CW + (i32::from(r#ref) << 1) - (16 << 3)) as u32 - u32::from(pwr_ofst_decrease);
    field_prep(tssi_ofst_cw, B_DPD_TSSI_CW)
        | field_prep(pwr_cw, B_DPD_PWR_CW)
        | field_prep(r#ref as u16 as u32, B_DPD_REF)
}

/// `__rtw8852bx_set_txpwr_ctrl` = `set_txpwr_ref(phy0, 0)`.
fn set_txpwr_ctrl<I: Io + ?Sized>(io: &mut I) {
    io.mask32(R_AX_PWR_RATE_CTRL, B_AX_PWR_REF, 0x0);
    let mask = B_DPD_TSSI_CW | B_DPD_PWR_CW | B_DPD_REF;
    let val = cal_txpwr_ref(0, 0);
    for base in [0x5800u32, 0x7800] {
        io.phy_mask(base + 0x4, mask, val); // OFDM
    }
    for base in [0x5800u32, 0x7800] {
        io.phy_mask(base + 0x8, mask, val); // CCK
    }
}

/// `__rtw8852bx_bb_sethw` (efuse gain bases are read but unused here).
fn bb_sethw<I: Io + ?Sized>(io: &mut I) {
    io.phy_clr(R_P0_EN_SOUND_WO_NDP, B_P0_EN_SOUND_WO_NDP);
    io.phy_clr(R_P1_EN_SOUND_WO_NDP, B_P1_EN_SOUND_WO_NDP);
    // rtw8852bx_bb_macid_ctrl_init
    let mut a = R_AX_PWR_MACID_LMT_TABLE0;
    while a <= R_AX_PWR_MACID_LMT_TABLE127 {
        io.w32(a, 0);
        a += 4;
    }
}

/// `__rtw8852bx_bb_cfg_txrx_path` with RF_AB rx, 2 NSS.
fn cfg_txrx_path<I: Io + ?Sized>(io: &mut I, ch: u8) {
    // __rtw8852bx_bb_ctrl_rx_path(RF_AB)
    io.phy_mask(R_CHBW_MOD_V1, B_ANT_RX_SEG0, 3);
    io.phy_mask(R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG0, 3);
    io.phy_mask(R_FC0_BW_V1, B_ANT_RX_1RCCA_SEG1, 3);
    io.phy_mask(R_RXHT_MCS_LIMIT, B_RXHT_MCS_LIMIT, 1);
    io.phy_mask(R_RXVHT_MCS_LIMIT, B_RXVHT_MCS_LIMIT, 1);
    io.phy_mask(R_RXHE, B_RXHE_USER_MAX, 4);
    io.phy_mask(R_RXHE, B_RXHE_MAX_NSS, 1);
    io.phy_mask(R_RXHE, B_RXHETB_MAX_NSS, 1);
    // set_gain_offset: no writes (efuse gain not parsed)
    ctrl_btg_bt_rx(io, ch <= 14);
    let rst1 = B_P1_TXPW_RSTB_MANON | B_P1_TXPW_RSTB_TSSI;
    io.phy_mask(R_P1_TXPW_RSTB, rst1, 1);
    io.phy_mask(R_P1_TXPW_RSTB, rst1, 3);
    // rtw8852bx_bb_ctrl_rf_mode_rx_path(RF_AB)
    io.phy_mask(R_P0_RFMODE, B_P0_RFMODE_ORI_TXRX_FTM_TX, 0x1233312);
    io.phy_mask(R_P0_RFMODE_FTM_RX, B_P0_RFMODE_FTM_RX, 0x333);
    io.phy_mask(R_P1_RFMODE, B_P1_RFMODE_ORI_TXRX_FTM_TX, 0x1233312);
    io.phy_mask(R_P1_RFMODE_FTM_RX, B_P1_RFMODE_FTM_RX, 0x333);
    // rx_nss 2
    io.phy_mask(R_RXHT_MCS_LIMIT, B_RXHT_MCS_LIMIT, 1);
    io.phy_mask(R_RXVHT_MCS_LIMIT, B_RXVHT_MCS_LIMIT, 1);
    io.phy_mask(R_RXHE, B_RXHE_MAX_NSS, 1);
    io.phy_mask(R_RXHE, B_RXHETB_MAX_NSS, 1);
    io.phy_mask(R_MAC_SEL, B_MAC_SEL_MOD, 0x0);
}

/// `__rtw8852bx_ctrl_btg_bt_rx`.
fn ctrl_btg_bt_rx<I: Io + ?Sized>(io: &mut I, en: bool) {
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

/// `rtw89_phy_preinit_rf_nctl_ax` + NCTL table (`rtw89_phy_init_rf_nctl`).
fn init_rf_nctl<I: Io + ?Sized>(
    io: &mut I,
    t: &Tables<'_>,
    rfe: u8,
    cv: u8,
) -> Result<(), PhyError> {
    io.phy_set(R_IOQ_IQK_DPK, 0x3);
    io.phy_set(R_GNT_BT_WGT_EN, 0x1);
    io.phy_set(R_P0_PATH_RST, 0x800_0000);
    io.phy_set(R_P1_PATH_RST, 0x800_0000);
    io.phy_set(R_IOQ_IQK_DPK, 0x2);
    io.phy_w32(R_NCTL_CFG, 0x8);
    // read_poll_timeout(rtw89_phy_nctl_poll, val == 0x4, 10, 1000)
    let mut ok = false;
    let mut t_us = 0;
    while t_us <= 1000 {
        io.phy_w32(0x8080, 0x4);
        io.udelay(1);
        if io.phy_r32(0x8080) == 0x4 {
            ok = true;
            break;
        }
        io.udelay(10);
        t_us += 10;
    }
    // C logs "failed to poll nctl block" and continues.
    let _ = ok;
    let nctl = t.nctl.ok_or(PhyError::MissingTable("nctl"))?;
    walk_bb(io, &nctl, rfe, cv, "nctl")
}

/// `rtw89_mac_disable_bb_rf` + `enable_bb_rf` (`rtw89_chip_reset_bb_rf`).
fn reset_bb_rf<I: Io + ?Sized>(io: &mut I) -> Result<(), PhyError> {
    io.clr32(R_AX_WLRF_CTRL, B_AX_AFC_AFEDIG);
    io.clr8(
        R_AX_SYS_FUNC_EN,
        (B_AX_FEN_BBRSTB | B_AX_FEN_BB_GLB_RSTN) as u8,
    );
    for (off, en) in [
        (mac::XTAL_SI_WL_RFC_S0, XTAL_SI_RF00S_EN),
        (mac::XTAL_SI_WL_RFC_S1, XTAL_SI_RF10S_EN),
    ] {
        let v = read_xtal_si(io, off)?;
        mac::write_xtal_si(io, off, v & !(en as u8), 0xff)?;
    }
    mac::enable_bb_rf(io)?;
    Ok(())
}

/// `rtw89_mac_read_xtal_si_ax`.
pub fn read_xtal_si<I: Io + ?Sized>(io: &mut I, offset: u8) -> Result<u8, MacError> {
    io.w32(
        R_AX_WLAN_XTAL_SI_CTRL,
        field_prep(u32::from(offset), B_AX_WL_XTAL_SI_ADDR_MASK)
            | field_prep(XTAL_SI_NORMAL_READ, B_AX_WL_XTAL_SI_MODE_MASK)
            | B_AX_WL_XTAL_SI_CMD_POLL,
    );
    let v = io
        .poll32(R_AX_WLAN_XTAL_SI_CTRL, 50, 50_000, |v| {
            v & B_AX_WL_XTAL_SI_CMD_POLL == 0
        })
        .map_err(|t| MacError::Timeout("xtal_si read", t))?;
    Ok(super::rtw89_io::field_get(v, B_AX_WL_XTAL_SI_DATA_MASK) as u8)
}

/// MAC init after FWDL plus the station port (`rtw89_mac_init` remainder
/// + `rtw89_mac_vif_init`).  `mac` carries the MAC address.
pub fn mac_init<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    vif: &StaVif,
) -> Result<(), PhyError> {
    mac::mac_init(io)?;
    // rtw89_core_start: rtw89_btc_ntfy_init follows rtw89_mac_init.
    let _ = mac::coex_wl_only(io);
    mac::vif_init(io, h, vif)?;
    Ok(())
}

/// The PHY part of `rtw89_core_start` after `rtw89_mac_init`:
/// reset_bb_rf, init_bb_reg (+txpwr unit, bb_reset), init_rf_reg (+H2C
/// RF pages), dm_init subset, PPDU status on.  `rfe` = efuse byte 0x2CA,
/// `cv` = chip cut version.  `ch` is the channel the RF is calibrated on
/// first (Linux uses its default chanctx).
pub fn phy_init<I: Io + ?Sized, H: H2c + ?Sized>(
    io: &mut I,
    h: &mut H,
    t: &Tables<'_>,
    rfe: u8,
    cv: u8,
    ch: u8,
    st: &mut RfkState,
) -> Result<(), PhyError> {
    if !channel_valid(ch) {
        return Err(PhyError::BadChannel(ch));
    }
    reset_bb_rf(io)?;
    // rtw89_phy_init_bb_reg
    let bb = t.bb.ok_or(PhyError::MissingTable("bb"))?;
    walk_bb(io, &bb, rfe, cv, "bb")?;
    init_txpwr_unit(io);
    // bb_gain table: absent in this firmware (see module doc).
    bb_reset(io);
    // rtw89_phy_init_rf_reg (rf v1 config, by_acv false)
    for path in [RF_PATH_A, RF_PATH_B] {
        let rt = t.radio[usize::from(path)].ok_or(PhyError::MissingTable("radio"))?;
        let mut store = RfRegStore::new();
        elm::walk(&rt, rfe, cv, |a, d| {
            config_rf_reg_v1(io, rt.rf_path, a, d, &mut store)
        })
        .map_err(|_| PhyError::BadTable("radio"))?;
        config_rf_reg_fw(h, rt.rf_path, &store)?;
    }
    // rtw89_phy_dm_init (subset)
    bb_sethw(io);
    init_rf_nctl(io, t, rfe, cv)?;
    // Program the first channel before calibrating on it.
    set_channel_only(io, ch)?;
    rfk::rfk_init(io, h, st, &ChanInfo::new(ch));
    set_txpwr_ctrl(io);
    set_txpwr_fixed(io);
    cfg_txrx_path(io, ch);
    cfg_ppdu_status(io, true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels() {
        for c in 1..=13 {
            assert!(channel_valid(c));
        }
        assert!(!channel_valid(14));
        for c in [36, 64, 100, 144, 149, 165] {
            assert!(channel_valid(c), "{c}");
        }
        for c in [0, 34, 38, 68, 96, 146, 169] {
            assert!(!channel_valid(c), "{c}");
        }
    }

    #[test]
    fn chan_create_matches_rtw89() {
        // 40 MHz, primary 36 below centre 38 -> SC_20_LOWER.
        let c = Chan::new(38, 36, rfk::RTW89_CHANNEL_WIDTH_40);
        assert_eq!(c.pri_ch_idx, RTW89_SC_20_LOWER);
        assert_eq!(get_txsc(&c, rfk::RTW89_CHANNEL_WIDTH_20), 2);
        assert!(chan_valid(&c));
        let c = Chan::new(38, 40, rfk::RTW89_CHANNEL_WIDTH_40);
        assert_eq!(c.pri_ch_idx, RTW89_SC_20_UPPER);
        assert_eq!(get_txsc(&c, rfk::RTW89_CHANNEL_WIDTH_20), 1);
        // 80 MHz at 42: 36 lowest, 40 lower, 44 upper, 48 upmost.
        let idx: Vec<u8> = [36u8, 40, 44, 48]
            .iter()
            .map(|&p| Chan::new(42, p, rfk::RTW89_CHANNEL_WIDTH_80).pri_ch_idx)
            .collect();
        assert_eq!(
            idx,
            [
                RTW89_SC_20_LOWEST,
                RTW89_SC_20_LOWER,
                RTW89_SC_20_UPPER,
                RTW89_SC_20_UPMOST
            ]
        );
        let c = Chan::new(42, 36, rfk::RTW89_CHANNEL_WIDTH_80);
        assert_eq!(get_txsc(&c, rfk::RTW89_CHANNEL_WIDTH_20), 4);
        assert_eq!(get_txsc(&c, rfk::RTW89_CHANNEL_WIDTH_40), 10);
        let c = Chan::new(42, 48, rfk::RTW89_CHANNEL_WIDTH_80);
        assert_eq!(get_txsc(&c, rfk::RTW89_CHANNEL_WIDTH_20), 3);
        assert_eq!(get_txsc(&c, rfk::RTW89_CHANNEL_WIDTH_40), 9);
        assert!(chan_valid(&c));
        // Invalid: 80 MHz on 2.4 GHz, 40 MHz pair 40/44, centre 1.
        assert!(!chan_valid(&Chan::new(6, 2, rfk::RTW89_CHANNEL_WIDTH_80)));
        assert!(!chan_valid(&Chan::new(42, 40, rfk::RTW89_CHANNEL_WIDTH_40)));
        assert!(!chan_valid(&Chan::new(1, 3, rfk::RTW89_CHANNEL_WIDTH_40)));
        assert!(chan_valid(&Chan::new(3, 1, rfk::RTW89_CHANNEL_WIDTH_40)));
        assert!(chan_valid(&Chan::new(155, 165, rfk::RTW89_CHANNEL_WIDTH_80)) == false);
        assert!(chan_valid(&Chan::new(
            155,
            161,
            rfk::RTW89_CHANNEL_WIDTH_80
        )));
        assert_eq!(rfk::rxbb_lut(rfk::RTW89_CHANNEL_WIDTH_80), 0xb);
    }

    #[test]
    fn chan_idx_matches_c() {
        assert_eq!(encode_chan_idx(6), 0x06);
        assert_eq!(encode_chan_idx(36), 0x20);
        assert_eq!(encode_chan_idx(64), 0x2e);
        assert_eq!(encode_chan_idx(100), 0x30);
        assert_eq!(encode_chan_idx(132), 0x40);
        assert_eq!(encode_chan_idx(165), 0x58);
    }

    #[test]
    fn rf_store_pages() {
        let mut s = RfRegStore::new();
        for i in 0..1200u32 {
            s.store(0x100 + (i & 0xff), i);
        }
        assert_eq!(s.n_pages(), 3);
        assert_eq!(s.page(0).len(), 2000);
        assert_eq!(s.page(2).len(), 200 * 4);
        assert_eq!(&s.page(0)[..4], &((0x100u32 << 20) | 0).to_le_bytes());
        for _ in 0..400 {
            s.store(0x100, 0);
        }
        assert!(s.overflow);
        assert_eq!(s.len(), 1500);
    }

    #[test]
    fn txpwr_ref_zero() {
        // ref 0, no decrease: pwr = 0x27<<3 -> rf 0x27, bb 0; tssi = 0x12c - 128
        let v = cal_txpwr_ref(0, 0);
        assert_eq!(
            v,
            field_prep(0x12c - 128, B_DPD_TSSI_CW) | field_prep(0x27 << 3, B_DPD_PWR_CW)
        );
    }

    #[test]
    fn delays() {
        assert_eq!(table_delay_us(0xfe), Some(50_000));
        assert_eq!(table_delay_us(0xf9), Some(1));
        assert_eq!(table_delay_us(0x100), None);
    }
}
