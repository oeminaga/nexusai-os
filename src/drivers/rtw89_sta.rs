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
//! SIMPLIFIED (each marked at the site; reviewed 2026-12-20):
//!  * no user rate mask and no rate pattern.  Both come from
//!    `ieee80211_ops::set_bitrate_mask` (an operator forcing rates through
//!    nl80211); with none set `rtw89_phy_ra_mask_cfg` returns all ones and
//!    `rate_pattern->enable` is false, which is what this computes.  Not a
//!    difference in behaviour, only a missing knob.
//!  * no ER (`rtwsta_link->er_cap`): rtw89 sets it only from a 6 GHz /
//!    HE ER SU beacon report, a mode this station never joins in.
//!  * CSI (beamformee report rate control): `ra_assoc` keeps `csi = false`
//!    because a host test outside this file pins its bytes; `ra_assoc_csi`
//!    is the full `rtw89_phy_ra_assoc` and is what the radio sends.
//!  * RSSI: until 2026-12-20 the radio passed `rssi_scale` (dB above
//!    -110 dBm) where rtw89 passes a RAW value (0.5 dB steps), so the RA
//!    floor table and the initial rate level saw half the signal.  The
//!    radio now passes `rssi_raw`, and keeps rtw89's EWMA (`RssiEwma`) of
//!    the PHY status RSSI of frames addressed to it for the periodic
//!    `ra_update`.  At association the EWMA is seeded from the beacon RSSI
//!    the station logic supplies (rtw89 has PPDU samples by then).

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
    /// `csi` argument of `rtw89_fw_h2c_ra` plus the fields
    /// `rtw89_phy_ra_sta_update` fills for it (phy.c:494-502): the rate
    /// the firmware sends beamforming reports at.  All zero = `csi` false.
    pub csi: bool,
    pub ra_csi_rate_en: bool,
    pub fixed_csi_rate_en: bool,
    pub cr_tbl_sel: bool,
    pub band_num: u8,
    pub csi_bw: u8,
    pub csi_gi_ltf: u8,
    pub csi_mcs_ss_idx: u8,
    pub csi_mode: u8,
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

/// dB above -110 dBm (0..110).  NOT rtw89's raw RSSI: `ra_sta_update` /
/// `ra_assoc` take the raw value (`rssi_raw`), and passing this one halves
/// the signal they see (the bug of the first port).  Kept only because a
/// host test outside this file (`tests/kernel_unit_tests.rs`,
/// `rtw89_ra_mask_and_h2c`) calls it; the driver no longer does.
pub fn rssi_scale(dbm: i8) -> u8 {
    (i16::from(dbm) + 110).clamp(0, 110) as u8
}

/// A signal in dBm as rtw89's raw RSSI: the inverse of
/// `RTW89_RSSI_RAW_TO_DBM` (core.h:61, `(raw >> RSSI_FACTOR) - MAX_RSSI`
/// with factor 1 and MAX_RSSI 110), i.e. 0.5 dB steps above -110 dBm.
/// This is the scale of `ewma_rssi_read(&rtwsta_link->avg_rssi)` that
/// `rtw89_phy_ra_sta_update` (phy.c:333) and `rtw89_phy_ra_assoc`
/// (phy.c:736) read.
pub fn rssi_raw(dbm: i8) -> u8 {
    ((i16::from(dbm) + 110).clamp(0, 110) * 2) as u8
}

/// `DECLARE_EWMA(rssi, 10, 16)` (core.h:4649) over raw RSSI samples:
/// 10 fractional bits, each new sample weighs 1/16.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RssiEwma {
    internal: u32,
}

impl RssiEwma {
    pub const fn new() -> Self {
        RssiEwma { internal: 0 }
    }
    /// `ewma_rssi_add`: the first sample initialises the average.
    pub fn add(&mut self, raw: u8) {
        let v = u32::from(raw) << 10;
        self.internal = if self.internal == 0 {
            v
        } else {
            (self.internal * 15 + v) / 16
        };
    }
    /// `ewma_rssi_read`.
    pub fn read(&self) -> u8 {
        (self.internal >> 10) as u8
    }
    pub fn is_set(&self) -> bool {
        self.internal != 0
    }
    pub fn reset(&mut self) {
        self.internal = 0;
    }
}

