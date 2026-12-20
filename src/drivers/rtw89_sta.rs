// SPDX-License-Identifier: GPL-2.0-only
//! rtw89 per-station firmware commands for the RTL8852B (2026-12-16, pure,
//! host-tested; BOARD-UNVERIFIED).
//!
//! What rtw89 sends when a station associates (`rtw89_core_sta_link_assoc`
//! order: addr CAM, `rtw89_fw_h2c_assoc_cmac_tbl`, join info, CAM update,
//! `rtw89_phy_ra_assoc` -> `rtw89_fw_h2c_ra`) and when a Block Ack session
//! starts (`rtw89_fw_h2c_ba_cam`), plus the firmware's rate-adaptation
//! report (`rtw89_phy_c2h_ra_rpt`).  Ported from Linux rtw89 master
//! (2026-12): `phy.c` (`get_mcs_ra_mask`, `get_he_ra_mask`,
//! `rtw89_phy_ra_mask_rssi`, `rtw89_phy_ra_mask_recover`,
//! `rtw89_phy_ra_sta_update`, `rtw89_phy_ra_assoc`,
//! `__rtw89_phy_c2h_ra_rpt_iter` AX format), `fw.c`
//! (`rtw89_fw_h2c_ra` v0, `rtw89_fw_h2c_assoc_cmac_tbl` with
//! `H2C_FUNC_MAC_CCTLINFO_UD`, `__get_sta_he_pkt_padding`,
//! `rtw89_fw_h2c_ba_cam` `RTW89_BACAM_V0`), `fw.h` bit layouts.
//!
//! The station capabilities come from `wifi_ht::PeerCaps` (the AP's
//! association response, else its beacon) — what mac80211 puts in
//! `ieee80211_link_sta`.
//!
//! SIMPLIFIED (each marked at the site):
//!  * no user rate mask (`use_cfg_mask` false -> `rtw89_phy_ra_mask_cfg`
//!    returns all ones), no rate pattern, no ER, no CSI (beamformee report
//!    control in the RA command is left off: `csi = false`).
//!  * the RSSI used for the RA floor and the initial rate level is the
//!    beacon RSSI in dBm converted to rtw89's 0..110 scale (`rssi + 110`),
//!    not rtw89's EWMA of PPDU RSSI.

use super::wifi_ht::{self as ht, Bw, OpChan, PeerCaps, PhyMode};

// phy.h
pub const RA_MASK_CCK_RATES: u64 = 0xF;
pub const RA_MASK_OFDM_RATES: u64 = 0xFF0;
pub const RA_MASK_SUBCCK_RATES: u64 = 0x5;
pub const RA_MASK_SUBOFDM_RATES: u64 = 0x10;
const fn genmask(h: u32, l: u32) -> u64 {
    ((!0u64) >> (63 - h)) & !((1u64 << l) - 1)
}
pub const RA_MASK_HT_RATES: [u64; 4] = [
    genmask(19, 12),
    genmask(31, 24),
    genmask(43, 36),
    genmask(55, 48),
];
pub const RA_MASK_VHT_RATES: [u64; 4] = [
    genmask(21, 12),
    genmask(33, 24),
    genmask(45, 36),
    genmask(57, 48),
];
pub const RA_MASK_HE_RATES: [u64; 4] = [
    genmask(23, 12),
    genmask(35, 24),
    genmask(47, 36),
    genmask(59, 48),
];

// core.h enum rtw89_ra_mode
pub const RA_MODE_CCK: u8 = 1 << 0;
pub const RA_MODE_OFDM: u8 = 1 << 1;
pub const RA_MODE_HT: u8 = 1 << 2;
pub const RA_MODE_VHT: u8 = 1 << 3;
pub const RA_MODE_HE: u8 = 1 << 4;
// enum rtw89_gi_ltf
pub const GILTF_LGI_4XHE32: u8 = 0;
pub const GILTF_SGI_4XHE08: u8 = 1;
pub const GILTF_2XHE16: u8 = 2;
pub const GILTF_2XHE08: u8 = 3;
pub const GILTF_1XHE16: u8 = 4;
pub const GILTF_1XHE08: u8 = 5;
// enum rtw89_ra_report_mode
pub const RA_RPT_MODE_LEGACY: u8 = 0;
pub const RA_RPT_MODE_HT: u8 = 1;
pub const RA_RPT_MODE_VHT: u8 = 2;
pub const RA_RPT_MODE_HE: u8 = 3;

