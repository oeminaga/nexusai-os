// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852B TX power by rate and by regulatory limit (2026-12-16, pure,
//! host-tested; BOARD-UNVERIFIED).
//!
//! Port of rtw89 (Linux master fetched 2026-12-16, Copyright(c) 2019-2022
//! Realtek Corporation, GPL-2.0 OR BSD-3-Clause):
//!  * fw.c `rtw89_fw_recognize_txpwr_from_elm` (which element serves the
//!    board's RFE type), `rtw89_fw_load_txpwr_byrate`,
//!    `rtw89_fw_load_txpwr_lmt_{2,5}ghz`, `..._lmt_ru_{2,5}ghz` with
//!    `rtw89_for_each_in_txpwr_conf` / `rtw89_txpwr_entcpy` /
//!    `__fw_txpwr_entry_acceptable`, `rtw89_recognize_regd_from_elm` /
//!    `rtw89_regd_entcpy`;
//!  * regd.c `rtw89_regd_map`, `rtw89_regd_find_reg_by_name`,
//!    `rtw89_regd_init_hint` (the eFuse country code picks the regulation;
//!    an unknown or blank code is worldwide "00") and core.h
//!    `rtw89_regd_get` (UK follows ETSI: PCIe without ACPI DSM);
//!  * phy.c `rtw89_phy_read_txpwr_byrate`, `rtw89_channel_to_idx`,
//!    `rtw89_phy_read_txpwr_limit{,_ru}` and the AX page builders
//!    `rtw89_phy_fill_txpwr_limit{,_ru}_{20,40,80}m_ax`,
//!    `rtw89_phy_set_txpwr_{byrate,offset,limit,limit_ru}_ax` (values only:
//!    the register writes are in `rtw8852b_phy::set_txpwr`).
//!
//! Units: tables hold dBm in rtw89's RF unit (factor 2: 0.25 dB steps);
//! the MAC registers take factor 1 (0.5 dB steps;
//! `rtw89_phy_txpwr_rf_to_mac` is `>> 1`).
//!
//! SIMPLIFIED (each marked at the site):
//!  * no SAR and no antenna-gain (DAG) tables: `rtw89_query_sar` with no
//!    SAR source returns `S8_MAX`, the DA limit tables are unused without
//!    ACPI — the same values Linux uses on such a board.
//!  * no 6 GHz and no 160 MHz pages (the station tunes 20/40/80 MHz).
//!  * the regulation comes from the eFuse country code only: a worldwide
//!    chip stays on "00" (Linux would follow cfg80211 / the AP's country
//!    element; there is no regulatory database here).
//!  * TX shape (`rtw8852bx_set_tx_shape`) and the SAR path difference
//!    (`set_txpwr_diff`, 0 without SAR/DAG) are not written.

use alloc::vec;
use alloc::vec::Vec;

// core.h enum rtw89_band
pub const BAND_2G: u8 = 0;
pub const BAND_5G: u8 = 1;
const BAND_NUM: usize = 3;
// enum rtw89_bandwidth
pub const BW_20: u8 = 0;
pub const BW_40: u8 = 1;
pub const BW_80: u8 = 2;
const BYR_BW_NUM: usize = 5; // RTW89_CHANNEL_WIDTH_320 + 1
const BW_2G_NUM: usize = 2; // RTW89_CHANNEL_WIDTH_40 + 1
const BW_5G_NUM: usize = 4; // RTW89_CHANNEL_WIDTH_160 + 1
                            // enum rtw89_rate_section
pub const RS_CCK: u8 = 0;
pub const RS_OFDM: u8 = 1;
pub const RS_MCS: u8 = 2;
pub const RS_HEDCM: u8 = 3;
pub const RS_OFFSET: u8 = 4;
const RS_LMT_NUM: usize = 3;
// enum rtw89_rate_num / nss / ofdma
const RATE_CCK_NUM: usize = 4;
const RATE_OFDM_NUM: usize = 8;
const RATE_HEDCM_NUM: usize = 4;
const RATE_MCS_NUM_AX: usize = 12;
const RATE_MCS_NUM: usize = 16; // __RTW89_RATE_MCS_NUM
const RATE_OFFSET_NUM: usize = 8; // __RTW89_RATE_OFFSET_NUM
const RATE_OFFSET_NUM_AX: usize = 5;
const NSS_NUM: usize = 4;
const NSS_HEDCM_NUM: usize = 2;
const OFDMA_NUM: usize = 2;
const NTX_NUM: usize = 2;
const BF_NUM: usize = 2;
const RU_NUM: usize = 8;
pub const RU26: u8 = 0;
pub const RU52: u8 = 1;
pub const RU106: u8 = 2;
const CH_2G_NUM: usize = 14;
const CH_5G_NUM: usize = 53;
/// RTL8852B `rf_path_num` (= max NSS and NTX of the pages).
const RF_PATH_NUM: u8 = 2;
/// `RTW89_TXPWR_LMT_PAGE_SIZE_AX` / `RTW89_TXPWR_LMT_RU_PAGE_SIZE_AX`.
pub const LMT_PAGE: usize = 40;
pub const LMT_RU_PAGE: usize = 24;
/// Words `rtw89_phy_set_txpwr_byrate_ax` writes for 2 NSS (CCK 4 + OFDM
/// 8 + MCS 12 + HEDCM 4 for NSS 1, MCS 12 + HEDCM 4 for NSS 2).
pub const BYRATE_WORDS: usize = 11;

