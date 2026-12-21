// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852B RF-calibration inputs that do not come from a register
//! (2026-12-20, host-tested, BOARD-UNVERIFIED): the TSSI part of the logical
//! efuse map and the thermal-meter power-track tables.
//!
//! Pure leaf (no I/O, no allocation).  Mounted as a `#[path]` child of
//! `rtw8852b_rfk.rs`, so the host test crate that mounts the parent gets it
//! with no mount of its own.
//!
//! Sources (torvalds/linux master fetched 2026-12-16; Copyright(c)
//! 2019-2022 Realtek Corporation, GPL-2.0 OR BSD-3-Clause, used here under
//! GPL-2.0):
//!  * `struct rtw8852bx_efuse` / `struct rtw8852bx_tssi_offset`
//!    (rtw8852b_common.h) and `rtw8852bx_efuse_parsing_tssi`
//!    (rtw8852b_common.c:182);
//!  * `rtw89_build_txpwr_trk_tbl_from_elm` (fw.c:1324) and
//!    `enum rtw89_fw_txpwr_trk_type` (fw.h);
//!  * `rtw89_8852b_trk_cfg` and its `_txpwr_track_delta_swingidx_*` arrays
//!    (rtw8852b_table.c:14601), the built-in table `_tssi_set_tmeter_tbl`
//!    falls back to when the firmware file carries no PWR_TRK element.

/// core.h group counts.
pub const TSSI_CCK_CH_GROUP_NUM: usize = 6;
pub const TSSI_MCS_2G_CH_GROUP_NUM: usize = 5;
pub const TSSI_MCS_5G_CH_GROUP_NUM: usize = 14;
pub const TSSI_MCS_CH_GROUP_NUM: usize = TSSI_MCS_2G_CH_GROUP_NUM + TSSI_MCS_5G_CH_GROUP_NUM;
pub const TSSI_TRIM_CH_GROUP_NUM: usize = 8;

// `struct rtw8852bx_efuse` offsets in the logical map.  `rsvd[0x210]`, then
// `path_a_tssi` (cck[6], bw40[5], rsvd[7], bw40_1s_5g[14] = 32 bytes),
// `rsvd1[10]`, `path_b_tssi`; the thermal bytes follow `country_code[2]`
// (0x2CB) and `rsvd7[3]`.  Cross-check: the same struct puts `xtal_k` at
// 0x2B9 and `rfe_type` at 0x2CA, the values `rtw8852b_fw.rs` already uses.
pub const EFUSE_PATH_A_TSSI_OFFSET: usize = 0x210;
pub const EFUSE_PATH_B_TSSI_OFFSET: usize = 0x23A;
pub const EFUSE_PATH_A_THERM_OFFSET: usize = 0x2D0;
pub const EFUSE_PATH_B_THERM_OFFSET: usize = 0x2D1;
/// Offsets inside `struct rtw8852bx_tssi_offset`.
const TSSI_OFS_CCK: usize = 0;
const TSSI_OFS_BW40: usize = TSSI_OFS_CCK + TSSI_CCK_CH_GROUP_NUM;
const TSSI_OFS_BW40_5G: usize = TSSI_OFS_BW40 + TSSI_MCS_2G_CH_GROUP_NUM + 7;

/// The efuse values the RF calibration reads (`struct rtw89_tssi_info`
/// members filled by `rtw8852bx_efuse_parsing_tssi`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RfkEfuse {
    /// `tssi->thermal[path]`: the thermal-meter reading at calibration time.
    /// 0xff = not programmed; `_tssi_set_tmeter_tbl` then uses 32 and a
    /// zero offset table.
    pub thermal: [u8; 2],
    /// `tssi->tssi_cck[path][group]` (signed DE, 1..2 / 3..5 / 6..8 / 9..11 /
    /// 12..13 / 14).
    pub tssi_cck: [[i8; TSSI_CCK_CH_GROUP_NUM]; 2],
    /// `tssi->tssi_mcs[path][group]`: 5 groups for 2.4 GHz, then 14 for
    /// 5 GHz.
    pub tssi_mcs: [[i8; TSSI_MCS_CH_GROUP_NUM]; 2],
    /// `tssi->tssi_trim[path][group]`: from the PHY-capability block of
    /// the physical eFuse (`rtw8852bx_phycap_parsing_tssi`), not from the
    /// logical map - `parse` leaves it 0 and the chip probe
    /// (`wifi_rtl8852be.rs`) fills it.  0 = not programmed.
    pub tssi_trim: [[i8; TSSI_TRIM_CH_GROUP_NUM]; 2],
}

