// SPDX-License-Identifier: GPL-2.0-only
//! Hardware-independent IEEE 802.11 station (2026-12-16, pure, host-tested
//! against a simulated access point in `tests/kernel_unit_tests.rs`;
//! BOARD-UNVERIFIED: no radio backend implements `WifiHw` yet).
//!
//! The station is a SoftMAC state machine: the radio driver only moves
//! frames, tunes channels and (optionally) holds keys.  Everything else is
//! here, driven by two entry points:
//!
//! - `tick(hw, now_ms)` — timeouts, scan dwell, retries, beacon loss,
//!   reconnect back-off;
//! - `on_rx_frame(hw, frame, rssi, now_ms, eth_out)` — every received
//!   802.11 frame; a data frame for the host comes back as Ethernet II.
//!
//! Covered: active scan over a channel list (probe request, beacons and
//! probe responses, SSID/BSSID/channel/RSSI/RSN), Open System
//! authentication, association request with RSN IE + rates + minimal HT
//! capabilities, the WPA2-PSK 4-way handshake (PMK = PBKDF2, PTK = PRF-384,
//! EAPOL-Key MIC, replay counter, GTK unwrap from message 3) and the group
//! key handshake, deauthentication / disassociation, beacon-loss timeout,
//! reconnect, and software CCMP for unicast + group data (PN tracking,
//! replay refusal).  Added 2026-12-17: WPA3-SAE, OWE, PMF, and
//! WPA2/3-Enterprise (802.1X AKMs 1 and 5: EAP in EAPOL frames through
//! `wifi_eap`, PMK = first 32 octets of the MSK).  TKIP, WEP, FT, roaming
//! and power save are NOT implemented; an AP that requires any of them is
//! not offered for connection.
//!
//! Section numbers are IEEE 802.11-2016.

use super::wifi_crypto as wc;
use super::wifi_crypto::Akm;
use super::wifi_eap as eap;
use super::wifi_frame as wf;
use super::wifi_ht as ht;
use super::wifi_sae as sae;
use super::wpa2_ccmp as ccmp;

/// Radio backend contract.  The RTL8852BE driver (`wifi_rtl8852be`)
/// implements this once its firmware download, DMA rings and PHY/MAC init
/// exist; until then `wifi_net::probe()` returns `None`.
pub trait WifiHw {
    /// Transmit a management frame (header + body, no FCS) at a basic rate.
    fn tx_mgmt(&mut self, frame: &[u8]);
    /// Transmit a data frame (header + body, no FCS).  With software crypto
    /// the frame is already CCMP-protected; when `install_keys` returned
    /// `true` it is plaintext and the hardware encrypts.
    fn tx_data(&mut self, frame: &[u8]);
    /// Tune to a channel (2.4 GHz 1-14, 5 GHz 36-165).  `false` = channel
    /// not supported (skipped by the scan).
    fn set_channel(&mut self, ch: u8) -> bool;
    /// Offer a key to hardware crypto.  Return `false` to keep software
    /// CCMP (then received protected frames must be handed up with the
    /// Protected bit and the CCMP header intact).  `peer` is the BSSID for
    /// pairwise keys and broadcast for group keys.
    fn install_keys(&mut self, kind: KeyKind, key_id: u8, key: &[u8; 16], peer: [u8; 6]) -> bool;
    /// Remove all installed keys (disconnect).
    fn clear_keys(&mut self) {}
    /// Station MAC address.
    fn mac(&self) -> [u8; 6];
    /// Fill `buf` with random bytes (SNonce).  Must come from the kernel
    /// CSPRNG on hardware.
    fn fill_random(&mut self, buf: &mut [u8]);
    /// Tune to the association's operating channel (primary + width +
    /// centre).  `false` = this chandef is not supported; the station then
    /// falls back to 20 MHz on the primary.  Default: 20 MHz only.
    fn set_chan(&mut self, op: &ht::OpChan) -> bool {
        op.bw == ht::Bw::B20 && self.set_channel(op.primary)
    }
    /// The association completed (before any 4-way handshake): firmware
    /// station setup (rtw89 `rtw89_core_sta_link_assoc`).
    fn on_assoc(&mut self, _info: &AssocInfo) {}
    /// The association ended.
    fn on_disassoc(&mut self) {}
    /// RX Block Ack session for `tid` started (`Some((ssn, buf_size))`)
    /// or ended (`None`) — rtw89 `rtw89_fw_h2c_ba_cam`.
    fn rx_ba(&mut self, _tid: u8, _session: Option<(u16, u16)>) {}
    /// TX aggregation for `tid` granted by the AP with `buf_size`
    /// (`None` = stopped).
    fn tx_ba(&mut self, _tid: u8, _buf: Option<u16>) {}
    /// A scan started (`true`) or ended (`false`).  While it runs the
    /// radio must hand up beacons and probe responses of EVERY BSS: the
    /// RTL8852B's default RX filter checks beacons against the address
    /// CAM, which holds no BSSID before association, so a scan with the
    /// filter left alone hears nothing (board 2026-12-17: `wifi scan: no
    /// networks` next to a visible AP).  rtw89 does the same through
    /// mac80211's FIF_BCN_PRBRESP_PROMISC (`rtw89_ops_configure_filter`).
    fn scan_filter(&mut self, _open: bool) {}
    /// Device clock, Unix seconds (0 = not set).  Only 802.1X uses it:
    /// the RADIUS server's certificate validity is checked against it, and
    /// an Enterprise network is refused while the clock is not set.
    fn unix_time(&self) -> u64 {
        0
    }
}

/// What the radio needs to set the station up in firmware.
#[derive(Clone, Copy, Debug)]
pub struct AssocInfo {
    pub bssid: [u8; 6],
    pub aid: u16,
    pub op: ht::OpChan,
    /// The AP's capabilities (association response, else beacon).
    pub peer: ht::PeerCaps,
    /// Beacon RSSI, dBm.
    pub rssi: i8,
}

/// TX Block Ack session state for TID 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxBa {
    Off,
    /// ADDBA request sent (dialog token, deadline).
    Pending(u8, u64),
    On(u16),
    /// Refused or timed out: not asked again on this association.
    Refused,
}

/// TID used for all data (best effort; see `send_eth_inner`).
pub const DATA_TID: u8 = 0;
pub const ADDBA_TIMEOUT_MS: u64 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Pairwise,
    Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Scanning,
    /// Waiting before the next connection attempt.
    Backoff,
    Authenticating,
    Associating,
    /// 4-way handshake in progress (802.1X port closed).
    Handshake,
    Connected,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Scanning => "scanning",
            State::Backoff => "backoff",
            State::Authenticating => "authenticating",
            State::Associating => "associating",
            State::Handshake => "handshake",
            State::Connected => "connected",
        }
    }
}

/// Why the last join attempt (or association) ended - `wifi status`
/// `last_fail=` (2026-12-17: the first 5 Plus board run showed
/// `reconnects=12` against a WPA2/WPA3 network and no way to tell which
/// step failed).  Stable strings; never key material or a password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// SAE could not start (password-to-element failed).
    SaeStart,
    /// No answer to our SAE commit after `MGMT_RETRIES` tries: our frames
    /// do not reach the AP, or its answers are not received.
    SaeNoCommit,
    /// The AP sent its commit but never its confirm: it did not accept our
    /// confirm (a wrong password - hostapd answers one with silence - or
    /// a confirm that belonged to another commit).
    SaeNoConfirm,
    /// The AP's commit was malformed, in another group or encoding.
    SaeBadCommit,
    /// The AP's confirm did not verify (wrong password).
    SaeBadConfirm,
    /// SAE refused by the AP with a status code (`code`).
    SaeRefused,
    /// No answer to open-system authentication.
    AuthNoAnswer,
    /// Open-system authentication refused (`code` = status).
    AuthRefused,
    /// No answer to the association request.
    AssocNoAnswer,
    /// Association refused (`code` = status).
    AssocRefused,
    /// OWE key exchange failed.
    Owe,
    /// The 4-way handshake never started (no message 1).
    NoMsg1,
    /// Message 1 came, message 3 never did: the AP rejected our message 2
    /// MIC - with WPA2-PSK that is a wrong password.
    NoMsg3,
    /// Message 3 contradicted the beacon (RSN / RSNXE / missing IGTK).
    Msg3Mismatch,
    /// Deauthentication or disassociation from the AP (`code` = reason).
    Deauth,
    /// Beacons stopped.
    NoBeacons,
    /// 802.1X failure (see `eap_fail`).
    Eap,
}

impl Loss {
    pub fn as_str(self) -> &'static str {
        match self {
            Loss::SaeStart => "sae-start",
            Loss::SaeNoCommit => "sae-no-answer",
            Loss::SaeNoConfirm => "sae-no-confirm",
            Loss::SaeBadCommit => "sae-bad-commit",
            Loss::SaeBadConfirm => "sae-bad-confirm(wrong-password?)",
            Loss::SaeRefused => "sae-refused",
            Loss::AuthNoAnswer => "auth-no-answer",
            Loss::AuthRefused => "auth-refused",
            Loss::AssocNoAnswer => "assoc-no-answer",
            Loss::AssocRefused => "assoc-refused",
            Loss::Owe => "owe-failed",
            Loss::NoMsg1 => "handshake-no-msg1",
            Loss::NoMsg3 => "handshake-no-msg3(wrong-password?)",
            Loss::Msg3Mismatch => "handshake-msg3-mismatch",
            Loss::Deauth => "deauth",
            Loss::NoBeacons => "beacon-loss",
            Loss::Eap => "eap",
        }
    }
}

/// 2.4 GHz channels scanned by default.
pub const CHANNELS_24: [u8; 13] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
/// 5 GHz channels (UNII-1..3, no DFS-only distinction: active probing on a
/// DFS channel is the radio's regulatory responsibility).
pub const CHANNELS_5: [u8; 25] = [
    36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140, 144,
    149, 153, 157, 161, 165,
];

pub const SCAN_DWELL_MS: u64 = 120;
pub const MGMT_TIMEOUT_MS: u64 = 300;
/// SAE step timeout (mac80211 `IEEE80211_AUTH_TIMEOUT_SAE`, 2 s): an AP
/// computes its commit with a hunting-and-pecking loop or H2E, and the
/// first exchange on a channel follows our own retune + calibration.
pub const SAE_TIMEOUT_MS: u64 = 2000;
pub const MGMT_RETRIES: u8 = 3;
pub const HANDSHAKE_TIMEOUT_MS: u64 = 4000;
/// 802.1X: longest wait for the next EAP packet (the server may query a
/// directory between two), EAPOL-Start after this long without one, and
/// consecutive failed authentications before the station stops trying
/// (a wrong password retried forever would lock a directory account).
pub const EAP_STEP_MS: u64 = 10_000;
pub const EAPOL_START_MS: u64 = 1000;
pub const EAP_MAX_FAILURES: u8 = 3;
/// How long an outer EAP-Failure that came while the password verdict was
/// open waits for the server to say otherwise inside the tunnel
/// (`EapPeer::failure_held`).
pub const EAP_FAILURE_HOLD_MS: u64 = 1500;
pub const BEACON_LOSS_MS: u64 = 4000;
/// Association status 30, "refused temporarily; try again later".
pub const ST_REFUSED_TEMPORARILY: u16 = 30;
/// Timeout Interval element (9.4.2.48) and its Association Comeback type.
pub const IE_TIMEOUT_INTERVAL: u8 = 56;
pub const TIE_ASSOC_COMEBACK: u8 = 3;
/// Comebacks per attempt, and the longest wait honoured for one.
pub const ASSOC_COMEBACKS: u8 = 3;
pub const ASSOC_COMEBACK_MAX_MS: u64 = 10_000;
pub const BACKOFF_MS: u64 = 2000;
pub const MAX_BSS: usize = 32;
const MAX_CH: usize = 48;
const BUF: usize = 2400;
/// Largest EAPOL PDU sent or received: an EAP-TLS fragment (1398 octets
/// from us, the server's own choice the other way) plus the EAP-TLS, EAP
/// and EAPOL headers.
const EAPOL_MAX: usize = 2048;
const EAPOL_KEY_MAX: usize = 512;
const EAPOL_TYPE_EAP: u8 = 0;
const EAPOL_TYPE_START: u8 = 1;