// fw.h classes / functions
pub const H2C_CAT_OUTSRC: u8 = 2;
pub const H2C_CL_OUTSRC_RA: u8 = 0x1;
pub const H2C_FUNC_OUTSRC_RA_MACIDCFG: u8 = 0x0;
pub const H2C_CAT_MAC: u8 = 1;
pub const H2C_CL_BA_CAM: u8 = 0xc;
pub const H2C_FUNC_MAC_BA_CAM: u8 = 0x0;
pub const C2H_CAT_OUTSRC: u8 = 2;
pub const PHY_C2H_CLASS_RA: u8 = 1;
pub const PHY_C2H_FUNC_STS_RPT: u8 = 0;
pub const H2C_CMC_TBL_LEN: usize = 68;
/// `RTW89_HW_RATE_CCK1` / `RTW89_HW_RATE_OFDM6`.
pub const HW_RATE_CCK1: u32 = 0x0;
pub const HW_RATE_OFDM6: u32 = 0x4;
/// 8852B `bacam_num`.
pub const BACAM_NUM: usize = 2;

/// `struct rtw89_ra_info` (AX subset).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RaInfo {
    pub mode_ctrl: u8,
    pub bw_cap: u8,
    pub macid: u8,
    pub dcm_cap: bool,
    pub er_cap: bool,
    pub init_rate_lv: u8,
    pub upd_all: bool,
    pub en_sgi: bool,
    pub ldpc_cap: bool,
    pub stbc_cap: bool,
    pub ss_num: u8,
    pub giltf: u8,
    pub upd_bw_nss_mask: bool,
    pub upd_mask: bool,
    pub ra_mask: u64,
    pub fix_giltf_en: bool,
    pub fix_giltf: u8,
    pub partial_bw_er: bool,
}

/// `get_mcs_ra_mask`.
pub fn get_mcs_ra_mask(mut mcs_map: u16, highest_mcs: u8, gap: u8) -> u64 {
    let mut m = 0u64;
    let mut nss = 12;
    for _ in 0..4 {
        let top = match mcs_map & 0x3 {
            2 => Some(highest_mcs),
            1 => Some(highest_mcs - gap),
            0 => Some(highest_mcs - gap * 2),
            _ => None,
        };
        if let Some(t) = top {
            m |= genmask(u32::from(t), 0) << nss;
        }
        mcs_map >>= 2;
        nss += 12;
    }
    m
}

/// `rtw89_phy_ra_mask_rssi` (`rssi` on rtw89's scale before `>> 1`).
pub fn ra_mask_rssi(rssi: u8, ratr_state: u8) -> u64 {
    let mut t: [u8; 7] = [30, 44, 48, 52, 56, 60, 100];
    let r = rssi >> 1;
    let mut lv = 0;
    for (i, th) in t.iter_mut().enumerate() {
        if i as u8 >= ratr_state {
            *th += 3;
        }
        if r < *th {
            lv = i;
            break;
        }
    }
    match lv {
        0 => 0xffff_ffff_ffff_ffff,
        1 => 0xffff_ffff_ffff_fff0,
        2 => 0xffff_ffff_ffff_efe0,
        3 => 0xffff_ffff_ffff_cfc0,
        4 => 0xffff_ffff_ffff_8f80,
        _ => 0xffff_ffff_ffff_0f00,
    }
}

/// `rtw89_phy_ra_mask_recover`.
pub fn ra_mask_recover(mut m: u64, bak: u64) -> u64 {
    let leg = RA_MASK_CCK_RATES | RA_MASK_OFDM_RATES;
    if m & !leg == 0 {
        m |= bak & !leg;
    }
    if m == 0 {
        m |= bak & leg;
    }
    m
}

/// mac80211 `supp_rates[band]` bitmap: index into the band's bitrate
/// table (rtw89 2.4 GHz: 1, 2, 5.5, 11, 6 ... 54 Mb/s; 5 GHz: 6 ... 54).
pub fn supp_rates(rates: &[u8], is_2g: bool) -> u32 {
    const G2: [u8; 12] = [2, 4, 11, 22, 12, 18, 24, 36, 48, 72, 96, 108];
    let tbl: &[u8] = if is_2g { &G2 } else { &G2[4..] };
    let mut m = 0u32;
    for &r in rates {
        if let Some(i) = tbl.iter().position(|&x| x == r & 0x7F) {
            m |= 1 << i;
        }
    }
    m
}

