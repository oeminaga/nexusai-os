// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852B receive-gain data (pure, 2026-12-20, BOARD-UNVERIFIED): the
//! chip's built-in BB gain table, its decode into per-sub-band gain errors
//! and RPL offsets, and the two eFuse sources of per-board receive gain
//! (logical map: RX gain offsets; PHY-capability map: gain compensation,
//! thermal trim, PA bias trim).  No register access here: `rtw8852b_phy`
//! writes what these functions compute.
//!
//! Why this exists: until this date the port wrote 0 for every LNA / TIA
//! gain error and every RPL offset, on the reading that "the firmware file
//! carries no BB_GAIN element, so Linux writes 0 too".  The first half is
//! true, the second is not: `rtw89_phy_init_bb_reg` (phy.c) falls back to
//! `chip->bb_gain_table` when the element is absent, and rtw8852b.c sets
//! that to `rtw89_8852b_phy_bb_gain_table`.  The table says what the LNA
//! and TIA steps REALLY gain on this silicon (2.4 GHz LNA6 = 0x6F = 27.75
//! dB where the baseband otherwise assumes its reset value); with zeros
//! the AGC's idea of the input level is wrong at every gain step.
//!
//! Ported from Linux rtw89 master (2026-12; Copyright(c) 2019-2022 Realtek
//! Corporation, GPL-2.0 OR BSD-3-Clause): rtw8852b_table.c
//! (`rtw89_8852b_phy_bb_reg_gain`), phy.c (`rtw89_phy_config_bb_gain_ax`,
//! `rtw89_phy_cfg_bb_gain_error` / `_rpl_ofst` / `_gain_bypass` /
//! `_gain_op1db`), rtw8852b_common.c (`rtw8852bx_efuse_parsing_gain_offset`,
//! `rtw8852bx_phycap_parsing_*`, the arithmetic of
//! `rtw8852bx_set_gain_offset` and `rtw8852bx_set_rxsc_rpl_comp`), phy.h
//! (`rtw89_subband_to_bb_gain_band`,
//! `rtw89_subband_to_gain_offset_band_of_ofdm`), chan.c
//! (`rtw89_get_subband_type`).

/// `rtw89_8852b_phy_bb_reg_gain[]`, generated from rtw8852b_table.c by a
/// throwaway text script (not in the repo); each entry is `{addr, data}`
/// where `addr` is a `union rtw89_phy_bb_gain_arg`, not a register.  The
/// table has no headline and no condition rows, so `rtw89_phy_init_reg`
/// applies every row for every RFE type and cut.
pub const BB_GAIN_TABLE: [(u32, u32); 66] = [
    (0x00000000, 0x18fbddb7),
    (0x00000001, 0x006f5436),
    (0x00000002, 0x00004f31),
    (0x00000100, 0x1bfee0b7),
    (0x00000101, 0x006c5238),
    (0x00000102, 0x00005031),
    (0x00010000, 0x07e6c39e),
    (0x00010001, 0x00654526),
    (0x00010002, 0x00006750),
    (0x00010100, 0x09e9c69f),
    (0x00010101, 0x00674627),
    (0x00010102, 0x00006750),
    (0x00020000, 0x06e8c49f),
    (0x00020001, 0x00654526),
    (0x00020002, 0x00006750),
    (0x00020100, 0x07e9c6a0),
    (0x00020101, 0x00674728),
    (0x00020102, 0x00006850),
    (0x00030000, 0x04e5c39d),
    (0x00030001, 0x00634325),
    (0x00030002, 0x00006750),
    (0x00030100, 0x06e9c69f),
    (0x00030101, 0x00654527),
    (0x00030102, 0x00006750),
    (0x01000000, 0x000000f4),
    (0x01000010, 0x000000f8),
    (0x01000011, 0x0000f8f8),
    (0x01000100, 0x000000f8),
    (0x01000110, 0x00000000),
    (0x01000111, 0x00000000),
    (0x01010000, 0x000000f4),
    (0x01010010, 0x000000f8),
    (0x01010011, 0x0000f8f8),
    (0x01010020, 0x000000f8),
    (0x01010021, 0x0808e8e8),
    (0x01010029, 0x0000f8f8),
    (0x01010100, 0x000000f4),
    (0x01010110, 0x000000f8),
    (0x01010111, 0x0000f8f8),
    (0x01010120, 0x000000f8),
    (0x01010121, 0x0808e8e8),
    (0x01010129, 0x0000f8f8),
    (0x01020000, 0x000000f4),
    (0x01020010, 0x000000f8),
    (0x01020011, 0x0000f8f8),
    (0x01020020, 0x000000f8),
    (0x01020021, 0x0808e8e8),
    (0x01020029, 0x0000f8f8),
    (0x01020100, 0x000000f4),
    (0x01020110, 0x000000f8),
    (0x01020111, 0x0000f8f8),
    (0x01020120, 0x000000f8),
    (0x01020121, 0x0808e8e8),
    (0x01020129, 0x0000f8f8),
    (0x01030000, 0x000000f4),
    (0x01030010, 0x000000f8),
    (0x01030011, 0x0000f8f8),
    (0x01030020, 0x000000f8),
    (0x01030021, 0x0808e8e8),
    (0x01030029, 0x0000f8f8),
    (0x01030100, 0x000000f4),
    (0x01030110, 0x000000f8),
    (0x01030111, 0x0000f8f8),
    (0x01030120, 0x000000f8),
    (0x01030121, 0x0808e8e8),
    (0x01030129, 0x0000f8f8),
];