// EAPOL-Key (12.7.2) field offsets from the start of the 802.1X header.
const EK_INFO: usize = 5;
const EK_REPLAY: usize = 9;
const EK_NONCE: usize = 17;
/// Key RSC: 8 bytes after the 16-byte Key IV (802.1X header 4 + body 61).
const EK_RSC: usize = 65;
const EK_MIC: usize = 81;
const EK_DATA_LEN: usize = 97;
const EK_DATA: usize = 99;

pub const KI_VER_AES: u16 = 2;
pub const KI_PAIRWISE: u16 = 1 << 3;
pub const KI_INSTALL: u16 = 1 << 6;
pub const KI_ACK: u16 = 1 << 7;
pub const KI_MIC: u16 = 1 << 8;
pub const KI_SECURE: u16 = 1 << 9;
pub const KI_ENC: u16 = 1 << 12;

/// PMK from a WPA2 passphrase (8-63 printable characters) or a 64-hex PSK
/// (12.4.7.3 / Annex J.4).  `None` for anything else.
pub fn pmk_from_passphrase(pass: &[u8], ssid: &[u8]) -> Option<[u8; 32]> {
    let mut pmk = [0u8; 32];
    if pass.len() == 64 {
        for (i, c) in pass.chunks(2).enumerate() {
            let s = core::str::from_utf8(c).ok()?;
            pmk[i] = u8::from_str_radix(s, 16).ok()?;
        }
        return Some(pmk);
    }
    if pass.len() < 8 || pass.len() > 63 || ssid.is_empty() || ssid.len() > 32 {
        return None;
    }
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(pass, ssid, 4096, &mut pmk);
    Some(pmk)
}

/// PRF-n (12.7.1.2): HMAC-SHA1(K, A || 0 || B || i) concatenated.
pub fn prf(key: &[u8], label: &[u8], data: &[u8], out: &mut [u8]) {
    use hmac::{Hmac, Mac};
    let mut i = 0u8;
    let mut pos = 0;
    while pos < out.len() {
        let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(key).expect("hmac key");
        m.update(label);
        m.update(&[0]);
        m.update(data);
        m.update(&[i]);
        let d = m.finalize().into_bytes();
        let n = (out.len() - pos).min(20);
        out[pos..pos + n].copy_from_slice(&d[..n]);
        pos += n;
        i = i.wrapping_add(1);
    }
}

/// PTK (12.7.1.3) for CCMP: 48 bytes = KCK | KEK | TK.
pub fn derive_ptk(
    pmk: &[u8; 32],
    aa: [u8; 6],
    spa: [u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> [u8; 48] {
    let mut d = [0u8; 76];
    let (lo, hi) = if aa <= spa { (aa, spa) } else { (spa, aa) };
    d[..6].copy_from_slice(&lo);
    d[6..12].copy_from_slice(&hi);
    let (nl, nh) = if anonce <= snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };
    d[12..44].copy_from_slice(nl);
    d[44..76].copy_from_slice(nh);
    let mut ptk = [0u8; 48];
    prf(pmk, b"Pairwise key expansion", &d, &mut ptk);
    ptk
}

/// Find the GTK KDE (12.7.2, OUI 00-0F-AC type 1) in decrypted Key Data.
/// Returns (key id, key).
pub fn find_gtk(kd: &[u8]) -> Option<(u8, [u8; 16])> {
    let mut p = 0;
    while p + 2 <= kd.len() {
        let t = kd[p];
        let n = kd[p + 1] as usize;
        if t == 0xDD && n == 0 {
            break; // padding
        }
        let v = kd.get(p + 2..p + 2 + n)?;
        if t == 0xDD && n >= 6 + 16 && v[..4] == [0x00, 0x0F, 0xAC, 0x01] {
            let mut k = [0u8; 16];
            k.copy_from_slice(&v[6..22]);
            return Some((v[4] & 3, k));
        }
        p += 2 + n;
    }
    None
}

/// Key RSC of an EAPOL-Key frame: the group key's PN, 48-bit little
/// endian (12.7.2; the upper two octets are 0 for CCMP).
pub fn key_rsc(e: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    if let Some(r) = e.get(EK_RSC..EK_RSC + 8) {
        b.copy_from_slice(r);
    }
    u64::from_le_bytes(b) & 0xFFFF_FFFF_FFFF
}

/// Console-safe SSID: bytes outside 0x20..=0x7E, `"` and `\` become `\xNN`
/// (SSIDs come from the air; raw bytes could carry terminal escapes).
/// Writes into `out`, returns the length (stops before a partial escape).
pub fn escape_ssid(ssid: &[u8], out: &mut [u8]) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut n = 0;
    for &c in ssid {
        if (0x20..=0x7E).contains(&c) && c != b'"' && c != b'\\' {
            if n + 1 > out.len() {
                break;
            }
            out[n] = c;
            n += 1;
        } else {
            if n + 4 > out.len() {
                break;
            }
            out[n..n + 4].copy_from_slice(&[
                b'\\',
                b'x',
                HEX[(c >> 4) as usize],
                HEX[(c & 15) as usize],
            ]);
            n += 4;
        }
    }
    n
}

/// Counters for `wifi status`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub rx_data: u32,
    pub tx_data: u32,
    pub rx_dropped: u32,
    pub mic_failures: u32,
    pub replays: u32,
    pub eapol_bad_mic: u32,
    pub reconnects: u32,
    pub beacon_losses: u32,
    pub deauths: u32,
    /// Connect scans that ended without a usable BSS of the wanted SSID
    /// (not heard, or no security mode we may use).
    pub not_found: u32,
    /// Protected management frames whose CCMP check failed (`mic_failures`
    /// counts data frames only since 2026-12-17).
    pub mgmt_mic_failures: u32,
}

/// Status snapshot for the console.
#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub state: State,
    /// AKM of the association (`None` = open).
    pub akm: Option<Akm>,
    /// Management frame protection negotiated.
    pub pmf: bool,
    pub bss: Option<wf::BssInfo>,
    pub stats: Stats,
    /// Operating channel of the association (connected only).
    pub op: Option<ht::OpChan>,
    pub aid: u16,
    pub tx_ba: TxBa,
    /// Bit per TID with an RX Block Ack session.
    pub rx_ba: u8,
    /// Downgrade lock in force (`TD_*` bits): from `wifi connect --wpa3`,
    /// a Transition Disable KDE or an earlier SAE / OWE association.
    pub td_lock: u8,
    /// 802.1X configured: the EAP method.
    pub eap_method: Option<eap::Method>,
    /// Why the last 802.1X authentication failed (stable string via
    /// `as_str`; never a password or certificate content).
    pub eap_fail: Option<eap::Fail>,
    /// The TLS tunnel used the extended master secret (RFC 7627).
    pub eap_ems: bool,
    /// Consecutive failed authentications (stops at `EAP_MAX_FAILURES`).
    pub eap_failures: u8,
    /// Why the last attempt ended, with the AP's status / reason code
    /// where it gave one (0 otherwise).
    pub last_loss: Option<(Loss, u16)>,
}

/// WFA WPA3 Transition Disable bits (KDE 50-6F-9A:0x20).
pub const TD_WPA3_PERSONAL: u8 = 1 << 0;
pub const TD_ENHANCED_OPEN: u8 = 1 << 3;
/// WPA3-Enterprise: PMF is required from then on (the WFA spec's only
/// station rule for this bit, as wpa_supplicant applies it).
pub const TD_WPA3_ENTERPRISE: u8 = 1 << 2;

/// Transition Disable KDE (WPA3 spec 13.4) in decrypted Key Data: the
/// bitmap, or 0 when absent.
pub fn find_transition_disable(kd: &[u8]) -> u8 {
    wf::ies(kd)
        .find_map(|(id, v)| {
            (id == 0xDD && v.len() >= 5 && v[..4] == [0x50, 0x6F, 0x9A, 0x20]).then(|| v[4])
        })
        .unwrap_or(0)
}

/// Strength of what a BSS offers, for `record_bss`: WPA3 / OWE above WPA2
/// above anything else.
fn sec_rank(b: &wf::BssInfo) -> u8 {
    if b.offers_sae() || b.offers_owe() || (b.offers_8021x() && b.rsn.is_some_and(|r| r.mfpr)) {
        3
    } else if b.offers_psk() || b.offers_8021x() {
        2
    } else if b.rsn.is_some() || b.privacy {
        1
    } else {
        0
    }
}

/// SAE status codes (9.4.1.9).
const ST_SUCCESS: u16 = 0;
const ST_ANTI_CLOGGING: u16 = 76;
const ST_GROUP_UNSUPPORTED: u16 = 77;
const ST_SAE_H2E: u16 = 126;
/// SA Query (11.13): retry every 201 ms, give up after 1 s.
pub const SA_QUERY_RETRY_MS: u64 = 201;
pub const SA_QUERY_TRIES: u8 = 5;
/// Action category SA Query (9.6.9).
const CAT_SA_QUERY: u8 = 8;

/// One SAE authentication in progress (12.4.8.6, station side only).
struct SaeRun {
    sae: sae::Sae,
    h2e: bool,
    send_confirm: u16,
    confirmed: bool,
    token: [u8; 128],
    token_len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanPurpose {
    List,
    Connect,
}

pub struct WifiSta {
    mac: [u8; 6],
    state: State,
    seq: wf::SeqCounter,
    // configuration
    want: bool,
    ssid: [u8; 32],
    ssid_len: usize,
    /// PSK from a WPA2 passphrase (or 64 hex digits).
    psk: Option<[u8; 32]>,
    /// The password itself, for SAE (its element depends on both MAC
    /// addresses, so it cannot be reduced to a PMK in advance).  RAM only,
    /// wiped by `disconnect`.
    pass: [u8; 128],
    pass_len: usize,
    /// Downgrade lock for the configured network (`TD_*` bits, WFA WPA3
    /// Transition Disable bitmap): set by a Transition Disable KDE in
    /// message 3 or by our own successful SAE / OWE association; from then
    /// on a WPA2-PSK (bit 0) or plain open (bit 3) BSS of the same SSID is
    /// not joined, so a forged WPA2-only beacon cannot pull a later
    /// reconnect down (security review 2026-12-17).  Reset by `wifi
    /// connect` (a new configuration), never by a reconnect.
    td_lock: u8,
    /// PMK of the current association (PSK, SAE or OWE).
    pmk: Option<[u8; 32]>,
    akm: Option<Akm>,
    pmf: bool,
    sae: Option<SaeRun>,
    owe: Option<sae::OweKey>,
    /// RSN element (+ RSNXE) sent in the association request; message 2
    /// carries the same bytes (12.7.6.3).
    assoc_ie: [u8; 48],
    assoc_ie_len: usize,
    h2e_used: bool,
    igtk: Option<(u16, [u8; 16])>,
    rx_ipn: Option<u64>,
    rx_pn_mgmt: Option<u64>,
    /// SA Query in flight: (transaction id, next deadline, tries).
    sa_query: Option<(u16, u64, u8)>,
    /// 802.1X supplicant (configured by `connect_enterprise`; kept across
    /// reconnects, restarted for each association, dropped by
    /// `disconnect` - its Drop wipes the password and the MSK).
    eap: Option<eap::EapPeer>,
    eap_fail: Option<eap::Fail>,
    eap_failures: u8,
    eap_ems: bool,
    /// `wifi status` `last_fail=` (kept across attempts until the next).
    last_loss: Option<(Loss, u16)>,
    /// EAPOL message 1 seen in this association (tells "no message 1"
    /// from "no message 3" when the handshake times out).
    m1_seen: bool,
    /// EAPOL-Start schedule while no EAP request came: (next, left).
    eapol_start: Option<(u64, u8)>,
    /// When a held EAP-Failure becomes the verdict.
    eap_hold: Option<u64>,
    // scan
    channels: [u8; MAX_CH],
    n_channels: usize,
    scan_idx: usize,
    scan_purpose: ScanPurpose,
    cur_channel: u8,
    bss: [Option<wf::BssInfo>; MAX_BSS],
    scan_done: bool,
    /// The dwell on the channel just tuned has not started yet: it starts
    /// at the first `tick` AFTER the retune returned (see `scan_channel`).
    dwell_pending: bool,
    // current BSS
    target: Option<wf::BssInfo>,
    deadline: u64,
    retries: u8,
    /// Association comebacks taken in this attempt (status 30).
    comebacks: u8,
    last_beacon: u64,
    op: ht::OpChan,
    aid: u16,
    associated: bool,
    tx_ba: TxBa,
    rx_ba: u8,
    ba_dialog: u8,
    /// Last accepted unicast QoS data sequence number per TID (bounds the
    /// starting sequence number of an ADDBA request).
    rx_seq: [Option<u16>; 8],
    // keys
    anonce: [u8; 32],
    snonce: [u8; 32],
    msg1_replay: u64,
    replay: Option<u64>,
    ptk_pending: Option<[u8; 48]>,
    kck: [u8; 16],
    kek: [u8; 16],
    tk: Option<[u8; 16]>,
    gtk: [Option<[u8; 16]>; 4],
    gtk_id: u8,
    hw_ptk: bool,
    hw_gtk: bool,
    tx_pn: u64,
    rx_pn_uc: Option<u64>,
    rx_pn_gtk: [Option<u64>; 4],
    stats: Stats,
    tx: [u8; BUF],
    work: [u8; BUF],
}

impl WifiSta {
    pub fn new(mac: [u8; 6]) -> Self {
        WifiSta {
            mac,
            state: State::Idle,
            seq: wf::SeqCounter::default(),
            want: false,
            ssid: [0; 32],
            ssid_len: 0,
            psk: None,
            pass: [0; 128],
            pass_len: 0,
            td_lock: 0,
            pmk: None,
            akm: None,
            pmf: false,
            sae: None,
            owe: None,
            assoc_ie: [0; 48],
            assoc_ie_len: 0,
            h2e_used: false,
            igtk: None,
            rx_ipn: None,
            rx_pn_mgmt: None,
            sa_query: None,
            eap: None,
            eap_fail: None,
            eap_failures: 0,
            eap_ems: false,
            last_loss: None,
            m1_seen: false,
            eapol_start: None,
            eap_hold: None,
            channels: [0; MAX_CH],
            n_channels: 0,
            scan_idx: 0,
            scan_purpose: ScanPurpose::List,
            cur_channel: 0,
            bss: [None; MAX_BSS],
            scan_done: false,
            dwell_pending: false,
            target: None,
            deadline: 0,
            retries: 0,
            comebacks: 0,
            last_beacon: 0,
            op: ht::OpChan::bw20(1, ht::PhyMode::Legacy),
            aid: 0,
            associated: false,
            tx_ba: TxBa::Off,
            rx_ba: 0,
            ba_dialog: 0,
            rx_seq: [None; 8],
            anonce: [0; 32],
            snonce: [0; 32],
            msg1_replay: 0,
            replay: None,
            ptk_pending: None,
            kck: [0; 16],
            kek: [0; 16],
            tk: None,
            gtk: [None; 4],
            gtk_id: 0,
            hw_ptk: false,
            hw_gtk: false,
            tx_pn: 0,
            rx_pn_uc: None,
            rx_pn_gtk: [None; 4],
            stats: Stats::default(),
            tx: [0; BUF],
            work: [0; BUF],
        }
    }