impl RfkEfuse {
    /// A blank map: Linux fills the logical map with 0xff before decoding
    /// (`rtw89_dump_logical_efuse_map`), and `rtw8852bx_efuse_parsing_tssi`
    /// copies the bytes as they are, so every DE is 0xff = -1 and the
    /// thermal is the "not programmed" 0xff.
    pub const UNPROGRAMMED: RfkEfuse = RfkEfuse {
        thermal: [0xff; 2],
        tssi_cck: [[-1; TSSI_CCK_CH_GROUP_NUM]; 2],
        tssi_mcs: [[-1; TSSI_MCS_CH_GROUP_NUM]; 2],
        tssi_trim: [[0; TSSI_TRIM_CH_GROUP_NUM]; 2],
    };

    /// `rtw8852bx_efuse_parsing_tssi` over the logical efuse map.  A byte
    /// the slice does not hold reads 0xff, the value an unprogrammed cell
    /// has in the logical map, so a short map gives the same result as a
    /// blank one for the missing part.  0xff is NOT special-cased for the
    /// DE bytes: Linux copies it as -1.
    pub fn parse(logical_map: &[u8]) -> RfkEfuse {
        let b = |off: usize| -> u8 { logical_map.get(off).copied().unwrap_or(0xff) };
        let mut e = RfkEfuse::UNPROGRAMMED;
        e.thermal = [b(EFUSE_PATH_A_THERM_OFFSET), b(EFUSE_PATH_B_THERM_OFFSET)];
        for (path, base) in [EFUSE_PATH_A_TSSI_OFFSET, EFUSE_PATH_B_TSSI_OFFSET]
            .into_iter()
            .enumerate()
        {
            for j in 0..TSSI_CCK_CH_GROUP_NUM {
                e.tssi_cck[path][j] = b(base + TSSI_OFS_CCK + j) as i8;
            }
            for j in 0..TSSI_MCS_2G_CH_GROUP_NUM {
                e.tssi_mcs[path][j] = b(base + TSSI_OFS_BW40 + j) as i8;
            }
            for j in 0..TSSI_MCS_5G_CH_GROUP_NUM {
                e.tssi_mcs[path][TSSI_MCS_2G_CH_GROUP_NUM + j] =
                    b(base + TSSI_OFS_BW40_5G + j) as i8;
            }
        }
        e
    }
}

impl Default for RfkEfuse {
    fn default() -> Self {
        Self::UNPROGRAMMED
    }
}

/// core.h `DELTA_SWINGIDX_SIZE`.
pub const DELTA_SWINGIDX_SIZE: usize = 30;

// enum rtw89_fw_txpwr_trk_type (bit numbers of the element's bitmap).
const TRK_TYPE_6GHZ_MAX: u32 = 3;
const TRK_TYPE_5GB_N: u32 = 4;
const TRK_TYPE_5GB_P: u32 = 5;
const TRK_TYPE_5GA_N: u32 = 6;
const TRK_TYPE_5GA_P: u32 = 7;
const TRK_TYPE_2GB_N: u32 = 8;
const TRK_TYPE_2GB_P: u32 = 9;
const TRK_TYPE_2GA_N: u32 = 10;
const TRK_TYPE_2GA_P: u32 = 11;
const TRK_TYPE_2GHZ_MAX: u32 = 15;
/// `RTW89_DEFAULT_NEEDED_FW_TXPWR_TRK_5GHZ | .._2GHZ`: the 8852B supports
/// 2.4 and 5 GHz, so types 4..=15 must all be present.
const TRK_NEEDED_BITMAP: u32 = 0x0000_FFF0;

/// Thermal power-track delta tables (`struct rtw89_fw_txpwr_track_cfg`, the
/// members `_tssi_set_tmeter_tbl` reads).  5 GHz rows are indexed by
/// sub-band: 0 = channels 36..64, 1 = 100..144, 2 = 149..177.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TxpwrTrack {
    pub d2ga_p: [i8; DELTA_SWINGIDX_SIZE],
    pub d2ga_n: [i8; DELTA_SWINGIDX_SIZE],
    pub d2gb_p: [i8; DELTA_SWINGIDX_SIZE],
    pub d2gb_n: [i8; DELTA_SWINGIDX_SIZE],
    pub d5ga_p: [[i8; DELTA_SWINGIDX_SIZE]; 3],
    pub d5ga_n: [[i8; DELTA_SWINGIDX_SIZE]; 3],
    pub d5gb_p: [[i8; DELTA_SWINGIDX_SIZE]; 3],
    pub d5gb_n: [[i8; DELTA_SWINGIDX_SIZE]; 3],
}

