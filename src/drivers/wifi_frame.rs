// SPDX-License-Identifier: GPL-2.0-only
//! IEEE 802.11 frame helpers for the software station (2026-12-16, pure,
//! host-tested in `tests/kernel_unit_tests.rs`; BOARD-UNVERIFIED as part of
//! the RTL8852BE Wi-Fi path).
//!
//! - management frame builders (probe request, open-system authentication,
//!   association request, deauthentication) and the parsers the station
//!   needs (header, information elements, beacon / probe response, RSN IE),
//! - 802.11 data <-> Ethernet II conversion (RFC 1042 LLC/SNAP, QoS data,
//!   ToDS from the station, FromDS to it),
//! - the 12-bit sequence counter.
//!
//! Every parser is bounded and returns `None` on a short or malformed frame;
//! nothing here allocates.  Section numbers are IEEE 802.11-2016.

pub const FC_MGMT: u8 = 0;
pub const FC_DATA: u8 = 2;

pub const ST_ASSOC_REQ: u8 = 0;
pub const ST_ASSOC_RESP: u8 = 1;
pub const ST_REASSOC_RESP: u8 = 3;
pub const ST_PROBE_REQ: u8 = 4;
pub const ST_PROBE_RESP: u8 = 5;
pub const ST_BEACON: u8 = 8;
pub const ST_DISASSOC: u8 = 10;
pub const ST_AUTH: u8 = 11;
pub const ST_DEAUTH: u8 = 12;
pub const ST_ACTION: u8 = 13;

pub const IE_SSID: u8 = 0;
pub const IE_RATES: u8 = 1;
pub const IE_DS: u8 = 3;
pub const IE_HT_CAP: u8 = 45;
pub const IE_RSN: u8 = 48;
pub const IE_EXT_RATES: u8 = 50;
pub const IE_HT_OP: u8 = 61;
pub const IE_VENDOR: u8 = 221;

pub const BROADCAST: [u8; 6] = [0xFF; 6];
pub const ETHERTYPE_EAPOL: u16 = 0x888E;
/// RFC 1042 LLC/SNAP prefix (8.3 / 802.1H); the ethertype follows.
pub const LLC_SNAP: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];

/// 802.11b/g rates in 500 kb/s units; basic rates (1/2/5.5/11) flagged.
pub const RATES: [u8; 8] = [0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24];
pub const EXT_RATES: [u8; 4] = [0x30, 0x48, 0x60, 0x6C];

/// The station's own rate set for the band of `channel`, as it goes into a
/// probe request and an association request: (Supported Rates, Extended
/// Supported Rates).  2026-12-20: 2.4 GHz = the eight 802.11b/g rates
/// 1..18 Mb/s + 24..54 in the extended element; 5 GHz = the eight OFDM
/// rates and NO extended element - until then the CCK rates went out on
/// 5 GHz with their basic bits set, which a strict AP may refuse (status
/// 18, basic rate set mismatch).  No basic-rate bit: the BSS's basic rate
/// set is the AP's to state (9.4.2.3); mac80211 writes the request's rates
/// without it (`ieee80211_assoc_add_rates`, from memory - no source on
/// disk).  mac80211 also drops rates the AP does not list; this does not.
pub fn sta_rates(channel: u8) -> (&'static [u8], &'static [u8]) {
    const R24: [u8; 8] = [0x02, 0x04, 0x0B, 0x16, 0x0C, 0x12, 0x18, 0x24];
    const R5: [u8; 8] = [0x0C, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6C];
    if channel > 14 {
        (&R5, &[])
    } else {
        (&R24, &EXT_RATES)
    }
}

/// Channels the station only LISTENS on during a scan (no probe request):
/// the 5 GHz DFS channels 52-144, where a client may not transmit before it
/// has heard a master device (radar rules; mac80211 `IEEE80211_CHAN_NO_IR`
/// / `IEEE80211_CHAN_RADAR`), and 2.4 GHz channels 12-14, which the world
/// regulatory domain marks no-initiate-radiation - this kernel has no
/// regulatory database, so "world" is always the case (2026-12-20).
pub fn passive_scan(channel: u8) -> bool {
    matches!(channel, 12..=14 | 52..=144)
}

/// Capability Information bits (9.4.1.4).
pub const CAP_ESS: u16 = 0x0001;
pub const CAP_PRIVACY: u16 = 0x0010;
pub const CAP_SHORT_PREAMBLE: u16 = 0x0020;
pub const CAP_SHORT_SLOT: u16 = 0x0400;