    pub fn state(&self) -> State {
        self.state
    }
    pub fn is_connected(&self) -> bool {
        self.state == State::Connected
    }
    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }
    pub fn status(&self) -> Status {
        Status {
            state: self.state,
            akm: self.akm,
            pmf: self.pmf,
            bss: if self.state == State::Connected {
                self.target
            } else {
                None
            },
            stats: self.stats,
            op: (self.state == State::Connected).then_some(self.op),
            aid: self.aid,
            tx_ba: self.tx_ba,
            rx_ba: self.rx_ba,
            td_lock: self.td_lock,
            eap_method: self.eap.as_ref().map(eap::EapPeer::method),
            eap_fail: self.eap_fail,
            eap_ems: self.eap_ems,
            eap_failures: self.eap_failures,
            last_loss: self.last_loss,
        }
    }
    /// True once a list scan has walked every channel.
    pub fn scan_done(&self) -> bool {
        self.scan_done
    }
    pub fn scan_results(&self) -> impl Iterator<Item = &wf::BssInfo> {
        self.bss.iter().flatten()
    }

    /// Use `channels` for scans (first `MAX_CH` kept).
    pub fn set_channels(&mut self, channels: &[u8]) {
        let n = channels.len().min(MAX_CH);
        self.channels[..n].copy_from_slice(&channels[..n]);
        self.n_channels = n;
    }

    fn ensure_channels(&mut self) {
        if self.n_channels == 0 {
            let mut all = [0u8; 38];
            all[..13].copy_from_slice(&CHANNELS_24);
            all[13..].copy_from_slice(&CHANNELS_5);
            self.set_channels(&all);
        }
    }

    /// Start a list scan.  Refused (`false`) while connected or connecting:
    /// leaving the operating channel would drop the link; the previous
    /// results stay readable.
    pub fn start_scan(&mut self, hw: &mut dyn WifiHw, now: u64) -> bool {
        if !matches!(self.state, State::Idle | State::Backoff) || self.want {
            return false;
        }
        self.begin_scan(hw, ScanPurpose::List, now);
        true
    }

    /// Configure the network and start connecting.  `pass` empty = open
    /// network or Enhanced Open (OWE); otherwise WPA3-SAE when the AP
    /// offers it, else WPA2-PSK.  Returns `false` for a password neither
    /// can use (WPA2 needs 8-63 characters or 64 hex digits; SAE takes
    /// 1-128 octets).
    pub fn connect(&mut self, hw: &mut dyn WifiHw, ssid: &[u8], pass: &[u8], now: u64) -> bool {
        if ssid.is_empty() || ssid.len() > 32 || pass.len() > self.pass.len() {
            return false;
        }
        let psk = if pass.is_empty() {
            None
        } else {
            pmk_from_passphrase(pass, ssid)
        };
        self.connect_pmk(hw, ssid, psk, now);
        self.pass[..pass.len()].copy_from_slice(pass);
        self.pass_len = pass.len();
        true
    }

    /// `connect` that never joins WPA2-PSK or plain open: the downgrade
    /// lock is set before the first scan, so not even the FIRST join of
    /// the network can be pulled down to WPA2 by a forged beacon (the lock
    /// otherwise starts only at the first WPA3 association).  With a
    /// password only WPA3-SAE joins, without one only Enhanced Open (OWE).
    /// Security review 2026-12-17; BOARD-UNVERIFIED.
    pub fn connect_wpa3_only(
        &mut self,
        hw: &mut dyn WifiHw,
        ssid: &[u8],
        pass: &[u8],
        now: u64,
    ) -> bool {
        if !self.connect(hw, ssid, pass, now) {
            return false;
        }
        // The scan just started; the BSS is chosen when it ends.
        self.td_lock = TD_WPA3_PERSONAL | TD_ENHANCED_OPEN;
        true
    }

    /// As `connect` with a precomputed PMK (`None` = open).
    pub fn connect_pmk(
        &mut self,
        hw: &mut dyn WifiHw,
        ssid: &[u8],
        pmk: Option<[u8; 32]>,
        now: u64,
    ) {
        self.leave(hw, 3);
        self.ssid[..ssid.len()].copy_from_slice(ssid);
        self.ssid_len = ssid.len();
        self.psk = pmk;
        self.td_lock = 0;
        self.pass.fill(0);
        self.pass_len = 0;
        self.eap = None;
        self.eap_fail = None;
        self.eap_failures = 0;
        self.eap_ems = false;
        self.last_loss = None;
        self.want = true;
        self.begin_scan(hw, ScanPurpose::Connect, now);
    }

    /// Forget the network and leave it (deauth reason 3, leaving).
    pub fn disconnect(&mut self, hw: &mut dyn WifiHw) {
        if self.state == State::Scanning {
            hw.scan_filter(false);
        }
        self.want = false;
        self.psk = None;
        self.pass.fill(0);
        self.pass_len = 0;
        self.eap = None;
        self.leave(hw, 3);
        self.state = State::Idle;
    }

    /// Join a WPA2/WPA3-Enterprise network (802.1X) with `cfg`.  Only a
    /// BSS of `ssid` offering AKM 1 or 5 with CCMP is joined; AKM 5 with
    /// PMF is preferred.  `wpa3_only` = PMF required from the first join
    /// (WPA3-Enterprise; a beacon forged without PMF cannot pull the
    /// station down).  Credentials stay in RAM until `disconnect` or
    /// another `connect*`.  2026-12-17, BOARD-UNVERIFIED.
    pub fn connect_enterprise(
        &mut self,
        hw: &mut dyn WifiHw,
        ssid: &[u8],
        cfg: eap::Config,
        wpa3_only: bool,
        now: u64,
    ) -> bool {
        if ssid.is_empty() || ssid.len() > 32 {
            return false;
        }
        self.connect_pmk(hw, ssid, None, now);
        // The scan just started; the BSS is chosen when it ends.
        let seeds = Self::eap_seeds(hw);
        self.eap = Some(eap::EapPeer::new(cfg, seeds));
        if wpa3_only {
            self.td_lock = TD_WPA3_ENTERPRISE;
        }
        true
    }

    fn eap_seeds(hw: &mut dyn WifiHw) -> eap::Seeds {
        let mut s = eap::Seeds {
            tls: super::wifi_tls12::Seeds {
                client_random: [0; 32],
                x25519: [0; 32],
                p256: [0; 32],
            },
            peer_challenge: [0; 16],
        };
        hw.fill_random(&mut s.tls.client_random);
        hw.fill_random(&mut s.tls.x25519);
        hw.fill_random(&mut s.tls.p256);
        hw.fill_random(&mut s.peer_challenge);
        s
    }

    fn begin_scan(&mut self, hw: &mut dyn WifiHw, purpose: ScanPurpose, now: u64) {
        self.ensure_channels();
        self.scan_purpose = purpose;
        self.scan_idx = 0;
        self.scan_done = false;
        self.bss = [None; MAX_BSS];
        self.state = State::Scanning;
        hw.scan_filter(true);
        self.scan_channel(hw, now);
    }

    /// Tune to `channels[scan_idx]` (skipping unsupported ones) and probe.
    fn scan_channel(&mut self, hw: &mut dyn WifiHw, now: u64) {
        while self.scan_idx < self.n_channels {
            let ch = self.channels[self.scan_idx];
            if hw.set_channel(ch) {
                self.cur_channel = ch;
                let ssid_len = if self.scan_purpose == ScanPurpose::Connect {
                    self.ssid_len
                } else {
                    0
                };
                let seq = self.seq.next();
                let ssid = self.ssid;
                if let Some(n) =
                    wf::build_probe_req(&mut self.tx, self.mac, &ssid[..ssid_len], ch, seq)
                {
                    hw.tx_mgmt(&self.tx[..n]);
                }
                // The dwell is counted from the next tick, not from `now`:
                // `now` was read BEFORE `set_channel`, and a retune can
                // block for a long time (the RTL8852B ran RX DCK + IQK on
                // every hop until 2026-12-17), which can leave no time on
                // the channel at all - suspected (board-unverified) reason
                // a `wifi scan` heard 4 of 38 channels and missed a network.
                self.deadline = now + SCAN_DWELL_MS;
                self.dwell_pending = true;
                return;
            }
            self.scan_idx += 1;
        }
        self.finish_scan(hw, now);
    }

    fn finish_scan(&mut self, hw: &mut dyn WifiHw, now: u64) {
        self.scan_done = true;
        hw.scan_filter(false);
        if self.scan_purpose == ScanPurpose::List || !self.want {
            self.state = State::Idle;
            return;
        }
        match self.choose_bss() {
            Some((b, akm)) => {
                self.target = Some(b);
                self.akm = akm;
                let r = b.rsn.unwrap_or_default();
                // PMF whenever the AP is capable (MFPC; `rsn_usable` already
                // demands BIP-CMAC-128 then), not only when the AKM or the AP
                // requires it: a WPA2 AP that merely offers PMF otherwise
                // stays open to forged deauths (security review 2026-12-17;
                // "PMF optional" as NetworkManager, Android and iOS default).
                self.pmf = akm.is_some() && (r.mfpc || akm.is_some_and(|a| a.requires_pmf()));
                self.pmk = match akm {
                    Some(Akm::Psk | Akm::PskSha256) => self.psk,
                    _ => None,
                };
                self.retries = 0;
                self.start_auth(hw, now);
            }
            None => {
                self.stats.not_found += 1;
                self.backoff(now);
            }
        }
    }

