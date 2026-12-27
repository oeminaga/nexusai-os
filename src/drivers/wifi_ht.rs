// SPDX-License-Identifier: GPL-2.0-only
//! HT / VHT / HE for the software station (2026-12-16, pure, host-tested in
//! `tests/kernel_unit_tests.rs`; BOARD-UNVERIFIED as part of the RTL8852BE
//! Wi-Fi path).
//!
//! - parsers for the AP's HT Capabilities / HT Operation (9.4.2.56/57),
//!   VHT Capabilities / Operation (9.4.2.158/159) and the HE Capabilities /
//!   Operation extension elements (802.11ax 9.4.2.248/249),
//! - operating-channel selection: the widest width both sides support,
//!   following mac80211 `ieee80211_determine_ap_chan` (`ieee80211_chandef_
//!   ht_oper`, `ieee80211_chandef_vht_oper`, HE operation's VHT info) and
//!   its downgrade on an unusable chandef,
//! - the station's own HT/VHT/HE capability elements for the association
//!   request: rtw89 `rtw89_init_ht_cap` / `rtw89_init_vht_cap` /
//!   `rtw89_init_he_cap` (RTL8852B: 2x2, 20/40/80 MHz, LDPC, SGI, STBC)
//!   adjusted per association like mac80211 `ieee80211_add_ht_ie`,
//!   `ieee80211_add_vht_ie` and `ieee80211_get_adjusted_he_cap`.
//!
//! SIMPLIFIED (each marked at the site):
//!  * maximum MPDU / A-MSDU: rtw89 advertises 11454-byte VHT MPDUs and
//!    7935-byte HT A-MSDUs; this port's RX buffers are bounded at 2400
//!    bytes, so it advertises the minimum (3895 / 3839) and no A-MSDU
//!    inside A-MPDU.
//!  * 160 / 80+80 MHz: the 8852B has no 160 MHz; an AP's 160 MHz BSS is
//!    joined on its 80 MHz half that holds the primary (as mac80211 does
//!    for a 80 MHz-limited station).
//!  * no 6 GHz, no EHT, no regulatory channel flags (`NO_HT40PLUS/MINUS`):
//!    the channel lists of `rtw8852b_phy::chan_valid` stand in for them.

pub const IE_HT_CAP: u8 = 45;
pub const IE_HT_OP: u8 = 61;
pub const IE_VHT_CAP: u8 = 191;
pub const IE_VHT_OP: u8 = 192;
pub const IE_EXTENSION: u8 = 255;
pub const EXT_HE_CAP: u8 = 35;
pub const EXT_HE_OP: u8 = 36;

// ieee80211-ht.h
pub const HT_CAP_LDPC_CODING: u16 = 0x0001;
pub const HT_CAP_SUP_WIDTH_20_40: u16 = 0x0002;
pub const HT_CAP_SM_PS: u16 = 0x000C;
pub const HT_CAP_SM_PS_SHIFT: u16 = 2;
pub const WLAN_HT_CAP_SM_PS_DISABLED: u16 = 3;
pub const HT_CAP_SGI_20: u16 = 0x0020;
pub const HT_CAP_SGI_40: u16 = 0x0040;
pub const HT_CAP_TX_STBC: u16 = 0x0080;
pub const HT_CAP_RX_STBC: u16 = 0x0300;
pub const HT_CAP_RX_STBC_SHIFT: u16 = 8;
pub const HT_CAP_MAX_AMSDU: u16 = 0x0800;
pub const HT_CAP_DSSSCCK40: u16 = 0x1000;
pub const HT_MAX_AMPDU_64K: u8 = 3;
pub const HT_MPDU_DENSITY_NONE: u8 = 0;
pub const HT_MCS_TX_DEFINED: u8 = 0x01;
pub const HT_PARAM_CHA_SEC_OFFSET: u8 = 0x03;
pub const HT_PARAM_CHA_SEC_ABOVE: u8 = 0x01;
pub const HT_PARAM_CHA_SEC_BELOW: u8 = 0x03;
/// HT Operation Information octet 1, bit 2, "STA Channel Width" (9.4.2.56):
/// 1 = any width of the Supported Channel Width Set, 0 = 20 MHz only.
/// (Linux `IEEE80211_HT_PARAM_CHAN_WIDTH_ANY`.)
pub const HT_PARAM_CHAN_WIDTH_ANY: u8 = 0x04;

// ieee80211-vht.h
pub const VHT_CAP_MAX_MPDU_LENGTH_3895: u32 = 0;
pub const VHT_CAP_MAX_MPDU_LENGTH_11454: u32 = 2;
pub const VHT_CAP_SUPP_CHAN_WIDTH_MASK: u32 = 0x0000_000C;
pub const VHT_CAP_RXLDPC: u32 = 0x0000_0010;
pub const VHT_CAP_SHORT_GI_80: u32 = 0x0000_0020;
pub const VHT_CAP_SHORT_GI_160: u32 = 0x0000_0040;
pub const VHT_CAP_TXSTBC: u32 = 0x0000_0080;
pub const VHT_CAP_RXSTBC_1: u32 = 0x0000_0100;
pub const VHT_CAP_RXSTBC_MASK: u32 = 0x0000_0700;
pub const VHT_CAP_SU_BEAMFORMER_CAPABLE: u32 = 0x0000_0800;
pub const VHT_CAP_SU_BEAMFORMEE_CAPABLE: u32 = 0x0000_1000;
pub const VHT_CAP_BEAMFORMEE_STS_SHIFT: u32 = 13;
pub const VHT_CAP_BEAMFORMEE_STS_MASK: u32 = 7 << VHT_CAP_BEAMFORMEE_STS_SHIFT;
pub const VHT_CAP_MU_BEAMFORMER_CAPABLE: u32 = 0x0008_0000;
pub const VHT_CAP_MU_BEAMFORMEE_CAPABLE: u32 = 0x0010_0000;
pub const VHT_CAP_HTC_VHT: u32 = 0x0040_0000;
pub const VHT_CAP_MAX_A_MPDU_LENGTH_EXPONENT_MASK: u32 = 0x0380_0000;
pub const VHT_MCS_SUPPORT_0_9: u16 = 2;
pub const VHT_MCS_NOT_SUPPORTED: u16 = 3;
pub const VHT_CHANWIDTH_USE_HT: u8 = 0;
pub const VHT_CHANWIDTH_80MHZ: u8 = 1;
pub const VHT_CHANWIDTH_160MHZ: u8 = 2;
pub const VHT_CHANWIDTH_80P80MHZ: u8 = 3;