/// Minimal HT capabilities (9.4.2.56): 20 MHz only, SGI-20, one spatial
/// stream (MCS 0-7), A-MPDU factor 0, no TX beamforming.
pub const HT_CAP: [u8; 26] = [
    0x20, 0x00, // HT capability info: SGI 20 MHz
    0x00, // A-MPDU parameters
    0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // RX MCS bitmask (MCS 0-7)
    0, 0, // extended
    0, 0, 0, 0, // TX beamforming
    0, // ASEL
];

/// WMM information element (station form, QoS info 0).
pub const WMM_INFO: [u8; 7] = [0x00, 0x50, 0xF2, 0x02, 0x00, 0x01, 0x00];

/// RSN IE the station sends (9.4.2.25): version 1, group CCMP, one pairwise
/// CCMP, one AKM PSK, capabilities 0.
pub const RSN_IE_PSK_CCMP: [u8; 22] = [
    IE_RSN, 20, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00,
    0x00, 0x0F, 0xAC, 0x02, 0x00, 0x00,
];

/// 12-bit sequence number counter (9.2.4.4).
#[derive(Clone, Copy, Debug, Default)]
pub struct SeqCounter(u16);

impl SeqCounter {
    /// The Sequence Control field value for the next frame (fragment 0).
    pub fn next(&mut self) -> u16 {
        let s = self.0;
        self.0 = (self.0 + 1) & 0x0FFF;
        s << 4
    }
    /// The sequence number (0..4095) the next frame will carry.
    pub fn peek(&self) -> u16 {
        self.0
    }
}

/// Parsed MAC header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hdr {
    pub ftype: u8,
    pub subtype: u8,
    pub to_ds: bool,
    pub from_ds: bool,
    pub protected: bool,
    /// Retry bit (9.2.4.1.6): a retransmission; with the sequence control
    /// it is what receive duplicate detection keys on (10.3.2.14).
    pub retry: bool,
    pub addr1: [u8; 6],
    pub addr2: [u8; 6],
    pub addr3: [u8; 6],
    pub seq: u16,
    /// Header length incl. QoS control / addr4.
    pub len: usize,
}

/// HT Control field length (9.2.4.6).
pub const HT_CTL_LEN: usize = 4;

/// Offset of the QoS Control field of a QoS Data frame (after addr4 when
/// present; HT Control, if any, follows it).
pub fn qos_ctl_at(f: &[u8]) -> Option<usize> {
    let h = parse_hdr(f)?;
    if h.ftype != FC_DATA || h.subtype & 0x8 == 0 {
        return None;
    }
    Some(if h.to_ds && h.from_ds { 30 } else { 24 })
}

fn mac_at(f: &[u8], o: usize) -> [u8; 6] {
    let mut m = [0u8; 6];
    m.copy_from_slice(&f[o..o + 6]);
    m
}

pub fn parse_hdr(f: &[u8]) -> Option<Hdr> {
    if f.len() < 24 {
        return None;
    }
    let ftype = (f[0] >> 2) & 3;
    let subtype = f[0] >> 4;
    let to_ds = f[1] & 1 != 0;
    let from_ds = f[1] & 2 != 0;
    let mut len = 24;
    // HT Control (+HTC, 9.2.4.7): four bytes after the QoS Control field
    // of a QoS Data frame, or after the header of a management frame,
    // when the Order bit is set (mac80211 `ieee80211_hdrlen`).  We
    // advertise +HTC-HE and +HTC-VHT, so an AP may send it; before
    // 2026-12-17 it was taken as the first payload bytes, which put the
    // CCMP header 4 bytes off and failed every such frame's MIC (first
    // 5 Plus board run: connected, rx=0, mic_fail=2).
    let order = f[1] & 0x80 != 0;
    if ftype == FC_DATA {
        if to_ds && from_ds {
            len += 6;
        }
        if subtype & 0x8 != 0 {
            len += 2;
            if order {
                len += HT_CTL_LEN;
            }
        }
    } else if ftype == FC_MGMT && order {
        len += HT_CTL_LEN;
    }
    if f.len() < len {
        return None;
    }
    Some(Hdr {
        ftype,
        subtype,
        to_ds,
        from_ds,
        protected: f[1] & 0x40 != 0,
        retry: f[1] & 0x08 != 0,
        addr1: mac_at(f, 4),
        addr2: mac_at(f, 10),
        addr3: mac_at(f, 16),
        seq: u16::from_le_bytes([f[22], f[23]]),
        len,
    })
}

/// Iterator over information elements `(id, body)`; stops at a truncated
/// element.
pub struct Ies<'a>(&'a [u8]);