    /// The BSS and AKM to join (strongest signal within the best mode):
    /// with a password SAE, then PSK-SHA256, then PSK; without one OWE
    /// (also through an open BSS's OWE transition element), then open.
    fn choose_bss(&self) -> Option<(wf::BssInfo, Option<Akm>)> {
        let ssid = &self.ssid[..self.ssid_len];
        let mut best: Option<(u8, wf::BssInfo, Option<Akm>)> = None;
        let mut consider = |rank: u8, b: wf::BssInfo, akm: Option<Akm>| {
            let better = match &best {
                None => true,
                Some((r, cur, _)) => rank > *r || (rank == *r && b.rssi > cur.rssi),
            };
            if better {
                best = Some((rank, b, akm));
            }
        };
        for b in self.bss.iter().flatten() {
            if self.eap.is_some() {
                if b.ssid() != ssid || !b.offers_8021x() {
                    continue;
                }
                let r = b.rsn.unwrap_or_default();
                if self.td_lock & TD_WPA3_ENTERPRISE != 0 && !r.mfpc {
                    continue;
                }
                // AKM 5 (SHA-256 KDF, CMAC MIC) whenever PMF is usable.
                let akm = if r.has_akm(5) && (r.mfpc || !r.has_akm(1)) {
                    Akm::EapSha256
                } else {
                    Akm::Eap
                };
                consider(2 + u8::from(r.mfpc) + u8::from(r.mfpr), *b, Some(akm));
                continue;
            }
            if self.pass_len > 0 || self.psk.is_some() {
                if b.ssid() != ssid {
                    continue;
                }
                let r = b.rsn.unwrap_or_default();
                if self.pass_len > 0 && b.offers_sae() {
                    consider(4, *b, Some(Akm::Sae));
                } else if self.psk.is_some()
                    && b.offers_psk()
                    && self.td_lock & TD_WPA3_PERSONAL == 0
                {
                    if r.has_akm(6) && r.mfpc {
                        consider(3, *b, Some(Akm::PskSha256));
                    } else {
                        consider(2, *b, Some(Akm::Psk));
                    }
                }
            } else if b.ssid() == ssid && b.offers_owe() {
                consider(4, *b, Some(Akm::Owe));
            } else if b.ssid() == ssid && b.is_open() {
                // OWE transition: the paired (usually hidden) OWE BSS.
                if let Some(t) = b.owe_trans {
                    if let Some(o) = self
                        .bss
                        .iter()
                        .flatten()
                        .find(|o| o.bssid == t.bssid && o.offers_owe())
                    {
                        let mut o = *o;
                        o.ssid = t.ssid;
                        o.ssid_len = t.ssid_len;
                        consider(4, o, Some(Akm::Owe));
                        continue;
                    }
                }
                if self.td_lock & TD_ENHANCED_OPEN == 0 {
                    consider(1, *b, None);
                }
            }
        }
        best.map(|(_, b, a)| (b, a))
    }

    fn backoff(&mut self, now: u64) {
        self.state = State::Backoff;
        self.deadline = now + BACKOFF_MS;
    }

    fn start_auth(&mut self, hw: &mut dyn WifiHw, now: u64) {
        let Some(b) = self.target else { return };
        // Widest chandef both sides support (mac80211
        // ieee80211_determine_ap_chan); a radio that cannot tune it falls
        // back to 20 MHz on the primary, same PHY mode.
        let mut op = ht::select(b.channel, &b.caps);
        if !hw.set_chan(&op) {
            op = ht::OpChan::bw20(b.channel, op.mode);
            if !hw.set_chan(&op) && !hw.set_channel(b.channel) {
                self.backoff(now);
                return;
            }
        }
        self.op = op;
        self.cur_channel = b.channel;
        self.state = State::Authenticating;
        self.deadline = now + MGMT_TIMEOUT_MS;
        if self.akm == Some(Akm::Sae) {
            self.deadline = now + SAE_TIMEOUT_MS;
            if !self.sae_start(hw, &b) {
                self.lose(hw, now, false, Loss::SaeStart, 0);
            }
            return;
        }
        let seq = self.seq.next();
        if let Some(n) = wf::build_auth(&mut self.tx, b.bssid, self.mac, b.bssid, seq, 1, 0) {
            hw.tx_mgmt(&self.tx[..n]);
        }
    }

    /// New SAE commit (12.4.4): password element by hash-to-element when
    /// the AP advertises it (RSNXE), else hunting-and-pecking.
    fn sae_start(&mut self, hw: &mut dyn WifiHw, b: &wf::BssInfo) -> bool {
        let pass = &self.pass[..self.pass_len];
        let h2e = b.h2e;
        let pwe = if h2e {
            sae::derive_pt(b.ssid(), pass, &[])
                .and_then(|pt| sae::pwe_from_pt(&pt, self.mac, b.bssid))
        } else {
            sae::pwe_hnp(self.mac, b.bssid, pass)
        };
        let Some(pwe) = pwe else { return false };
        let mut run = None;
        for _ in 0..8 {
            let mut rand = [0u8; 32];
            let mut mask = [0u8; 32];
            hw.fill_random(&mut rand);
            hw.fill_random(&mut mask);
            if let Some(s) = sae::Sae::commit(pwe, rand, mask) {
                run = Some(s);
                break;
            }
        }
        let Some(s) = run else { return false };
        self.sae = Some(SaeRun {
            sae: s,
            h2e,
            send_confirm: 0,
            confirmed: false,
            token: [0; 128],
            token_len: 0,
        });
        self.sae_send_commit(hw);
        true
    }

    fn sae_send_commit(&mut self, hw: &mut dyn WifiHw) {
        let Some(b) = self.target else { return };
        let Some(r) = &self.sae else { return };
        let mut body = [0u8; 2 + 128 + 96 + 3 + 128];
        let mut n = 0;
        body[..2].copy_from_slice(&sae::GROUP.to_le_bytes());
        n += 2;
        // Anti-clogging token: after the group (status 0), or in a
        // container element after the element (status 126).
        if !r.h2e && r.token_len > 0 {
            body[n..n + r.token_len].copy_from_slice(&r.token[..r.token_len]);
            n += r.token_len;
        }
        body[n..n + 96].copy_from_slice(&r.sae.commit_fields());
        n += 96;
        if r.h2e && r.token_len > 0 {
            body[n] = wf::IE_EXT;
            body[n + 1] = (1 + r.token_len) as u8;
            body[n + 2] = wf::EXT_ACT;
            body[n + 3..n + 3 + r.token_len].copy_from_slice(&r.token[..r.token_len]);
            n += 3 + r.token_len;
        }
        let status = if r.h2e { ST_SAE_H2E } else { ST_SUCCESS };
        let seq = self.seq.next();
        if let Some(m) =
            wf::build_sae_auth(&mut self.tx, b.bssid, self.mac, seq, 1, status, &body[..n])
        {
            hw.tx_mgmt(&self.tx[..m]);
        }
    }

    fn sae_send_confirm(&mut self, hw: &mut dyn WifiHw) {
        let Some(b) = self.target else { return };
        let Some(r) = &mut self.sae else { return };
        r.send_confirm = r.send_confirm.wrapping_add(1);
        let mut body = [0u8; 34];
        body[..2].copy_from_slice(&r.send_confirm.to_le_bytes());
        body[2..].copy_from_slice(&r.sae.confirm(r.send_confirm));
        let seq = self.seq.next();
        if let Some(m) =
            wf::build_sae_auth(&mut self.tx, b.bssid, self.mac, seq, 2, ST_SUCCESS, &body)
        {
            hw.tx_mgmt(&self.tx[..m]);
        }
    }

    /// An SAE authentication frame from the AP (algorithm 3).
    fn on_sae_auth(&mut self, hw: &mut dyn WifiHw, body: &[u8], now: u64) {
        if body.len() < 6 || self.sae.is_none() {
            return;
        }
        let tr = u16::from_le_bytes([body[2], body[3]]);
        let status = u16::from_le_bytes([body[4], body[5]]);
        let f = &body[6..];
        let h2e = self.sae.as_ref().is_some_and(|r| r.h2e);
        match (tr, status) {
            (1, ST_ANTI_CLOGGING) => {
                // Token: after the group, or in the container element.
                if f.len() < 2 || u16::from_le_bytes([f[0], f[1]]) != sae::GROUP {
                    return;
                }
                let tok = if h2e {
                    wf::ies(&f[2..]).find_map(|(id, v)| {
                        (id == wf::IE_EXT && v.first() == Some(&wf::EXT_ACT)).then(|| &v[1..])
                    })
                } else {
                    Some(&f[2..])
                };
                let Some(tok) = tok.filter(|t| !t.is_empty() && t.len() <= 128) else {
                    return;
                };
                if let Some(r) = &mut self.sae {
                    r.token[..tok.len()].copy_from_slice(tok);
                    r.token_len = tok.len();
                }
                self.sae_send_commit(hw);
                self.deadline = now + SAE_TIMEOUT_MS;
            }
            (1, ST_SUCCESS | ST_SAE_H2E) => {
                // The AP's commit: same encoding as ours, group 19 only.
                if (status == ST_SAE_H2E) != h2e
                    || f.len() < 2 + 96
                    || u16::from_le_bytes([f[0], f[1]]) != sae::GROUP
                {
                    self.lose(hw, now, false, Loss::SaeBadCommit, status);
                    return;
                }
                let Some(r) = &mut self.sae else { return };
                if !r.confirmed {
                    if r.sae.process_peer(&f[2..98]).is_err() {
                        self.lose(hw, now, false, Loss::SaeBadCommit, status);
                        return;
                    }
                    r.confirmed = true;
                }
                // (A retransmitted commit is answered with a new confirm.)
                self.sae_send_confirm(hw);
                self.deadline = now + SAE_TIMEOUT_MS;
            }
            (2, ST_SUCCESS) => {
                let ok = self.sae.as_ref().is_some_and(|r| {
                    r.confirmed && r.sae.verify_confirm(f.get(..34).unwrap_or(&[])).is_ok()
                });
                if !ok {
                    self.lose(hw, now, false, Loss::SaeBadConfirm, 0);
                    return;
                }
                if let Some(r) = self.sae.take() {
                    self.pmk = Some(r.sae.pmk);
                    self.h2e_used = r.h2e;
                }
                self.retries = 0;
                self.start_assoc(hw, now);
            }
            // Group 19 refused: it is the only one offered.
            (_, ST_GROUP_UNSUPPORTED) => {
                self.lose(hw, now, false, Loss::SaeRefused, status);
            }
            // Anything else = the AP rejected us (a wrong password shows
            // up as a failed confirm above).
            _ => self.lose(hw, now, false, Loss::SaeRefused, status),
        }
    }

    fn start_assoc(&mut self, hw: &mut dyn WifiHw, now: u64) {
        let Some(b) = self.target else { return };
        self.state = State::Associating;
        self.deadline = now + MGMT_TIMEOUT_MS;
        // RSN element (+ RSNXE when SAE used hash-to-element); message 2
        // repeats these bytes.
        self.assoc_ie_len = 0;
        if let Some(a) = self.akm {
            let (ie, n) = wf::rsn_ie(a.suite(), self.pmf, self.pmf, None);
            self.assoc_ie[..n].copy_from_slice(&ie[..n]);
            self.assoc_ie_len = n;
            if a == Akm::Sae && self.h2e_used {
                let m = wf::RSNXE_H2E.len();
                self.assoc_ie[n..n + m].copy_from_slice(&wf::RSNXE_H2E);
                self.assoc_ie_len += m;
            }
        }
        // OWE: a fresh key pair per association (RFC 8110 4.3).
        let mut dh = [0u8; 37];
        let mut dh_len = 0;
        if self.akm == Some(Akm::Owe) {
            let mut k = None;
            for _ in 0..8 {
                let mut sk = [0u8; 32];
                hw.fill_random(&mut sk);
                k = sae::OweKey::new(sk);
                if k.is_some() {
                    break;
                }
            }
            let Some(k) = k else {
                self.lose(hw, now, false, Loss::Owe, 0);
                return;
            };
            dh[0] = wf::IE_EXT;
            dh[1] = 35;
            dh[2] = wf::EXT_OWE_DH;
            dh[3..5].copy_from_slice(&sae::GROUP.to_le_bytes());
            dh[5..].copy_from_slice(&k.public_x);
            dh_len = 37;
            self.owe = Some(k);
        }
        let seq = self.seq.next();
        let op = self.op;
        let rsn_len = self.assoc_ie_len;
        let ie = self.assoc_ie;
        let rsn = (rsn_len > 0).then_some(&ie[..rsn_len]);
        if let Some(n) =
            wf::build_assoc_req(&mut self.tx, self.mac, &b, rsn, &dh[..dh_len], seq, &op)
        {
            hw.tx_mgmt(&self.tx[..n]);
        }
    }