impl TxpwrTrack {
    /// `rtw89_8852b_trk_cfg` (rtw8852b_table.c), copied value for value.
    /// Used when the firmware file has no PWR_TRK element, as in Linux.
    #[rustfmt::skip]
    pub const DEFAULT: TxpwrTrack = TxpwrTrack {
        d2ga_p: [0, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 3, 3,
                 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 5, 5, 5],
        d2ga_n: [0; DELTA_SWINGIDX_SIZE],
        d2gb_p: [0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3,
                 3, 4, 4, 4, 4, 4, 5, 5, 5, 5, 5, 5, 6, 6],
        d2gb_n: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, -1, -1, -1,
                 -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -2, -2],
        d5ga_p: [
            [0, 1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4,
             4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7],
            [0, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 4, 5,
             5, 5, 5, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8, 9],
            [0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5, 5,
             5, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 9, 9, 9],
        ],
        d5ga_n: [
            [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2,
             2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4],
            [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2,
             2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3],
            [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2,
             2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3],
        ],
        d5gb_p: [
            [0, 1, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5,
             5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 8],
            [0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4,
             4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8],
            [0, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5,
             5, 5, 5, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8, 9],
        ],
        d5gb_n: [
            [0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4,
             4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8],
            [0, 1, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 5,
             5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 8],
            [0, 1, 1, 2, 2, 2, 3, 3, 4, 4, 4, 5, 5, 6, 6, 6, 7,
             7, 8, 8, 8, 9, 9, 10, 10, 10, 11, 11, 12, 12],
        ],
    };

    /// `rtw89_build_txpwr_trk_tbl_from_elm`: `prefix` is the element's
    /// 8-byte union head (`__le32 bitmap`, `__le32 rsvd`), `contents` the
    /// rows of `DELTA_SWINGIDX_SIZE` bytes after it (`Element::prefix` /
    /// `Element::body` of `rtw8852b_elm.rs`).  Rows are laid out in type
    /// order, 4 per 6 GHz type, 3 per 5 GHz type, 1 per 2.4 GHz type.
    /// `None` = the bitmap lacks a needed type (Linux `-ENOENT`) or a row
    /// runs past the element (Linux `-EFAULT`); the caller then keeps
    /// [`TxpwrTrack::DEFAULT`].  The `aid` check is the caller's (the
    /// element collector already selects by `hal->aid`).
    pub fn from_element(prefix: &[u8; 8], contents: &[u8]) -> Option<TxpwrTrack> {
        let mut bitmap = u32::from_le_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
        if bitmap & TRK_NEEDED_BITMAP != TRK_NEEDED_BITMAP {
            return None;
        }
        let mut t = TxpwrTrack::DEFAULT;
        let mut offset = 0usize;
        let mut ty = 0u32;
        while bitmap != 0 {
            if bitmap & 1 != 0 {
                let subband = if ty <= TRK_TYPE_6GHZ_MAX {
                    4
                } else if ty < TRK_TYPE_2GB_N {
                    3
                } else if ty <= TRK_TYPE_2GHZ_MAX {
                    1
                } else {
                    break;
                };
                let first = offset;
                offset += subband;
                // `if (offset * DELTA_SWINGIDX_SIZE > size) goto err;`
                if offset * DELTA_SWINGIDX_SIZE > contents.len() {
                    return None;
                }
                let row = |i: usize| -> [i8; DELTA_SWINGIDX_SIZE] {
                    let mut r = [0i8; DELTA_SWINGIDX_SIZE];
                    let s = (first + i) * DELTA_SWINGIDX_SIZE;
                    for (k, v) in r.iter_mut().enumerate() {
                        *v = contents[s + k] as i8;
                    }
                    r
                };
                let rows3 = || [row(0), row(1), row(2)];
                match ty {
                    TRK_TYPE_5GB_N => t.d5gb_n = rows3(),
                    TRK_TYPE_5GB_P => t.d5gb_p = rows3(),
                    TRK_TYPE_5GA_N => t.d5ga_n = rows3(),
                    TRK_TYPE_5GA_P => t.d5ga_p = rows3(),
                    TRK_TYPE_2GB_N => t.d2gb_n = row(0),
                    TRK_TYPE_2GB_P => t.d2gb_p = row(0),
                    TRK_TYPE_2GA_N => t.d2ga_n = row(0),
                    TRK_TYPE_2GA_P => t.d2ga_p = row(0),
                    // 6 GHz and the 2.4 GHz CCK tables: not read by the
                    // 8852B's `_tssi_set_tmeter_tbl`.
                    _ => {}
                }
            }
            ty += 1;
            bitmap >>= 1;
        }
        Some(t)
    }

    /// The four tables `_tssi_set_tmeter_tbl` selects for a central
    /// channel: `(up_a, down_a, up_b, down_b)`.  `switch (subband)`:
    /// default / 2G -> the 2.4 GHz rows, 5G_BAND_1 (36..64) -> row 0,
    /// BAND_3 (100..144) -> row 1, BAND_4 (149..177) -> row 2.
    #[allow(clippy::type_complexity)]
    pub fn select(
        &self,
        channel: u8,
    ) -> (
        &[i8; DELTA_SWINGIDX_SIZE],
        &[i8; DELTA_SWINGIDX_SIZE],
        &[i8; DELTA_SWINGIDX_SIZE],
        &[i8; DELTA_SWINGIDX_SIZE],
    ) {
        let i = match channel {
            36..=64 => 0,
            100..=144 => 1,
            149..=177 => 2,
            _ => return (&self.d2ga_p, &self.d2ga_n, &self.d2gb_p, &self.d2gb_n),
        };
        (
            &self.d5ga_p[i],
            &self.d5ga_n[i],
            &self.d5gb_p[i],
            &self.d5gb_n[i],
        )
    }
}