pub fn ies(body: &[u8]) -> Ies<'_> {
    Ies(body)
}

impl<'a> Iterator for Ies<'a> {
    type Item = (u8, &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        if self.0.len() < 2 {
            return None;
        }
        let id = self.0[0];
        let n = self.0[1] as usize;
        if self.0.len() < 2 + n {
            self.0 = &[];
            return None;
        }
        let b = &self.0[2..2 + n];
        self.0 = &self.0[2 + n..];
        Some((id, b))
    }
}

/// RSN IE contents the station cares about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rsn {
    pub group_ccmp: bool,
    pub pairwise_ccmp: bool,
    /// AKM 00-0F-AC:2 offered (kept for the WPA2 paths).
    pub akm_psk: bool,
    /// Bit n set = AKM suite 00-0F-AC:n offered (n < 32).
    pub akms: u32,
    /// RSN Capabilities (9.4.2.24.4) bit 6 / bit 7: PMF required /
    /// capable.
    pub mfpr: bool,
    pub mfpc: bool,
    /// Group management cipher suite type (00-0F-AC:n); `None` = absent
    /// (the default, BIP-CMAC-128 = 6, when PMF is negotiated).
    pub group_mgmt: Option<u8>,
    /// Pairwise or group cipher other than CCMP-128 offered alone (TKIP,
    /// WEP, GCMP): the station cannot use the BSS.
    pub legacy_cipher: bool,
}

impl Rsn {
    /// With MFPC an absent group management cipher means BIP-CMAC-128
    /// (9.4.2.24.1), so a beacon that omits it and a message 3 that lists
    /// it compare equal.
    fn normalized(mut self) -> Rsn {
        if self.mfpc && self.group_mgmt.is_none() {
            self.group_mgmt = Some(6);
        }
        self
    }
    pub fn has_akm(&self, n: u8) -> bool {
        n < 32 && self.akms & (1 << n) != 0
    }
    /// Group management cipher when PMF is used: only BIP-CMAC-128.
    pub fn bip_cmac_ok(&self) -> bool {
        matches!(self.group_mgmt, None | Some(6))
    }
}

/// Parse an RSN IE body (without id/len).  Suite counts are bounded by the
/// element length.
pub fn parse_rsn(b: &[u8]) -> Option<Rsn> {
    const OUI: [u8; 3] = [0x00, 0x0F, 0xAC];
    if b.len() < 2 || u16::from_le_bytes([b[0], b[1]]) != 1 {
        return None;
    }
    let mut r = Rsn::default();
    let mut p = 2;
    // Truncated element (9.4.2.25.1): ciphers default to CCMP and the AKM
    // to 802.1X, so a PSK station only accepts an explicit PSK suite.
    if b.len() < p + 4 {
        r.group_ccmp = true;
        r.pairwise_ccmp = true;
        r.akms = 1 << 1;
        return Some(r.normalized());
    }
    r.group_ccmp = b[p..p + 3] == OUI && b[p + 3] == 4;
    if !r.group_ccmp {
        r.legacy_cipher = true;
    }
    p += 4;
    if b.len() < p + 2 {
        r.pairwise_ccmp = true;
        r.akms = 1 << 1;
        return Some(r.normalized());
    }
    let n = u16::from_le_bytes([b[p], b[p + 1]]) as usize;
    p += 2;
    for _ in 0..n {
        let s = b.get(p..p + 4)?;
        if s[..3] == OUI && s[3] == 4 {
            r.pairwise_ccmp = true;
        }
        p += 4;
    }
    if !r.pairwise_ccmp {
        r.legacy_cipher = true;
    }
    if b.len() < p + 2 {
        r.akms = 1 << 1;
        return Some(r.normalized());
    }
    let n = u16::from_le_bytes([b[p], b[p + 1]]) as usize;
    p += 2;
    for _ in 0..n {
        let s = b.get(p..p + 4)?;
        if s[..3] == OUI && s[3] < 32 {
            r.akms |= 1 << s[3];
        }
        p += 4;
    }
    r.akm_psk = r.has_akm(2);
    if b.len() < p + 2 {
        return Some(r.normalized());
    }
    let caps = u16::from_le_bytes([b[p], b[p + 1]]);
    r.mfpr = caps & (1 << 6) != 0;
    r.mfpc = caps & (1 << 7) != 0;
    p += 2;
    // PMKID list, then the group management cipher suite.
    if b.len() < p + 2 {
        return Some(r.normalized());
    }
    let n = u16::from_le_bytes([b[p], b[p + 1]]) as usize;
    p += 2 + 16 * n;
    if let Some(s) = b.get(p..p + 4) {
        r.group_mgmt = Some(if s[..3] == OUI { s[3] } else { 0xFF });
    }
    Some(r.normalized())
}