// enum rtw89_regulation_type
pub const WW: u8 = 0;
pub const ETSI: u8 = 1;
pub const FCC: u8 = 2;
pub const MKK: u8 = 3;
pub const NA: u8 = 4;
pub const IC: u8 = 5;
pub const KCC: u8 = 6;
pub const ACMA: u8 = 7;
pub const NCC: u8 = 8;
pub const MEXICO: u8 = 9;
pub const CHILE: u8 = 10;
pub const UKRAINE: u8 = 11;
pub const CN: u8 = 12;
pub const QATAR: u8 = 13;
pub const UK: u8 = 14;
pub const THAILAND: u8 = 15;
pub const NZ: u8 = 16;
pub const BR: u8 = 17;
pub const AR: u8 = 18;
const REGD_NUM: usize = 19;
/// `rtw89_regd_string`.
pub const REGD_NAMES: [&str; REGD_NUM] = [
    "WW", "ETSI", "FCC", "MKK", "NA", "IC", "KCC", "ACMA", "NCC", "MEXICO", "CHILE", "UKRAINE",
    "CN", "QATAR", "UK", "THAILAND", "NZ", "BR", "AR",
];

// fw.h element ids
pub const ID_TXPWR_BYRATE: u32 = 9;
pub const ID_TXPWR_LMT_2GHZ: u32 = 10;
pub const ID_TXPWR_LMT_5GHZ: u32 = 11;
pub const ID_TXPWR_LMT_RU_2GHZ: u32 = 13;
pub const ID_TXPWR_LMT_RU_5GHZ: u32 = 14;
pub const ID_REGD: u32 = 20;
/// `RTW89_TXPWR_CONF_DFLT_RFE_TYPE`.
const DFLT_RFE_TYPE: u8 = 0;
/// `RTW89_REGD_MAX_COUNTRY_NUM`.
const REGD_MAX_COUNTRY_NUM: u32 = 255;

/// One country's regulation (`struct rtw89_regd`, function bitmap not kept).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Regd {
    pub alpha2: [u8; 2],
    /// TX power regulation for 2.4 / 5 / 6 GHz.
    pub rule: [u8; 3],
}

impl Regd {
    pub const fn new(alpha2: [u8; 2], rule: [u8; 3]) -> Self {
        Self { alpha2, rule }
    }
}

/// `rtw89_ww_regd`.
pub const WW_REGD: Regd = Regd::new(*b"00", [WW, WW, WW]);