pub const LNA_GAIN_NUM: usize = 7;
pub const TIA_GAIN_NUM: usize = 2;
/// 2.4 / 5 GHz part of `enum rtw89_phy_bb_gain_band` (2G, 5G_L, 5G_M, 5G_H).
pub const GAIN_BAND_NR: usize = 4;
pub const PATH_NR: usize = 2;
/// `RTW89_BB_RXSC_NUM_40` / `_80`: sub-channel 0 = the whole width.
pub const RXSC_NUM_40: usize = 9;
pub const RXSC_NUM_80: usize = 13;

/// `enum rtw89_subband`, 2.4 / 5 GHz (value 2 is unused in rtw89).
pub const CH_2G: u8 = 0;
pub const CH_5G_BAND_1: u8 = 1;
pub const CH_5G_BAND_3: u8 = 3;
pub const CH_5G_BAND_4: u8 = 4;
/// `RTW89_SUBBAND_2GHZ_5GHZ_NR`.
pub const SUBBAND_NR: usize = 5;

/// `enum rtw89_gain_offset`, 2.4 / 5 GHz.
pub const GAIN_OFFSET_2G_CCK: usize = 0;
pub const GAIN_OFFSET_2G_OFDM: usize = 1;
pub const GAIN_OFFSET_5G_LOW: usize = 2;
pub const GAIN_OFFSET_5G_MID: usize = 3;
pub const GAIN_OFFSET_5G_HIGH: usize = 4;
pub const GAIN_OFFSET_NR: usize = 5;

/// `rtw89_get_subband_type` for the CENTRAL channel.
pub fn subband(central_ch: u8) -> u8 {
    match central_ch {
        0..=14 => CH_2G,
        100..=144 => CH_5G_BAND_3,
        149..=177 => CH_5G_BAND_4,
        // C: `default: case 36 ... 64`.
        _ => CH_5G_BAND_1,
    }
}

/// `rtw89_subband_to_bb_gain_band`.
pub fn gain_band(subband: u8) -> usize {
    match subband {
        CH_5G_BAND_1 => 1,
        CH_5G_BAND_3 => 2,
        CH_5G_BAND_4 => 3,
        _ => 0,
    }
}

/// `rtw89_subband_to_gain_offset_band_of_ofdm`.
pub fn gain_offset_band_ofdm(subband: u8) -> usize {
    match subband {
        CH_5G_BAND_1 => GAIN_OFFSET_5G_LOW,
        CH_5G_BAND_3 => GAIN_OFFSET_5G_MID,
        CH_5G_BAND_4 => GAIN_OFFSET_5G_HIGH,
        _ => GAIN_OFFSET_2G_OFDM,
    }
}