/// What a BSS offers, for the scan list and the connect choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    /// Open BSS paired with an OWE BSS (transition mode).
    OpenOwe,
    Owe,
    Wpa2Psk,
    /// WPA2/WPA3 transition (PSK and SAE).
    Wpa2Wpa3,
    Wpa3Sae,
    /// 802.1X (AKM 1 or 5) with PMF optional or off: WPA2-Enterprise
    /// (`wifi enterprise`, 2026-12-17).
    Wpa2Enterprise,
    /// 802.1X with PMF required: WPA3-Enterprise (not the 192-bit mode).
    Wpa3Enterprise,
    /// Other 802.1X AKMs (Suite B / 192-bit, FT): not implemented.
    Enterprise,
    /// WEP, TKIP or another cipher the station refuses.
    Legacy,
    Unsupported,
}

impl Security {
    pub fn label(self) -> &'static str {
        match self {
            Security::Open => "open",
            Security::OpenOwe => "open+owe",
            Security::Owe => "owe",
            Security::Wpa2Psk => "wpa2-psk",
            Security::Wpa2Wpa3 => "wpa2/wpa3",
            Security::Wpa3Sae => "wpa3-sae",
            Security::Wpa2Enterprise => "wpa2-enterprise",
            Security::Wpa3Enterprise => "wpa3-enterprise",
            Security::Enterprise => "enterprise-unsupported",
            Security::Legacy => "wep/tkip-refused-insecure",
            Security::Unsupported => "unsupported",
        }
    }
}

/// OWE Transition Mode element (WFA vendor 50-6F-9A:28): the paired BSS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OweTrans {
    pub bssid: [u8; 6],
    pub ssid: [u8; 32],
    pub ssid_len: u8,
}

pub fn parse_owe_trans(v: &[u8]) -> Option<OweTrans> {
    if v.len() < 4 + 6 + 1 || v[..4] != [0x50, 0x6F, 0x9A, 0x1C] {
        return None;
    }
    let mut t = OweTrans {
        bssid: [0; 6],
        ssid: [0; 32],
        ssid_len: 0,
    };
    t.bssid.copy_from_slice(&v[4..10]);
    let n = v[10] as usize;
    let s = v.get(11..11 + n)?;
    if n > 32 {
        return None;
    }
    t.ssid[..n].copy_from_slice(s);
    t.ssid_len = n as u8;
    Some(t)
}

/// Element ID Extension (255) carrying the OWE Diffie-Hellman Parameter
/// element (extension 32): group, public key.
pub const IE_EXT: u8 = 255;
pub const EXT_OWE_DH: u8 = 32;
/// Anti-Clogging Token Container (extension 93), SAE-H2E commits.
pub const EXT_ACT: u8 = 93;
/// RSN Extension element (9.4.2.241); bit 5 of its first octet = SAE
/// hash-to-element.
pub const IE_RSNXE: u8 = 244;

/// The OWE DH element in an element list: (group, public key bytes).
pub fn find_owe_dh(body: &[u8]) -> Option<(u16, &[u8])> {
    ies(body).find_map(|(id, v)| {
        if id == IE_EXT && v.len() >= 3 && v[0] == EXT_OWE_DH {
            Some((u16::from_le_bytes([v[1], v[2]]), &v[3..]))
        } else {
            None
        }
    })
}

/// Our RSN IE for an association / message 2 (9.4.2.24): version 1, group
/// CCMP, pairwise CCMP, one AKM, capabilities with MFPC/MFPR, then (when
/// `pmkid`) one PMKID.  With `mfpc` the group management cipher suite
/// BIP-CMAC-128 is listed explicitly behind a PMKID count (0 when there is
/// no PMKID), as wpa_supplicant writes it (`wpa_gen_wpa_ie_rsn`, from
/// memory - no source on disk): it is the default when absent, but an AP
/// that compares the element literally, or that also offers another BIP
/// suite, then has no room for a different reading (2026-12-20; until then
/// the suite was left out).  Returns the element (id + len + body).
pub fn rsn_ie(akm: u8, mfpc: bool, mfpr: bool, pmkid: Option<&[u8; 16]>) -> ([u8; 44], usize) {
    let mut o = [0u8; 44];
    let body: [u8; 20] = [
        0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00, 0x00, 0x0F, 0xAC, 0x04, 0x01, 0x00, 0x00,
        0x0F, 0xAC, akm, 0, 0,
    ];
    o[0] = IE_RSN;
    o[2..22].copy_from_slice(&body);
    let caps: u16 = if mfpr { 1 << 6 } else { 0 } | if mfpc { 1 << 7 } else { 0 };
    o[20..22].copy_from_slice(&caps.to_le_bytes());
    let mut n = 22;
    if let Some(id) = pmkid {
        o[22..24].copy_from_slice(&1u16.to_le_bytes());
        o[24..40].copy_from_slice(id);
        n = 40;
    } else if mfpc {
        // PMKID Count 0 (the list is positional: it precedes the suite).
        n = 24;
    }
    if mfpc {
        o[n..n + 4].copy_from_slice(&[0x00, 0x0F, 0xAC, 0x06]);
        n += 4;
    }
    o[1] = (n - 2) as u8;
    (o, n)
}