/// `rtw89_core_get_mgmt_rate` (core.c): CCK 1 Mb/s on 2.4 GHz, OFDM 6 Mb/s
/// on 5 GHz, plus the index of the lowest BASIC rate of the BSS once a
/// station entry exists (`basic` = the peer's rate set with the basic bit,
/// `None` before that).  rtw89's `IEEE80211_TX_CTL_NO_CCK_RATE` / P2P case
/// does not occur here.
pub fn mgmt_rate(is_2g: bool, basic: Option<&[u8]>) -> u16 {
    let lowest = if is_2g { HW_RATE_CCK1 } else { HW_RATE_OFDM6 } as u16;
    let Some(rates) = basic else {
        return lowest;
    };
    let mut only_basic = [0u8; 16];
    let mut n = 0;
    for &r in rates {
        if r & 0x80 != 0 && n < only_basic.len() {
            only_basic[n] = r;
            n += 1;
        }
    }
    let m = supp_rates(&only_basic[..n], is_2g);
    if m == 0 {
        lowest
    } else {
        lowest + m.trailing_zeros() as u16
    }
}

/// `rtw89_core_get_data_rate` (core.c): the lowest retry rate of a data
/// frame = the band's lowest rate plus the index of the peer's lowest
/// SUPPORTED rate.
pub fn data_lowest_rate(is_2g: bool, rates: &[u8]) -> u16 {
    let lowest = if is_2g { HW_RATE_CCK1 } else { HW_RATE_OFDM6 } as u16;
    let m = supp_rates(rates, is_2g);
    if m == 0 {
        lowest
    } else {
        lowest + m.trailing_zeros() as u16
    }
}

// ieee80211.h beamformer capability bits (the peer SENDS sounding frames).
const VHT_CAP_SU_BEAMFORMER_CAPABLE: u32 = 0x0000_0800;
const VHT_CAP_MU_BEAMFORMER_CAPABLE: u32 = 0x0008_0000;
const VHT_CAP_SOUNDING_DIMENSIONS_MASK: u32 = 0x0007_0000;
const HE_PHY_CAP3_SU_BEAMFORMER: u8 = 0x80;
const HE_PHY_CAP4_MU_BEAMFORMER: u8 = 0x02;
const HE_PHY_CAP5_NUM_SND_DIM_UNDER_80MHZ_MASK: u8 = 0x07;

/// `rtw89_sta_has_beamformer_cap` (core.h:9251).
pub fn has_beamformer_cap(peer: &PeerCaps) -> bool {
    peer.vht_cap.is_some_and(|v| {
        v.cap & (VHT_CAP_MU_BEAMFORMER_CAPABLE | VHT_CAP_SU_BEAMFORMER_CAPABLE) != 0
    }) || peer.he_cap.is_some_and(|h| {
        h.phy[3] & HE_PHY_CAP3_SU_BEAMFORMER != 0 || h.phy[4] & HE_PHY_CAP4_MU_BEAMFORMER != 0
    })
}

/// What `rtw89_mac_set_csi_para_reg_ax` and `rtw89_mac_csi_rrsc_ax` read
/// from the peer (mac.c): which PHY generations it has, and the LDPC /
/// STBC / sounding-dimension limits of the CSI report this station sends
/// back.  Plain values so `rtw8852b_mac` needs no element parser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BfPeer {
    pub ht: bool,
    pub vht: bool,
    pub he: bool,
    pub ldpc: bool,
    pub stbc: bool,
    pub sound_dim: u8,
}