/// `struct rtw89_phy_bb_gain_info` for two paths and four bands (no
/// 160 MHz on this chip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BbGain {
    pub lna_gain: [[[i8; LNA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
    pub tia_gain: [[[i8; TIA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
    pub lna_gain_bypass: [[[i8; LNA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
    pub lna_op1db: [[[i8; LNA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
    /// TIA0_LNA0..6 + TIA1_LNA6.
    pub tia_lna_op1db: [[[i8; LNA_GAIN_NUM + 1]; PATH_NR]; GAIN_BAND_NR],
    pub rpl_ofst_20: [[i8; PATH_NR]; GAIN_BAND_NR],
    pub rpl_ofst_40: [[[i8; RXSC_NUM_40]; PATH_NR]; GAIN_BAND_NR],
    pub rpl_ofst_80: [[[i8; RXSC_NUM_80]; PATH_NR]; GAIN_BAND_NR],
    /// Rows `rtw89_phy_config_bb_gain_ax` would have warned about (unknown
    /// cfg type, type or width; a flow-control address).  0 for the
    /// built-in table; kept so a future firmware BB_GAIN element that this
    /// decode does not understand is visible instead of silently dropped.
    pub unknown_rows: u16,
}

/// `enum rtw89_phy_bb_rxsc_start_idx`.
const RXSC_START_FULL: u8 = 0;
const RXSC_START_20: u8 = 1;
const RXSC_START_40: u8 = 9;

impl BbGain {
    /// Every value 0: what `rtwdev->bb_gain` is before the table is read.
    pub const fn zero() -> Self {
        Self {
            lna_gain: [[[0; LNA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
            tia_gain: [[[0; TIA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
            lna_gain_bypass: [[[0; LNA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
            lna_op1db: [[[0; LNA_GAIN_NUM]; PATH_NR]; GAIN_BAND_NR],
            tia_lna_op1db: [[[0; LNA_GAIN_NUM + 1]; PATH_NR]; GAIN_BAND_NR],
            rpl_ofst_20: [[0; PATH_NR]; GAIN_BAND_NR],
            rpl_ofst_40: [[[0; RXSC_NUM_40]; PATH_NR]; GAIN_BAND_NR],
            rpl_ofst_80: [[[0; RXSC_NUM_80]; PATH_NR]; GAIN_BAND_NR],
            unknown_rows: 0,
        }
    }

    /// The chip's own table (`chip->bb_gain_table`).
    pub fn builtin() -> Self {
        Self::from_rows(BB_GAIN_TABLE.iter().copied())
    }

    /// Decode `{addr, data}` rows (the built-in table, or a firmware
    /// BB_GAIN element's default rows).
    pub fn from_rows(rows: impl Iterator<Item = (u32, u32)>) -> Self {
        let mut g = Self::zero();
        for (a, d) in rows {
            g.config(a, d);
        }
        g
    }

    /// `rtw89_phy_config_bb_gain_ax`: `addr` is `union
    /// rtw89_phy_bb_gain_arg` on a little-endian CPU - byte 0 = `type` (or
    /// `rxsc_start` in bits 3:0 and `bw` in bits 7:4), byte 1 = path, byte
    /// 2 = gain band, byte 3 = cfg type.
    pub fn config(&mut self, addr: u32, data: u32) {
        let [b0, path, gband, cfg_type] = addr.to_le_bytes();
        let (path, gband) = (usize::from(path), usize::from(gband));
        // C: silently skipped (6 GHz bands, paths the chip does not have).
        if gband >= GAIN_BAND_NR || path >= PATH_NR {
            return;
        }
        // C: "bb gain table with flow ctrl".
        if (0xf9..=0xfe).contains(&addr) {
            self.unknown_rows += 1;
            return;
        }
        let d = data.to_le_bytes().map(|b| b as i8);
        let known = match cfg_type {
            0 => self.cfg_gain_error(b0, path, gband, d),
            1 => self.cfg_rpl_ofst(b0 & 0xf, b0 >> 4, path, gband, d),
            2 => self.cfg_gain_bypass(b0, path, gband, d),
            3 => self.cfg_gain_op1db(b0, path, gband, d),
            // 4 is eFEM-only (rfe_type >= 50) and warns below that.
            _ => false,
        };
        if !known {
            self.unknown_rows += 1;
        }
    }

    /// `rtw89_phy_cfg_bb_gain_error`.
    fn cfg_gain_error(&mut self, ty: u8, path: usize, gband: usize, d: [i8; 4]) -> bool {
        match ty {
            0 => self.lna_gain[gband][path][..4].copy_from_slice(&d),
            1 => self.lna_gain[gband][path][4..7].copy_from_slice(&d[..3]),
            2 => self.tia_gain[gband][path].copy_from_slice(&d[..2]),
            _ => return false,
        }
        true
    }

    /// `rtw89_phy_cfg_bb_rpl_ofst` (20 / 40 / 80 MHz).
    fn cfg_rpl_ofst(&mut self, start: u8, bw: u8, path: usize, gband: usize, d: [i8; 4]) -> bool {
        match (bw, start) {
            (0, _) => self.rpl_ofst_20[gband][path] = d[0],
            (1, RXSC_START_FULL) => self.rpl_ofst_40[gband][path][0] = d[0],
            (1, RXSC_START_20) => self.rpl_ofst_40[gband][path][1..3].copy_from_slice(&d[..2]),
            (2, RXSC_START_FULL) => self.rpl_ofst_80[gband][path][0] = d[0],
            (2, RXSC_START_20) => self.rpl_ofst_80[gband][path][1..5].copy_from_slice(&d),
            (2, RXSC_START_40) => self.rpl_ofst_80[gband][path][9..11].copy_from_slice(&d[..2]),
            // C: a known width with another start index is ignored without
            // a warning; 160 MHz does not exist on this chip.
            (1..=3, _) => {}
            _ => return false,
        }
        true
    }

    /// `rtw89_phy_cfg_bb_gain_bypass`.
    fn cfg_gain_bypass(&mut self, ty: u8, path: usize, gband: usize, d: [i8; 4]) -> bool {
        match ty {
            0 => self.lna_gain_bypass[gband][path][..4].copy_from_slice(&d),
            1 => self.lna_gain_bypass[gband][path][4..7].copy_from_slice(&d[..3]),
            _ => return false,
        }
        true
    }

    /// `rtw89_phy_cfg_bb_gain_op1db`.
    fn cfg_gain_op1db(&mut self, ty: u8, path: usize, gband: usize, d: [i8; 4]) -> bool {
        match ty {
            0 => self.lna_op1db[gband][path][..4].copy_from_slice(&d),
            1 => self.lna_op1db[gband][path][4..7].copy_from_slice(&d[..3]),
            2 => self.tia_lna_op1db[gband][path][..4].copy_from_slice(&d),
            3 => self.tia_lna_op1db[gband][path][4..8].copy_from_slice(&d),
            _ => return false,
        }
        true
    }

    /// The three words of `rtw8852bx_set_rxsc_rpl_comp` for a sub-band:
    /// `(RPL1 field value, RPL2 word, RPL3 word)`.  Each byte is the mean
    /// of the two paths' offsets (`(a + b) >> 1`, arithmetic shift as in C).
    /// The first is written with `B_P0_RPL1_MASK` (bits 31:8), so it is
    /// already shifted down by `B_P0_RPL1_SHIFT`.
    pub fn rxsc_rpl_comp(&self, subband: u8) -> (u32, u32, u32) {
        let b = gain_band(subband);
        let avg = |a: i8, c: i8| u32::from(((i32::from(a) + i32::from(c)) >> 1) as u8);
        let r20 = avg(self.rpl_ofst_20[b][0], self.rpl_ofst_20[b][1]);
        let r40 = |i: usize| avg(self.rpl_ofst_40[b][0][i], self.rpl_ofst_40[b][1][i]);
        let r80 = |i: usize| avg(self.rpl_ofst_80[b][0][i], self.rpl_ofst_80[b][1][i]);
        // B_P0_RPL1_20 / _40 / _41 = bytes 1 / 2 / 3, then `>>= 8`.
        let v1 = r20 | r40(0) << 8 | r40(1) << 16;
        // B_P0_RTL2_42 / _80 / _81 / _8A = bytes 0..3.
        let v2 = r40(2) | r80(0) << 8 | r80(1) << 16 | r80(10) << 24;
        // B_P0_RTL3_82 / _83 / _84 / _89 = bytes 0..3.
        let v3 = r80(2) | r80(3) << 8 | r80(4) << 16 | r80(9) << 24;
        (v1, v2, v3)
    }
}

// ── eFuse: logical map ──

/// Offsets in the 8852B logical eFuse map (`struct rtw8852bx_efuse`,
/// rtw8852b_common.h: 0x210 reserved, two 32-byte TSSI blocks 10 bytes
/// apart, 94 reserved, then `channel_plan` at 0x2B8 ... `rfe_type` at
/// 0x2CA, which is the offset the Wi-Fi driver already reads).
pub const EFUSE_XTAL_K: usize = 0x2B9;
pub const EFUSE_RFE_TYPE: usize = 0x2CA;
pub const EFUSE_PATH_A_THERM: usize = 0x2D0;
pub const EFUSE_PATH_B_THERM: usize = 0x2D1;
pub const EFUSE_RX_GAIN_2G_OFDM: usize = 0x2D4;
pub const EFUSE_RX_GAIN_2G_CCK: usize = 0x2D6;
pub const EFUSE_RX_GAIN_5G_LOW: usize = 0x2D8;
pub const EFUSE_RX_GAIN_5G_MID: usize = 0x2DA;
pub const EFUSE_RX_GAIN_5G_HIGH: usize = 0x2DC;

/// `_decode_efuse_gain`: high nibble and low nibble as signed 4-bit
/// values; `false` when the byte is unprogrammed (0xFF).
fn decode_efuse_gain(data: u8) -> (i8, i8, bool) {
    let s4 = |n: u8| ((n << 4) as i8) >> 4;
    (s4(data >> 4), s4(data & 0xf), data != 0xff)
}

/// RX gain offsets from the logical eFuse map
/// (`rtw8852bx_efuse_parsing_gain_offset`): `offset[path][enum
/// rtw89_gain_offset]`, path A in the high nibble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GainEfuse {
    pub offset: [[i8; GAIN_OFFSET_NR]; PATH_NR],
    /// `efuse_gain.offset_valid`: any of the five bytes is programmed.
    /// `false` = `rtw8852bx_set_gain_offset` writes no offset.
    pub offset_valid: bool,
}

impl GainEfuse {
    /// Nothing programmed: no offset is ever written.
    pub const fn none() -> Self {
        Self {
            offset: [[0; GAIN_OFFSET_NR]; PATH_NR],
            offset_valid: false,
        }
    }

    /// `logical_map` is the whole logical eFuse map (at least 0x2DD
    /// bytes); a shorter slice is "not programmed".
    pub fn parse(logical_map: &[u8]) -> Self {
        let mut g = Self::none();
        if logical_map.len() <= EFUSE_RX_GAIN_5G_HIGH {
            return g;
        }
        // (enum rtw89_gain_offset, map offset) in the C's order.
        let src = [
            (GAIN_OFFSET_2G_CCK, EFUSE_RX_GAIN_2G_CCK),
            (GAIN_OFFSET_2G_OFDM, EFUSE_RX_GAIN_2G_OFDM),
            (GAIN_OFFSET_5G_LOW, EFUSE_RX_GAIN_5G_LOW),
            (GAIN_OFFSET_5G_MID, EFUSE_RX_GAIN_5G_MID),
            (GAIN_OFFSET_5G_HIGH, EFUSE_RX_GAIN_5G_HIGH),
        ];
        for (band, off) in src {
            let (a, b, valid) = decode_efuse_gain(logical_map[off]);
            // C stores the nibbles even for 0xFF (-1, -1); only the valid
            // flag decides whether they are used.
            g.offset[0][band] = a;
            g.offset[1][band] = b;
            g.offset_valid |= valid;
        }
        g
    }
}

impl Default for GainEfuse {
    fn default() -> Self {
        Self::none()
    }
}

// ── eFuse: PHY capability map ──

/// `chip->phycap_addr` / `phycap_size`: the physical eFuse range
/// 0x580..0x600 that `rtw89_parse_phycap_map` dumps.
pub const PHYCAP_ADDR: usize = 0x580;
pub const PHYCAP_SIZE: usize = 128;

const PWR_K_CHK_OFFSET: usize = 0x5E9;
const PWR_K_CHK_VALUE: u8 = 0xAA;
/// Per path, addresses in the physical map.
const THM_TRIM_ADDR: [usize; PATH_NR] = [0x5DF, 0x5DC];
const PABIAS_TRIM_ADDR: [usize; PATH_NR] = [0x5DE, 0x5DB];
/// `comp_addrs[path][enum rtw89_subband]` (0 = no such sub-band).
const COMP_ADDRS: [[usize; SUBBAND_NR]; PATH_NR] = [
    [0x5BB, 0x5BA, 0, 0x5B9, 0x5B8],
    [0x590, 0x58F, 0, 0x58E, 0x58D],
];

/// What `__rtw8852bx_read_phycap` takes from the PHY capability map
/// (TSSI trim left out: TSSI is off in this port).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhyCap {
    /// `efuse.power_k_valid` (0x5E9 == 0xAA).
    pub power_k_valid: bool,
    /// `pwr_trim.thermal_trim[path]`, raw byte.
    pub thermal_trim: [u8; PATH_NR],
    pub pg_thermal_trim: bool,
    /// `pwr_trim.pa_bias_trim[path]`, raw byte (2.4 GHz low nibble).
    pub pa_bias_trim: [u8; PATH_NR],
    pub pg_pa_bias_trim: bool,
    /// `efuse_gain.comp[path][subband]` (low nibble, signed).
    pub comp: [[i8; SUBBAND_NR]; PATH_NR],
    /// `efuse_gain.comp_valid`; `false` = no compensation is written.
    pub comp_valid: bool,
}

impl PhyCap {
    /// Nothing programmed: no trim, no compensation.
    pub const fn none() -> Self {
        Self {
            power_k_valid: false,
            thermal_trim: [0xff; PATH_NR],
            pg_thermal_trim: false,
            pa_bias_trim: [0xff; PATH_NR],
            pg_pa_bias_trim: false,
            comp: [[0; SUBBAND_NR]; PATH_NR],
            comp_valid: false,
        }
    }

    /// `phycap_map` = the `PHYCAP_SIZE` bytes of the PHYSICAL eFuse from
    /// `PHYCAP_ADDR`; a shorter slice is "not programmed".
    pub fn parse(phycap_map: &[u8]) -> Self {
        let mut c = Self::none();
        if phycap_map.len() < PHYCAP_SIZE {
            return c;
        }
        let at = |addr: usize| phycap_map[addr - PHYCAP_ADDR];
        // rtw8852bx_phycap_parsing_power_cal
        c.power_k_valid = at(PWR_K_CHK_OFFSET) == PWR_K_CHK_VALUE;
        for p in 0..PATH_NR {
            // rtw8852bx_phycap_parsing_thermal_trim
            c.thermal_trim[p] = at(THM_TRIM_ADDR[p]);
            c.pg_thermal_trim |= c.thermal_trim[p] != 0xff;
            // rtw8852bx_phycap_parsing_pa_bias_trim
            c.pa_bias_trim[p] = at(PABIAS_TRIM_ADDR[p]);
            c.pg_pa_bias_trim |= c.pa_bias_trim[p] != 0xff;
            // rtw8852bx_phycap_parsing_gain_comp
            for (sb, &addr) in COMP_ADDRS[p].iter().enumerate() {
                if addr == 0 {
                    continue;
                }
                let (_, low, valid) = decode_efuse_gain(at(addr));
                c.comp[p][sb] = low;
                c.comp_valid |= valid;
            }
        }
        c
    }

    /// `rtw8852bx_thermal_trim`'s `__thm_setting(raw)`: the RR_TM2_OFF
    /// field for a path, `None` when nothing is programmed.
    pub fn thermal_setting(&self, path: usize) -> Option<u32> {
        if !self.pg_thermal_trim {
            return None;
        }
        let v = self.thermal_trim[path];
        Some(u32::from(((v & 0x1) << 3) | ((v & 0x1f) >> 1)))
    }

    /// `rtw8852bx_pa_bias_trim`: `(RR_BIASA_TXG, RR_BIASA_TXA)` for a
    /// path, `None` when nothing is programmed.
    pub fn pa_bias(&self, path: usize) -> Option<(u32, u32)> {
        if !self.pg_pa_bias_trim {
            return None;
        }
        let v = self.pa_bias_trim[path];
        Some((u32::from(v & 0xf), u32::from(v >> 4)))
    }
}

impl Default for PhyCap {
    fn default() -> Self {
        Self::none()
    }
}

/// `clamp_t(s32, v, S8_MIN, S8_MAX)` as the byte a masked write takes.
fn clamp_s8(v: i32) -> u32 {
    u32::from(v.clamp(-128, 127) as i8 as u8)
}

/// The values `rtw8852bx_set_gain_offset` writes for one sub-band.
/// `None` = that write is skipped (source not programmed / other band).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GainOffsetWrites {
    /// `R_P0_AGC_RSVD` / `R_P1_AGC_RSVD` byte 0 (needs `comp_valid`).
    pub comp: Option<[u32; PATH_NR]>,
    /// `R_PATH{0,1}_G_TIA1_LNA6_OP1DB_V1` `B_PATH0_R_G_OFST_MASK`.
    pub rssi_ofst: Option<[u32; PATH_NR]>,
    /// `R_P0_RPL1` and `R_P1_RPL1` `B_P0_RPL1_BIAS_MASK`.
    pub rpl_bias: Option<[u32; 2]>,
    /// `R_RX_RPL_OFST` `B_RX_RPL_OFST_CCK_MASK` (2.4 GHz only, 7 bits).
    pub cck_rpl: Option<u32>,
}

/// `rtw8852bx_set_gain_offset` arithmetic with `hal->antenna_rx` = both
/// paths (the `else` branch: path A's offsets feed the common RPL bias).
/// `offset_base` / `rssi_base` are the two bias bytes `bb_sethw` reads
/// from `R_P0_RPL1` / `R_P1_RPL1` right after the BB table is loaded.
pub fn gain_offset_writes(
    efuse: &GainEfuse,
    cap: &PhyCap,
    subband: u8,
    offset_base: i8,
    rssi_base: i8,
) -> GainOffsetWrites {
    let mut w = GainOffsetWrites::default();
    let sb = usize::from(subband).min(SUBBAND_NR - 1);
    if cap.comp_valid {
        w.comp = Some([0, 1].map(|p| clamp_s8(i32::from(cap.comp[p][sb]) << 2)));
    }
    if !efuse.offset_valid {
        return w;
    }
    let band = gain_offset_band_ofdm(subband);
    let base = i32::from(offset_base);
    let offset_a = -i32::from(efuse.offset[0][band]);
    let offset_b = -i32::from(efuse.offset[1][band]);
    w.rssi_ofst = Some([offset_a, offset_b].map(|o| clamp_s8(-((o << 2) + (base >> 2)))));
    let offset_ofdm = offset_a;
    let offset_cck = -i32::from(efuse.offset[0][GAIN_OFFSET_2G_CCK]);
    w.rpl_bias = Some([
        clamp_s8((offset_ofdm << 4) + base),
        clamp_s8((offset_ofdm << 4) + i32::from(rssi_base)),
    ]);
    if subband == CH_2G {
        // clamp to S8_MIN >> 1 ..= S8_MAX >> 1, written to a 7-bit field.
        let t = ((offset_cck << 3) + (base >> 1)).clamp(-64, 63);
        w.cck_rpl = Some(u32::from(t as i8 as u8) & 0x7f);
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spot checks against the C array, row by row of the union layout.
    #[test]
    fn table_decodes_like_rtw89() {
        assert_eq!(BB_GAIN_TABLE.len(), 66);
        assert_eq!(BB_GAIN_TABLE[0], (0x000, 0x18FB_DDB7));
        assert_eq!(BB_GAIN_TABLE[65], (0x0103_0129, 0x0000_F8F8));
        let g = BbGain::builtin();
        assert_eq!(g.unknown_rows, 0);
        // {0x000, 0x18FBDDB7}, {0x001, 0x006F5436}, {0x002, 0x00004F31}:
        // 2.4 GHz path A.
        assert_eq!(
            g.lna_gain[0][0],
            [
                0xB7u8 as i8,
                0xDDu8 as i8,
                0xFBu8 as i8,
                0x18,
                0x36,
                0x54,
                0x6F
            ]
        );
        assert_eq!(g.tia_gain[0][0], [0x31, 0x4F]);
        // {0x100, 0x1BFEE0B7} ...: 2.4 GHz path B.
        assert_eq!(
            g.lna_gain[0][1],
            [
                0xB7u8 as i8,
                0xE0u8 as i8,
                0xFEu8 as i8,
                0x1B,
                0x38,
                0x52,
                0x6C
            ]
        );
        assert_eq!(g.tia_gain[0][1], [0x31, 0x50]);
        // {0x30100, 0x06E9C69F}, {0x30101, 0x00654527}, {0x30102, 0x6750}:
        // 5 GHz high, path B.
        assert_eq!(
            g.lna_gain[3][1],
            [
                0x9Fu8 as i8,
                0xC6u8 as i8,
                0xE9u8 as i8,
                0x06,
                0x27,
                0x45,
                0x65
            ]
        );
        assert_eq!(g.tia_gain[3][1], [0x50, 0x67]);
        // RPL offsets.  {0x1000000, 0xF4}: 2.4 GHz A 20 MHz = -12.
        assert_eq!(g.rpl_ofst_20[0][0], -12);
        assert_eq!(g.rpl_ofst_20[0][1], -8); // {0x1000100, 0xF8}
        assert_eq!(g.rpl_ofst_40[0][0][..3], [-8, -8, -8]);
        assert_eq!(g.rpl_ofst_40[0][1][..3], [0, 0, 0]);
        // {0x1010020, 0xF8}, {0x1010021, 0x0808E8E8}, {0x1010029, 0xF8F8}.
        assert_eq!(g.rpl_ofst_80[1][0][0], -8);
        assert_eq!(g.rpl_ofst_80[1][0][1..5], [-24, -24, 8, 8]);
        assert_eq!(g.rpl_ofst_80[1][0][9..11], [-8, -8]);
        assert_eq!(g.rpl_ofst_80[0][0], [0; RXSC_NUM_80]); // none on 2.4 GHz
                                                           // Nothing of cfg type 2 / 3 in this table.
        assert_eq!(g.lna_op1db, BbGain::zero().lna_op1db);
        assert_eq!(g.lna_gain_bypass, BbGain::zero().lna_gain_bypass);
    }

    #[test]
    fn config_rejects_what_the_c_rejects() {
        let mut g = BbGain::zero();
        g.config(0x0004_0000, 0x1111_1111); // 6 GHz band: skipped, no warning
        g.config(0x0000_0200, 0x1111_1111); // path C: skipped
        assert_eq!(g, BbGain::zero());
        g.config(0x0000_0003, 1); // gain error type 3
        g.config(0x0400_0000, 1); // cfg type 4 (eFEM)
        g.config(0x0100_0040, 1); // rpl bw 4
        g.config(0x0000_00fe, 1); // flow control
        assert_eq!(g.unknown_rows, 4);
        // op1db / bypass decode
        g.config(0x0300_0103, 0x0403_0201);
        assert_eq!(g.tia_lna_op1db[0][1][4..8], [1, 2, 3, 4]);
        g.config(0x0202_0001, 0x00ff_0201);
        assert_eq!(g.lna_gain_bypass[2][0][4..7], [1, 2, -1]);
    }

    #[test]
    fn subbands() {
        assert_eq!(subband(1), CH_2G);
        assert_eq!(subband(13), CH_2G);
        assert_eq!(subband(36), CH_5G_BAND_1);
        assert_eq!(subband(64), CH_5G_BAND_1);
        assert_eq!(subband(100), CH_5G_BAND_3);
        assert_eq!(subband(144), CH_5G_BAND_3);
        assert_eq!(subband(149), CH_5G_BAND_4);
        assert_eq!(subband(155), CH_5G_BAND_4);
        assert_eq!(gain_band(CH_5G_BAND_3), 2);
        assert_eq!(gain_band(CH_5G_BAND_4), 3);
        assert_eq!(gain_offset_band_ofdm(CH_2G), GAIN_OFFSET_2G_OFDM);
        assert_eq!(gain_offset_band_ofdm(CH_5G_BAND_4), GAIN_OFFSET_5G_HIGH);
    }

    #[test]
    fn rxsc_rpl_comp_words() {
        let g = BbGain::builtin();
        // 2.4 GHz: 20 MHz (-12 + -8) >> 1 = -10 = 0xF6; 40 MHz full and
        // sc1 (-8 + 0) >> 1 = -4 = 0xFC; sc2 the same; no 80 MHz.
        assert_eq!(g.rxsc_rpl_comp(CH_2G), (0x00FC_FCF6, 0x0000_00FC, 0));
        // 5 GHz low: both paths equal.  20 = F4, 40[0..3] = F8,
        // 80[0] = F8, 80[1..5] = E8 E8 08 08, 80[9] = 80[10] = F8.
        assert_eq!(
            g.rxsc_rpl_comp(CH_5G_BAND_1),
            (0x00F8_F8F4, 0xF8E8_F8F8, 0xF808_08E8)
        );
    }

    #[test]
    fn efuse_gain_parse() {
        // Too short / blank = not valid.
        assert_eq!(GainEfuse::parse(&[0u8; 16]), GainEfuse::none());
        let mut map = [0xFFu8; 0x400];
        assert!(!GainEfuse::parse(&map).offset_valid);
        map[EFUSE_RX_GAIN_2G_CCK] = 0x1F; // A +1, B -1
        map[EFUSE_RX_GAIN_2G_OFDM] = 0x82; // A -8, B +2
        map[EFUSE_RX_GAIN_5G_HIGH] = 0x70; // A +7, B 0
        let g = GainEfuse::parse(&map);
        assert!(g.offset_valid);
        assert_eq!(g.offset[0][GAIN_OFFSET_2G_CCK], 1);
        assert_eq!(g.offset[1][GAIN_OFFSET_2G_CCK], -1);
        assert_eq!(g.offset[0][GAIN_OFFSET_2G_OFDM], -8);
        assert_eq!(g.offset[1][GAIN_OFFSET_2G_OFDM], 2);
        assert_eq!(g.offset[0][GAIN_OFFSET_5G_HIGH], 7);
        // An unprogrammed band still decodes to -1 / -1, as in C.
        assert_eq!(g.offset[0][GAIN_OFFSET_5G_LOW], -1);
        // The struct offsets: rfe_type is where the driver reads it.
        assert_eq!(EFUSE_RFE_TYPE, 0x210 + 32 + 10 + 32 + 94 + 18);
        assert_eq!(EFUSE_RX_GAIN_2G_OFDM, EFUSE_RFE_TYPE + 10);
    }

    #[test]
    fn phycap_parse() {
        assert_eq!(PhyCap::parse(&[0u8; 8]), PhyCap::none());
        let mut m = [0xFFu8; PHYCAP_SIZE];
        let blank = PhyCap::parse(&m);
        assert!(!blank.comp_valid && !blank.pg_thermal_trim && !blank.pg_pa_bias_trim);
        assert_eq!(blank.thermal_setting(0), None);
        assert_eq!(blank.pa_bias(1), None);
        m[0x5E9 - PHYCAP_ADDR] = 0xAA;
        m[0x5DF - PHYCAP_ADDR] = 0x15; // path A thermal
        m[0x5DB - PHYCAP_ADDR] = 0xA3; // path B PA bias
        m[0x5BB - PHYCAP_ADDR] = 0x0E; // path A 2.4 GHz comp = -2
        m[0x58D - PHYCAP_ADDR] = 0xF3; // path B 5 GHz band 4 comp = +3
        let c = PhyCap::parse(&m);
        assert!(c.power_k_valid && c.comp_valid);
        // __thm_setting(0x15) = (1 << 3) | (0x15 >> 1) = 0x8 | 0xA
        assert_eq!(c.thermal_setting(0), Some(0xA | 0x8));
        assert_eq!(c.thermal_setting(1), Some(0xF | 0x8)); // raw 0xFF
        assert_eq!(c.pa_bias(1), Some((0x3, 0xA)));
        assert_eq!(c.comp[0][usize::from(CH_2G)], -2);
        assert_eq!(c.comp[1][usize::from(CH_5G_BAND_4)], 3);
        assert_eq!(c.comp[0][2], 0); // unused sub-band
    }

    #[test]
    fn gain_offset_values() {
        // Nothing programmed: nothing written (C `!comp_valid`,
        // `!offset_valid`).
        let w = gain_offset_writes(&GainEfuse::none(), &PhyCap::none(), CH_2G, 0x30, 0x30);
        assert_eq!(w, GainOffsetWrites::default());

        let mut e = GainEfuse::none();
        e.offset_valid = true;
        e.offset[0][GAIN_OFFSET_2G_OFDM] = 2;
        e.offset[1][GAIN_OFFSET_2G_OFDM] = -1;
        e.offset[0][GAIN_OFFSET_2G_CCK] = 1;
        let mut c = PhyCap::none();
        c.comp_valid = true;
        c.comp[0][0] = -2;
        c.comp[1][0] = 3;
        let w = gain_offset_writes(&e, &c, CH_2G, 0x10, 0x20);
        // comp << 2
        assert_eq!(w.comp, Some([(-8i8) as u8 as u32, 12]));
        // offset_a = -2, offset_b = 1: -((o << 2) + (0x10 >> 2))
        assert_eq!(w.rssi_ofst, Some([4, (-8i8) as u8 as u32]));
        // (offset_ofdm << 4) + base = -32 + 16 / -32 + 32
        assert_eq!(w.rpl_bias, Some([(-16i8) as u8 as u32, 0]));
        // (offset_cck << 3) + (base >> 1) = -8 + 8
        assert_eq!(w.cck_rpl, Some(0));
        // 5 GHz: no CCK word, 5 GHz offsets (0 here) and comp of that band.
        let w = gain_offset_writes(&e, &c, CH_5G_BAND_1, 0x10, 0x20);
        assert_eq!(w.cck_rpl, None);
        assert_eq!(w.comp, Some([0, 0]));
        assert_eq!(w.rpl_bias, Some([0x10, 0x20]));
        // Clamping: offset -8 -> offset_ofdm 8 -> 128 + 100 > S8_MAX.
        e.offset[0][GAIN_OFFSET_5G_LOW] = -8;
        let w = gain_offset_writes(&e, &c, CH_5G_BAND_1, 100, 100);
        assert_eq!(w.rpl_bias, Some([127, 127]));
    }
}