/// RSNXE with only SAE hash-to-element set.
pub const RSNXE_H2E: [u8; 3] = [IE_RSNXE, 1, 0x20];

/// SAE authentication frame (9.3.3.12): algorithm 3.
pub fn build_sae_auth(
    out: &mut [u8],
    da: [u8; 6],
    sa: [u8; 6],
    seq: u16,
    seq_no: u16,
    status: u16,
    body: &[u8],
) -> Option<usize> {
    let n = 30 + body.len();
    let b = out.get_mut(..n)?;
    mgmt_hdr(b, ST_AUTH, da, sa, da, seq);
    b[24..26].copy_from_slice(&3u16.to_le_bytes());
    b[26..28].copy_from_slice(&seq_no.to_le_bytes());
    b[28..30].copy_from_slice(&status.to_le_bytes());
    b[30..].copy_from_slice(body);
    Some(n)
}

/// One BSS from a beacon or probe response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BssInfo {
    pub bssid: [u8; 6],
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub channel: u8,
    pub rssi: i8,
    pub privacy: bool,
    pub rsn: Option<Rsn>,
    pub ht: bool,
    pub wmm: bool,
    pub beacon_interval: u16,
    /// HT/VHT/HE capabilities and operation the BSS advertises.
    pub caps: super::wifi_ht::PeerCaps,
    /// RSNXE: SAE hash-to-element supported.
    pub h2e: bool,
    /// OWE transition mode: the paired BSS.
    pub owe_trans: Option<OweTrans>,
    /// Heard while the radio was tuned to the BSS's own channel (the DS
    /// Parameter Set names the tuned channel, or there is none).  A
    /// 2.4 GHz beacon is also received one to four channels off, weaker
    /// and distorted: `rssi` of such a sighting says little, so an
    /// on-channel sighting replaces it (`WifiSta::record_bss`).
    pub on_chan: bool,
    /// A probe response was seen (not only beacons): the BSS heard OUR
    /// probe request and its answer reached us - the link works both ways.
    pub probe_resp: bool,
}

impl BssInfo {
    pub fn ssid(&self) -> &[u8] {
        &self.ssid[..self.ssid_len as usize]
    }
    /// WPA2-PSK with CCMP pairwise and group (the only secured mode the
    /// station implements).
    pub fn is_wpa2_psk_ccmp(&self) -> bool {
        self.rsn
            .is_some_and(|r| r.pairwise_ccmp && r.group_ccmp && r.akm_psk)
    }
    pub fn is_open(&self) -> bool {
        !self.privacy && self.rsn.is_none()
    }
    /// RSN with CCMP-128 pairwise and group, and PMF usable (BIP-CMAC-128)
    /// when the BSS requires it.
    fn rsn_usable(&self) -> Option<Rsn> {
        self.rsn
            .filter(|r| r.pairwise_ccmp && r.group_ccmp && (!r.mfpc || r.bip_cmac_ok()))
    }
    pub fn offers_sae(&self) -> bool {
        self.rsn_usable().is_some_and(|r| r.has_akm(8) && r.mfpc)
    }
    pub fn offers_owe(&self) -> bool {
        self.rsn_usable().is_some_and(|r| r.has_akm(18) && r.mfpc)
    }
    /// PSK (AKM 2 or 6) usable: when the BSS requires PMF the station runs
    /// it with PMF.
    pub fn offers_psk(&self) -> bool {
        self.rsn_usable()
            .is_some_and(|r| r.has_akm(2) || (r.has_akm(6) && r.mfpc))
    }
    /// IEEE 802.1X (AKM 1, or 5 = 802.1X-SHA256) usable.
    pub fn offers_8021x(&self) -> bool {
        self.rsn_usable()
            .is_some_and(|r| r.has_akm(1) || r.has_akm(5))
    }
    pub fn security(&self) -> Security {
        let Some(r) = self.rsn else {
            if self.privacy {
                return Security::Legacy; // WEP
            }
            return if self.owe_trans.is_some() {
                Security::OpenOwe
            } else {
                Security::Open
            };
        };
        if self.rsn_usable().is_none() {
            return if r.legacy_cipher {
                Security::Legacy
            } else {
                Security::Unsupported
            };
        }
        let (sae, psk) = (self.offers_sae(), self.offers_psk());
        if sae && psk {
            Security::Wpa2Wpa3
        } else if sae {
            Security::Wpa3Sae
        } else if psk {
            Security::Wpa2Psk
        } else if self.offers_owe() {
            Security::Owe
        } else if self.offers_8021x() {
            if r.mfpr {
                Security::Wpa3Enterprise
            } else {
                Security::Wpa2Enterprise
            }
        } else if r.akms & ((1 << 1) | (1 << 5) | (1 << 11) | (1 << 12) | (1 << 3)) != 0 {
            Security::Enterprise
        } else {
            Security::Unsupported
        }
    }
}