    /// Drop the association: deauth to the AP when one is joined, clear
    /// every key and counter.
    fn leave(&mut self, hw: &mut dyn WifiHw, reason: u16) {
        if let Some(b) = self.target {
            if matches!(
                self.state,
                State::Associating | State::Handshake | State::Connected
            ) {
                let seq = self.seq.next();
                if let Some(n) = wf::build_deauth(
                    &mut self.tx,
                    wf::ST_DEAUTH,
                    b.bssid,
                    self.mac,
                    b.bssid,
                    seq,
                    reason,
                ) {
                    self.send_mgmt(hw, n);
                }
            }
        }
        if self.tk.is_some() || self.gtk.iter().any(Option::is_some) {
            hw.clear_keys();
        }
        if self.associated {
            for tid in 0..8 {
                if self.rx_ba & (1 << tid) != 0 {
                    hw.rx_ba(tid, None);
                }
            }
            if matches!(self.tx_ba, TxBa::On(_)) {
                hw.tx_ba(DATA_TID, None);
            }
            hw.on_disassoc();
        }
        self.associated = false;
        self.aid = 0;
        self.tx_ba = TxBa::Off;
        self.rx_ba = 0;
        self.rx_seq = [None; 8];
        self.target = None;
        self.tk = None;
        self.ptk_pending = None;
        self.gtk = [None; 4];
        self.replay = None;
        self.rx_pn_uc = None;
        self.rx_pn_gtk = [None; 4];
        self.tx_pn = 0;
        self.hw_ptk = false;
        self.hw_gtk = false;
        self.kck = [0; 16];
        self.kek = [0; 16];
        self.pmk = None;
        self.akm = None;
        self.pmf = false;
        self.sae = None;
        self.owe = None;
        self.m1_seen = false;
        self.comebacks = 0;
        self.assoc_ie_len = 0;
        self.h2e_used = false;
        self.igtk = None;
        self.rx_ipn = None;
        self.rx_pn_mgmt = None;
        self.sa_query = None;
        self.eapol_start = None;
        self.eap_hold = None;
        if let Some(p) = self.eap.as_mut() {
            p.reset();
        }
    }

    /// `lost` with the reason kept for `wifi status`.
    fn lose(&mut self, hw: &mut dyn WifiHw, now: u64, send_deauth: bool, why: Loss, code: u16) {
        self.last_loss = Some((why, code));
        self.lost(hw, now, send_deauth);
    }

    /// Lost the BSS (deauth, beacon loss, handshake failure): leave and
    /// reconnect after the back-off while the network is still wanted.
    fn lost(&mut self, hw: &mut dyn WifiHw, now: u64, send_deauth: bool) {
        if !send_deauth {
            self.state = State::Idle; // suppress the deauth in leave()
        }
        self.leave(hw, 1);
        self.stats.reconnects += 1;
        if self.want {
            self.backoff(now);
        } else {
            self.state = State::Idle;
        }
    }

    pub fn tick(&mut self, hw: &mut dyn WifiHw, now: u64) {
        if self.eap_hold.is_some_and(|at| now >= at)
            && matches!(self.state, State::Handshake | State::Connected)
        {
            self.eap_hold = None;
            if let Some(p) = self.eap.as_mut() {
                p.commit_held_failure();
                if let eap::Outcome::Failed(f) = p.outcome() {
                    self.eap_failed(hw, now, f);
                    return;
                }
            }
        }
        match self.state {
            State::Idle => {}
            State::Scanning => {
                if self.dwell_pending {
                    self.dwell_pending = false;
                    self.deadline = now + SCAN_DWELL_MS;
                } else if now >= self.deadline {
                    self.scan_idx += 1;
                    self.scan_channel(hw, now);
                }
            }
            State::Backoff => {
                if now >= self.deadline && self.want {
                    self.begin_scan(hw, ScanPurpose::Connect, now);
                }
            }
            State::Authenticating | State::Associating => {
                if now >= self.deadline {
                    self.retries += 1;
                    if self.retries >= MGMT_RETRIES {
                        let why = match (&self.sae, self.state) {
                            (_, State::Associating) => Loss::AssocNoAnswer,
                            (Some(r), _) if r.confirmed => Loss::SaeNoConfirm,
                            (Some(_), _) => Loss::SaeNoCommit,
                            (None, _) => Loss::AuthNoAnswer,
                        };
                        self.lose(hw, now, false, why, 0);
                    } else if self.state == State::Authenticating && self.sae.is_some() {
                        // SAE retransmission (12.4.8.6.x, t0 expiry): the
                        // SAME commit - and, once the AP's commit is in,
                        // the confirm with send-confirm advanced - on the
                        // same channel.  Until 2026-12-18 a timeout ran
                        // `start_auth` again: a retune + calibration and a
                        // NEW commit, so the AP's late answer to the first
                        // belonged to a run we had thrown away (board:
                        // sae-no-answer, sae-no-confirm, and a deauth with
                        // reason 6 = the AP never counted us
                        // authenticated).  wpa_supplicant / mac80211
                        // re-send the stored frame the same way.
                        self.sae_send_commit(hw);
                        if self.sae.as_ref().is_some_and(|r| r.confirmed) {
                            self.sae_send_confirm(hw);
                        }
                        self.deadline = now + SAE_TIMEOUT_MS;
                    } else if self.state == State::Authenticating {
                        self.start_auth(hw, now);
                    } else {
                        self.start_assoc(hw, now);
                    }
                }
            }
            State::Handshake => {
                if now >= self.deadline {
                    if self.akm.is_some_and(Akm::is_8021x) && self.pmk.is_none() {
                        // The EAP exchange stalled (not counted as a
                        // failed authentication: nothing was refused).
                        self.eap_fail = Some(eap::Fail::Timeout);
                    }
                    let why = if self.akm.is_some_and(Akm::is_8021x) {
                        Loss::Eap
                    } else if self.m1_seen {
                        Loss::NoMsg3
                    } else {
                        Loss::NoMsg1
                    };
                    self.lose(hw, now, true, why, 0);
                } else if let Some((at, left)) = self.eapol_start {
                    if now >= at {
                        self.send_eapol_pdu(hw, EAPOL_TYPE_START, &[]);
                        self.eapol_start =
                            (left > 1).then_some((now + 2 * EAPOL_START_MS, left - 1));
                    }
                }
            }
            State::Connected => {
                if now.saturating_sub(self.last_beacon) > BEACON_LOSS_MS {
                    self.stats.beacon_losses += 1;
                    // Deauth on the way out (mac80211 connection loss does
                    // too), protected under PMF while the keys still exist:
                    // an AP that still hears us drops the association, so
                    // the rejoin is not refused with status 30.
                    self.lose(hw, now, true, Loss::NoBeacons, 0);
                    return;
                }
                if let Some((id, d, tries)) = self.sa_query {
                    if now >= d {
                        if tries >= SA_QUERY_TRIES {
                            // No protected answer: the deauth stands.
                            self.stats.deauths += 1;
                            self.lose(hw, now, false, Loss::Deauth, 0);
                            return;
                        }
                        self.sa_query = Some((id, now + SA_QUERY_RETRY_MS, tries + 1));
                        self.send_sa_query(hw, 0, id);
                    }
                }
                match self.tx_ba {
                    TxBa::Off => self.maybe_start_tx_ba(hw, now),
                    TxBa::Pending(_, d) if now >= d => self.tx_ba = TxBa::Refused,
                    _ => {}
                }
            }
        }
    }

    /// Feed one received frame (no FCS).  A data frame for the host is
    /// written to `eth_out` as Ethernet II and its length returned.
    pub fn on_rx_frame(
        &mut self,
        hw: &mut dyn WifiHw,
        frame: &[u8],
        rssi: i8,
        now: u64,
        eth_out: &mut [u8],
    ) -> Option<usize> {
        let h = wf::parse_hdr(frame)?;
        match h.ftype {
            wf::FC_MGMT => {
                self.on_mgmt(hw, &h, frame, rssi, now);
                None
            }
            wf::FC_DATA => self.on_data(hw, &h, frame, now, eth_out),
            _ => None,
        }
    }

    fn from_bss(&self, h: &wf::Hdr) -> bool {
        self.target
            .is_some_and(|b| h.addr2 == b.bssid && h.addr3 == b.bssid)
    }

    fn on_mgmt(&mut self, hw: &mut dyn WifiHw, h: &wf::Hdr, f: &[u8], rssi: i8, now: u64) {
        if h.protected {
            // A robust management frame under PMF (12.6.18): unicast from
            // our BSS, CCMP with the TK, its own replay counter.
            let Some(tk) = self.tk else { return };
            if !self.pmf || self.hw_ptk || h.addr1 != self.mac || !self.from_bss(h) {
                return;
            }
            // 2304 = the largest MMPDU body (9.2.4.7.1) plus header + CCMP;
            // a smaller buffer silently dropped large protected actions.
            let mut buf = [0u8; 2400];
            if f.len() > buf.len() || f.len() < 24 + ccmp::CCMP_HDR_LEN {
                return;
            }
            buf[..f.len()].copy_from_slice(f);
            match ccmp::decrypt(&tk, self.rx_pn_mgmt, &mut buf[..f.len()]) {
                Ok((n, pn)) => {
                    self.rx_pn_mgmt = Some(pn);
                    let Some(h2) = wf::parse_hdr(&buf[..n]) else {
                        return;
                    };
                    self.on_mgmt_plain(hw, &h2, &buf[..n], rssi, now, true);
                }
                Err(ccmp::CcmpError::Replay) => self.stats.replays += 1,
                Err(_) => self.stats.mgmt_mic_failures += 1,
            }
            return;
        }
        self.on_mgmt_plain(hw, h, f, rssi, now, false);
    }

    /// PMF is in force: negotiated and the TK installed.
    fn pmf_active(&self) -> bool {
        self.pmf && self.tk.is_some()
    }

    /// Send the management frame in `self.tx[..n]`; a unicast robust one is
    /// CCMP-protected once PMF is in force (12.6.18).
    fn send_mgmt(&mut self, hw: &mut dyn WifiHw, n: usize) {
        let robust = self.tx[4] & 1 == 0 && wc::is_robust_mgmt(self.tx[0] >> 4, &self.tx[24..n]);
        match self.tk {
            Some(tk) if self.pmf && robust && !self.hw_ptk => {
                self.tx_pn += 1;
                let mut out = [0u8; 1024];
                if let Some(m) = ccmp::encrypt(&tk, 0, self.tx_pn, &self.tx[..n], &mut out) {
                    hw.tx_mgmt(&out[..m]);
                }
            }
            _ => hw.tx_mgmt(&self.tx[..n]),
        }
    }

    /// SA Query request or response (9.6.9) to the AP.
    fn send_sa_query(&mut self, hw: &mut dyn WifiHw, action: u8, id: u16) {
        let Some(b) = self.target else { return };
        let seq = self.seq.next();
        let n = wf::mgmt_hdr(&mut self.tx, wf::ST_ACTION, b.bssid, self.mac, b.bssid, seq);
        self.tx[n] = CAT_SA_QUERY;
        self.tx[n + 1] = action;
        self.tx[n + 2..n + 4].copy_from_slice(&id.to_le_bytes());
        self.send_mgmt(hw, n + 4);
    }

    /// An unprotected deauth / disassoc under PMF may be forged: ask the AP
    /// with a protected SA Query and leave only if it does not answer
    /// (11.13).
    fn start_sa_query(&mut self, hw: &mut dyn WifiHw, now: u64) {
        if self.sa_query.is_some() || self.state != State::Connected {
            return;
        }
        let mut r = [0u8; 2];
        hw.fill_random(&mut r);
        let id = u16::from_le_bytes(r);
        self.sa_query = Some((id, now + SA_QUERY_RETRY_MS, 1));
        self.send_sa_query(hw, 0, id);
    }