/// `rtw89_regd_map` (regd.c, 242 countries): alpha2, then the TX power
/// regulation of 2.4 / 5 / 6 GHz.  Generated from regd.c (Linux master,
/// fetched 2026-12-16) by the port; order kept.
pub const REGD_MAP: [Regd; 242] = [
    Regd::new(*b"AR", [MEXICO, MEXICO, FCC]),
    Regd::new(*b"BO", [FCC, FCC, NA]),
    Regd::new(*b"BR", [FCC, FCC, FCC]),
    Regd::new(*b"CL", [CHILE, CHILE, CHILE]),
    Regd::new(*b"CO", [FCC, FCC, FCC]),
    Regd::new(*b"CR", [FCC, FCC, FCC]),
    Regd::new(*b"EC", [FCC, FCC, NA]),
    Regd::new(*b"SV", [FCC, FCC, FCC]),
    Regd::new(*b"GT", [FCC, FCC, FCC]),
    Regd::new(*b"HN", [FCC, FCC, FCC]),
    Regd::new(*b"MX", [MEXICO, MEXICO, FCC]),
    Regd::new(*b"NI", [FCC, FCC, NA]),
    Regd::new(*b"PA", [FCC, FCC, NA]),
    Regd::new(*b"PY", [FCC, FCC, FCC]),
    Regd::new(*b"PE", [FCC, FCC, FCC]),
    Regd::new(*b"US", [FCC, FCC, FCC]),
    Regd::new(*b"UY", [FCC, FCC, NA]),
    Regd::new(*b"VE", [FCC, FCC, NA]),
    Regd::new(*b"PR", [FCC, FCC, NA]),
    Regd::new(*b"DO", [FCC, FCC, FCC]),
    Regd::new(*b"AT", [ETSI, ETSI, ETSI]),
    Regd::new(*b"BE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CY", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"DK", [ETSI, ETSI, ETSI]),
    Regd::new(*b"EE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"FI", [ETSI, ETSI, ETSI]),
    Regd::new(*b"FR", [ETSI, ETSI, ETSI]),
    Regd::new(*b"DE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GR", [ETSI, ETSI, ETSI]),
    Regd::new(*b"HU", [ETSI, ETSI, ETSI]),
    Regd::new(*b"IS", [ETSI, ETSI, ETSI]),
    Regd::new(*b"IE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"IT", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LV", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LI", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LT", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LU", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MT", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MC", [ETSI, ETSI, ETSI]),
    Regd::new(*b"NL", [ETSI, ETSI, ETSI]),
    Regd::new(*b"NO", [ETSI, ETSI, ETSI]),
    Regd::new(*b"PL", [ETSI, ETSI, ETSI]),
    Regd::new(*b"PT", [ETSI, ETSI, ETSI]),
    Regd::new(*b"SK", [ETSI, ETSI, ETSI]),
    Regd::new(*b"SI", [ETSI, ETSI, ETSI]),
    Regd::new(*b"ES", [ETSI, ETSI, ETSI]),
    Regd::new(*b"SE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CH", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GB", [UK, UK, UK]),
    Regd::new(*b"AL", [ETSI, ETSI, NA]),
    Regd::new(*b"AZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"BH", [ETSI, ETSI, ETSI]),
    Regd::new(*b"BA", [ETSI, ETSI, NA]),
    Regd::new(*b"BG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"HR", [ETSI, ETSI, ETSI]),
    Regd::new(*b"EG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GH", [ETSI, ETSI, ETSI]),
    Regd::new(*b"IQ", [ETSI, ETSI, NA]),
    Regd::new(*b"IL", [ETSI, ETSI, ETSI]),
    Regd::new(*b"JO", [ETSI, ETSI, ETSI]),
    Regd::new(*b"KZ", [ETSI, ETSI, NA]),
    Regd::new(*b"KE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"KW", [ETSI, ETSI, ETSI]),
    Regd::new(*b"KG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LB", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LS", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MK", [ETSI, ETSI, NA]),
    Regd::new(*b"MA", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"NA", [ETSI, ETSI, ETSI]),
    Regd::new(*b"NG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"OM", [ETSI, ETSI, ETSI]),
    Regd::new(*b"QA", [QATAR, QATAR, QATAR]),
    Regd::new(*b"RO", [ETSI, ETSI, ETSI]),
    Regd::new(*b"RU", [ETSI, ETSI, NA]),
    Regd::new(*b"SA", [ETSI, ETSI, ETSI]),
    Regd::new(*b"SN", [ETSI, ETSI, NA]),
    Regd::new(*b"RS", [ETSI, ETSI, ETSI]),
    Regd::new(*b"ME", [ETSI, ETSI, NA]),
    Regd::new(*b"ZA", [ETSI, ETSI, ETSI]),
    Regd::new(*b"TR", [ETSI, ETSI, ETSI]),
    Regd::new(*b"UA", [UKRAINE, UKRAINE, UKRAINE]),
    Regd::new(*b"AE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"YE", [ETSI, ETSI, NA]),
    Regd::new(*b"ZW", [ETSI, ETSI, ETSI]),
    Regd::new(*b"BD", [ETSI, ETSI, ETSI]),
    Regd::new(*b"KH", [ETSI, ETSI, NA]),
    Regd::new(*b"CN", [CN, CN, CN]),
    Regd::new(*b"HK", [ETSI, ETSI, ETSI]),
    Regd::new(*b"IN", [ETSI, ETSI, NA]),
    Regd::new(*b"ID", [ETSI, ETSI, ETSI]),
    Regd::new(*b"KR", [KCC, KCC, KCC]),
    Regd::new(*b"MY", [ETSI, ETSI, ETSI]),
    Regd::new(*b"PK", [ETSI, ETSI, ETSI]),
    Regd::new(*b"PH", [ETSI, ETSI, ETSI]),
    Regd::new(*b"SG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LK", [ETSI, ETSI, NA]),
    Regd::new(*b"TW", [FCC, FCC, ETSI]),
    Regd::new(*b"TH", [THAILAND, THAILAND, THAILAND]),
    Regd::new(*b"VN", [ETSI, ETSI, ETSI]),
    Regd::new(*b"AU", [ACMA, ACMA, ACMA]),
    Regd::new(*b"NZ", [ACMA, ACMA, ACMA]),
    Regd::new(*b"PG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CA", [IC, IC, IC]),
    Regd::new(*b"JP", [MKK, MKK, MKK]),
    Regd::new(*b"JM", [FCC, FCC, FCC]),
    Regd::new(*b"AN", [FCC, FCC, FCC]),
    Regd::new(*b"TT", [FCC, FCC, NA]),
    Regd::new(*b"TN", [ETSI, ETSI, ETSI]),
    Regd::new(*b"AF", [ETSI, ETSI, NA]),
    Regd::new(*b"DZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"AS", [FCC, FCC, NA]),
    Regd::new(*b"AD", [ETSI, ETSI, NA]),
    Regd::new(*b"AO", [ETSI, ETSI, NA]),
    Regd::new(*b"AI", [ETSI, ETSI, ETSI]),
    Regd::new(*b"AQ", [ETSI, ETSI, NA]),
    Regd::new(*b"AG", [FCC, FCC, FCC]),
    Regd::new(*b"AM", [ETSI, ETSI, ETSI]),
    Regd::new(*b"AW", [FCC, FCC, FCC]),
    Regd::new(*b"BS", [FCC, FCC, FCC]),
    Regd::new(*b"BB", [FCC, FCC, FCC]),
    Regd::new(*b"BY", [ETSI, ETSI, NA]),
    Regd::new(*b"BZ", [FCC, FCC, NA]),
    Regd::new(*b"BJ", [ETSI, ETSI, NA]),
    Regd::new(*b"BM", [FCC, FCC, FCC]),
    Regd::new(*b"BT", [ETSI, ETSI, NA]),
    Regd::new(*b"BW", [ETSI, ETSI, ETSI]),
    Regd::new(*b"BV", [ETSI, ETSI, NA]),
    Regd::new(*b"IO", [ETSI, ETSI, NA]),
    Regd::new(*b"VG", [FCC, FCC, FCC]),
    Regd::new(*b"BN", [ETSI, ETSI, NA]),
    Regd::new(*b"BF", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MM", [ETSI, ETSI, NA]),
    Regd::new(*b"BI", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CM", [ETSI, ETSI, NA]),
    Regd::new(*b"CV", [ETSI, ETSI, NA]),
    Regd::new(*b"KY", [FCC, FCC, FCC]),
    Regd::new(*b"CF", [ETSI, ETSI, NA]),
    Regd::new(*b"TD", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CX", [ACMA, ACMA, NA]),
    Regd::new(*b"CC", [ACMA, ACMA, NA]),
    Regd::new(*b"KM", [ETSI, ETSI, NA]),
    Regd::new(*b"CG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CD", [ETSI, ETSI, ETSI]),
    Regd::new(*b"CK", [ETSI, ETSI, NA]),
    Regd::new(*b"CI", [ETSI, ETSI, NA]),
    Regd::new(*b"DJ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"DM", [FCC, FCC, NA]),
    Regd::new(*b"GQ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"ER", [ETSI, ETSI, NA]),
    Regd::new(*b"ET", [ETSI, ETSI, NA]),
    Regd::new(*b"FK", [ETSI, ETSI, NA]),
    Regd::new(*b"FO", [ETSI, ETSI, NA]),
    Regd::new(*b"FJ", [FCC, FCC, NA]),
    Regd::new(*b"GF", [ETSI, ETSI, NA]),
    Regd::new(*b"PF", [ETSI, ETSI, NA]),
    Regd::new(*b"TF", [ETSI, ETSI, NA]),
    Regd::new(*b"GA", [ETSI, ETSI, NA]),
    Regd::new(*b"GM", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GE", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GI", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GL", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GD", [FCC, FCC, FCC]),
    Regd::new(*b"GP", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GU", [FCC, FCC, FCC]),
    Regd::new(*b"GG", [ETSI, ETSI, NA]),
    Regd::new(*b"GN", [ETSI, ETSI, ETSI]),
    Regd::new(*b"GW", [ETSI, ETSI, NA]),
    Regd::new(*b"GY", [FCC, FCC, NA]),
    Regd::new(*b"HT", [FCC, FCC, FCC]),
    Regd::new(*b"HM", [ACMA, ACMA, NA]),
    Regd::new(*b"VA", [ETSI, ETSI, NA]),
    Regd::new(*b"IM", [ETSI, ETSI, NA]),
    Regd::new(*b"JE", [ETSI, ETSI, NA]),
    Regd::new(*b"KI", [ETSI, ETSI, NA]),
    Regd::new(*b"XK", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LA", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LR", [ETSI, ETSI, ETSI]),
    Regd::new(*b"LY", [ETSI, ETSI, NA]),
    Regd::new(*b"MO", [ETSI, ETSI, NA]),
    Regd::new(*b"MG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MW", [ETSI, ETSI, NA]),
    Regd::new(*b"MV", [ETSI, ETSI, NA]),
    Regd::new(*b"ML", [ETSI, ETSI, NA]),
    Regd::new(*b"MH", [FCC, FCC, FCC]),
    Regd::new(*b"MQ", [ETSI, ETSI, NA]),
    Regd::new(*b"MR", [ETSI, ETSI, NA]),
    Regd::new(*b"MU", [ETSI, ETSI, ETSI]),
    Regd::new(*b"YT", [ETSI, ETSI, ETSI]),
    Regd::new(*b"FM", [FCC, FCC, FCC]),
    Regd::new(*b"MD", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MN", [ETSI, ETSI, ETSI]),
    Regd::new(*b"MS", [ETSI, ETSI, NA]),
    Regd::new(*b"NR", [ETSI, ETSI, NA]),
    Regd::new(*b"NP", [ETSI, ETSI, NA]),
    Regd::new(*b"NC", [ETSI, ETSI, NA]),
    Regd::new(*b"NE", [ETSI, ETSI, NA]),
    Regd::new(*b"NU", [ACMA, ACMA, NA]),
    Regd::new(*b"NF", [ACMA, ACMA, NA]),
    Regd::new(*b"MP", [FCC, FCC, FCC]),
    Regd::new(*b"PW", [FCC, FCC, FCC]),
    Regd::new(*b"RE", [ETSI, ETSI, NA]),
    Regd::new(*b"RW", [ETSI, ETSI, NA]),
    Regd::new(*b"SH", [ETSI, ETSI, NA]),
    Regd::new(*b"KN", [FCC, FCC, FCC]),
    Regd::new(*b"LC", [FCC, FCC, FCC]),
    Regd::new(*b"MF", [FCC, FCC, FCC]),
    Regd::new(*b"SX", [FCC, FCC, FCC]),
    Regd::new(*b"PM", [ETSI, ETSI, NA]),
    Regd::new(*b"VC", [FCC, FCC, NA]),
    Regd::new(*b"WS", [FCC, FCC, NA]),
    Regd::new(*b"SM", [ETSI, ETSI, NA]),
    Regd::new(*b"ST", [ETSI, ETSI, NA]),
    Regd::new(*b"SC", [FCC, FCC, NA]),
    Regd::new(*b"SL", [ETSI, ETSI, ETSI]),
    Regd::new(*b"SB", [ETSI, ETSI, NA]),
    Regd::new(*b"SO", [ETSI, ETSI, NA]),
    Regd::new(*b"GS", [ETSI, ETSI, NA]),
    Regd::new(*b"SR", [FCC, FCC, FCC]),
    Regd::new(*b"SJ", [ETSI, ETSI, NA]),
    Regd::new(*b"SZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"TJ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"TZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"TG", [ETSI, ETSI, ETSI]),
    Regd::new(*b"TK", [ACMA, ACMA, NA]),
    Regd::new(*b"TO", [ETSI, ETSI, NA]),
    Regd::new(*b"TM", [ETSI, ETSI, NA]),
    Regd::new(*b"TC", [ETSI, ETSI, NA]),
    Regd::new(*b"TV", [ETSI, NA, NA]),
    Regd::new(*b"UG", [ETSI, ETSI, NA]),
    Regd::new(*b"VI", [FCC, FCC, FCC]),
    Regd::new(*b"UZ", [ETSI, ETSI, ETSI]),
    Regd::new(*b"VU", [ETSI, ETSI, NA]),
    Regd::new(*b"WF", [ETSI, ETSI, NA]),
    Regd::new(*b"EH", [ETSI, ETSI, ETSI]),
    Regd::new(*b"ZM", [ETSI, ETSI, NA]),
    Regd::new(*b"CU", [ETSI, ETSI, NA]),
    Regd::new(*b"IR", [ETSI, ETSI, NA]),
    Regd::new(*b"SY", [ETSI, NA, NA]),
    Regd::new(*b"SD", [ETSI, ETSI, NA]),
    Regd::new(*b"PS", [ETSI, ETSI, NA]),
];

/// One element as `struct rtw89_txpwr_conf`: the entries, bounded to the
/// element body (Linux trusts `num_ents * ent_sz`; a hostile or truncated
/// file is cut here).
#[derive(Clone, Copy, Debug)]
pub struct Conf<'a> {
    pub rfe_type: u8,
    pub ent_sz: u8,
    pub data: &'a [u8],
}

impl<'a> Conf<'a> {
    /// From the 8-byte element prefix (`rsvd0, rsvd1, rfe_type, ent_sz,
    /// num_ents`) and the body.
    pub fn from_prefix(prefix: &[u8; 8], body: &'a [u8]) -> Self {
        let ent_sz = prefix[3];
        let num = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]) as usize;
        let n = if ent_sz == 0 {
            0
        } else {
            num.min(body.len() / usize::from(ent_sz))
        };
        Self {
            rfe_type: prefix[2],
            ent_sz,
            data: &body[..n * usize::from(ent_sz)],
        }
    }

    /// `rtw89_for_each_in_txpwr_conf` + `rtw89_txpwr_entcpy`: `entry`
    /// persists across iterations (only `min(N, ent_sz)` bytes are copied
    /// each time, as in the C), and an entry is offered only when
    /// `__fw_txpwr_entry_acceptable` (bytes past the known struct are 0).
    fn for_each<const N: usize>(&self, mut f: impl FnMut(&[u8; N])) {
        let sz = usize::from(self.ent_sz);
        if sz == 0 {
            return;
        }
        let mut e = [0u8; N];
        for cur in self.data.chunks_exact(sz) {
            let k = N.min(sz);
            e[..k].copy_from_slice(&cur[..k]);
            if N < sz && cur[N..].iter().any(|&b| b != 0) {
                continue;
            }
            f(&e);
        }
    }
}

/// Which element of `id` serves `rfe_type` (`rtw89_fw_recognize_txpwr_from_elm`):
/// the last one matching the RFE type, else a default-RFE one.
fn pick<'a>(
    elms: impl Iterator<Item = (u32, u16, [u8; 8], &'a [u8])>,
    id: u32,
    hal_aid: u16,
    rfe_type: u8,
) -> Option<Conf<'a>> {
    let mut conf: Option<Conf<'a>> = None;
    for (eid, aid, prefix, body) in elms {
        if eid != id || (aid != 0 && aid != hal_aid) {
            continue;
        }
        let c = Conf::from_prefix(&prefix, body);
        let take = c.rfe_type == rfe_type
            || (c.rfe_type == DFLT_RFE_TYPE
                && conf.is_none_or(|old| old.rfe_type == DFLT_RFE_TYPE));
        if take {
            conf = Some(c);
        }
    }
    conf
}

/// `struct rtw89_txpwr_byrate`.
#[derive(Clone, Copy, Debug)]
struct Byr {
    cck: [i8; RATE_CCK_NUM],
    ofdm: [i8; RATE_OFDM_NUM],
    mcs: [[[i8; RATE_MCS_NUM]; NSS_NUM]; OFDMA_NUM],
    hedcm: [[[i8; RATE_HEDCM_NUM]; NSS_HEDCM_NUM]; OFDMA_NUM],
    offset: [i8; RATE_OFFSET_NUM],
}

const BYR0: Byr = Byr {
    cck: [0; RATE_CCK_NUM],
    ofdm: [0; RATE_OFDM_NUM],
    mcs: [[[0; RATE_MCS_NUM]; NSS_NUM]; OFDMA_NUM],
    hedcm: [[[0; RATE_HEDCM_NUM]; NSS_HEDCM_NUM]; OFDMA_NUM],
    offset: [0; RATE_OFFSET_NUM],
};

/// `struct rtw89_rate_desc`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RateDesc {
    pub nss: u8,
    pub rs: u8,
    pub ofdma: u8,
    pub idx: u8,
}

impl Byr {
    /// `rtw89_phy_raw_byr_seek` (indices validated by the caller).
    fn seek(&mut self, d: &RateDesc) -> Option<&mut i8> {
        let (o, n, i) = (usize::from(d.ofdma), usize::from(d.nss), usize::from(d.idx));
        match d.rs {
            RS_CCK => self.cck.get_mut(i),
            RS_OFDM => self.ofdm.get_mut(i),
            RS_MCS => self.mcs.get_mut(o)?.get_mut(n)?.get_mut(i),
            RS_HEDCM => self.hedcm.get_mut(o)?.get_mut(n)?.get_mut(i),
            RS_OFFSET => self.offset.get_mut(i),
            _ => None,
        }
    }
    fn get(&self, d: &RateDesc) -> i8 {
        let mut c = *self;
        c.seek(d).map_or(0, |v| *v)
    }
}

/// Why the tables are not usable (the radio then keeps the fixed power).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxpwrError {
    /// No by-rate / limit element for this RFE type (id).
    Missing(u32),
}

/// The loaded tables (`rtwdev->byr`, `rfe_parms->rule_{2,5}ghz`) and the
/// regulation in force.
pub struct Tables {
    byr: Vec<Byr>,
    lmt2: Vec<i8>,
    lmt5: Vec<i8>,
    ru2: Vec<i8>,
    ru5: Vec<i8>,
    pub regd: Regd,
    /// The country came from the eFuse (`regulatory.programmed`).
    pub programmed: bool,
    /// The country map came from the firmware's REGD element.
    pub regd_from_fw: bool,
    /// UK limits follow ETSI (`txpwr_uk_follow_etsi`, PCIe without DSM).
    pub uk_follow_etsi: bool,
}

fn lmt_idx(dims: &[usize], ix: &[usize]) -> Option<usize> {
    let mut o = 0;
    for (d, i) in dims.iter().zip(ix) {
        if i >= d {
            return None;
        }
        o = o * d + i;
    }
    Some(o)
}

const LMT2_DIMS: [usize; 6] = [BW_2G_NUM, NTX_NUM, RS_LMT_NUM, BF_NUM, REGD_NUM, CH_2G_NUM];
const LMT5_DIMS: [usize; 6] = [BW_5G_NUM, NTX_NUM, RS_LMT_NUM, BF_NUM, REGD_NUM, CH_5G_NUM];
const RU2_DIMS: [usize; 4] = [RU_NUM, NTX_NUM, REGD_NUM, CH_2G_NUM];
const RU5_DIMS: [usize; 4] = [RU_NUM, NTX_NUM, REGD_NUM, CH_5G_NUM];

fn dims_len(d: &[usize]) -> usize {
    d.iter().product()
}

/// `rtw89_fw_load_txpwr_lmt_{2,5}ghz`: entry `{bw, nt, rs, bf, regd,
/// ch_idx, v}`.
fn load_lmt(c: &Conf<'_>, dims: &[usize; 6]) -> Vec<i8> {
    let mut v = vec![0i8; dims_len(dims)];
    c.for_each::<7>(|e| {
        let ix = [e[0], e[1], e[2], e[3], e[4], e[5]].map(usize::from);
        if let Some(o) = lmt_idx(dims, &ix) {
            v[o] = e[6] as i8;
        }
    });
    v
}

/// `rtw89_fw_load_txpwr_lmt_ru_{2,5}ghz`: entry `{ru, nt, regd, ch_idx, v}`.
fn load_ru(c: &Conf<'_>, dims: &[usize; 4]) -> Vec<i8> {
    let mut v = vec![0i8; dims_len(dims)];
    c.for_each::<5>(|e| {
        let ix = [e[0], e[1], e[2], e[3]].map(usize::from);
        if let Some(o) = lmt_idx(dims, &ix) {
            v[o] = e[4] as i8;
        }
    });
    v
}

/// `fw_txpwr_byrate_entry_valid` + `rtw89_fw_load_txpwr_byrate`: entry
/// `{band, nss, rs, shf, len, data le32, bw, ofdma}`.
fn load_byrate(c: &Conf<'_>) -> Vec<Byr> {
    let mut byr = vec![BYR0; BAND_NUM * BYR_BW_NUM];
    c.for_each::<11>(|e| {
        let (band, nss, rs, shf, len) = (e[0], e[1], e[2], e[3], e[4]);
        let mut data = u32::from_le_bytes([e[5], e[6], e[7], e[8]]);
        let (bw, ofdma) = (e[9], e[10]);
        if usize::from(band) >= BAND_NUM || usize::from(bw) >= BYR_BW_NUM {
            return;
        }
        let end = usize::from(shf) + usize::from(len);
        let ok = match rs {
            RS_CCK => end <= RATE_CCK_NUM,
            RS_OFDM => end <= RATE_OFDM_NUM,
            RS_MCS => {
                end <= RATE_MCS_NUM && usize::from(nss) < NSS_NUM && usize::from(ofdma) < OFDMA_NUM
            }
            RS_HEDCM => {
                end <= RATE_HEDCM_NUM
                    && usize::from(nss) < NSS_HEDCM_NUM
                    && usize::from(ofdma) < OFDMA_NUM
            }
            RS_OFFSET => end <= RATE_OFFSET_NUM,
            _ => false,
        };
        if !ok {
            return;
        }
        let head = &mut byr[usize::from(band) * BYR_BW_NUM + usize::from(bw)];
        for i in 0..len {
            let d = RateDesc {
                nss,
                rs,
                ofdma,
                idx: shf + i,
            };
            if let Some(b) = head.seek(&d) {
                *b = (data & 0xff) as u8 as i8;
            }
            data >>= 8;
        }
    });
    byr
}

/// `rtw89_recognize_regd_from_elm` + `rtw89_regd_entcpy`: entry `{alpha2[2],
/// rule_2ghz, rule_5ghz, rule_6ghz, fmap le32}`, missing rules default to
/// NA, out-of-range rules become NA.  `None` = element ignored (too many
/// entries, or entries past the body).
pub fn parse_regd(prefix: &[u8; 8], body: &[u8]) -> Option<Vec<Regd>> {
    let ent_sz = usize::from(prefix[3]);
    let num = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    if num > REGD_MAX_COUNTRY_NUM || ent_sz == 0 {
        return None;
    }
    let data = body.get(..num as usize * ent_sz)?;
    let mut out = Vec::with_capacity(num as usize);
    for cur in data.chunks_exact(ent_sz) {
        let mut e = [0u8, 0, NA, NA, NA];
        let k = e.len().min(ent_sz);
        e[..k].copy_from_slice(&cur[..k]);
        let r = |v: u8| if usize::from(v) < REGD_NUM { v } else { NA };
        out.push(Regd::new([e[0], e[1]], [r(e[2]), r(e[3]), r(e[4])]));
    }
    Some(out)
}

/// `rtw89_channel_to_idx` (2.4 / 5 GHz).
pub fn channel_to_idx(ch: u8) -> u8 {
    match ch {
        1..=14 => ch - 1,
        36..=64 => (ch - 36) / 2,
        100..=144 => (ch - 100) / 2 + 15,
        149..=177 => (ch - 149) / 2 + 38,
        _ => 0,
    }
}

/// `rtw89_phy_txpwr_rf_to_mac` (8852B: factor rf 2, mac 1).
fn rf_to_mac(v: i8) -> i8 {
    v >> 1
}

/// `rtw89_phy_txpwr_dbm_to_mac(S8_MAX)` = the 2/5 GHz TPE constraint.
const CSTR_MAC: i8 = 63;
/// `rtw89_query_sar` with no SAR source (SIMPLIFIED: no SAR tables).
const SAR_MAC: i8 = i8::MAX;

impl Tables {
    /// Build from the firmware file's elements (`(id, aid, prefix, body)`,
    /// in file order) for `rfe_type`, with the eFuse `country` code.
    pub fn build<'a>(
        elms: impl Iterator<Item = (u32, u16, [u8; 8], &'a [u8])> + Clone,
        hal_aid: u16,
        rfe_type: u8,
        country: [u8; 2],
    ) -> Result<Self, TxpwrError> {
        let get = |id| pick(elms.clone(), id, hal_aid, rfe_type).ok_or(TxpwrError::Missing(id));
        let byr = load_byrate(&get(ID_TXPWR_BYRATE)?);
        let lmt2 = load_lmt(&get(ID_TXPWR_LMT_2GHZ)?, &LMT2_DIMS);
        let lmt5 = load_lmt(&get(ID_TXPWR_LMT_5GHZ)?, &LMT5_DIMS);
        let ru2 = load_ru(&get(ID_TXPWR_LMT_RU_2GHZ)?, &RU2_DIMS);
        let ru5 = load_ru(&get(ID_TXPWR_LMT_RU_5GHZ)?, &RU5_DIMS);
        // "regd element take the latter"
        let mut fw_map = None;
        for (id, _, prefix, body) in elms {
            if id == ID_REGD {
                if let Some(m) = parse_regd(&prefix, body) {
                    fw_map = Some(m);
                }
            }
        }
        let regd_from_fw = fw_map.is_some();
        let found = match &fw_map {
            Some(m) => m.iter().find(|r| r.alpha2 == country).copied(),
            None => REGD_MAP.iter().find(|r| r.alpha2 == country).copied(),
        };
        Ok(Self {
            byr,
            lmt2,
            lmt5,
            ru2,
            ru5,
            regd: found.unwrap_or(WW_REGD),
            programmed: found.is_some(),
            regd_from_fw,
            uk_follow_etsi: true,
        })
    }

    /// `rtw89_regd_get`.
    pub fn regd_get(&self, band: u8) -> u8 {
        let r = self.regd.rule[usize::from(band).min(2)];
        if self.uk_follow_etsi && r == UK {
            ETSI
        } else {
            r
        }
    }

    /// `rtw89_phy_read_txpwr_byrate` (MAC unit).
    pub fn read_byrate(&self, band: u8, bw: u8, d: &RateDesc) -> i8 {
        let band = if d.rs == RS_CCK { BAND_2G } else { band };
        let b =
            usize::from(band).min(BAND_NUM - 1) * BYR_BW_NUM + usize::from(bw).min(BYR_BW_NUM - 1);
        rf_to_mac(self.byr[b].get(d))
    }

    fn lmt_raw(&self, band: u8, bw: u8, ntx: u8, rs: u8, bf: u8, regd: u8, ch_idx: u8) -> i8 {
        let ix = [bw, ntx, rs, bf, regd, ch_idx].map(usize::from);
        let (v, d) = if band == BAND_2G {
            (&self.lmt2, &LMT2_DIMS)
        } else {
            (&self.lmt5, &LMT5_DIMS)
        };
        lmt_idx(d, &ix).map_or(0, |o| v[o])
    }

    /// `rtw89_phy_read_txpwr_limit` (MAC unit), 2.4 / 5 GHz.
    pub fn read_limit(&self, band: u8, bw: u8, ntx: u8, rs: u8, bf: u8, ch: u8) -> i8 {
        let max_bw = if band == BAND_2G {
            BW_2G_NUM
        } else {
            BW_5G_NUM
        };
        if usize::from(bw) >= max_bw {
            return 0;
        }
        let ch_idx = channel_to_idx(ch);
        let regd = self.regd_get(band);
        let mut lmt = self.lmt_raw(band, bw, ntx, rs, bf, regd, ch_idx);
        if lmt == 0 {
            lmt = self.lmt_raw(band, bw, ntx, rs, bf, WW, ch_idx);
        }
        // da_lmt = S8_MAX (no DAG), offset 0
        rf_to_mac(lmt).min(SAR_MAC).min(CSTR_MAC)
    }

    /// `rtw89_phy_read_txpwr_limit_ru` (MAC unit), 2.4 / 5 GHz.
    pub fn read_limit_ru(&self, band: u8, ru: u8, ntx: u8, ch: u8) -> i8 {
        let ch_idx = channel_to_idx(ch);
        let regd = self.regd_get(band);
        let (v, d) = if band == BAND_2G {
            (&self.ru2, &RU2_DIMS)
        } else {
            (&self.ru5, &RU5_DIMS)
        };
        let at = |r: u8| lmt_idx(d, &[ru, ntx, r, ch_idx].map(usize::from)).map_or(0, |o| v[o]);
        let mut lmt = at(regd);
        if lmt == 0 {
            lmt = at(WW);
        }
        rf_to_mac(lmt).min(SAR_MAC).min(CSTR_MAC)
    }

    /// `rtw89_phy_set_txpwr_byrate_ax` values: the words written from
    /// `R_AX_PWR_BY_RATE` on.
    pub fn byrate_words(&self, band: u8) -> [u32; BYRATE_WORDS] {
        const RS: [(u8, usize, u8); 4] = [
            (RS_CCK, RATE_CCK_NUM, 1),
            (RS_OFDM, RATE_OFDM_NUM, 1),
            (RS_MCS, RATE_MCS_NUM_AX, NSS_NUM as u8),
            (RS_HEDCM, RATE_HEDCM_NUM, NSS_HEDCM_NUM as u8),
        ];
        let mut out = [0u32; BYRATE_WORDS];
        let mut w = 0;
        for nss in 0..RF_PATH_NUM {
            for &(rs, n, nss_num) in &RS {
                if nss >= nss_num {
                    continue;
                }
                let mut v = [0i8; 4];
                for idx in 0..n {
                    let d = RateDesc {
                        nss,
                        rs,
                        ofdma: 0,
                        idx: idx as u8,
                    };
                    v[idx % 4] = self.read_byrate(band, 0, &d);
                    if (idx + 1) % 4 == 0 {
                        out[w] = pack4(v);
                        w += 1;
                    }
                }
            }
        }
        out
    }

    /// `rtw89_phy_set_txpwr_offset_ax` value for `R_AX_PWR_RATE_OFST_CTRL`
    /// bits 19:0.
    pub fn offset_value(&self, band: u8) -> u32 {
        let mut val = 0u32;
        for i in 0..RATE_OFFSET_NUM_AX {
            let d = RateDesc {
                nss: 0,
                rs: RS_OFFSET,
                ofdma: 0,
                idx: i as u8,
            };
            val |= (u32::from(self.read_byrate(band, 0, &d) as u8) & 0xF) << (4 * i);
        }
        val
    }

    /// `rtw89_phy_fill_txpwr_limit_ax` for 20/40/80 MHz: the 40-byte page
    /// of `struct rtw89_txpwr_limit_ax` (`cck_20m[2] cck_40m[2] ofdm[2]
    /// mcs_20m[8][2] mcs_40m[4][2] mcs_80m[2][2] mcs_160m[2] 40m_0p5[2]
    /// 40m_2p5[2]`).  `ch` is the centre channel.
    pub fn limit_page(&self, band: u8, bw: u8, ch: u8, pri: u8, ntx: u8) -> [i8; LMT_PAGE] {
        let mut p = [0i8; LMT_PAGE];
        let mut fill = |off: usize, bw: u8, rs: u8, c: u8| {
            for bf in 0..BF_NUM as u8 {
                p[off + usize::from(bf)] = self.read_limit(band, bw, ntx, rs, bf, c);
            }
        };
        const CCK20: usize = 0;
        const CCK40: usize = 2;
        const OFDM: usize = 4;
        const MCS20: usize = 6;
        const MCS40: usize = 22;
        const MCS80: usize = 30;
        const P0P5: usize = 36;
        // channel arithmetic as the C (u8; the chandef is validated)
        match bw {
            BW_20 => {
                fill(CCK20, BW_20, RS_CCK, ch);
                fill(CCK40, BW_40, RS_CCK, ch);
                fill(OFDM, BW_20, RS_OFDM, ch);
                fill(MCS20, BW_20, RS_MCS, ch);
            }
            BW_40 => {
                fill(CCK20, BW_20, RS_CCK, ch.wrapping_sub(2));
                fill(CCK40, BW_40, RS_CCK, ch);
                fill(OFDM, BW_20, RS_OFDM, pri);
                fill(MCS20, BW_20, RS_MCS, ch.wrapping_sub(2));
                fill(MCS20 + 2, BW_20, RS_MCS, ch.wrapping_add(2));
                fill(MCS40, BW_40, RS_MCS, ch);
            }
            BW_80 => {
                fill(OFDM, BW_20, RS_OFDM, pri);
                fill(MCS20, BW_20, RS_MCS, ch.wrapping_sub(6));
                fill(MCS20 + 2, BW_20, RS_MCS, ch.wrapping_sub(2));
                fill(MCS20 + 4, BW_20, RS_MCS, ch.wrapping_add(2));
                fill(MCS20 + 6, BW_20, RS_MCS, ch.wrapping_add(6));
                fill(MCS40, BW_40, RS_MCS, ch.wrapping_sub(4));
                fill(MCS40 + 2, BW_40, RS_MCS, ch.wrapping_add(4));
                fill(MCS80, BW_80, RS_MCS, ch);
                for bf in 0..BF_NUM as u8 {
                    let n = self.read_limit(band, BW_40, ntx, RS_MCS, bf, ch.wrapping_sub(4));
                    let q = self.read_limit(band, BW_40, ntx, RS_MCS, bf, ch.wrapping_add(4));
                    p[P0P5 + usize::from(bf)] = n.min(q);
                }
            }
            // SIMPLIFIED: no 160 MHz page (never tuned).
            _ => {}
        }
        p
    }

    /// `rtw89_phy_fill_txpwr_limit_ru_ax` for 20/40/80 MHz: `ru26[8]
    /// ru52[8] ru106[8]`.
    pub fn limit_ru_page(&self, band: u8, bw: u8, ch: u8, ntx: u8) -> [i8; LMT_RU_PAGE] {
        let mut p = [0i8; LMT_RU_PAGE];
        let ofst: &[i8] = match bw {
            BW_20 => &[0],
            BW_40 => &[-2, 2],
            BW_80 => &[-6, -2, 2, 6],
            _ => &[],
        };
        for (i, &o) in ofst.iter().enumerate() {
            let c = ch.wrapping_add_signed(o);
            for (k, ru) in [RU26, RU52, RU106].into_iter().enumerate() {
                p[k * 8 + i] = self.read_limit_ru(band, ru, ntx, c);
            }
        }
        p
    }

    /// The words written from `R_AX_PWR_LMT` (NTX 1 then 2) and from
    /// `R_AX_PWR_RU_LMT` (`rtw89_phy_set_txpwr_limit{,_ru}_ax`).
    pub fn limit_words(&self, band: u8, bw: u8, ch: u8, pri: u8) -> (Vec<u32>, Vec<u32>) {
        let mut lmt = Vec::new();
        let mut ru = Vec::new();
        for ntx in 0..RF_PATH_NUM {
            for c in self.limit_page(band, bw, ch, pri, ntx).chunks_exact(4) {
                lmt.push(pack4([c[0], c[1], c[2], c[3]]));
            }
            for c in self.limit_ru_page(band, bw, ch, ntx).chunks_exact(4) {
                ru.push(pack4([c[0], c[1], c[2], c[3]]));
            }
        }
        (lmt, ru)
    }

    /// The power MCS 0 / 1 SS / NTX 1 gets on a channel: min(by-rate,
    /// limit at the operating width), in 0.5 dB steps (MAC unit), for
    /// `wifi hw`.
    pub fn max_half_db(&self, band: u8, bw: u8, ch: u8, pri: u8) -> i8 {
        let d = RateDesc {
            nss: 0,
            rs: RS_MCS,
            ofdma: 0,
            idx: 0,
        };
        let byr = self.read_byrate(band, 0, &d);
        let lmt = match bw {
            BW_20 => self.read_limit(band, BW_20, 0, RS_MCS, 0, ch),
            BW_40 => self.read_limit(band, BW_40, 0, RS_MCS, 0, ch),
            BW_80 => self.read_limit(band, BW_80, 0, RS_MCS, 0, ch),
            _ => self.read_limit(band, BW_20, 0, RS_MCS, 0, pri),
        };
        byr.min(lmt)
    }
}

fn pack4(v: [i8; 4]) -> u32 {
    u32::from_le_bytes(v.map(|x| x as u8))
}