/// Parse a beacon or probe response.  `rx_channel` is used when the frame
/// carries no DS Parameter Set.
pub fn parse_beacon(f: &[u8], rx_channel: u8, rssi: i8) -> Option<BssInfo> {
    let h = parse_hdr(f)?;
    if h.ftype != FC_MGMT || (h.subtype != ST_BEACON && h.subtype != ST_PROBE_RESP) {
        return None;
    }
    let body = f.get(h.len..)?;
    if body.len() < 12 {
        return None;
    }
    let beacon_interval = u16::from_le_bytes([body[8], body[9]]);
    let cap = u16::from_le_bytes([body[10], body[11]]);
    let mut b = BssInfo {
        bssid: h.addr3,
        ssid: [0; 32],
        ssid_len: 0,
        channel: rx_channel,
        rssi,
        privacy: cap & 0x10 != 0,
        rsn: None,
        ht: false,
        wmm: false,
        beacon_interval,
        caps: super::wifi_ht::PeerCaps::parse(&body[12..]),
        h2e: false,
        owe_trans: None,
        on_chan: true,
        probe_resp: h.subtype == ST_PROBE_RESP,
    };
    let mut ds = false;
    for (id, v) in ies(&body[12..]) {
        match id {
            IE_SSID if v.len() <= 32 => {
                b.ssid[..v.len()].copy_from_slice(v);
                b.ssid_len = v.len() as u8;
            }
            IE_DS if v.len() == 1 => {
                b.channel = v[0];
                ds = true;
            }
            IE_HT_CAP => b.ht = true,
            IE_RSN => b.rsn = parse_rsn(v),
            IE_VENDOR if v.len() >= 4 && v[..4] == [0x00, 0x50, 0xF2, 0x02] => b.wmm = true,
            IE_VENDOR if v.len() >= 4 && v[..4] == [0x50, 0x6F, 0x9A, 0x1C] => {
                b.owe_trans = parse_owe_trans(v)
            }
            IE_RSNXE if !v.is_empty() => b.h2e = v[0] & 0x20 != 0,
            _ => {}
        }
    }
    // No DS Parameter Set (usual on 5 GHz): the HT Operation element's
    // primary channel names the BSS's channel (mac80211
    // `ieee80211_bss_info_update` reads it the same way, from memory).
    // Only for a frame heard on a channel of the plan (checked first: the
    // element is the sender's word, the receive channel is ours).
    if !ds {
        if !super::wifi_ht::chandef_ok(rx_channel, rx_channel, super::wifi_ht::Bw::B20) {
            return None;
        }
        if let Some(o) = b.caps.ht_op {
            b.channel = o.primary;
        }
    }
    b.on_chan = b.channel == rx_channel;
    // The channel (DS Parameter Set, else the one it was heard on) must be
    // one the station tunes: an unauthenticated beacon naming any other
    // value is dropped (security review 2026-12-16).
    if !super::wifi_ht::chandef_ok(b.channel, b.channel, super::wifi_ht::Bw::B20) {
        return None;
    }
    Some(b)
}

fn put_hdr(out: &mut [u8], fc0: u8, fc1: u8, a1: [u8; 6], a2: [u8; 6], a3: [u8; 6], seq: u16) {
    out[0] = fc0;
    out[1] = fc1;
    out[2] = 0;
    out[3] = 0;
    out[4..10].copy_from_slice(&a1);
    out[10..16].copy_from_slice(&a2);
    out[16..22].copy_from_slice(&a3);
    out[22..24].copy_from_slice(&seq.to_le_bytes());
}