/// Beacon RSSI (dBm) on rtw89's RSSI scale (`RTW89_RSSI_RAW_TO_DBM`
/// inverse, 0..110).  SIMPLIFIED, see module doc.
pub fn rssi_scale(dbm: i8) -> u8 {
    (i16::from(dbm) + 110).clamp(0, 110) as u8
}

/// `rtw89_phy_ra_sta_update` (csi = false, no cfg mask, no rate pattern)
/// for the association `op` against the peer's capabilities.  `rssi` is
/// on rtw89's scale (`ewma_rssi_read`, i.e. before `>> RSSI_FACTOR`).
pub fn ra_sta_update(peer: &PeerCaps, op: &OpChan, macid: u8, rssi: u8) -> RaInfo {
    let mut ra = RaInfo::default();
    let mut mode = 0u8;
    let mut ra_mask = 0u64;
    let mut high: &[u64; 4] = &RA_MASK_HT_RATES;
    let mut stbc = false;
    let mut ldpc = false;
    let he = op.mode >= PhyMode::He && peer.he_cap.is_some();
    let vht = !he && op.mode >= PhyMode::Vht && peer.vht_cap.is_some();
    let htm = !he && !vht && op.mode >= PhyMode::Ht && peer.ht_cap.is_some();
    if he {
        let h = peer.he_cap.unwrap();
        mode |= RA_MODE_HE;
        // MCS11, MCS9, MCS7 (80 MHz map: no 160 here)
        ra_mask |= get_mcs_ra_mask(h.rx_mcs80, 11, 2);
        high = &RA_MASK_HE_RATES;
        stbc = h.phy[2] & ht::HE_PHY_CAP2_STBC_RX_UNDER_80MHZ != 0;
        ldpc = h.phy[1] & ht::HE_PHY_CAP1_LDPC_CODING_IN_PAYLOAD != 0;
        // rtw89_phy_ra_gi_ltf, no cfg mask, not 8852C
        ra.fix_giltf_en = true;
        ra.fix_giltf = GILTF_2XHE08;
    } else if vht {
        let v = peer.vht_cap.unwrap();
        mode |= RA_MODE_VHT;
        // MCS9 (non-20MHz), MCS8, MCS7
        ra_mask |= if op.bw == Bw::B20 {
            get_mcs_ra_mask(v.rx_mcs, 8, 1)
        } else {
            get_mcs_ra_mask(v.rx_mcs, 9, 1)
        };
        high = &RA_MASK_VHT_RATES;
        stbc = v.cap & ht::VHT_CAP_RXSTBC_MASK != 0;
        ldpc = v.cap & ht::VHT_CAP_RXLDPC != 0;
    } else if htm {
        let h = peer.ht_cap.unwrap();
        mode |= RA_MODE_HT;
        ra_mask |= u64::from(h.rx_mask[3]) << 48
            | u64::from(h.rx_mask[2]) << 36
            | u64::from(h.rx_mask[1]) << 24
            | u64::from(h.rx_mask[0]) << 12;
        high = &RA_MASK_HT_RATES;
        stbc = h.cap & ht::HT_CAP_RX_STBC != 0;
        ldpc = h.cap & ht::HT_CAP_LDPC_CODING != 0;
    }
    let is_2g = op.primary <= 14;
    let sr = supp_rates(peer.rates(), is_2g);
    if is_2g {
        ra_mask |= u64::from(sr);
        if sr & 0xf != 0 {
            mode |= RA_MODE_CCK;
        }
        if sr & 0xff0 != 0 {
            mode |= RA_MODE_OFDM;
        }
    } else {
        ra_mask |= u64::from(sr) << 4;
        mode |= RA_MODE_OFDM;
    }
    let bak = ra_mask;
    if mode >= RA_MODE_HT {
        let mut m = 0u64;
        for hm in high.iter().take(usize::from(ht::NSS)) {
            m |= hm;
        }
        if mode & RA_MODE_OFDM != 0 {
            m |= RA_MASK_SUBOFDM_RATES;
        }
        if mode & RA_MODE_CCK != 0 {
            m |= RA_MASK_SUBCCK_RATES;
        }
        ra_mask &= m;
    } else if mode & RA_MODE_OFDM != 0 {
        ra_mask &= RA_MASK_OFDM_RATES | RA_MASK_SUBCCK_RATES;
    }
    if mode != RA_MODE_CCK {
        ra_mask &= ra_mask_rssi(rssi, 0);
    }
    ra_mask = ra_mask_recover(ra_mask, bak);
    // ra_mask &= rtw89_phy_ra_mask_cfg() = all ones (SIMPLIFIED: no cfg).
    let sgi = match op.bw {
        Bw::B80 => peer
            .vht_cap
            .is_some_and(|v| v.cap & ht::VHT_CAP_SHORT_GI_80 != 0),
        Bw::B40 => peer.ht_cap.is_some_and(|h| h.cap & ht::HT_CAP_SGI_40 != 0),
        Bw::B20 => peer.ht_cap.is_some_and(|h| h.cap & ht::HT_CAP_SGI_20 != 0),
    };
    if peer
        .he_cap
        .is_some_and(|h| h.phy[3] & ht::HE_PHY_CAP3_DCM_MAX_CONST_RX_16_QAM != 0)
    {
        ra.dcm_cap = true;
    }
    ra.bw_cap = op.bw as u8;
    ra.mode_ctrl = mode;
    ra.macid = macid;
    ra.stbc_cap = stbc;
    ra.ldpc_cap = ldpc;
    ra.ss_num = peer.rx_nss().min(ht::NSS) - 1;
    ra.en_sgi = sgi;
    ra.ra_mask = ra_mask;
    ra.partial_bw_er = he
        && peer
            .he_cap
            .is_some_and(|h| h.phy[6] & ht::HE_PHY_CAP6_PARTIAL_BW_EXT_RANGE != 0);
    ra
}