/// `None` when the peer is no beamformer (rtw89 then leaves the beamformee
/// side alone: `rtw89_mac_bf_assoc_ax`).
pub fn bf_peer(peer: &PeerCaps) -> Option<BfPeer> {
    if !has_beamformer_cap(peer) {
        return None;
    }
    let (mut ldpc, mut stbc, mut dim) = (true, true, 3u8);
    if let Some(h) = peer.he_cap {
        if h.phy[3] & HE_PHY_CAP3_SU_BEAMFORMER != 0 || h.phy[4] & HE_PHY_CAP4_MU_BEAMFORMER != 0 {
            ldpc &= h.phy[1] & ht::HE_PHY_CAP1_LDPC_CODING_IN_PAYLOAD != 0;
            stbc &= h.phy[2] & ht::HE_PHY_CAP2_STBC_RX_UNDER_80MHZ != 0;
            dim = dim.min(h.phy[5] & HE_PHY_CAP5_NUM_SND_DIM_UNDER_80MHZ_MASK);
        }
    }
    if let Some(v) = peer.vht_cap {
        if v.cap & (VHT_CAP_MU_BEAMFORMER_CAPABLE | VHT_CAP_SU_BEAMFORMER_CAPABLE) != 0 {
            ldpc &= v.cap & ht::VHT_CAP_RXLDPC != 0;
            stbc &= v.cap & ht::VHT_CAP_RXSTBC_MASK != 0;
            dim = dim.min(((v.cap & VHT_CAP_SOUNDING_DIMENSIONS_MASK) >> 16) as u8);
        }
    }
    Some(BfPeer {
        ht: peer.ht_cap.is_some(),
        vht: peer.vht_cap.is_some(),
        he: peer.he_cap.is_some(),
        ldpc,
        stbc,
        sound_dim: dim,
    })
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
    // ra_mask &= rtw89_phy_ra_mask_cfg() = all ones: no operator bitrate
    // mask exists here (see the module doc, SIMPLIFIED).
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

/// Transmit on one spatial stream only (`wifi opt 1ss`, 2026-12-21): the
/// rate mask keeps the legacy rates and the first stream's HT/VHT/HE
/// rates (bits 0..24, `RA_MASK_*_1SS` = 12 bits from bit 12) and
/// `ss_num` drops to 0.  Linux has no such limit; on by default here
/// (`wifi opt 1ss`) because `wifi txtest` on the 5 Plus heard every one-stream rate and no
/// two-stream MCS 15 frame, while the firmware started data at
/// HE-MCS 9 NSS 2.
pub fn limit_one_stream(ra: &mut RaInfo) {
    ra.ra_mask &= (1u64 << 24) - 1;
    ra.ss_num = 0;
}

/// Data frames handed to the chip at the firmware's own rate and not
/// reported back yet.  Not in rtw89.  Board 2026-12-27 (5 Plus, 5 GHz
/// 80 MHz): in every join the frames at a fixed legacy rate were
/// acknowledged within 50 ms, while no data frame at the firmware's rate was
/// ever reported, not even as failed; they sat in the chip for minutes, so
/// DHCP got no answer.  Why the chip holds them is OPEN.
pub struct TxWatch {
    since: [u64; 64],
    armed: u64,
}

/// A healthy frame is reported within its retries, well below 100 ms.
pub const TX_STALL_MS: u64 = 500;

impl TxWatch {
    pub const fn new() -> Self {
        TxWatch {
            since: [0; 64],
            armed: 0,
        }
    }
    /// Slot `slot` now holds a new frame; `fw_rate` = watch it.
    pub fn queued(&mut self, slot: usize, fw_rate: bool, now: u64) {
        let bit = 1u64 << (slot & 63);
        self.since[slot & 63] = now;
        if fw_rate {
            self.armed |= bit;
        } else {
            self.armed &= !bit;
        }
    }
    /// `busy` = slots without a release report.  True when a watched one
    /// has waited `TX_STALL_MS`.
    pub fn stalled(&mut self, busy: u64, now: u64) -> bool {
        self.armed &= busy;
        (0..64)
            .any(|i| self.armed & (1 << i) != 0 && now.saturating_sub(self.since[i]) >= TX_STALL_MS)
    }
}

/// The fixed data rate after a stall: OFDM 24 Mb/s, a mandatory rate, and
/// 6 Mb/s below -70 dBm (`rssi_raw` = 0.5 dB steps above -110 dBm).
pub fn stall_data_rate(rssi_raw: u8) -> u16 {
    if rssi_raw >= 80 {
        HW_RATE_OFDM6 as u16 + 4
    } else {
        HW_RATE_OFDM6 as u16
    }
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

/// The whole `rtw89_phy_ra_assoc`: `ra_assoc` plus the CSI block when the
/// peer is a beamformer (`csi = rtw89_sta_has_beamformer_cap`, phy.c:743
/// and :494-502).  `rssi` is raw (`rssi_raw` / `RssiEwma::read`).
pub fn ra_assoc_csi(peer: &PeerCaps, op: &OpChan, macid: u8, rssi: u8) -> RaInfo {
    let mut ra = ra_assoc(peer, op, macid, rssi);
    if has_beamformer_cap(peer) {
        ra.csi = true;
        ra.fixed_csi_rate_en = false;
        ra.ra_csi_rate_en = true;
        ra.cr_tbl_sel = false;
        ra.band_num = 0; // rtwvif_link->phy_idx
        ra.csi_bw = ra.bw_cap;
        ra.csi_gi_ltf = GILTF_LGI_4XHE32;
        ra.csi_mcs_ss_idx = 5;
        ra.csi_mode = if ra.mode_ctrl & RA_MODE_HE != 0 {
            RA_RPT_MODE_HE
        } else if ra.mode_ctrl & RA_MODE_VHT != 0 {
            RA_RPT_MODE_VHT
        } else if ra.mode_ctrl & RA_MODE_HT != 0 {
            RA_RPT_MODE_HT
        } else {
            RA_RPT_MODE_LEGACY
        };
    }
    ra
}

/// `rtw89_phy_ra_update_sta_link` with `IEEE80211_RC_SUPP_RATES_CHANGED`,
/// what the 2 s track work sends for every station (`rtw89_phy_ra_update`
/// -> `rtw89_phy_ra_update_sta_iter`, phy.c:717): the mask recomputed
/// against the current average RSSI, `upd_mask` set, no CSI.
pub fn ra_update(peer: &PeerCaps, op: &OpChan, macid: u8, rssi: u8) -> RaInfo {
    let mut ra = ra_sta_update(peer, op, macid, rssi);
    ra.upd_mask = true;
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
    let mut w2 = ((ra.ra_mask >> 32) as u32) & 0x7fff_ffff;
    let mut w3 = fp(u32::from(ra.fix_giltf_en), 1 << 11) | fp(u32::from(ra.fix_giltf), 0x7000);
    if ra.csi {
        // fw.c:6005-6013, RTW89_H2C_RA_W2_BFEE_CSI_CTL and the W3 CSI fields
        w2 |= 1 << 31;
        w3 |= fp(u32::from(ra.band_num), 0xff)
            | fp(u32::from(ra.ra_csi_rate_en), 1 << 8)
            | fp(u32::from(ra.fixed_csi_rate_en), 1 << 9)
            | fp(u32::from(ra.cr_tbl_sel), 1 << 10)
            | fp(u32::from(ra.csi_mcs_ss_idx), 0xff_0000)
            | fp(u32::from(ra.csi_mode), 0x300_0000)
            | fp(u32::from(ra.csi_gi_ltf), 0x1c00_0000)
            | fp(u32::from(ra.csi_bw), 0xe000_0000);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_watch_sees_only_firmware_rate_frames_that_wait() {
        let mut w = TxWatch::new();
        w.queued(0, false, 1000); // EAPOL at a fixed rate
        assert!(!w.stalled(0b1, 9000));
        w.queued(1, true, 1000);
        assert!(!w.stalled(0b11, 1000 + TX_STALL_MS - 1));
        assert!(w.stalled(0b11, 1000 + TX_STALL_MS));
        // Reported, then the slot is used again: its old age is gone.
        assert!(!w.stalled(0b01, 5000));
        w.queued(1, true, 5000);
        assert!(!w.stalled(0b11, 5100));
        // Reused by a fixed-rate frame between two looks.
        w.queued(1, false, 5200);
        assert!(!w.stalled(0b11, 9000));
        w.queued(63, true, 6000);
        assert!(w.stalled(1 << 63, 9000));
    }

    #[test]
    fn stall_rate_is_legacy_and_follows_the_signal() {
        assert_eq!(stall_data_rate(107), 8); // -56.5 dBm: 24 Mb/s
        assert_eq!(stall_data_rate(80), 8);
        assert_eq!(stall_data_rate(79), 4); // 6 Mb/s
        assert_eq!(stall_data_rate(0), 4);
    }

    #[test]
    fn rssi_scales_and_ewma() {
        // RTW89_RSSI_RAW_TO_DBM(raw) = (raw >> 1) - 110
        assert_eq!(rssi_raw(-40), 140);
        assert_eq!(rssi_raw(-110), 0);
        assert_eq!(rssi_raw(-127), 0);
        assert_eq!(rssi_raw(10), 220);
        assert_eq!(i16::from(rssi_raw(-67) >> 1) - 110, -67);
        // the old scale is half of it
        assert_eq!(rssi_scale(-40), 70);
        // rtw89_phy_ra_assoc thresholds on raw >> 1: -40 dBm -> 70 > 40
        let mut e = RssiEwma::new();
        assert!(!e.is_set());
        e.add(140);
        assert_eq!(e.read(), 140);
        // weight 1/16: 140 -> 100 moves by 2.5 per sample
        e.add(100);
        assert_eq!(e.read(), 137);
        for _ in 0..200 {
            e.add(100);
        }
        assert_eq!(e.read(), 100);
        e.reset();
        assert!(!e.is_set());
    }

    #[test]
    fn rssi_floor_uses_the_raw_scale() {
        // rtw89_phy_ra_mask_rssi: raw >> 1 against {30,44,48,52,56,60,100}
        // (+3 from ratr_state 0 up).  -40 dBm = raw 140 -> 70 -> level 6:
        // only the top of the legacy set is masked off.
        assert_eq!(ra_mask_rssi(rssi_raw(-40), 0), 0xffff_ffff_ffff_0f00);
        // -85 dBm = raw 50 -> 25 < 33 -> level 0: nothing masked
        assert_eq!(ra_mask_rssi(rssi_raw(-85), 0), u64::MAX);
        // -70 dBm = raw 80 -> 40 < 47 -> level 1
        assert_eq!(ra_mask_rssi(rssi_raw(-70), 0), 0xffff_ffff_ffff_fff0);
    }

    #[test]
    fn lowest_rates_follow_rtw89() {
        // 2.4 GHz AP, basic 1/2/5.5/11, plus 6..54
        let r = [0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24];
        assert_eq!(mgmt_rate(true, None), 0);
        assert_eq!(mgmt_rate(true, Some(&r)), 0);
        assert_eq!(data_lowest_rate(true, &r), 0);
        // 11g-only AP: basic 6/12/24 -> OFDM6 = hw rate 4
        let g = [0x8c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c];
        assert_eq!(mgmt_rate(true, Some(&g)), 4);
        assert_eq!(data_lowest_rate(true, &g), 4);
        // 5 GHz, basic 12/24 only, supports from 6: mgmt at 12 Mb/s (hw 6),
        // data retries down to 6 Mb/s (hw 4)
        let a = [0x0c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c];
        assert_eq!(mgmt_rate(false, Some(&a)), 6);
        assert_eq!(mgmt_rate(false, None), 4);
        assert_eq!(data_lowest_rate(false, &a), 4);
        // no basic rate marked: the band's lowest
        assert_eq!(mgmt_rate(false, Some(&[0x0c, 0x12])), 4);
    }

    #[test]
    fn ra_csi_words() {
        // RTW89_H2C_RA_W2_BFEE_CSI_CTL BIT(31); W3: BAND_NUM 7:0,
        // RA_CSI_RATE_EN 8, FIXED_CSI_RATE_EN 9, CR_TBL_SEL 10,
        // FIX_GILTF_EN 11, FIX_GILTF 14:12, FIXED_CSI_MCS_SS_IDX 23:16,
        // FIXED_CSI_MODE 25:24, FIXED_CSI_GI_LTF 28:26, FIXED_CSI_BW 31:29
        let ra = RaInfo {
            fix_giltf_en: true,
            fix_giltf: GILTF_2XHE08,
            csi: true,
            ra_csi_rate_en: true,
            csi_bw: 2,
            csi_mcs_ss_idx: 5,
            csi_mode: RA_RPT_MODE_HE,
            ..RaInfo::default()
        };
        let b = h2c_ra(&ra);
        let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(w(2), 1 << 31);
        assert_eq!(
            w(3),
            (1 << 8) | (1 << 11) | (3 << 12) | (5 << 16) | (3 << 24) | (2 << 29)
        );
        // without csi the words are the old ones
        let b = h2c_ra(&RaInfo { csi: false, ..ra });
        let w = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!((w(2), w(3)), (0, (1 << 11) | (3 << 12)));
    }

    #[test]
    fn beamformer_peer() {
        let mut p = PeerCaps::default();
        assert!(!has_beamformer_cap(&p) && bf_peer(&p).is_none());
        // VHT SU beamformer, 2 sounding dimensions (field 1), RX LDPC, no STBC
        p.vht_cap = Some(ht::VhtCap {
            cap: VHT_CAP_SU_BEAMFORMER_CAPABLE | (1 << 16) | ht::VHT_CAP_RXLDPC,
            rx_mcs: 0xfffa,
            tx_mcs: 0xfffa,
        });
        let b = bf_peer(&p).unwrap();
        assert_eq!(
            b,
            BfPeer {
                ht: false,
                vht: true,
                he: false,
                ldpc: true,
                stbc: false,
                sound_dim: 1
            }
        );
    }
}