fn put_ie(out: &mut [u8], p: &mut usize, id: u8, body: &[u8]) -> Option<()> {
    let e = out.get_mut(*p..*p + 2 + body.len())?;
    e[0] = id;
    e[1] = body.len() as u8;
    e[2..].copy_from_slice(body);
    *p += 2 + body.len();
    Some(())
}

/// Management frame header.  Returns 24.
pub fn mgmt_hdr(
    out: &mut [u8],
    subtype: u8,
    da: [u8; 6],
    sa: [u8; 6],
    bssid: [u8; 6],
    seq: u16,
) -> usize {
    put_hdr(out, subtype << 4, 0, da, sa, bssid, seq);
    24
}

/// Probe request (9.3.3.10): SSID (empty = wildcard), the band's rates
/// (`sta_rates`), DS parameter set, HT capabilities.  Broadcast.
pub fn build_probe_req(
    out: &mut [u8],
    sa: [u8; 6],
    ssid: &[u8],
    channel: u8,
    seq: u16,
) -> Option<usize> {
    build_probe_req_to(out, sa, BROADCAST, ssid, channel, seq)
}

/// Probe request to `da` (a unicast one, to the BSSID, asks one AP
/// whether it is still there: `WifiSta` connection monitor).
pub fn build_probe_req_to(
    out: &mut [u8],
    sa: [u8; 6],
    da: [u8; 6],
    ssid: &[u8],
    channel: u8,
    seq: u16,
) -> Option<usize> {
    if out.len() < 24 || ssid.len() > 32 {
        return None;
    }
    let mut p = mgmt_hdr(out, ST_PROBE_REQ, da, sa, da, seq);
    let (rates, ext) = sta_rates(channel);
    put_ie(out, &mut p, IE_SSID, ssid)?;
    put_ie(out, &mut p, IE_RATES, rates)?;
    if !ext.is_empty() {
        put_ie(out, &mut p, IE_EXT_RATES, ext)?;
    }
    put_ie(out, &mut p, IE_DS, &[channel])?;
    put_ie(out, &mut p, IE_HT_CAP, &HT_CAP)?;
    Some(p)
}

/// Open System authentication (9.3.3.12): algorithm 0, transaction `seq_no`.
pub fn build_auth(
    out: &mut [u8],
    da: [u8; 6],
    sa: [u8; 6],
    bssid: [u8; 6],
    seq: u16,
    seq_no: u16,
    status: u16,
) -> Option<usize> {
    let b = out.get_mut(..30)?;
    mgmt_hdr(b, ST_AUTH, da, sa, bssid, seq);
    b[24..26].copy_from_slice(&0u16.to_le_bytes());
    b[26..28].copy_from_slice(&seq_no.to_le_bytes());
    b[28..30].copy_from_slice(&status.to_le_bytes());
    Some(30)
}

/// Association request (9.3.3.6): capability (ESS; on 2.4 GHz short
/// preamble and short slot time; privacy when `rsn`), listen interval 10,
/// SSID, the band's rates (`sta_rates`), RSN IE, HT
/// capabilities when the AP is HT, WMM when the AP advertises it.  `rsn`
/// = the RSN element to send (`rsn_ie`), `extra` = further elements in
/// order (RSNXE, OWE DH parameter).
pub fn build_assoc_req(
    out: &mut [u8],
    sa: [u8; 6],
    bss: &BssInfo,
    rsn: Option<&[u8]>,
    extra: &[u8],
    seq: u16,
    op: &super::wifi_ht::OpChan,
) -> Option<usize> {
    if out.len() < 28 {
        return None;
    }
    let mut p = mgmt_hdr(out, ST_ASSOC_REQ, bss.bssid, sa, bss.bssid, seq);
    // 2026-12-20: Short Slot Time was missing on 2.4 GHz - an ERP AP whose
    // every station supports it runs 9 us slots, and one that does not
    // pulls the whole BSS back to 20 us (10.3.2.13 / 9.4.1.4) - and Short
    // Preamble went out on 5 GHz, where the bit has no meaning.  mac80211
    // sets both for the 2.4 GHz band only (`ieee80211_send_assoc`, from
    // memory - no source on disk).
    let cap: u16 = CAP_ESS
        | if bss.channel <= 14 {
            CAP_SHORT_PREAMBLE | CAP_SHORT_SLOT
        } else {
            0
        }
        | if rsn.is_some() { CAP_PRIVACY } else { 0 };
    out[24..26].copy_from_slice(&cap.to_le_bytes());
    out[26..28].copy_from_slice(&10u16.to_le_bytes());
    p += 4;
    let (rates, ext) = sta_rates(bss.channel);
    put_ie(out, &mut p, IE_SSID, bss.ssid())?;
    put_ie(out, &mut p, IE_RATES, rates)?;
    if !ext.is_empty() {
        put_ie(out, &mut p, IE_EXT_RATES, ext)?;
    }
    if let Some(ie) = rsn {
        let d = out.get_mut(p..p + ie.len())?;
        d.copy_from_slice(ie);
        p += ie.len();
    }
    let d = out.get_mut(p..p + extra.len())?;
    d.copy_from_slice(extra);
    p += extra.len();
    // HT / VHT / HE capabilities for the chosen operating channel
    // (rtw89 8852B caps as mac80211 adjusts them per association).
    p = super::wifi_ht::put_cap_ies(out, p, op, &bss.caps)?;
    if bss.wmm {
        put_ie(out, &mut p, IE_VENDOR, &WMM_INFO)?;
    }
    Some(p)
}