/// `rtw89_phy_ra_assoc`: sta update + initial rate level from RSSI
/// (`rssi_scaled >> RSSI_FACTOR`, factor 1) + update-all.
pub fn ra_assoc(peer: &PeerCaps, op: &OpChan, macid: u8, rssi: u8) -> RaInfo {
    let mut ra = ra_sta_update(peer, op, macid, rssi);
    let r = rssi >> 1;
    ra.init_rate_lv = if r > 40 {
        1
    } else if r > 20 {
        2
    } else if r > 1 {
        3
    } else {
        0
    };
    ra.upd_all = true;
    ra
}

fn fp(v: u32, mask: u32) -> u32 {
    (v << mask.trailing_zeros()) & mask
}

/// `rtw89_fw_h2c_ra` (AX, struct rtw89_h2c_ra = 4 words, csi = false).
pub fn h2c_ra(ra: &RaInfo) -> [u8; 16] {
    let w0 = fp(u32::from(ra.mode_ctrl), 0x3e)
        | fp(u32::from(ra.bw_cap), 0xc0)
        | fp(u32::from(ra.macid), 0xff00)
        | fp(u32::from(ra.dcm_cap), 1 << 16)
        | fp(u32::from(ra.er_cap), 1 << 17)
        | fp(u32::from(ra.init_rate_lv), 0xc_0000)
        | fp(u32::from(ra.upd_all), 1 << 20)
        | fp(u32::from(ra.en_sgi), 1 << 21)
        | fp(u32::from(ra.ldpc_cap), 1 << 22)
        | fp(u32::from(ra.stbc_cap), 1 << 23)
        | fp(u32::from(ra.ss_num), 0x700_0000)
        | fp(u32::from(ra.giltf), 0x3800_0000)
        | fp(u32::from(ra.upd_bw_nss_mask), 1 << 30)
        | fp(u32::from(ra.upd_mask), 1 << 31);
    let w1 = ra.ra_mask as u32;
    let w2 = ((ra.ra_mask >> 32) as u32) & 0x7fff_ffff;
    let w3 = fp(u32::from(ra.fix_giltf_en), 1 << 11) | fp(u32::from(ra.fix_giltf), 0x7000);
    let mut b = [0u8; 16];
    for (i, w) in [w0, w1, w2, w3].iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    b
}