// ieee80211-he.h
pub const HE_MAC_CAP0_HTC_HE: u8 = 0x01;
pub const HE_MAC_CAP1_TF_MAC_PAD_DUR_16US: u8 = 0x08;
pub const HE_MAC_CAP2_ALL_ACK: u8 = 0x02;
pub const HE_MAC_CAP2_BSR: u8 = 0x08;
pub const HE_MAC_CAP3_MAX_AMPDU_LEN_EXP_EXT_2: u8 = 0x10;
pub const HE_MAC_CAP4_OPS: u8 = 0x20;
pub const HE_MAC_CAP4_AMSDU_IN_AMPDU: u8 = 0x40;
pub const HE_MAC_CAP5_HT_VHT_TRIG_FRAME_RX: u8 = 0x80;
pub const HE_PHY_CAP0_CHANNEL_WIDTH_SET_40MHZ_IN_2G: u8 = 0x02;
pub const HE_PHY_CAP0_CHANNEL_WIDTH_SET_40MHZ_80MHZ_IN_5G: u8 = 0x04;
pub const HE_PHY_CAP0_CHANNEL_WIDTH_SET_160MHZ_IN_5G: u8 = 0x08;
pub const HE_PHY_CAP0_CHANNEL_WIDTH_SET_80PLUS80_MHZ_IN_5G: u8 = 0x10;
pub const HE_PHY_CAP1_DEVICE_CLASS_A: u8 = 0x10;
pub const HE_PHY_CAP1_LDPC_CODING_IN_PAYLOAD: u8 = 0x20;
pub const HE_PHY_CAP1_HE_LTF_AND_GI_FOR_HE_PPDUS_0_8US: u8 = 0x40;
pub const HE_PHY_CAP2_NDP_4X_LTF_AND_3_2US: u8 = 0x02;
pub const HE_PHY_CAP2_STBC_TX_UNDER_80MHZ: u8 = 0x04;
pub const HE_PHY_CAP2_STBC_RX_UNDER_80MHZ: u8 = 0x08;
pub const HE_PHY_CAP2_DOPPLER_TX: u8 = 0x10;
pub const HE_PHY_CAP3_DCM_MAX_CONST_TX_16_QAM: u8 = 0x03;
pub const HE_PHY_CAP3_DCM_MAX_TX_NSS_2: u8 = 0x04;
pub const HE_PHY_CAP3_DCM_MAX_CONST_RX_16_QAM: u8 = 0x18;
pub const HE_PHY_CAP4_SU_BEAMFORMEE: u8 = 0x01;
pub const HE_PHY_CAP4_BEAMFORMEE_MAX_STS_UNDER_80MHZ_4: u8 = 0x0c;
pub const HE_PHY_CAP5_NG16_SU_FEEDBACK: u8 = 0x40;
pub const HE_PHY_CAP5_NG16_MU_FEEDBACK: u8 = 0x80;
pub const HE_PHY_CAP6_CODEBOOK_SIZE_42_SU: u8 = 0x01;
pub const HE_PHY_CAP6_CODEBOOK_SIZE_75_MU: u8 = 0x02;
pub const HE_PHY_CAP6_TRIG_SU_BEAMFORMING_FB: u8 = 0x04;
pub const HE_PHY_CAP6_PARTIAL_BW_EXT_RANGE: u8 = 0x20;
pub const HE_PHY_CAP6_PPE_THRESHOLD_PRESENT: u8 = 0x80;
pub const HE_PHY_CAP7_POWER_BOOST_FACTOR_SUPP: u8 = 0x02;
pub const HE_PHY_CAP7_HE_SU_MU_PPDU_4XLTF_AND_08_US_GI: u8 = 0x04;
pub const HE_PHY_CAP7_MAX_NC_1: u8 = 0x08;
pub const HE_PHY_CAP8_HE_ER_SU_PPDU_4XLTF_AND_08_US_GI: u8 = 0x01;
pub const HE_PHY_CAP8_HE_ER_SU_1XLTF_AND_08_US_GI: u8 = 0x10;
pub const HE_PHY_CAP8_DCM_MAX_RU_242: u8 = 0x00;
pub const HE_PHY_CAP8_DCM_MAX_RU_484: u8 = 0x40;
pub const HE_PHY_CAP8_DCM_MAX_RU_996: u8 = 0x80;
pub const HE_PHY_CAP8_DCM_MAX_RU_MASK: u8 = 0xc0;
pub const HE_PHY_CAP9_LONGER_THAN_16_SIGB_OFDM_SYM: u8 = 0x01;
pub const HE_PHY_CAP9_TX_1024_QAM_LESS_THAN_242_TONE_RU: u8 = 0x04;
pub const HE_PHY_CAP9_RX_1024_QAM_LESS_THAN_242_TONE_RU: u8 = 0x08;
pub const HE_PHY_CAP9_RX_FULL_BW_SU_USING_MU_WITH_COMP_SIGB: u8 = 0x10;
pub const HE_PHY_CAP9_RX_FULL_BW_SU_USING_MU_WITH_NON_COMP_SIGB: u8 = 0x20;
pub const HE_PHY_CAP9_NOMINAL_PKT_PADDING_16US: u8 = 0x2;
pub const HE_PHY_CAP9_NOMINAL_PKT_PADDING_MASK: u8 = 0xc0;
pub const HE_MCS_SUPPORT_0_11: u16 = 2;
pub const HE_MCS_NOT_SUPPORTED: u16 = 3;
pub const HE_OPERATION_VHT_OPER_INFO: u32 = 0x0000_4000;
pub const HE_OPERATION_CO_HOSTED_BSS: u32 = 0x0000_8000;
pub const HE_OPERATION_6GHZ_OP_INFO: u32 = 0x0002_0000;