/// Deauthentication / disassociation with a reason code.
pub fn build_deauth(
    out: &mut [u8],
    subtype: u8,
    da: [u8; 6],
    sa: [u8; 6],
    bssid: [u8; 6],
    seq: u16,
    reason: u16,
) -> Option<usize> {
    let b = out.get_mut(..26)?;
    mgmt_hdr(b, subtype, da, sa, bssid, seq);
    b[24..26].copy_from_slice(&reason.to_le_bytes());
    Some(26)
}

/// Ethernet II -> 802.11 data frame from a station (ToDS): addr1 = BSSID,
/// addr2 = SA, addr3 = DA, then LLC/SNAP + ethertype + payload.  `qos`
/// selects a QoS Data frame with that TID.  Returns the frame length.
pub fn eth_to_data(
    eth: &[u8],
    bssid: [u8; 6],
    seq: u16,
    qos: Option<u8>,
    out: &mut [u8],
) -> Option<usize> {
    if eth.len() < 14 {
        return None;
    }
    let hl = if qos.is_some() { 26 } else { 24 };
    let payload = &eth[14..];
    let total = hl + 8 + payload.len();
    if out.len() < total {
        return None;
    }
    let fc0 = (FC_DATA << 2) | if qos.is_some() { 0x80 } else { 0 };
    put_hdr(out, fc0, 0x01, bssid, mac_at(eth, 6), mac_at(eth, 0), seq);
    if let Some(tid) = qos {
        out[24] = tid & 0x0F;
        out[25] = 0;
    }
    out[hl..hl + 6].copy_from_slice(&LLC_SNAP);
    out[hl + 6..hl + 8].copy_from_slice(&eth[12..14]);
    out[hl + 8..total].copy_from_slice(payload);
    Some(total)
}

/// Plaintext 802.11 data frame -> Ethernet II.  FromDS: DA = addr1,
/// SA = addr3; ToDS-less (IBSS-style) frames use addr2 as SA.  Frames
/// without an RFC 1042 / 802.1H SNAP header and null-data frames are
/// refused.
pub fn data_to_eth(f: &[u8], out: &mut [u8]) -> Option<usize> {
    let h = parse_hdr(f)?;
    if h.ftype != FC_DATA || h.subtype & 0x4 != 0 || h.to_ds {
        return None;
    }
    let body = f.get(h.len..)?;
    if body.len() < 8 || body[..3] != [0xAA, 0xAA, 0x03] {
        return None;
    }
    let oui = &body[3..6];
    if oui != [0, 0, 0] && oui != [0x00, 0x00, 0xF8] {
        return None;
    }
    let payload = &body[8..];
    let total = 14 + payload.len();
    if out.len() < total {
        return None;
    }
    let sa = if h.from_ds { h.addr3 } else { h.addr2 };
    out[0..6].copy_from_slice(&h.addr1);
    out[6..12].copy_from_slice(&sa);
    out[12..14].copy_from_slice(&body[6..8]);
    out[14..total].copy_from_slice(payload);
    Some(total)
}

/// Ethertype of a plaintext data frame body (after LLC/SNAP), if any.
pub fn data_ethertype(f: &[u8]) -> Option<u16> {
    let h = parse_hdr(f)?;
    let b = f.get(h.len..h.len + 8)?;
    if b[..6] != LLC_SNAP {
        return None;
    }
    Some(u16::from_be_bytes([b[6], b[7]]))
}