/// `__get_sta_he_pkt_padding` -> pads[20, 40, 80, 160, 80+80].
pub fn he_pkt_padding(h: &ht::HeCap) -> [u8; 5] {
    const PPET: u32 = 3;
    let mut pads = [0u8; 5];
    if h.phy[6] & ht::HE_PHY_CAP6_PPE_THRESHOLD_PRESENT == 0 {
        let pad = (h.phy[9] & ht::HE_PHY_CAP9_NOMINAL_PKT_PADDING_MASK) >> 6;
        return [pad; 5];
    }
    let ppe = &h.ppe[..usize::from(h.ppe_len)];
    let hdr = ppe.first().copied().unwrap_or(0);
    let ru_bitmap = (hdr & 0x78) >> 3;
    // nss = min(rx_nss, tx_nss) - 1 with the peer's NSS from its PPE header
    let nss = u32::from((hdr & 7).min(ht::NSS - 1));
    let mut n = 7 + (ru_bitmap.count_ones() * PPET * 2) * nss;
    for (i, pad) in pads.iter_mut().enumerate() {
        if ru_bitmap & (1 << i) == 0 {
            *pad = 1;
            continue;
        }
        let idx = (n >> 3) as usize;
        let mut sh = n & 7;
        n += PPET * 2;
        let lo = ppe.get(idx).copied().unwrap_or(0xff);
        let hi = ppe.get(idx + 1).copied().unwrap_or(0xff);
        let v = u16::from_le_bytes([lo, hi]);
        let ppe16 = (v >> sh) & 7;
        sh += PPET;
        let ppe8 = (v >> sh) & 7;
        *pad = if ppe16 != 7 && ppe8 == 7 {
            2 // RTW89_PE_DURATION_16
        } else if ppe8 != 7 {
            1 // RTW89_PE_DURATION_8
        } else {
            0
        };
    }
    pads
}

/// `rtw89_fw_h2c_assoc_cmac_tbl` (AX, `H2C_FUNC_MAC_CCTLINFO_UD`, station
/// on port `port`).
pub fn h2c_assoc_cmac_tbl(
    macid: u32,
    port: u32,
    is_2g: bool,
    peer: &PeerCaps,
    op: &OpChan,
) -> [u8; H2C_CMC_TBL_LEN] {
    let mut w = [0u32; 17];
    w[0] = fp(macid, 0x7f) | (1 << 7);
    let mut f = |k: usize, mask: u32, v: u32| {
        w[k] = (w[k] & !mask) | fp(v, mask);
        w[k + 8] |= mask;
    };
    let he = op.mode >= PhyMode::He && peer.he_cap.is_some();
    let pads = if he {
        he_pkt_padding(peer.he_cap.as_ref().unwrap())
    } else {
        [0; 5]
    };
    let lowest = if is_2g { HW_RATE_CCK1 } else { HW_RATE_OFDM6 };
    f(1, 1 << 25, 1); // DISRTSFB
    f(1, 1 << 26, 1); // DISDATAFB
    f(2, 0xf000_0000, lowest); // RTS_RTY_LOWEST_RATE
    f(2, 1 << 11, 0); // RTS_TXCNT_LMT_SEL
    f(3, 1 << 6, 0); // DATA_TXCNT_LMT_SEL
    f(7, 1 << 17, 1); // ULDL (station)
    f(5, 0x7, port); // MULTI_PORT_ID
    f(7, 0x30_0000, u32::from(pads[0])); // NOMINAL_PKT_PADDING
    f(7, 0xc0_0000, u32::from(pads[1])); // ..40
    f(7, 0xc000_0000, u32::from(pads[2])); // ..80
    f(8, 0x3000_0000, u32::from(pads[3])); // ..160
    f(6, 1 << 13, u32::from(he)); // BSR_QUEUE_SIZE_FORMAT
    let mut b = [0u8; H2C_CMC_TBL_LEN];
    for (i, v) in w.iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    b
}

/// Static BA CAM entries (`rtw89_core_acquire/release_sta_ba_entry`).
#[derive(Clone, Copy, Debug, Default)]
pub struct BaCam {
    tid: [Option<u8>; BACAM_NUM],
}

impl BaCam {
    pub fn acquire(&mut self, tid: u8) -> Option<u8> {
        if let Some(i) = self.tid.iter().position(|t| *t == Some(tid)) {
            return Some(i as u8);
        }
        let i = self.tid.iter().position(Option::is_none)?;
        self.tid[i] = Some(tid);
        Some(i as u8)
    }
    pub fn release(&mut self, tid: u8) -> Option<u8> {
        let i = self.tid.iter().position(|t| *t == Some(tid))?;
        self.tid[i] = None;
        Some(i as u8)
    }
    pub fn clear(&mut self) {
        self.tid = [None; BACAM_NUM];
    }
}