    fn on_mgmt_plain(
        &mut self,
        hw: &mut dyn WifiHw,
        h: &wf::Hdr,
        f: &[u8],
        rssi: i8,
        now: u64,
        prot: bool,
    ) {
        let Some(body) = f.get(h.len..) else { return };
        let unicast = h.addr1 == self.mac;
        // Under PMF a unicast robust frame must have arrived protected and a
        // broadcast deauth / disassoc must carry a valid BIP MMIE.
        if self.pmf_active() && self.from_bss(h) && wc::is_robust_mgmt(h.subtype, body) && !prot {
            if unicast {
                if matches!(h.subtype, wf::ST_DEAUTH | wf::ST_DISASSOC) {
                    self.start_sa_query(hw, now);
                }
                self.stats.rx_dropped += 1;
                return;
            }
            let ok = matches!(h.subtype, wf::ST_DEAUTH | wf::ST_DISASSOC)
                && match self.igtk {
                    Some((id, k)) => match wc::bip_verify(&k, id, self.rx_ipn, f) {
                        Ok(ipn) => {
                            self.rx_ipn = Some(ipn);
                            true
                        }
                        Err(_) => false,
                    },
                    None => false,
                };
            if !ok {
                self.stats.rx_dropped += 1;
                return;
            }
        }
        match h.subtype {
            wf::ST_BEACON | wf::ST_PROBE_RESP => {
                if self.state == State::Scanning {
                    if let Some(b) = wf::parse_beacon(f, self.cur_channel, rssi) {
                        self.record_bss(b);
                    }
                } else if self.from_bss(h) {
                    self.last_beacon = now;
                }
            }
            wf::ST_AUTH
                if self.state == State::Authenticating
                    && h.addr1 == self.mac
                    && self.from_bss(h) =>
            {
                if body.len() >= 6 && u16::from_le_bytes([body[0], body[1]]) == 3 {
                    if self.akm == Some(Akm::Sae) {
                        self.on_sae_auth(hw, body, now);
                    }
                } else if body.len() >= 6
                    && self.akm != Some(Akm::Sae)
                    && u16::from_le_bytes([body[0], body[1]]) == 0
                    && u16::from_le_bytes([body[2], body[3]]) == 2
                {
                    if u16::from_le_bytes([body[4], body[5]]) == 0 {
                        self.retries = 0;
                        self.start_assoc(hw, now);
                    } else {
                        let st = u16::from_le_bytes([body[4], body[5]]);
                        self.lose(hw, now, false, Loss::AuthRefused, st);
                    }
                }
            }
            wf::ST_ASSOC_RESP | wf::ST_REASSOC_RESP
                if self.state == State::Associating && h.addr1 == self.mac && self.from_bss(h) =>
            {
                if body.len() < 6 {
                    return;
                }
                let st = u16::from_le_bytes([body[2], body[3]]);
                if st == ST_REFUSED_TEMPORARILY && self.comebacks < ASSOC_COMEBACKS {
                    // 11.3.5.3 / 11.13: the AP still holds a PMF
                    // association of ours (one we lost without a deauth it
                    // could verify) and is SA-Querying it.  Ask again after
                    // the Association Comeback Time it gives (Timeout
                    // Interval element, type 3, TUs) - mac80211 does the
                    // same.  Dropping instead, as before 2026-12-17, sent
                    // the station round scan -> SAE -> refused (board:
                    // last_fail=assoc-refused code=30).
                    self.comebacks += 1;
                    let tu = wf::ies(&body[6..])
                        .find_map(|(id, v)| {
                            (id == IE_TIMEOUT_INTERVAL
                                && v.len() >= 5
                                && v[0] == TIE_ASSOC_COMEBACK)
                                .then(|| u32::from_le_bytes([v[1], v[2], v[3], v[4]]))
                        })
                        .unwrap_or(1000);
                    let ms = (u64::from(tu) * 1024 / 1000).clamp(100, ASSOC_COMEBACK_MAX_MS);
                    self.last_loss = Some((Loss::AssocRefused, st));
                    // The tick re-sends the request at the deadline.
                    self.retries = 0;
                    self.deadline = now + ms;
                    return;
                }
                if st != 0 {
                    self.lose(hw, now, false, Loss::AssocRefused, st);
                    return;
                }
                self.last_beacon = now;
                // AID (9.4.1.8, two MSBs set) and the AP's capabilities as
                // the association response states them (mac80211 builds the
                // link station from these), falling back to the beacon's.
                self.aid = u16::from_le_bytes([body[4], body[5]]) & 0x3FFF;
                if let Some(b) = self.target {
                    let r = ht::PeerCaps::parse(&body[6..]);
                    let c = b.caps;
                    let peer = ht::PeerCaps {
                        ht_cap: r.ht_cap.or(c.ht_cap),
                        ht_op: r.ht_op.or(c.ht_op),
                        vht_cap: r.vht_cap.or(c.vht_cap),
                        vht_op: r.vht_op.or(c.vht_op),
                        he_cap: r.he_cap.or(c.he_cap),
                        he_op: r.he_op.or(c.he_op),
                        ..if r.n_rates > 0 { r } else { c }
                    };
                    let info = AssocInfo {
                        bssid: b.bssid,
                        aid: self.aid,
                        op: self.op,
                        peer,
                        rssi: b.rssi,
                    };
                    hw.on_assoc(&info);
                    self.associated = true;
                }
                if self.akm == Some(Akm::Owe) {
                    // The AP's DH element (RFC 8110 4.3): group 19 only.
                    let pmk = self.owe.as_ref().and_then(|k| {
                        let (g, pk) = wf::find_owe_dh(&body[6..])?;
                        let x: [u8; 32] = pk.try_into().ok()?;
                        if g != sae::GROUP {
                            return None;
                        }
                        k.derive(&x)
                    });
                    match pmk {
                        Some((pmk, _)) => self.pmk = Some(pmk),
                        None => {
                            self.lose(hw, now, true, Loss::Owe, 0);
                            return;
                        }
                    }
                }
                if self.akm.is_some() {
                    self.state = State::Handshake;
                    self.deadline = now + HANDSHAKE_TIMEOUT_MS;
                    if self.akm.is_some_and(Akm::is_8021x) {
                        self.eap_begin(hw, now);
                    }
                } else {
                    self.state = State::Connected;
                }
            }
            wf::ST_DEAUTH | wf::ST_DISASSOC
                if (h.addr1 == self.mac || h.addr1 == wf::BROADCAST) && self.from_bss(h) =>
            {
                if matches!(
                    self.state,
                    State::Associating | State::Handshake | State::Connected
                ) {
                    self.stats.deauths += 1;
                    let reason = body
                        .get(..2)
                        .map_or(0, |r| u16::from_le_bytes([r[0], r[1]]));
                    self.lose(hw, now, false, Loss::Deauth, reason);
                }
            }
            // Block Ack only once the 4-way handshake is done (security
            // review 2026-12-16): before it, any station on the air can
            // forge these frames.  Under PMF these robust frames arrive
            // CCMP-protected (checked above) and the replies go out the
            // same way (`send_mgmt`).
            wf::ST_ACTION
                if self.associated
                    && self.state == State::Connected
                    && h.addr1 == self.mac
                    && self.from_bss(h) =>
            {
                if body.first() == Some(&CAT_SA_QUERY) && body.len() >= 4 {
                    let id = u16::from_le_bytes([body[2], body[3]]);
                    match body[1] {
                        0 if prot => self.send_sa_query(hw, 1, id),
                        1 if prot && self.sa_query.is_some_and(|(q, _, _)| q == id) => {
                            // The AP is alive: the deauth was not its.
                            self.sa_query = None;
                        }
                        _ => {}
                    }
                    return;
                }
                self.on_block_ack(hw, body, now);
            }
            _ => {}
        }
    }

    /// Block Ack action frames (9.6.5).  RX: accept the AP's ADDBA for
    /// any TID with HT (mac80211 `ieee80211_process_addba_request`, buffer
    /// capped at 64) and hand the session to the radio's BA CAM.  TX: the
    /// response to our own TID 0 request.  SIMPLIFIED: no RX reorder
    /// buffer — the hardware delivers in order or the CCMP PN check drops
    /// the late frame (mac80211 reorders); no BAR handling.
    fn on_block_ack(&mut self, hw: &mut dyn WifiHw, body: &[u8], now: u64) {
        let Some(b) = self.target else { return };
        if let Some(req) = ht::parse_addba_req(body) {
            // Security review 2026-12-16: TIDs 8-15 are refused (never
            // masked onto 0-7), an existing session for the TID is not
            // replaced by a new request (mac80211 would tear down first;
            // a forged ADDBA must not move the window), and the starting
            // sequence number must lie near the last one received on the
            // TID.
            let ok = self.op.mode >= ht::PhyMode::Ht
                && req.policy_immediate
                && req.tid < 8
                && self.rx_ba & (1 << req.tid) == 0
                && ssn_plausible(
                    self.rx_seq.get(usize::from(req.tid)).copied().flatten(),
                    req.ssn,
                );
            // 0 = success, 37 = request declined
            let status = if ok { 0 } else { 37 };
            let resp = ht::addba_resp_body(&req, status);
            let seq = self.seq.next();
            let n = wf::mgmt_hdr(&mut self.tx, wf::ST_ACTION, b.bssid, self.mac, b.bssid, seq);
            self.tx[n..n + resp.len()].copy_from_slice(&resp);
            self.send_mgmt(hw, n + resp.len());
            if ok {
                self.rx_ba |= 1 << req.tid;
                hw.rx_ba(req.tid, Some((req.ssn, ht::rx_ba_buf_size(req.buf_size))));
            }
            return;
        }
        if let Some((dialog, status, tid, buf)) = ht::parse_addba_resp(body) {
            if let TxBa::Pending(d, _) = self.tx_ba {
                if d == dialog && tid == DATA_TID {
                    if status == 0 {
                        let buf = if buf == 0 {
                            ht::BA_BUF_MAX
                        } else {
                            buf.min(ht::BA_BUF_MAX)
                        };
                        self.tx_ba = TxBa::On(buf);
                        hw.tx_ba(DATA_TID, Some(buf));
                    } else {
                        self.tx_ba = TxBa::Refused;
                    }
                }
            }
            let _ = now;
            return;
        }
        if let Some((tid, initiator)) = ht::parse_delba(body) {
            if tid >= 8 {
                return;
            }
            if initiator {
                // the AP ends its TX (our RX) session
                if self.rx_ba & (1 << tid) != 0 {
                    self.rx_ba &= !(1 << tid);
                    hw.rx_ba(tid, None);
                }
            } else if tid == DATA_TID && matches!(self.tx_ba, TxBa::On(_)) {
                self.tx_ba = TxBa::Refused;
                hw.tx_ba(DATA_TID, None);
            }
        }
    }
}

/// How far (modulo 4096) an ADDBA starting sequence number may lie from
/// the last sequence number received on the TID: one 64-frame window back
/// or forward plus slack for frames lost meanwhile.  No frame received yet
/// on the TID: any SSN.
pub const ADDBA_SSN_SLACK: u16 = 256;

/// Is `ssn` within [`ADDBA_SSN_SLACK`] of `last` (12-bit sequence space)?
pub fn ssn_plausible(last: Option<u16>, ssn: u16) -> bool {
    let Some(last) = last else { return true };
    let d = ssn.wrapping_sub(last) & 0xFFF;
    d <= ADDBA_SSN_SLACK || d >= 0x1000 - ADDBA_SSN_SLACK
}

impl WifiSta {
    /// Ask for TX aggregation on TID 0 once connected with HT
    /// (rtw89 `rtw89_core_txq_check_agg` -> `ieee80211_start_tx_ba_session`).
    fn maybe_start_tx_ba(&mut self, hw: &mut dyn WifiHw, now: u64) {
        let Some(b) = self.target else { return };
        if self.tx_ba != TxBa::Off || self.op.mode < ht::PhyMode::Ht {
            return;
        }
        self.ba_dialog = self.ba_dialog.wrapping_add(1).max(1);
        let seq = self.seq.next();
        let ssn = self.seq.peek();
        let req = ht::addba_req_body(self.ba_dialog, DATA_TID, ht::BA_BUF_MAX, ssn);
        let n = wf::mgmt_hdr(&mut self.tx, wf::ST_ACTION, b.bssid, self.mac, b.bssid, seq);
        self.tx[n..n + req.len()].copy_from_slice(&req);
        self.send_mgmt(hw, n + req.len());
        self.tx_ba = TxBa::Pending(self.ba_dialog, now + ADDBA_TIMEOUT_MS);
    }