/// RTL8852B spatial streams (`hal->rx_nss` / `tx_nss`).
pub const NSS: u8 = 2;

/// Channel width (`enum rtw89_bandwidth` numbering: 20/40/80 = 0/1/2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Bw {
    #[default]
    B20 = 0,
    B40 = 1,
    B80 = 2,
}

impl Bw {
    pub fn mhz(self) -> u32 {
        20 << (self as u32)
    }
}

/// PHY mode of the association.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum PhyMode {
    #[default]
    Legacy,
    Ht,
    Vht,
    He,
}

impl PhyMode {
    pub fn name(self) -> &'static str {
        match self {
            PhyMode::Legacy => "legacy",
            PhyMode::Ht => "HT",
            PhyMode::Vht => "VHT",
            PhyMode::He => "HE",
        }
    }
}

/// HT Capabilities element body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HtCap {
    pub cap: u16,
    pub ampdu: u8,
    pub rx_mask: [u8; 10],
}

/// HT Operation element: primary channel and HT operation information
/// byte 1 (secondary channel offset, STA channel width).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HtOp {
    pub primary: u8,
    pub param: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VhtCap {
    pub cap: u32,
    pub rx_mcs: u16,
    pub tx_mcs: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VhtOp {
    pub width: u8,
    pub ccfs0: u8,
    pub ccfs1: u8,
}

/// Bytes of PPE thresholds kept (8 NSS x 4 RU x 6 bits + 7 bit header
/// fits 25 bytes; rtw89 reads at most the first NSS used).
pub const PPE_MAX: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeCap {
    pub mac: [u8; 6],
    pub phy: [u8; 11],
    pub rx_mcs80: u16,
    pub tx_mcs80: u16,
    pub ppe: [u8; PPE_MAX],
    pub ppe_len: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeOp {
    /// HE Operation Parameters (24 bits).
    pub params: u32,
    pub vht: Option<VhtOp>,
}

/// What a beacon / probe response / association response says about the
/// peer's HT/VHT/HE support and its legacy rate set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PeerCaps {
    pub ht_cap: Option<HtCap>,
    pub ht_op: Option<HtOp>,
    pub vht_cap: Option<VhtCap>,
    pub vht_op: Option<VhtOp>,
    pub he_cap: Option<HeCap>,
    pub he_op: Option<HeOp>,
    /// Supported + Extended Supported Rates, 500 kb/s units, basic bit kept.
    pub rates: [u8; 16],
    pub n_rates: u8,
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub fn parse_ht_cap(v: &[u8]) -> Option<HtCap> {
    if v.len() < 26 {
        return None;
    }
    let mut rx_mask = [0u8; 10];
    rx_mask.copy_from_slice(&v[3..13]);
    Some(HtCap {
        cap: le16(v, 0),
        ampdu: v[2],
        rx_mask,
    })
}

pub fn parse_ht_op(v: &[u8]) -> Option<HtOp> {
    if v.len() < 22 {
        return None;
    }
    Some(HtOp {
        primary: v[0],
        param: v[1],
    })
}

pub fn parse_vht_cap(v: &[u8]) -> Option<VhtCap> {
    if v.len() < 12 {
        return None;
    }
    Some(VhtCap {
        cap: u32::from_le_bytes([v[0], v[1], v[2], v[3]]),
        rx_mcs: le16(v, 4),
        tx_mcs: le16(v, 8),
    })
}

pub fn parse_vht_op(v: &[u8]) -> Option<VhtOp> {
    if v.len() < 5 {
        return None;
    }
    Some(VhtOp {
        width: v[0],
        ccfs0: v[1],
        ccfs1: v[2],
    })
}

/// `ieee80211_he_mcs_nss_size`.
pub fn he_mcs_nss_size(phy0: u8) -> usize {
    let mut n = 4;
    if phy0 & HE_PHY_CAP0_CHANNEL_WIDTH_SET_160MHZ_IN_5G != 0 {
        n += 4;
    }
    if phy0 & HE_PHY_CAP0_CHANNEL_WIDTH_SET_80PLUS80_MHZ_IN_5G != 0 {
        n += 4;
    }
    n
}

/// HE Capabilities extension element body (after the extension id).
pub fn parse_he_cap(v: &[u8]) -> Option<HeCap> {
    if v.len() < 17 {
        return None;
    }
    let mut mac = [0u8; 6];
    let mut phy = [0u8; 11];
    mac.copy_from_slice(&v[0..6]);
    phy.copy_from_slice(&v[6..17]);
    let n = he_mcs_nss_size(phy[0]);
    let m = v.get(17..17 + n)?;
    let mut ppe = [0u8; PPE_MAX];
    let rest = &v[17 + n..];
    let ppe_len = if phy[6] & HE_PHY_CAP6_PPE_THRESHOLD_PRESENT != 0 {
        let k = rest.len().min(PPE_MAX);
        ppe[..k].copy_from_slice(&rest[..k]);
        k as u8
    } else {
        0
    };
    Some(HeCap {
        mac,
        phy,
        rx_mcs80: le16(m, 0),
        tx_mcs80: le16(m, 2),
        ppe,
        ppe_len,
    })
}

/// HE Operation extension element body (after the extension id).
pub fn parse_he_op(v: &[u8]) -> Option<HeOp> {
    if v.len() < 6 {
        return None;
    }
    let params = u32::from(v[0]) | u32::from(v[1]) << 8 | u32::from(v[2]) << 16;
    // params(3) + BSS color(1) + basic HE-MCS and NSS set(2)
    let vht = if params & HE_OPERATION_VHT_OPER_INFO != 0 {
        let b = v.get(6..9)?;
        Some(VhtOp {
            width: b[0],
            ccfs0: b[1],
            ccfs1: b[2],
        })
    } else {
        None
    };
    Some(HeOp { params, vht })
}

impl PeerCaps {
    /// Walk the information elements of a beacon / probe response / assoc
    /// response body (after the fixed fields).  Bounded; a truncated
    /// element ends the walk.
    pub fn parse(mut ies: &[u8]) -> Self {
        let mut p = PeerCaps::default();
        while ies.len() >= 2 {
            let id = ies[0];
            let n = ies[1] as usize;
            let Some(v) = ies.get(2..2 + n) else { break };
            match id {
                1 | 50 => {
                    for &r in v {
                        if (p.n_rates as usize) < p.rates.len() {
                            p.rates[p.n_rates as usize] = r;
                            p.n_rates += 1;
                        }
                    }
                }
                IE_HT_CAP => p.ht_cap = parse_ht_cap(v),
                IE_HT_OP => p.ht_op = parse_ht_op(v),
                IE_VHT_CAP => p.vht_cap = parse_vht_cap(v),
                IE_VHT_OP => p.vht_op = parse_vht_op(v),
                IE_EXTENSION if !v.is_empty() => match v[0] {
                    EXT_HE_CAP => p.he_cap = parse_he_cap(&v[1..]),
                    EXT_HE_OP => p.he_op = parse_he_op(&v[1..]),
                    _ => {}
                },
                _ => {}
            }
            ies = &ies[2 + n..];
        }
        p
    }

    pub fn rates(&self) -> &[u8] {
        &self.rates[..self.n_rates as usize]
    }

    /// Number of spatial streams the peer receives (highest non-"not
    /// supported" stream in its HE / VHT map, else HT RX mask bytes).
    pub fn rx_nss(&self) -> u8 {
        fn from_map(m: u16) -> u8 {
            let mut n = 0;
            for i in 0..8 {
                if (m >> (2 * i)) & 3 != 3 {
                    n = i + 1;
                }
            }
            n
        }
        if let Some(h) = self.he_cap {
            return from_map(h.rx_mcs80).max(1);
        }
        if let Some(v) = self.vht_cap {
            return from_map(v.rx_mcs).max(1);
        }
        if let Some(h) = self.ht_cap {
            let n = h.rx_mask[..4].iter().take_while(|&&b| b != 0).count() as u8;
            return n.max(1);
        }
        1
    }
}

/// The operating channel of the association.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpChan {
    pub primary: u8,
    /// Centre channel (= primary at 20 MHz).
    pub center: u8,
    pub bw: Bw,
    pub mode: PhyMode,
}

impl OpChan {
    pub fn bw20(primary: u8, mode: PhyMode) -> Self {
        Self {
            primary,
            center: primary,
            bw: Bw::B20,
            mode,
        }
    }
}

/// 5 GHz 80 MHz blocks (centre channels) of the 2.4 / 5 GHz channel plan
/// this port tunes (36-64, 100-144, 149-161).
pub const CENTERS_80: [u8; 6] = [42, 58, 106, 122, 138, 155];

/// Is the (primary, centre, width) a chandef the station tunes?  Mirrors
/// `rtw8852b_phy::chan_valid` (the regulatory/channel-flag stand-in).
pub fn chandef_ok(primary: u8, center: u8, bw: Bw) -> bool {
    let p20 = |c: u8| {
        matches!(c, 1..=13)
            || matches!(c, 36 | 40 | 44 | 48 | 52 | 56 | 60 | 64)
            || (100..=144).contains(&c) && c % 4 == 0
            || matches!(c, 149 | 153 | 157 | 161 | 165)
    };
    if !p20(primary) {
        return false;
    }
    match bw {
        Bw::B20 => center == primary,
        Bw::B40 => {
            if center.abs_diff(primary) != 2 {
                return false;
            }
            if primary <= 14 {
                (3..=11).contains(&center)
            } else {
                // Checked: beacon-derived values (security review 2026-12-16).
                let Some(lo) = center.checked_sub(2) else {
                    return false;
                };
                let Some(hi) = lo.checked_add(4) else {
                    return false;
                };
                p20(lo) && p20(hi) && (lo / 4) % 2 == 1
            }
        }
        Bw::B80 => CENTERS_80.contains(&center) && primary.abs_diff(center) <= 6,
    }
}

/// `ieee80211_chandef_ht_oper`: the HT 40 MHz centre, if any.  `None`
/// also when the centre would leave the u8 channel range (the element
/// comes from an unauthenticated beacon).
pub fn ht_oper_center(op: &HtOp) -> Option<u8> {
    match op.param & HT_PARAM_CHA_SEC_OFFSET {
        HT_PARAM_CHA_SEC_ABOVE => op.primary.checked_add(2),
        HT_PARAM_CHA_SEC_BELOW => op.primary.checked_sub(2),
        _ => None,
    }
}

/// `ieee80211_chandef_vht_oper` limited to 80 MHz: the centre of the
/// 80 MHz segment that holds `primary`.  SIMPLIFIED: 160 / 80+80 BSSs are
/// joined on that 80 MHz segment.
pub fn vht_oper_center80(primary: u8, op: &VhtOp) -> Option<u8> {
    match op.width {
        VHT_CHANWIDTH_80MHZ | VHT_CHANWIDTH_80P80MHZ => {
            // New-style 160: ccfs0 is the 80 MHz segment of the primary,
            // ccfs1 the 160 centre; plain 80: ccfs1 = 0.
            Some(op.ccfs0)
        }
        VHT_CHANWIDTH_160MHZ => {
            // Deprecated signalling: ccfs0 is the 160 MHz centre.
            // Checked: ccfs0 comes from an unauthenticated beacon; 250 + 8
            // overflowed u8 (panic) before the 2026-12-16 security review.
            // `None` = no 80 MHz centre, the caller falls back to 40/20.
            if primary > op.ccfs0 {
                op.ccfs0.checked_add(8)
            } else {
                op.ccfs0.checked_sub(8)
            }
        }
        _ => None,
    }
}

/// Choose the operating channel: the widest width the AP operates and
/// the station supports (2.4 GHz: 40 MHz, 5 GHz: 80 MHz), falling back
/// one step at a time when a chandef is not usable (mac80211
/// `ieee80211_determine_ap_chan` + the `ieee80211_chandef_usable`
/// downgrade loop).  This is what the hardware and the AP allow; the
/// station joins with `select_for`, which adds its own 2.4 GHz policy.
pub fn select(primary: u8, p: &PeerCaps) -> OpChan {
    select_for(primary, p, true)
}

/// `select` with the station's 2.4 GHz policy: without `allow_2g_40` a
/// 2.4 GHz BSS is joined at 20 MHz whatever it offers.
///
/// Why (2026-12-20): a 40 MHz channel in 2.4 GHz covers two of the three
/// non-overlapping channels, and 11.15.3 / 11.15.12 allow it only to a
/// station that scans for overlapping BSSs (OBSS scan, 20/40 BSS
/// coexistence reports) and honours "40 MHz intolerant" neighbours.  This
/// station does neither, so it must not use the wide channel on its own
/// say; Linux marks the 2.4 GHz 40 MHz capability off unless those
/// requirements are met, and most client drivers ship 20 MHz there (my
/// memory of mac80211 / vendor defaults - no source on disk).  A 20 MHz
/// station in a 20/40 BSS is always legal.
///
/// Both forms respect HT Operation "STA Channel Width": an AP that keeps
/// its secondary channel offset but clears that bit has fallen back to
/// 20 MHz (the 20/40 coexistence mechanism itself) and is joined at
/// 20 MHz.  Until 2026-12-20 the secondary channel offset alone decided,
/// as mac80211 `ieee80211_chandef_ht_oper` does (from memory); the
/// standard's field definition is the stricter reading and costs nothing
/// against a correct AP.
pub fn select_for(primary: u8, p: &PeerCaps, allow_2g_40: bool) -> OpChan {
    let is_5g = primary > 14;
    let ht = p.ht_cap.is_some() && p.ht_op.is_some();
    let vht = ht
        && is_5g
        && p.vht_cap.is_some()
        && (p.vht_op.is_some() || p.he_op.and_then(|h| h.vht).is_some());
    // mac80211: HE needs HT, and on 5 GHz also VHT.
    let he = ht && p.he_cap.is_some() && p.he_op.is_some() && (!is_5g || vht);
    let mode = if he {
        PhyMode::He
    } else if vht {
        PhyMode::Vht
    } else if ht {
        PhyMode::Ht
    } else {
        PhyMode::Legacy
    };
    if !ht {
        return OpChan::bw20(primary, mode);
    }
    // mac80211 (`ieee80211_determine_ap_chan`): an HT Operation element
    // naming another primary channel than the one the BSS is on is not
    // trusted for the width; stay at 20 MHz.
    if p.ht_op.map(|o| o.primary) != Some(primary) {
        return OpChan::bw20(primary, mode);
    }
    // 20 MHz only: the AP says so, or the 2.4 GHz policy does.
    let wide = p
        .ht_op
        .is_some_and(|o| o.param & HT_PARAM_CHAN_WIDTH_ANY != 0)
        && (is_5g || allow_2g_40);
    if !wide {
        return OpChan::bw20(primary, mode);
    }
    let center40 = p.ht_op.as_ref().and_then(ht_oper_center);
    if vht {
        let vop = p.vht_op.or_else(|| p.he_op.and_then(|h| h.vht));
        if let Some(c) = vop.and_then(|o| vht_oper_center80(primary, &o)) {
            if chandef_ok(primary, c, Bw::B80) {
                return OpChan {
                    primary,
                    center: c,
                    bw: Bw::B80,
                    mode,
                };
            }
        }
    }
    if let Some(c) = center40 {
        if chandef_ok(primary, c, Bw::B40) {
            return OpChan {
                primary,
                center: c,
                bw: Bw::B40,
                mode,
            };
        }
    }
    OpChan::bw20(primary, mode)
}

/// `op` at 20 MHz when it is a wider 5 GHz channel (2026-12-27).
///
/// Why: on the 5 Plus a join on channel 44 at 80 MHz worked on one day and
/// on another sent no data frame at all, while frames at a fixed 20 MHz rate
/// on the same channel were acknowledged and 20 MHz on 2.4 GHz worked.  A
/// wide frame waits until the secondary channels are free as well; whether
/// that is what held them is not measured.  A 20 MHz station in a wider BSS
/// is legal, and the capability elements follow `bw`, so the AP sends 20 MHz.
/// VHT has no bit for "20 MHz only" (its elements promise 80 MHz): such a
/// BSS is joined as HT.
pub fn narrow_5g(op: OpChan) -> OpChan {
    if op.primary <= 14 || op.bw == Bw::B20 {
        return op;
    }
    let mode = if op.mode == PhyMode::Vht {
        PhyMode::Ht
    } else {
        op.mode
    };
    OpChan::bw20(op.primary, mode)
}

// ── the station's own capability elements ──

/// `rtw89_init_ht_cap` (nss 2) as `ieee80211_add_ht_ie` sends it: SM power
/// save disabled, 40 MHz bits cleared when the association is 20 MHz.
/// Returns the element body (26 bytes).
pub fn ht_cap_body(bw: Bw) -> [u8; 26] {
    // SIMPLIFIED: no IEEE80211_HT_CAP_MAX_AMSDU (RX buffers are 2400 B).
    let mut cap = HT_CAP_SGI_20
        | HT_CAP_TX_STBC
        | (1 << HT_CAP_RX_STBC_SHIFT)
        | HT_CAP_LDPC_CODING
        | HT_CAP_SUP_WIDTH_20_40
        | HT_CAP_DSSSCCK40
        | HT_CAP_SGI_40;
    if bw == Bw::B20 {
        cap &= !(HT_CAP_SUP_WIDTH_20_40 | HT_CAP_SGI_40);
    }
    cap &= !HT_CAP_SM_PS;
    cap |= WLAN_HT_CAP_SM_PS_DISABLED << HT_CAP_SM_PS_SHIFT;
    let mut b = [0u8; 26];
    b[0..2].copy_from_slice(&cap.to_le_bytes());
    // ampdu_factor | density << 2
    b[2] = HT_MAX_AMPDU_64K | (HT_MPDU_DENSITY_NONE << 2);
    for i in 0..NSS as usize {
        b[3 + i] = 0xFF;
    }
    b[3 + 4] = 0x01; // rx_mask[4]: MCS 32
                     // rx_highest: 150 Mb/s per stream (highest[nss - 1] = 300)
    b[13..15].copy_from_slice(&(150u16 * u16::from(NSS)).to_le_bytes());
    b[15] = HT_MCS_TX_DEFINED;
    b
}

/// Two bits per stream: MCS 0-9 for the station's NSS, others unsupported.
pub fn vht_mcs_map() -> u16 {
    let mut m = 0u16;
    for i in 0..8 {
        let v = if i < NSS {
            VHT_MCS_SUPPORT_0_9
        } else {
            VHT_MCS_NOT_SUPPORTED
        };
        m |= v << (2 * i);
    }
    m
}

/// `rtw89_init_vht_cap` (80 MHz chip, nss 2) adjusted as
/// `ieee80211_add_vht_ie` does against the AP's VHT capabilities, MINUS
/// what this port's radio side does not set up (see `WITHDRAWN` below).
/// Returns the element body (12 bytes).
pub fn vht_cap_body(ap: Option<&VhtCap>) -> [u8; 12] {
    // WITHDRAWN 2026-12-20 (restore together with a port of rtw89
    // `rtw89_mac_bf_assoc` / `rtw89_mac_bfee_ctrl`, which program the
    // beamformee: sounding protocol, CSI report rate and parameters,
    // MU group / P_AID):
    //   VHT_CAP_SU_BEAMFORMEE_CAPABLE, VHT_CAP_MU_BEAMFORMEE_CAPABLE,
    //   3 << VHT_CAP_BEAMFORMEE_STS_SHIFT.
    // rtw89 sets all three (`rtw89_init_vht_cap`).  A station that names
    // them and then answers no NDP announcement costs the AP its sounding
    // airtime, and an AP that steers on a report that never comes, or
    // puts the station in an MU group it cannot receive, loses the
    // frames.  The adjustment code below is kept for the day they return.
    // KEPT as rtw89 advertises them: RX LDPC, TX STBC, RX STBC 1 stream,
    // SGI 80, +HTC-VHT (a received HT Control field is skipped by
    // `wifi_frame::parse_hdr`; nothing has to answer it).
    // SIMPLIFIED: MAX_MPDU_LENGTH_3895 instead of the chip's 11454.
    let mut cap = VHT_CAP_MAX_MPDU_LENGTH_3895
        | VHT_CAP_SHORT_GI_80
        | VHT_CAP_RXSTBC_1
        | VHT_CAP_HTC_VHT
        | VHT_CAP_MAX_A_MPDU_LENGTH_EXPONENT_MASK
        | VHT_CAP_TXSTBC
        | VHT_CAP_RXLDPC;
    // bw_limit <= 80
    cap &= !VHT_CAP_SHORT_GI_160;
    cap &= !VHT_CAP_SUPP_CHAN_WIDTH_MASK;
    let ap_cap = ap.map_or(0, |a| a.cap);
    if ap_cap & VHT_CAP_SU_BEAMFORMER_CAPABLE == 0 {
        cap &= !(VHT_CAP_SU_BEAMFORMEE_CAPABLE | VHT_CAP_MU_BEAMFORMEE_CAPABLE);
    } else if ap_cap & VHT_CAP_MU_BEAMFORMER_CAPABLE == 0 {
        cap &= !VHT_CAP_MU_BEAMFORMEE_CAPABLE;
    }
    let ap_bf_sts = ap_cap & VHT_CAP_BEAMFORMEE_STS_MASK;
    if ap_bf_sts < cap & VHT_CAP_BEAMFORMEE_STS_MASK {
        cap &= !VHT_CAP_BEAMFORMEE_STS_MASK;
        cap |= ap_bf_sts;
    }
    let map = vht_mcs_map();
    // rtw89_init_vht_cap: highest[] = {433, 867, 1300, 1733}
    let highest: u16 = [433u16, 867, 1300, 1733][usize::from(NSS) - 1];
    let mut b = [0u8; 12];
    b[0..4].copy_from_slice(&cap.to_le_bytes());
    b[4..6].copy_from_slice(&map.to_le_bytes());
    b[6..8].copy_from_slice(&highest.to_le_bytes());
    b[8..10].copy_from_slice(&map.to_le_bytes());
    b[10..12].copy_from_slice(&highest.to_le_bytes());
    b
}

/// HE MCS map: MCS 0-11 for the station's NSS.
pub fn he_mcs_map() -> u16 {
    let mut m = 0u16;
    for i in 0..8 {
        let v = if i < NSS {
            HE_MCS_SUPPORT_0_11
        } else {
            HE_MCS_NOT_SUPPORTED
        };
        m |= v << (2 * i);
    }
    m
}

/// `rtw89_init_he_cap` for a station on 2.4 / 5 GHz (RTL8852B, not CAV
/// cut), adjusted by `ieee80211_get_adjusted_he_cap` for the association
/// width, MINUS what this port does not implement.  Returns the extension
/// element body after the id: MAC (6), PHY (11), RX/TX HE-MCS 80 (4) =
/// 21 bytes; no PPE thresholds (rtw89 sets none).
///
/// WITHDRAWN 2026-12-20 - every bit below is set by rtw89
/// (`rtw89_init_he_cap`, reference core.c) and is to be restored when the
/// named piece exists here:
///  * `HE_MAC_CAP0_HTC_HE` (+HTC-HE) and `HE_MAC_CAP2_BSR`: the AP may then
///    send A-Control (operating mode, link adaptation) and expect buffer
///    status reports in our HT Control field; this station builds no HT
///    Control field and acts on none (it only skips a received one).
///  * `HE_MAC_CAP4_OPS` (opportunistic power save): no power save at all.
///  * `HE_MAC_CAP5_HT_VHT_TRIG_FRAME_RX`: an optional way to be triggered
///    for uplink OFDMA; nothing here was tested against a trigger frame.
///  * beamformee - `HE_PHY_CAP4_SU_BEAMFORMEE`,
///    `HE_PHY_CAP4_BEAMFORMEE_MAX_STS_UNDER_80MHZ_4`,
///    `HE_PHY_CAP5_NG16_SU_FEEDBACK` / `_MU_FEEDBACK`,
///    `HE_PHY_CAP6_CODEBOOK_SIZE_42_SU` / `_75_MU`,
///    `HE_PHY_CAP6_TRIG_SU_BEAMFORMING_FB`, `HE_PHY_CAP7_MAX_NC_1`, and
///    `HE_PHY_CAP2_NDP_4X_LTF_AND_3_2US` (the sounding NDP format): needs
///    rtw89 `rtw89_mac_bf_assoc` (sounding protocol, CSI report
///    parameters) on the radio side.  SU beamformee is formally mandatory
///    for an HE station (my memory of 802.11ax 27.x); an honest "no" is
///    still better than a sounding sequence nobody answers.
///
/// NOT withdrawable: an HE station is triggered for uplink (basic trigger
/// frames, MU-BAR) whether it wants to or not - there is no capability bit
/// for it.  The chip answers those in MAC hardware / firmware; rtw89's
/// driver side for it is tuning only (`rtw89_phy_ul_tb_assoc`).  KEPT with
/// that in mind: the trigger frame padding duration (16 us is the LONGEST
/// request - clearing it would claim the station needs none) and All Ack.
/// KEPT as PHY / MAC hardware properties rtw89 advertises: LDPC, STBC TX /
/// RX below 80 MHz, DCM, ER SU, 1024-QAM in small RUs, HE MU PPDU receive
/// forms, the A-MPDU length exponent, 2 streams MCS 0-11.
pub fn he_cap_body(is_5g: bool, bw: Bw, cv_cav: bool) -> [u8; 21] {
    // Only the withdrawn NG16 feedback bits depended on the chip cut.
    let _ = cv_cav;
    let mut mac = [0u8; 6];
    mac[1] = HE_MAC_CAP1_TF_MAC_PAD_DUR_16US;
    mac[2] = HE_MAC_CAP2_ALL_ACK;
    mac[3] = HE_MAC_CAP3_MAX_AMPDU_LEN_EXP_EXT_2;
    // SIMPLIFIED: no HE_MAC_CAP4_AMSDU_IN_AMPDU (bounded RX buffers).
    let mut phy = [0u8; 11];
    phy[0] = if is_5g {
        HE_PHY_CAP0_CHANNEL_WIDTH_SET_40MHZ_80MHZ_IN_5G
    } else {
        HE_PHY_CAP0_CHANNEL_WIDTH_SET_40MHZ_IN_2G
    };
    phy[1] = HE_PHY_CAP1_DEVICE_CLASS_A
        | HE_PHY_CAP1_LDPC_CODING_IN_PAYLOAD
        | HE_PHY_CAP1_HE_LTF_AND_GI_FOR_HE_PPDUS_0_8US;
    phy[2] =
        HE_PHY_CAP2_STBC_TX_UNDER_80MHZ | HE_PHY_CAP2_STBC_RX_UNDER_80MHZ | HE_PHY_CAP2_DOPPLER_TX;
    phy[3] = HE_PHY_CAP3_DCM_MAX_CONST_RX_16_QAM
        | HE_PHY_CAP3_DCM_MAX_CONST_TX_16_QAM
        | HE_PHY_CAP3_DCM_MAX_TX_NSS_2;
    // phy[4], phy[5]: beamformee only (withdrawn, see above).
    phy[6] = HE_PHY_CAP6_PARTIAL_BW_EXT_RANGE;
    phy[7] = HE_PHY_CAP7_POWER_BOOST_FACTOR_SUPP | HE_PHY_CAP7_HE_SU_MU_PPDU_4XLTF_AND_08_US_GI;
    phy[8] = HE_PHY_CAP8_HE_ER_SU_PPDU_4XLTF_AND_08_US_GI
        | HE_PHY_CAP8_HE_ER_SU_1XLTF_AND_08_US_GI
        | HE_PHY_CAP8_DCM_MAX_RU_996;
    phy[9] = HE_PHY_CAP9_LONGER_THAN_16_SIGB_OFDM_SYM
        | HE_PHY_CAP9_RX_1024_QAM_LESS_THAN_242_TONE_RU
        | HE_PHY_CAP9_RX_FULL_BW_SU_USING_MU_WITH_COMP_SIGB
        | HE_PHY_CAP9_RX_FULL_BW_SU_USING_MU_WITH_NON_COMP_SIGB
        | (HE_PHY_CAP9_NOMINAL_PKT_PADDING_16US << 6)
        | HE_PHY_CAP9_TX_1024_QAM_LESS_THAN_242_TONE_RU;
    // ieee80211_get_adjusted_he_cap
    let ru_limit = match bw {
        Bw::B20 => HE_PHY_CAP8_DCM_MAX_RU_242,
        Bw::B40 => HE_PHY_CAP8_DCM_MAX_RU_484,
        Bw::B80 => HE_PHY_CAP8_DCM_MAX_RU_996,
    };
    let max_ru = (phy[8] & HE_PHY_CAP8_DCM_MAX_RU_MASK).min(ru_limit);
    phy[8] = (phy[8] & !HE_PHY_CAP8_DCM_MAX_RU_MASK) | max_ru;
    if bw < Bw::B40 {
        phy[0] &= !(HE_PHY_CAP0_CHANNEL_WIDTH_SET_40MHZ_80MHZ_IN_5G
            | HE_PHY_CAP0_CHANNEL_WIDTH_SET_40MHZ_IN_2G);
        phy[9] &= !HE_PHY_CAP9_LONGER_THAN_16_SIGB_OFDM_SYM;
    }
    let mut b = [0u8; 21];
    b[0..6].copy_from_slice(&mac);
    b[6..17].copy_from_slice(&phy);
    let m = he_mcs_map();
    b[17..19].copy_from_slice(&m.to_le_bytes());
    b[19..21].copy_from_slice(&m.to_le_bytes());
    b
}

/// Write the capability elements for `op` at `out[p..]` (HT, then VHT on
/// 5 GHz, then HE), as the association request carries them.  Returns
/// the new offset, `None` when `out` is too small.
pub fn put_cap_ies(out: &mut [u8], mut p: usize, op: &OpChan, peer: &PeerCaps) -> Option<usize> {
    let is_5g = op.primary > 14;
    let mut put = |id: u8, ext: Option<u8>, body: &[u8]| -> Option<()> {
        let extra = usize::from(ext.is_some());
        let e = out.get_mut(p..p + 2 + extra + body.len())?;
        e[0] = id;
        e[1] = (body.len() + extra) as u8;
        if let Some(x) = ext {
            e[2] = x;
        }
        e[2 + extra..].copy_from_slice(body);
        p += 2 + extra + body.len();
        Some(())
    };
    if op.mode >= PhyMode::Ht {
        put(IE_HT_CAP, None, &ht_cap_body(op.bw))?;
    }
    if op.mode >= PhyMode::Vht && is_5g {
        put(IE_VHT_CAP, None, &vht_cap_body(peer.vht_cap.as_ref()))?;
    }
    if op.mode >= PhyMode::He {
        put(
            IE_EXTENSION,
            Some(EXT_HE_CAP),
            &he_cap_body(is_5g, op.bw, false),
        )?;
    }
    Some(p)
}

// ── Block Ack (9.6.5) ──

pub const CATEGORY_BACK: u8 = 3;
pub const ACTION_ADDBA_REQ: u8 = 0;
pub const ACTION_ADDBA_RESP: u8 = 1;
pub const ACTION_DELBA: u8 = 2;
/// Buffer size the station accepts / asks for (`IEEE80211_MAX_AMPDU_BUF_HT`).
pub const BA_BUF_MAX: u16 = 64;

/// An ADDBA request (category and action already matched).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddbaReq {
    pub dialog: u8,
    pub tid: u8,
    pub amsdu: bool,
    pub policy_immediate: bool,
    pub buf_size: u16,
    pub timeout: u16,
    pub ssn: u16,
}