impl Default for TxpwrTrack {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The 64-entry thermal offset table of `_tssi_set_tmeter_tbl`: entries
/// 0..32 are `-down[0..]`, entries 63 down to 32 are `up[1..]`, each held
/// at the last table value once the table runs out.
pub fn thermal_offset_table(
    up: &[i8; DELTA_SWINGIDX_SIZE],
    down: &[i8; DELTA_SWINGIDX_SIZE],
) -> [i8; 64] {
    let mut thm_ofst = [0i8; 64];
    let mut i = 0usize;
    for o in thm_ofst.iter_mut().take(32) {
        *o = if i < DELTA_SWINGIDX_SIZE {
            let v = down[i];
            i += 1;
            v.wrapping_neg()
        } else {
            down[DELTA_SWINGIDX_SIZE - 1].wrapping_neg()
        };
    }
    let mut i = 1usize;
    for j in (32..64).rev() {
        thm_ofst[j] = if i < DELTA_SWINGIDX_SIZE {
            let v = up[i];
            i += 1;
            v
        } else {
            up[DELTA_SWINGIDX_SIZE - 1]
        };
    }
    thm_ofst
}

/// `RTW8852B_TSSI_GET_VAL(ptr, idx)`.  The C macro ORs `u8 __v = ptr[..]`
/// shifted by 8 * i: four table bytes, little-endian.
pub fn thermal_offset_word(tbl: &[i8; 64], idx: usize) -> u32 {
    u32::from_le_bytes([
        tbl[idx] as u8,
        tbl[idx + 1] as u8,
        tbl[idx + 2] as u8,
        tbl[idx + 3] as u8,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn efuse_blank_and_short_maps_are_unprogrammed() {
        assert_eq!(RfkEfuse::parse(&[]), RfkEfuse::UNPROGRAMMED);
        assert_eq!(RfkEfuse::parse(&[0xff; 0x600]), RfkEfuse::UNPROGRAMMED);
        assert_eq!(RfkEfuse::default().thermal, [0xff, 0xff]);
        // Cut inside path B: path A decoded, the rest reads 0xff.
        let mut m = [0u8; 0x240];
        m[0x210] = 5;
        let e = RfkEfuse::parse(&m);
        assert_eq!(e.tssi_cck[0][0], 5);
        assert_eq!(e.tssi_cck[1][0], 0);
        assert_eq!(e.tssi_mcs[1][18], -1);
        assert_eq!(e.thermal, [0xff, 0xff]);
    }

    #[test]
    fn efuse_fields_at_struct_offsets() {
        let mut m = [0xffu8; 0x600];
        // path A: cck 0x210..0x216, bw40 0x216..0x21b, 5g 0x222..0x230
        for j in 0..6 {
            m[0x210 + j] = 0x10 + j as u8;
        }
        for j in 0..5 {
            m[0x216 + j] = 0x20 + j as u8;
        }
        for j in 0..14 {
            m[0x222 + j] = 0xf0 + j as u8; // negative DE
        }
        // path B starts 10 bytes after path A's 32.
        m[0x23a] = 0x31;
        m[0x23a + 6] = 0x41;
        m[0x23a + 18] = 0x51;
        m[0x23a + 31] = 0x7f;
        m[0x2d0] = 0x22;
        m[0x2d1] = 0x24;
        let e = RfkEfuse::parse(&m);
        assert_eq!(e.tssi_cck[0], [0x10, 0x11, 0x12, 0x13, 0x14, 0x15]);
        assert_eq!(&e.tssi_mcs[0][..5], &[0x20, 0x21, 0x22, 0x23, 0x24]);
        assert_eq!(e.tssi_mcs[0][5], -16);
        assert_eq!(e.tssi_mcs[0][18], -3);
        assert_eq!(e.tssi_cck[1][0], 0x31);
        assert_eq!(e.tssi_mcs[1][0], 0x41);
        assert_eq!(e.tssi_mcs[1][5], 0x51);
        assert_eq!(e.tssi_mcs[1][18], 0x7f);
        assert_eq!(e.thermal, [0x22, 0x24]);
        assert_eq!(e.tssi_trim, [[0; 8]; 2]);
        // The reserved gap is not read.
        assert_eq!(e.tssi_cck[1][1], -1);
    }

    #[test]
    fn track_element_rows_in_type_order() {
        // types 4..=15: 4 x 3 rows (5 GHz) + 8 x 1 row (2.4 GHz) = 20 rows.
        let mut body = [0u8; 20 * DELTA_SWINGIDX_SIZE];
        for (r, chunk) in body.chunks_mut(DELTA_SWINGIDX_SIZE).enumerate() {
            chunk.fill(r as u8 + 1);
        }
        let mut prefix = [0u8; 8];
        prefix[..4].copy_from_slice(&0x0000_fff0u32.to_le_bytes());
        let t = TxpwrTrack::from_element(&prefix, &body).unwrap();
        assert_eq!(t.d5gb_n[0][0], 1);
        assert_eq!(t.d5gb_n[2][29], 3);
        assert_eq!(t.d5gb_p[0][0], 4);
        assert_eq!(t.d5ga_n[1][0], 8);
        assert_eq!(t.d5ga_p[2][0], 12);
        assert_eq!(t.d2gb_n[0], 13);
        assert_eq!(t.d2gb_p[0], 14);
        assert_eq!(t.d2ga_n[0], 15);
        assert_eq!(t.d2ga_p[0], 16);
        // One row short, or a needed type missing: refused.
        assert!(TxpwrTrack::from_element(&prefix, &body[..body.len() - 1]).is_none());
        prefix[..4].copy_from_slice(&0x0000_ffe0u32.to_le_bytes());
        assert!(TxpwrTrack::from_element(&prefix, &body).is_none());
        // With the four 6 GHz types too, every row moves 16 rows down.
        let mut big = [0u8; 36 * DELTA_SWINGIDX_SIZE];
        for (r, chunk) in big.chunks_mut(DELTA_SWINGIDX_SIZE).enumerate() {
            chunk.fill(r as u8 + 1);
        }
        prefix[..4].copy_from_slice(&0x0000_ffffu32.to_le_bytes());
        let t = TxpwrTrack::from_element(&prefix, &big).unwrap();
        assert_eq!(t.d5gb_n[0][0], 17);
        assert_eq!(t.d2ga_p[0], 32);
    }

    #[test]
    fn track_select_and_offset_table() {
        let t = TxpwrTrack::DEFAULT;
        let (up_a, down_a, up_b, down_b) = t.select(6);
        assert_eq!(up_a[29], 5);
        assert_eq!(down_a[29], 0);
        assert_eq!(up_b[29], 6);
        assert_eq!(down_b[29], -2);
        assert_eq!(t.select(36).0[29], 7);
        assert_eq!(t.select(100).0[29], 9);
        assert_eq!(t.select(165).3[29], 12);
        // Path B 2.4 GHz: entries 0..32 = -down[i], held at -down[29].
        let o = thermal_offset_table(up_b, down_b);
        assert_eq!(o[0], 0);
        assert_eq!(o[14], 1);
        assert_eq!(o[29], 2);
        assert_eq!(o[30], 2);
        assert_eq!(o[31], 2);
        // Entries 63 down to 32 = up[1..], held at up[29].
        assert_eq!(o[63], 1);
        assert_eq!(o[63 - 5], 2);
        assert_eq!(o[35], 6);
        assert_eq!(o[34], 6);
        assert_eq!(o[32], 6);
        // Little-endian packing of four entries.
        assert_eq!(thermal_offset_word(&o, 28), 0x0202_0202);
        assert_eq!(thermal_offset_word(&o, 60), 0x0101_0101);
        let mut n = [0i8; 64];
        n[4] = -1;
        n[7] = 0x12;
        assert_eq!(thermal_offset_word(&n, 4), 0x1200_00ff);
    }
}