    fn record_bss(&mut self, b: wf::BssInfo) {
        if let Some(slot) = self.bss.iter_mut().flatten().find(|x| x.bssid == b.bssid) {
            let ssid_known = slot.ssid_len > 0;
            let keep_ssid = (slot.ssid, slot.ssid_len);
            let old = *slot;
            *slot = b;
            // Within one scan a BSSID's security never goes DOWN: a forged
            // beacon with the real AP's address and a weaker RSN (no SAE,
            // no OWE, no H2E, no PMF) would otherwise replace the real one
            // and steer the choice to WPA2-PSK, where the handshake can be
            // captured for an offline dictionary attack (security review
            // 2026-12-17).  The stronger record is kept; a real AP that was
            // reconfigured is seen as such at the next scan.
            if sec_rank(&b) < sec_rank(&old) {
                slot.rsn = old.rsn;
                slot.privacy = old.privacy;
                slot.h2e = old.h2e;
            } else if sec_rank(&b) == sec_rank(&old) {
                slot.h2e |= old.h2e;
                if let (Some(n), Some(o)) = (slot.rsn.as_mut(), old.rsn) {
                    n.mfpc |= o.mfpc;
                    n.mfpr |= o.mfpr;
                }
            }
            if slot.owe_trans.is_none() {
                slot.owe_trans = old.owe_trans;
            }
            // A hidden-SSID beacon must not erase the probe response's SSID.
            if b.ssid_len == 0 && ssid_known {
                slot.ssid = keep_ssid.0;
                slot.ssid_len = keep_ssid.1;
            }
            return;
        }
        if let Some(slot) = self.bss.iter_mut().find(|x| x.is_none()) {
            *slot = Some(b);
        }
    }

    fn on_data(
        &mut self,
        hw: &mut dyn WifiHw,
        h: &wf::Hdr,
        f: &[u8],
        now: u64,
        eth_out: &mut [u8],
    ) -> Option<usize> {
        let b = self.target?;
        if !matches!(self.state, State::Handshake | State::Connected)
            || !h.from_ds
            || h.to_ds
            || h.addr2 != b.bssid
        {
            return None;
        }
        let multicast = h.addr1[0] & 1 != 0;
        if !multicast && h.addr1 != self.mac {
            return None;
        }
        // Group-addressed frames we sent ourselves come back from the AP.
        if multicast && h.addr3 == self.mac {
            return None;
        }
        // No defragmentation: a fragment (More Fragments set, or a fragment
        // number above 0) is dropped, never delivered as a whole frame.  A
        // non-first fragment whose payload begins with LLC/SNAP would
        // otherwise be read as a packet of its own (FragAttacks
        // CVE-2020-26142 class, security review 2026-12-17).  APs fragment
        // only above their fragmentation threshold, off by default.
        if f[1] & 0x04 != 0 || h.seq & 0x0F != 0 {
            self.stats.rx_dropped += 1;
            return None;
        }
        if f.len() > BUF {
            self.stats.rx_dropped += 1;
            return None;
        }
        self.work[..f.len()].copy_from_slice(f);
        let mut len = f.len();
        let protected = h.protected;
        if protected {
            let hl = h.len;
            if len < hl + ccmp::CCMP_HDR_LEN {
                return None;
            }
            let key_id = (self.work[hl + 3] >> 6) & 3;
            let (key, last) = if multicast {
                (self.gtk[key_id as usize], self.rx_pn_gtk[key_id as usize])
            } else {
                (self.tk, self.rx_pn_uc)
            };
            let Some(key) = key else {
                self.stats.rx_dropped += 1;
                return None;
            };
            match ccmp::decrypt(&key, last, &mut self.work[..len]) {
                Ok((n, pn)) => {
                    len = n;
                    if multicast {
                        self.rx_pn_gtk[key_id as usize] = Some(pn);
                    } else {
                        self.rx_pn_uc = Some(pn);
                    }
                }
                Err(ccmp::CcmpError::Replay) => {
                    self.stats.replays += 1;
                    return None;
                }
                Err(_) => {
                    self.stats.mic_failures += 1;
                    return None;
                }
            }
        }
        let et = wf::data_ethertype(&self.work[..len]);
        if et == Some(wf::ETHERTYPE_EAPOL) {
            // EAPOL travels unprotected only before the PTK exists.
            if protected
                || self.tk.is_none()
                || (multicast && self.hw_gtk)
                || (!multicast && self.hw_ptk)
            {
                let hl = h.len;
                // EAP-TLS fragments fill a whole frame.
                let mut eapol = [0u8; EAPOL_MAX];
                let body = self.work.get(hl + 8..len)?;
                if body.len() > eapol.len() {
                    return None;
                }
                eapol[..body.len()].copy_from_slice(body);
                self.on_eapol(hw, &eapol[..body.len()], now);
            }
            return None;
        }
        // Port closed until the 4-way handshake ends; with RSN, unprotected
        // data is refused unless hardware decrypted it.
        let hw_dec = if multicast { self.hw_gtk } else { self.hw_ptk };
        if self.state != State::Connected || (self.akm.is_some() && !protected && !hw_dec) {
            self.stats.rx_dropped += 1;
            return None;
        }
        // QoS data: remember the sequence number per TID (ADDBA SSN check).
        if let Some(q) = wf::qos_ctl_at(&self.work[..len]).filter(|_| !multicast) {
            let tid = usize::from(self.work[q] & 0x0F);
            if tid < 8 {
                self.rx_seq[tid] = Some(h.seq >> 4); // sequence control: number 15:4
            }
        }
        let n = wf::data_to_eth(&self.work[..len], eth_out)?;
        self.stats.rx_data += 1;
        Some(n)
    }

    /// Send an Ethernet II frame to the BSS.  `false` while not connected
    /// or when the frame does not fit.
    pub fn send_eth(&mut self, hw: &mut dyn WifiHw, eth: &[u8]) -> bool {
        if self.state != State::Connected {
            return false;
        }
        let ok = self.send_eth_inner(hw, eth);
        if ok {
            self.stats.tx_data += 1;
        }
        ok
    }

    fn send_eth_inner(&mut self, hw: &mut dyn WifiHw, eth: &[u8]) -> bool {
        let Some(b) = self.target else { return false };
        let seq = self.seq.next();
        let qos = if b.wmm || b.ht { Some(0) } else { None };
        let Some(n) = wf::eth_to_data(eth, b.bssid, seq, qos, &mut self.work) else {
            return false;
        };
        match self.tk {
            Some(tk) if !self.hw_ptk => {
                self.tx_pn += 1;
                let Some(m) = ccmp::encrypt(&tk, 0, self.tx_pn, &self.work[..n], &mut self.tx)
                else {
                    return false;
                };
                hw.tx_data(&self.tx[..m]);
            }
            _ => {
                if self.tk.is_some() {
                    // Hardware encrypts: mark the frame protected.
                    self.work[1] |= 0x40;
                }
                hw.tx_data(&self.work[..n]);
            }
        }
        true
    }

    /// Association done on an 802.1X AKM: a fresh EAP run, and an
    /// EAPOL-Start if the authenticator does not open with a request
    /// (wpa_supplicant waits the same second before sending one).
    fn eap_begin(&mut self, hw: &mut dyn WifiHw, now: u64) {
        let seeds = Self::eap_seeds(hw);
        let clock = hw.unix_time();
        let Some(p) = self.eap.as_mut() else {
            self.lost(hw, now, true);
            return;
        };
        p.restart(seeds, clock);
        self.eap_ems = false;
        self.deadline = now + EAP_STEP_MS;
        self.eapol_start = Some((now + EAPOL_START_MS, 3));
    }

    /// An EAPOL EAP-Packet (802.1X-2004 type 0).
    fn on_eap(&mut self, hw: &mut dyn WifiHw, e: &[u8], now: u64) {
        if !matches!(self.state, State::Handshake | State::Connected)
            || !self.akm.is_some_and(Akm::is_8021x)
        {
            return;
        }
        let blen = usize::from(u16::from_be_bytes([e[2], e[3]]));
        let Some(pkt) = e.get(4..4 + blen) else {
            return;
        };
        if pkt.len() < 5 && pkt.first() == Some(&eap::CODE_REQUEST) {
            return;
        }
        // The server starts a new authentication (re-authentication while
        // connected) with an Identity request once ours has ended.
        let reauth = pkt.first() == Some(&eap::CODE_REQUEST)
            && pkt.get(4) == Some(&eap::TYPE_IDENTITY)
            && self
                .eap
                .as_ref()
                .is_some_and(|p| p.outcome() != eap::Outcome::InProgress);
        if reauth {
            let seeds = Self::eap_seeds(hw);
            let clock = hw.unix_time();
            if let Some(p) = self.eap.as_mut() {
                p.restart(seeds, clock);
            }
        }
        let Some(p) = self.eap.as_mut() else { return };
        let resp = p.on_packet(pkt);
        let outcome = p.outcome();
        let pmk = p.pmk();
        let ems = p.tls_ems();
        self.eapol_start = None;
        if let Some(r) = resp {
            self.send_eapol_pdu(hw, EAPOL_TYPE_EAP, &r);
        }
        match outcome {
            eap::Outcome::InProgress => {
                if self.state == State::Handshake {
                    self.deadline = now + EAP_STEP_MS;
                }
            }
            eap::Outcome::Success => {
                if self.pmk != pmk {
                    self.pmk = pmk;
                    self.eap_ems = ems;
                    self.eap_fail = None;
                    self.eap_failures = 0;
                    // Message 1 of the 4-way handshake comes next.
                    if self.state == State::Handshake {
                        self.deadline = now + HANDSHAKE_TIMEOUT_MS;
                    }
                }
            }
            eap::Outcome::Failed(f) => self.eap_failed(hw, now, f),
        }
        // A held EAP-Failure (`EapPeer::failure_held`) becomes the verdict
        // after `EAP_FAILURE_HOLD_MS` unless the server speaks again.
        let held = self.eap.as_ref().is_some_and(eap::EapPeer::failure_held);
        self.eap_hold = if held {
            self.eap_hold.or(Some(now + EAP_FAILURE_HOLD_MS))
        } else {
            None
        };
    }

    fn eap_failed(&mut self, hw: &mut dyn WifiHw, now: u64, f: eap::Fail) {
        self.eap_fail = Some(f);
        // Only an attempt in which the password reached the server counts;
        // a forgeable failure before that costs one backoff
        // (`Fail::counts_toward_stop`).
        if f.counts_toward_stop() {
            self.eap_failures = self.eap_failures.saturating_add(1);
            if self.eap_failures >= EAP_MAX_FAILURES {
                // Stop: the password is wrong; `wifi enterprise` starts
                // over.
                self.want = false;
            }
        }
        self.lose(hw, now, true, Loss::Eap, 0);
    }

    /// Send an EAPOL PDU of `ty` (0 = EAP-Packet, 1 = EAPOL-Start).
    /// Version 1 (802.1X-2001), as wpa_supplicant sends by default: some
    /// authenticators drop version 2.
    fn send_eapol_pdu(&mut self, hw: &mut dyn WifiHw, ty: u8, body: &[u8]) {
        let mut f = [0u8; EAPOL_MAX];
        if 4 + body.len() > f.len() {
            return;
        }
        f[0] = 1;
        f[1] = ty;
        f[2..4].copy_from_slice(&(body.len() as u16).to_be_bytes());
        f[4..4 + body.len()].copy_from_slice(body);
        self.send_eapol(hw, &f[..4 + body.len()]);
    }

    fn send_eapol(&mut self, hw: &mut dyn WifiHw, eapol: &[u8]) {
        let Some(b) = self.target else { return };
        let mut eth = [0u8; 14 + EAPOL_MAX];
        if eapol.len() > EAPOL_MAX {
            return;
        }
        eth[..6].copy_from_slice(&b.bssid);
        eth[6..12].copy_from_slice(&self.mac);
        eth[12..14].copy_from_slice(&wf::ETHERTYPE_EAPOL.to_be_bytes());
        eth[14..14 + eapol.len()].copy_from_slice(eapol);
        self.send_eth_inner(hw, &eth[..14 + eapol.len()]);
    }