/// `rtw89_fw_h2c_ba_cam` (`RTW89_BACAM_V0`).  `None` for `valid` means a
/// release (only macid + entry).
pub fn h2c_ba_cam(macid: u8, entry: u8, valid: Option<(u8, u16, u16)>) -> [u8; 8] {
    let mut w0 = fp(u32::from(macid), 0xff00) | fp(u32::from(entry), 0xc);
    if let Some((tid, buf_size, ssn)) = valid {
        w0 |= 1 | fp(u32::from(tid), 0xf0);
        w0 |= fp(if buf_size > 64 { 4 } else { 0 }, 0xf_0000);
        w0 |= fp(1, 1 << 1) | fp(u32::from(ssn), 0xfff0_0000);
    }
    let mut b = [0u8; 8];
    b[0..4].copy_from_slice(&w0.to_le_bytes());
    b
}

/// Legacy rates in 100 kb/s by rtw89 hw rate index.
const LEGACY_100K: [u16; 12] = [10, 20, 55, 110, 60, 90, 120, 180, 240, 360, 480, 540];

/// The firmware's current TX rate (`__rtw89_phy_c2h_ra_rpt_iter`, AX).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TxRate {
    pub mode: u8,
    /// Legacy: hw rate index; HT: MCS index; VHT/HE: MCS.
    pub mcs: u8,
    pub nss: u8,
    pub bw: u8,
    pub giltf: u8,
}

/// Parse a C2H RA report (`struct rtw89_c2h_ra_rpt`, 8-byte C2H header
/// then w2, w3) for `macid`.
pub fn parse_ra_rpt(c2h: &[u8], macid: u8) -> Option<TxRate> {
    let w2 = u32::from_le_bytes(c2h.get(8..12)?.try_into().ok()?);
    let w3 = u32::from_le_bytes(c2h.get(12..16)?.try_into().ok()?);
    if (w2 & 0xffff) as u8 != macid || w2 & 0xffff > 0xff {
        return None;
    }
    let rate = (w3 & 0x7f) as u8;
    let mode = ((w3 >> 8) & 3) as u8;
    let giltf = ((w3 >> 10) & 7) as u8;
    let bw = ((w3 >> 13) & 3) as u8;
    let (mcs, nss) = match mode {
        RA_RPT_MODE_LEGACY => {
            // rtw89_legacy_rate_to_bitrate index (2G table 0..11)
            if usize::from(rate) >= LEGACY_100K.len() {
                return None;
            }
            (rate, 1)
        }
        // RTW89_RA_RATE_MASK_HT_MCS (not OLD_HT_RA_FORMAT)
        RA_RPT_MODE_HT => (rate & 0x1f, (rate & 0x1f) / 8 + 1),
        _ => (rate & 0xf, ((rate >> 4) & 7) + 1),
    };
    Some(TxRate {
        mode,
        mcs,
        nss,
        bw,
        giltf,
    })
}

impl TxRate {
    /// `HE-MCS 11 NSS 2 80 MHz GI 0.8` style text.
    pub fn describe(&self, out: &mut [u8]) -> usize {
        use core::fmt::Write;
        struct W<'a>(&'a mut [u8], usize);
        impl Write for W<'_> {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                let b = s.as_bytes();
                let n = b.len().min(self.0.len() - self.1);
                self.0[self.1..self.1 + n].copy_from_slice(&b[..n]);
                self.1 += n;
                Ok(())
            }
        }
        let mut w = W(out, 0);
        let bw = 20u32 << self.bw;
        let _ = match self.mode {
            RA_RPT_MODE_LEGACY => {
                let r = LEGACY_100K[usize::from(self.mcs) % LEGACY_100K.len()];
                write!(w, "{}.{} Mb/s", r / 10, r % 10)
            }
            RA_RPT_MODE_HT => write!(
                w,
                "HT-MCS {} {} MHz{}",
                self.mcs,
                bw,
                if self.giltf != 0 { " SGI" } else { "" }
            ),
            RA_RPT_MODE_VHT => write!(
                w,
                "VHT-MCS {} NSS {} {} MHz{}",
                self.mcs,
                self.nss,
                bw,
                if self.giltf != 0 { " SGI" } else { "" }
            ),
            _ => {
                let gi = match self.giltf {
                    GILTF_2XHE08 | GILTF_1XHE08 => "0.8",
                    GILTF_2XHE16 | GILTF_1XHE16 => "1.6",
                    _ => "3.2",
                };
                write!(
                    w,
                    "HE-MCS {} NSS {} {} MHz GI {}",
                    self.mcs, self.nss, bw, gi
                )
            }
        };
        w.1
    }
}