/// Parse an action frame body `[category, action, ...]` as ADDBA request.
pub fn parse_addba_req(b: &[u8]) -> Option<AddbaReq> {
    if b.len() < 9 || b[0] != CATEGORY_BACK || b[1] != ACTION_ADDBA_REQ {
        return None;
    }
    let param = le16(b, 3);
    Some(AddbaReq {
        dialog: b[2],
        amsdu: param & 1 != 0,
        policy_immediate: param & 2 != 0,
        tid: ((param >> 2) & 0xF) as u8,
        buf_size: param >> 6,
        timeout: le16(b, 5),
        ssn: le16(b, 7) >> 4,
    })
}

/// The buffer size a responder grants (mac80211 `__ieee80211_start_rx_ba_
/// session`: 0 = the maximum, else capped at our maximum).
pub fn rx_ba_buf_size(req: u16) -> u16 {
    if req == 0 {
        BA_BUF_MAX
    } else {
        req.min(BA_BUF_MAX)
    }
}

/// ADDBA response body `[3, 1, dialog, status, param, timeout]`
/// (`ieee80211_send_addba_resp`): immediate policy, A-MSDU not supported
/// (SIMPLIFIED, see module doc), the request's TID and timeout.
pub fn addba_resp_body(req: &AddbaReq, status: u16) -> [u8; 9] {
    let buf = rx_ba_buf_size(req.buf_size);
    let param: u16 = 2 | (u16::from(req.tid) << 2) | (buf << 6);
    let mut b = [0u8; 9];
    b[0] = CATEGORY_BACK;
    b[1] = ACTION_ADDBA_RESP;
    b[2] = req.dialog;
    b[3..5].copy_from_slice(&status.to_le_bytes());
    b[5..7].copy_from_slice(&param.to_le_bytes());
    b[7..9].copy_from_slice(&req.timeout.to_le_bytes());
    b
}