    /// Build an EAPOL-Key reply with MIC (msg 2 / msg 4 / group msg 2).
    #[allow(clippy::too_many_arguments)]
    fn eapol_reply(
        &self,
        akm: Akm,
        info: u16,
        replay: u64,
        nonce: Option<&[u8; 32]>,
        data: &[u8],
        kck: &[u8; 16],
        out: &mut [u8],
    ) -> usize {
        let n = EK_DATA + data.len();
        out[..n].fill(0);
        out[0] = 2; // 802.1X-2004
        out[1] = 3; // EAPOL-Key
        out[2..4].copy_from_slice(&((n - 4) as u16).to_be_bytes());
        out[4] = 2; // RSN key descriptor
        out[EK_INFO..EK_INFO + 2].copy_from_slice(&info.to_be_bytes());
        out[EK_REPLAY..EK_REPLAY + 8].copy_from_slice(&replay.to_be_bytes());
        if let Some(nn) = nonce {
            out[EK_NONCE..EK_NONCE + 32].copy_from_slice(nn);
        }
        out[EK_DATA_LEN..EK_DATA_LEN + 2].copy_from_slice(&(data.len() as u16).to_be_bytes());
        out[EK_DATA..n].copy_from_slice(data);
        let mic = akm.eapol_mic(kck, &out[..n]);
        out[EK_MIC..EK_MIC + 16].copy_from_slice(&mic);
        n
    }

    fn mic_ok(akm: Akm, kck: &[u8; 16], e: &[u8]) -> bool {
        let mut c = [0u8; EAPOL_KEY_MAX];
        c[..e.len()].copy_from_slice(e);
        c[EK_MIC..EK_MIC + 16].fill(0);
        let m = akm.eapol_mic(kck, &c[..e.len()]);
        let mut d = 0u8;
        for i in 0..16 {
            d |= m[i] ^ e[EK_MIC + i];
        }
        d == 0
    }

    fn unwrap_key_data(kek: &[u8; 16], e: &[u8], out: &mut [u8; 256]) -> Option<usize> {
        let dl = u16::from_be_bytes([e[EK_DATA_LEN], e[EK_DATA_LEN + 1]]) as usize;
        let w = e.get(EK_DATA..EK_DATA + dl)?;
        if w.len() < 24 || w.len() % 8 != 0 || w.len() - 8 > out.len() {
            return None;
        }
        let n = w.len() - 8;
        if !ccmp::aes_unwrap(kek, w, &mut out[..n]) {
            return None;
        }
        Some(n)
    }

    fn on_eapol(&mut self, hw: &mut dyn WifiHw, e: &[u8], now: u64) {
        if e.len() >= 4 && e[1] == EAPOL_TYPE_EAP {
            self.on_eap(hw, e, now);
            return;
        }
        let Some(pmk) = self.pmk else { return };
        let Some(akm) = self.akm else { return };
        let Some(b) = self.target else { return };
        let ver = akm.key_desc_version();
        if e.len() < EK_DATA || e[1] != 3 || e[4] != 2 {
            return;
        }
        let blen = u16::from_be_bytes([e[2], e[3]]) as usize;
        let Some(e) = e.get(..4 + blen) else { return };
        // `mic_ok` copies the frame into 512 octets; EAPOL-Key frames are
        // far smaller, and the receive buffer grew for EAP (2026-12-17).
        if e.len() < EK_DATA || e.len() > EAPOL_KEY_MAX {
            return;
        }
        let dl = u16::from_be_bytes([e[EK_DATA_LEN], e[EK_DATA_LEN + 1]]) as usize;
        if EK_DATA + dl > e.len() {
            return;
        }
        let info = u16::from_be_bytes([e[EK_INFO], e[EK_INFO + 1]]);
        if info & 7 != ver || info & KI_ACK == 0 {
            return;
        }
        let mut replay_b = [0u8; 8];
        replay_b.copy_from_slice(&e[EK_REPLAY..EK_REPLAY + 8]);
        let replay = u64::from_be_bytes(replay_b);
        let mut out = [0u8; 256];

        if info & KI_PAIRWISE != 0 && info & KI_MIC == 0 {
            // Message 1: ANonce -> SNonce, PTK, message 2.
            if self.replay.is_some_and(|r| replay <= r) {
                self.stats.replays += 1;
                return;
            }
            self.anonce.copy_from_slice(&e[EK_NONCE..EK_NONCE + 32]);
            self.m1_seen = true;
            let mut sn = [0u8; 32];
            hw.fill_random(&mut sn);
            self.snonce = sn;
            self.msg1_replay = replay;
            let ptk = if akm.sha256_kdf() {
                wc::derive_ptk_sha256(&pmk, b.bssid, self.mac, &self.anonce, &self.snonce)
            } else {
                derive_ptk(&pmk, b.bssid, self.mac, &self.anonce, &self.snonce)
            };
            self.ptk_pending = Some(ptk);
            let mut kck = [0u8; 16];
            kck.copy_from_slice(&ptk[..16]);
            // Key Data = the RSN element (+ RSNXE) of our association
            // request (12.7.6.3).
            let ie = self.assoc_ie;
            let n = self.eapol_reply(
                akm,
                ver | KI_PAIRWISE | KI_MIC,
                replay,
                Some(&sn),
                &ie[..self.assoc_ie_len],
                &kck,
                &mut out,
            );
            self.send_eapol(hw, &out[..n]);
            if self.state == State::Handshake {
                self.deadline = now + HANDSHAKE_TIMEOUT_MS;
            }
            return;
        }

        if info & KI_PAIRWISE != 0 {
            // Message 3.
            let Some(ptk) = self.ptk_pending else { return };
            if info & (KI_MIC | KI_INSTALL | KI_ENC) != KI_MIC | KI_INSTALL | KI_ENC {
                return;
            }
            if e[EK_NONCE..EK_NONCE + 32] != self.anonce
                || replay < self.msg1_replay
                || self.replay.is_some_and(|r| replay <= r)
            {
                self.stats.replays += 1;
                return;
            }
            let mut kck = [0u8; 16];
            let mut kek = [0u8; 16];
            let mut tk = [0u8; 16];
            kck.copy_from_slice(&ptk[..16]);
            kek.copy_from_slice(&ptk[16..32]);
            tk.copy_from_slice(&ptk[32..48]);
            if !Self::mic_ok(akm, &kck, e) {
                self.stats.eapol_bad_mic += 1;
                return;
            }
            let mut kd = [0u8; 256];
            let Some(kn) = Self::unwrap_key_data(&kek, e, &mut kd) else {
                self.stats.eapol_bad_mic += 1;
                return;
            };
            // The AP's RSN IE in message 3 must match its beacon (12.7.6.4);
            // our beacon parse only keeps the suites, so compare those.
            let rsn_ok = kd[..kn].first() == Some(&wf::IE_RSN)
                && kd.get(2..2 + kd[1] as usize).and_then(wf::parse_rsn) == b.rsn;
            // The RSNXE must match the beacon's in both directions
            // (12.7.6.4): message 3 with H2E set while the beacon we chose
            // by had none means the beacon was forged to force
            // hunting-and-pecking, and the reverse a stripped element.  Only
            // the H2E bit is kept from the beacon, so that is compared.
            let m3_h2e = wf::ies(&kd[..kn])
                .any(|(id, v)| id == wf::IE_RSNXE && v.first().is_some_and(|c| c & 0x20 != 0));
            let rsnxe_ok = m3_h2e == b.h2e && (!self.h2e_used || m3_h2e);
            let igtk = wc::find_igtk(&kd[..kn]);
            // PMF needs the IGTK (12.7.6.4); without it a broadcast deauth
            // could never be checked.
            if !rsn_ok || !rsnxe_ok || (self.pmf && igtk.is_none()) {
                self.lose(hw, now, true, Loss::Msg3Mismatch, 0);
                return;
            }
            let gtk = find_gtk(&kd[..kn]);
            // Lock the network against a later downgrade: the AP's
            // Transition Disable KDE, or our own WPA3 / OWE success.
            self.td_lock |= find_transition_disable(&kd[..kn]);
            match akm {
                Akm::Sae => self.td_lock |= TD_WPA3_PERSONAL,
                Akm::Owe => self.td_lock |= TD_ENHANCED_OPEN,
                Akm::Eap | Akm::EapSha256 if self.pmf => self.td_lock |= TD_WPA3_ENTERPRISE,
                _ => {}
            }
            self.replay = Some(replay);
            let n = self.eapol_reply(
                akm,
                ver | KI_PAIRWISE | KI_MIC | KI_SECURE,
                replay,
                None,
                &[],
                &kck,
                &mut out,
            );
            self.send_eapol(hw, &out[..n]);
            // Install after message 4 left (12.7.6.5): msg4 goes out under
            // the old (or no) key.
            // A retransmitted message 3 (same ANonce, so the same PTK) is
            // answered but must NOT reinstall the key: that would reset the
            // PNs and allow nonce reuse / replay (KRACK, security review
            // 2026-12-16).  `ptk_pending` is kept so the retransmit can be
            // answered at all; the next message 1 replaces it.
            if self.tk != Some(tk) {
                self.kck = kck;
                self.kek = kek;
                self.tk = Some(tk);
                self.tx_pn = 0;
                self.rx_pn_uc = None;
                self.rx_pn_mgmt = None;
                // Under PMF the pairwise key stays in software: robust
                // management frames are CCMP-protected here, and whether
                // the RTL8852B's security CAM covers management frames is
                // unverified.
                self.hw_ptk = !self.pmf && hw.install_keys(KeyKind::Pairwise, 0, &tk, b.bssid);
            }
            if let Some((id, k)) = gtk {
                self.set_gtk(hw, id, k, key_rsc(e));
            }
            if let Some(i) = igtk.filter(|_| self.pmf) {
                self.set_igtk(i);
            }
            if self.state == State::Handshake {
                self.state = State::Connected;
                self.last_beacon = now;
            }
            return;
        }

        // Group key message 1.
        if self.tk.is_none() || info & (KI_MIC | KI_SECURE | KI_ENC) != KI_MIC | KI_SECURE | KI_ENC
        {
            return;
        }
        if self.replay.is_some_and(|r| replay <= r) {
            self.stats.replays += 1;
            return;
        }
        if !Self::mic_ok(akm, &self.kck, e) {
            self.stats.eapol_bad_mic += 1;
            return;
        }
        let mut kd = [0u8; 256];
        let kek = self.kek;
        let Some(kn) = Self::unwrap_key_data(&kek, e, &mut kd) else {
            return;
        };
        let Some((id, k)) = find_gtk(&kd[..kn]) else {
            return;
        };
        self.replay = Some(replay);
        self.set_gtk(hw, id, k, key_rsc(e));
        if let Some(i) = wc::find_igtk(&kd[..kn]).filter(|_| self.pmf) {
            self.set_igtk(i);
        }
        let kck = self.kck;
        let n = self.eapol_reply(
            akm,
            ver | KI_MIC | KI_SECURE,
            replay,
            None,
            &[],
            &kck,
            &mut out,
        );
        self.send_eapol(hw, &out[..n]);
    }

    /// Install an IGTK (12.7.2 IGTK KDE).  As with the GTK, the same key
    /// again changes nothing, so a replayed handshake cannot rewind the
    /// IPN; a new key starts at the IPN the KDE gives.
    fn set_igtk(&mut self, (id, ipn, k): (u16, u64, [u8; 16])) {
        if self.igtk == Some((id, k)) {
            return;
        }
        self.igtk = Some((id, k));
        self.rx_ipn = ipn.checked_sub(1);
    }

    /// Install a GTK.  The receive counter starts at the Key RSC from the
    /// EAPOL-Key frame (only PN >= RSC accepted), and reinstalling the
    /// identical key in the same slot changes nothing, so a replayed group
    /// handshake cannot rewind the counter (KRACK-style group replay,
    /// security review 2026-12-16).
    fn set_gtk(&mut self, hw: &mut dyn WifiHw, id: u8, k: [u8; 16], rsc: u64) {
        let id = id & 3;
        if self.gtk[id as usize] == Some(k) {
            return;
        }
        self.gtk[id as usize] = Some(k);
        self.gtk_id = id;
        self.rx_pn_gtk[id as usize] = rsc.checked_sub(1);
        self.hw_gtk = hw.install_keys(KeyKind::Group, id, &k, wf::BROADCAST);
    }
}