/// ADDBA request body the station sends for TX aggregation
/// (`ieee80211_send_addba_request`): immediate policy, no A-MSDU.
pub fn addba_req_body(dialog: u8, tid: u8, buf: u16, ssn: u16) -> [u8; 9] {
    let param: u16 = 2 | (u16::from(tid) << 2) | (buf << 6);
    let mut b = [0u8; 9];
    b[0] = CATEGORY_BACK;
    b[1] = ACTION_ADDBA_REQ;
    b[2] = dialog;
    b[3..5].copy_from_slice(&param.to_le_bytes());
    b[5..7].copy_from_slice(&0u16.to_le_bytes());
    b[7..9].copy_from_slice(&(ssn << 4).to_le_bytes());
    b
}

/// An ADDBA response: (dialog, status, tid, buf_size).
pub fn parse_addba_resp(b: &[u8]) -> Option<(u8, u16, u8, u16)> {
    if b.len() < 9 || b[0] != CATEGORY_BACK || b[1] != ACTION_ADDBA_RESP {
        return None;
    }
    let param = le16(b, 5);
    Some((b[2], le16(b, 3), ((param >> 2) & 0xF) as u8, param >> 6))
}

/// A DELBA: (tid, initiator).
pub fn parse_delba(b: &[u8]) -> Option<(u8, bool)> {
    if b.len() < 6 || b[0] != CATEGORY_BACK || b[1] != ACTION_DELBA {
        return None;
    }
    let p = le16(b, 2);
    Some((((p >> 12) & 0xF) as u8, p & 0x0800 != 0))
}
