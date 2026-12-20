//! EAP peer for WPA2/3-Enterprise (2026-12-17, owner decision): EAP-TLS
//! (RFC 5216) and PEAPv0 with EAP-MSCHAPv2 inside (MS-PEAP, RFC 2759).
//!
//! Pure leaf: one EAP packet in, at most one EAP packet out, and at the end
//! the 64-octet MSK the 4-way handshake keys from.  The station (wifi_sta)
//! carries the packets in EAPOL frames.  Host tests in
//! `tests/wifi_eap_tests.rs`.  BOARD-UNVERIFIED; never joined a real
//! Enterprise network.
//!
//! Security rules this module holds:
//!   * the TLS server certificate is validated in `wifi_tls12` (operator CA
//!     + server name + clock); the password never leaves before the tunnel
//!     is up, and only as MSCHAPv2 inside it;
//!   * an EAP-Success is believed only after the method has finished with
//!     a key (EAP-TLS: server Finished verified; PEAP: MSCHAPv2 verified the
//!     SERVER's authenticator response AND the tunnel's Result TLV said
//!     success).  An early Success (the classic rogue-AP trick) fails;
//!   * PEAP crypto binding (MS-PEAP §3.1.5.5) is checked when the server
//!     sends it (Windows NPS does; FreeRADIUS does not), and a bad
//!     Compound MAC fails the authentication;
//!   * no method other than the configured one is ever run: any other
//!     request is answered with a NAK naming ours;
//!   * nothing here logs; the console shows only stable reason strings.

#![allow(dead_code)]

extern crate alloc;

use alloc::vec::Vec;
use hmac::{Hmac, Mac};
use sha1::Sha1;

use super::wifi_mschapv2 as ms;
use super::wifi_tls12::{self as tls, Tls12Client};

pub const CODE_REQUEST: u8 = 1;
pub const CODE_RESPONSE: u8 = 2;
pub const CODE_SUCCESS: u8 = 3;
pub const CODE_FAILURE: u8 = 4;

pub const TYPE_IDENTITY: u8 = 1;
pub const TYPE_NOTIFICATION: u8 = 2;
pub const TYPE_NAK: u8 = 3;
pub const TYPE_TLS: u8 = 13;
pub const TYPE_PEAP: u8 = 25;
pub const TYPE_MSCHAPV2: u8 = 26;
/// EAP-TLV / Extensions (PEAP result and crypto binding).
pub const TYPE_TLV: u8 = 33;

const FLAG_LENGTH: u8 = 0x80;
const FLAG_MORE: u8 = 0x40;
const FLAG_START: u8 = 0x20;
/// TLS data per EAP message (what wpa_supplicant sends): fits one
/// 1500-octet frame with the EAPOL and EAP headers.
pub const FRAGMENT: usize = 1398;
/// Largest reassembled TLS message accepted from the server.
const MAX_TLS_MESSAGE: usize = 64 * 1024;

const TLV_RESULT: u16 = 3;
const TLV_NAK: u16 = 4;
const TLV_CRYPTO_BINDING: u16 = 12;
const RESULT_SUCCESS: u16 = 1;
const RESULT_FAILURE: u16 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Tls,
    Peap,
}

impl Method {
    pub fn eap_type(self) -> u8 {
        match self {
            Method::Tls => TYPE_TLS,
            Method::Peap => TYPE_PEAP,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Method::Tls => "eap-tls",
            Method::Peap => "peap-mschapv2",
        }
    }
}

pub struct Config {
    pub method: Method,
    /// EAP-TLS identity, or the PEAP user name (inner identity).
    pub identity: Vec<u8>,
    /// PEAP outer identity sent in the clear (e.g. `anonymous@example.org`);
    /// `None` = the identity itself.
    pub outer_identity: Option<Vec<u8>>,
    /// PEAP password (UTF-8).
    pub password: Vec<u8>,
    pub tls: tls::Config,
}

impl Drop for Config {
    fn drop(&mut self) {
        self.password.fill(0);
    }
}

/// Random input, taken once (the station's RNG).
pub struct Seeds {
    pub tls: tls::Seeds,
    pub peer_challenge: [u8; 16],
}

/// Why the authentication failed.  Stable strings (console, never a
/// password or certificate content).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fail {
    Tls(tls::Fail),
    /// The server answered EAP-Failure.
    Rejected,
    /// EAP-Failure after our MSCHAPv2 response went out and before the
    /// server proved it knew the password: a server that refuses the
    /// password without an MSCHAPv2 failure packet looks like this.
    RejectedAfterPassword,
    /// EAP-Success before the method finished.
    EarlySuccess,
    /// MSCHAPv2: the server refused the password (E=691 and others).
    Password(u16),
    /// MSCHAPv2: the server's authenticator response was wrong - it does
    /// not know the password: not the real server.
    ServerProof,
    CryptoBinding,
    /// PEAP Result TLV: failure.
    PhaseTwo,
    /// The server switched methods mid-conversation or sent garbage.
    Protocol,
    /// The password cannot be used (not UTF-8 / too long).
    BadPassword,
    /// No answer in time (set by the station, never by the peer).
    Timeout,
}

impl Fail {
    /// Whether this failure counts toward the station's stop-after-three
    /// rule, which exists so a wrong PASSWORD TYPED BY THE OPERATOR does
    /// not lock the account (security review 2026-12-17, four rounds).
    /// It is a misconfiguration guard, not a defence against someone in
    /// radio range: EAPOL before the PTK is unprotected, so such a person
    /// can always either end an attempt or keep one from being counted
    /// (and can lock the account directly by trying the user name at the
    /// same access point).  The rules below keep forged frames from
    /// STOPPING the station and keep a real refusal counted when the
    /// frames are not tampered with.  Counted: every failure
    /// that ends an attempt in which the password proof reached the
    /// server - MSCHAPv2 refused it, the inner EAP / Result TLV said
    /// failure (both inside the server-authenticated tunnel), or an outer
    /// EAP-Failure arrived while the verdict on the password was still
    /// open.  The last one is unprotected and forgeable, but only in that
    /// window; leaving it out would let a server that refuses with a bare
    /// EAP-Failure take unlimited password attempts.  Not counted: an
    /// outer EAP-Failure, TLS alert or garbage before the password went
    /// out - anyone in radio range can forge those, and three would stop
    /// the station for good while no password was ever tried.
    pub fn counts_toward_stop(self) -> bool {
        matches!(
            self,
            Fail::Password(_) | Fail::PhaseTwo | Fail::RejectedAfterPassword
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Fail::Tls(f) => f.as_str(),
            Fail::Rejected => "eap-failure-from-server",
            Fail::RejectedAfterPassword => "eap-failure-after-password",
            Fail::EarlySuccess => "eap-success-before-authentication",
            Fail::Password(_) => "password-refused",
            Fail::ServerProof => "server-did-not-prove-password-knowledge",
            Fail::CryptoBinding => "peap-crypto-binding-mismatch",
            Fail::PhaseTwo => "peap-inner-failure",
            Fail::Protocol => "eap-protocol-error",
            Fail::BadPassword => "password-unusable",
            Fail::Timeout => "eap-timeout",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    InProgress,
    Success,
    Failed(Fail),
}

struct Peap {
    /// Tunnel key material: PRF(master, "client EAP encryption") 128 octets.
    key_data: Option<[u8; 128]>,
    started: bool,
    /// MSCHAPv2 verified the server's proof.
    mschap_ok: bool,
    auth_response: Option<[u8; ms::AUTH_RESPONSE_LEN]>,
    isk: [u8; 32],
    /// Result TLV success received (with a valid binding if one came).
    done: bool,
    binding_used: bool,
    ipmk: [u8; 40],
    /// An outer EAP-Failure came while the verdict on the password was
    /// open; held until the station commits it (see `on_packet`).
    failure_held: bool,
}

impl Default for Peap {
    fn default() -> Self {
        Peap {
            key_data: None,
            started: false,
            mschap_ok: false,
            auth_response: None,
            failure_held: false,
            isk: [0; 32],
            done: false,
            binding_used: false,
            ipmk: [0; 40],
        }
    }
}

impl Drop for Peap {
    fn drop(&mut self) {
        if let Some(k) = self.key_data.as_mut() {
            k.fill(0);
        }
        self.isk.fill(0);
        self.ipmk.fill(0);
    }
}

pub struct EapPeer {
    cfg: Config,
    peer_challenge: [u8; 16],
    tls: Option<Tls12Client>,
    tls_seeds: Option<tls::Seeds>,
    method_started: bool,
    outcome: Outcome,
    last_id: Option<u8>,
    last_resp: Vec<u8>,
    /// Reassembly of the server's TLS message.
    rx: Vec<u8>,
    rx_total: Option<usize>,
    /// Our TLS message not yet sent, and how much of it went out.
    tx: Vec<u8>,
    tx_pos: usize,
    peap: Peap,
    msk: [u8; 64],
}

impl Drop for EapPeer {
    fn drop(&mut self) {
        self.msk.fill(0);
    }
}

fn eap(code: u8, id: u8, ty: Option<u8>, data: &[u8]) -> Vec<u8> {
    let len = 4 + usize::from(ty.is_some()) + data.len();
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&[code, id]);
    v.extend_from_slice(&(len as u16).to_be_bytes());
    if let Some(t) = ty {
        v.push(t);
    }
    v.extend_from_slice(data);
    v
}

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut m = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("hmac key");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// PEAPv0 PRF+ (MS-PEAP §3.1.5.6, as wpa_supplicant's `peap_prfplus`
/// version 0): T_n = HMAC-SHA1(K, T_{n-1} | label | seed | n | 0x00 0x00).
pub fn peap_prf_plus(key: &[u8], label: &[u8], seed: &[u8], out: &mut [u8]) {
    let mut prev: [u8; 20] = [0; 20];
    let mut first = true;
    let mut pos = 0;
    let mut n = 0u8;
    while pos < out.len() {
        n = n.wrapping_add(1);
        let t = if first {
            hmac_sha1(key, &[label, seed, &[n, 0, 0]])
        } else {
            hmac_sha1(key, &[&prev, label, seed, &[n, 0, 0]])
        };
        first = false;
        let k = (out.len() - pos).min(20);
        out[pos..pos + k].copy_from_slice(&t[..k]);
        pos += k;
        prev = t;
    }
}

impl EapPeer {
    pub fn new(cfg: Config, seeds: Seeds) -> Self {
        EapPeer {
            cfg,
            peer_challenge: seeds.peer_challenge,
            tls: None,
            tls_seeds: Some(seeds.tls),
            method_started: false,
            outcome: Outcome::InProgress,
            last_id: None,
            last_resp: Vec::new(),
            rx: Vec::new(),
            rx_total: None,
            tx: Vec::new(),
            tx_pos: 0,
            peap: Peap::default(),
            msk: [0; 64],
        }
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// Forget the attempt: the MSK and the tunnel are wiped, the
    /// configuration is kept.  `on_packet` answers nothing until `restart`.
    pub fn reset(&mut self) {
        if let Some(mut t) = self.tls.take() {
            self.cfg.tls = t.take_config();
        }
        self.tls_seeds = None;
        self.peer_challenge.fill(0);
        self.method_started = false;
        self.outcome = Outcome::InProgress;
        self.last_id = None;
        self.last_resp.clear();
        self.rx.clear();
        self.rx_total = None;
        self.tx.clear();
        self.tx_pos = 0;
        self.peap = Peap::default();
        self.msk.fill(0);
    }

    /// A new authentication with the same configuration (each association,
    /// or a re-authentication the server starts).  `now_unix` = the device
    /// clock now (0 = not set: the server certificate is then refused).
    pub fn restart(&mut self, seeds: Seeds, now_unix: u64) {
        self.reset();
        self.cfg.tls.now_unix = now_unix;
        self.peer_challenge = seeds.peer_challenge;
        self.tls_seeds = Some(seeds.tls);
    }
    pub fn method(&self) -> Method {
        self.cfg.method
    }
    /// An outer EAP-Failure is held (see `on_packet`).
    pub fn failure_held(&self) -> bool {
        self.peap.failure_held && self.outcome == Outcome::InProgress
    }
    /// The hold ran out with no word from the server: the failure was its
    /// verdict on the password.
    pub fn commit_held_failure(&mut self) {
        if self.failure_held() {
            self.peap.failure_held = false;
            self.fail(Fail::RejectedAfterPassword);
        }
    }
    /// The MSK once the outcome is `Success`.
    pub fn msk(&self) -> Option<&[u8; 64]> {
        (self.outcome == Outcome::Success).then_some(&self.msk)
    }
    /// The PMK (first 32 octets of the MSK, IEEE 802.11-2020 12.7.1.3).
    pub fn pmk(&self) -> Option<[u8; 32]> {
        let m = self.msk()?;
        let mut p = [0u8; 32];
        p.copy_from_slice(&m[..32]);
        Some(p)
    }
    /// Extended master secret was used in the tunnel.
    pub fn tls_ems(&self) -> bool {
        self.tls.as_ref().is_some_and(Tls12Client::ems)
    }

    fn fail(&mut self, f: Fail) {
        if self.outcome == Outcome::InProgress {
            self.outcome = Outcome::Failed(f);
        }
    }

    /// One received EAP packet; the response to send, if any.
    pub fn on_packet(&mut self, pkt: &[u8]) -> Option<Vec<u8>> {
        if pkt.len() < 4 {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([pkt[2], pkt[3]]));
        if len < 4 || len > pkt.len() {
            return None;
        }
        let pkt = &pkt[..len];
        let (code, id) = (pkt[0], pkt[1]);
        match code {
            CODE_SUCCESS => {
                if self.outcome != Outcome::InProgress {
                    return None;
                }
                // A held failure is decided by the server inside the
                // tunnel or by its silence, never by another unprotected
                // outer frame.
                if self.peap.failure_held {
                    return None;
                }
                if self.method_complete() {
                    self.outcome = Outcome::Success;
                } else {
                    self.fail(Fail::EarlySuccess);
                }
                None
            }
            CODE_FAILURE => {
                // The password proof is out and the server has not proved
                // it knows the password: this failure may be the verdict.
                // It is HELD, not applied: the frame is unprotected, and a
                // forger racing the real server would otherwise end the
                // attempt (and count it) before the server's own answer -
                // inside the authenticated tunnel - arrives.  A tunnel
                // request that decrypts clears it; the station commits it
                // after `FAILURE_HOLD_MS` of silence (security review
                // 2026-12-17, third round).
                if self.peap.auth_response.is_some() && !self.peap.mschap_ok {
                    if self.outcome == Outcome::InProgress {
                        self.peap.failure_held = true;
                    }
                } else {
                    self.fail(Fail::Rejected);
                }
                None
            }
            CODE_REQUEST if len >= 5 => {
                if self.outcome != Outcome::InProgress {
                    return None;
                }
                // While a failure is held only our method's tunnel may
                // speak (an Identity or other request here is unprotected
                // and would otherwise end the attempt uncounted).
                if self.peap.failure_held && pkt[4] != self.cfg.method.eap_type() {
                    return None;
                }
                // A retransmitted request gets the same answer (RFC 3748
                // §4.1); the method is not run twice.
                if self.last_id == Some(id) && !self.last_resp.is_empty() {
                    return Some(self.last_resp.clone());
                }
                let resp = self.on_request(id, pkt[4], &pkt[5..])?;
                self.last_id = Some(id);
                self.last_resp = resp.clone();
                Some(resp)
            }
            _ => None,
        }
    }

    fn method_complete(&self) -> bool {
        match self.cfg.method {
            Method::Tls => {
                self.tls.as_ref().is_some_and(Tls12Client::established) && self.msk != [0; 64]
            }
            Method::Peap => self.peap.done && self.peap.mschap_ok,
        }
    }

    fn on_request(&mut self, id: u8, ty: u8, data: &[u8]) -> Option<Vec<u8>> {
        let mine = self.cfg.method.eap_type();
        match ty {
            TYPE_IDENTITY => {
                let outer = match (&self.cfg.method, &self.cfg.outer_identity) {
                    (Method::Peap, Some(o)) => o.clone(),
                    _ => self.cfg.identity.clone(),
                };
                Some(eap(CODE_RESPONSE, id, Some(TYPE_IDENTITY), &outer))
            }
            TYPE_NOTIFICATION => Some(eap(CODE_RESPONSE, id, Some(TYPE_NOTIFICATION), &[])),
            t if t == mine => self.on_method(id, data),
            _ => {
                if self.method_started {
                    // A different method once ours is running.
                    self.fail(Fail::Protocol);
                    return None;
                }
                Some(eap(CODE_RESPONSE, id, Some(TYPE_NAK), &[mine]))
            }
        }
    }

    /// The EAP-TLS / PEAP framing (RFC 5216 §3.1).
    fn on_method(&mut self, id: u8, data: &[u8]) -> Option<Vec<u8>> {
        let ty = self.cfg.method.eap_type();
        let Some((&flags, mut rest)) = data.split_first() else {
            // A request with no flags octet is an ACK.
            return self.next_fragment(id);
        };
        if flags & FLAG_START != 0 {
            if self.method_started {
                self.fail(Fail::Protocol);
                return None;
            }
            self.method_started = true;
            let seeds = self.tls_seeds.take()?;
            let cfg = core::mem::replace(
                &mut self.cfg.tls,
                tls::Config {
                    server_name: alloc::string::String::new(),
                    anchors: Vec::new(),
                    client: None,
                    now_unix: 0,
                },
            );
            let mut t = Tls12Client::new(cfg, seeds);
            t.start();
            self.tx = t.take_output();
            self.tx_pos = 0;
            self.tls = Some(t);
            return self.next_fragment(id);
        }
        if !self.method_started || self.tls.is_none() {
            self.fail(Fail::Protocol);
            return None;
        }
        if flags & FLAG_LENGTH != 0 {
            if rest.len() < 4 {
                self.fail(Fail::Protocol);
                return None;
            }
            let total = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            rest = &rest[4..];
            if total > MAX_TLS_MESSAGE || rest.len() > total {
                self.fail(Fail::Protocol);
                return None;
            }
            if self.rx.is_empty() {
                self.rx_total = Some(total);
            }
        }
        if rest.is_empty() && flags & FLAG_MORE == 0 && self.rx.is_empty() {
            // ACK of one of our fragments.
            return self.next_fragment(id);
        }
        if self.rx.len() + rest.len() > MAX_TLS_MESSAGE
            || self
                .rx_total
                .is_some_and(|t| self.rx.len() + rest.len() > t)
        {
            self.fail(Fail::Protocol);
            return None;
        }
        self.rx.extend_from_slice(rest);
        if flags & FLAG_MORE != 0 {
            // ACK, ask for the next fragment.
            return Some(eap(CODE_RESPONSE, id, Some(ty), &[self.version()]));
        }
        let msg = core::mem::take(&mut self.rx);
        self.rx_total = None;
        self.on_tls_message(id, &msg)
    }

    fn version(&self) -> u8 {
        // PEAPv0 only (what Windows and FreeRADIUS use); EAP-TLS has none.
        0
    }

    fn on_tls_message(&mut self, id: u8, msg: &[u8]) -> Option<Vec<u8>> {
        let (out, failed, established, app, keys) = {
            let t = self.tls.as_mut()?;
            let was = t.established();
            t.feed(msg);
            let out = t.take_output();
            let failed = t.failed();
            let established = t.established();
            let app = t.take_app();
            let mut keys = None;
            if failed.is_none() && established && !was {
                let mut kd = [0u8; 128];
                if t.export(b"client EAP encryption", &mut kd) {
                    keys = Some(kd);
                }
                kd.fill(0);
            }
            (out, failed, established, app, keys)
        };
        if let Some(f) = failed {
            // Send our alert (if any) so the server logs why, then stop.
            self.fail(Fail::Tls(f));
            if out.is_empty() {
                return None;
            }
            self.tx = out;
            self.tx_pos = 0;
            return self.next_fragment(id);
        }
        if let Some(mut kd) = keys {
            match self.cfg.method {
                Method::Tls => self.msk.copy_from_slice(&kd[..64]),
                Method::Peap => self.peap.key_data = Some(kd),
            }
            kd.fill(0);
        }
        let mut tx = out;
        if self.cfg.method == Method::Peap && established && !app.is_empty() {
            // Tunnel data that decrypted and passed its record MAC: the
            // server spoke again after a held EAP-Failure, so that failure
            // was not its verdict.  Nothing else (Identity, NAK, a bare
            // PEAP ack, an outer Success) may clear the hold.
            self.peap.failure_held = false;
            match self.on_phase2(&app) {
                Ok(Some(inner)) => {
                    let t = self.tls.as_mut()?;
                    t.send_app(&inner);
                    tx.extend_from_slice(&t.take_output());
                }
                Ok(None) => {}
                Err(f) => {
                    self.fail(f);
                    // Tell the server inside the tunnel when we can.
                    if let Some(t) = self.tls.as_mut() {
                        t.send_app(&tlv_result(RESULT_FAILURE, None));
                        tx.extend_from_slice(&t.take_output());
                    }
                    if tx.is_empty() {
                        return None;
                    }
                }
            }
        }
        if tx.is_empty() {
            // Nothing to say (server Finished / a message with no answer):
            // an empty response (RFC 5216 §2.1.1).
            return Some(eap(
                CODE_RESPONSE,
                id,
                Some(self.cfg.method.eap_type()),
                &[self.version()],
            ));
        }
        self.tx = tx;
        self.tx_pos = 0;
        self.next_fragment(id)
    }

    fn next_fragment(&mut self, id: u8) -> Option<Vec<u8>> {
        let ty = self.cfg.method.eap_type();
        if self.tx_pos >= self.tx.len() {
            // Nothing pending: an empty response.
            return Some(eap(CODE_RESPONSE, id, Some(ty), &[self.version()]));
        }
        let left = self.tx.len() - self.tx_pos;
        let n = left.min(FRAGMENT);
        let first = self.tx_pos == 0;
        let more = n < left;
        let handshaking = !self.tls.as_ref().is_some_and(Tls12Client::established);
        // The total length goes in a message's first fragment; Windows NPS
        // also wants it on unfragmented PEAPv0 handshake messages.
        let length = first && (more || (self.cfg.method == Method::Peap && handshaking));
        let mut d = Vec::with_capacity(5 + n);
        d.push(
            self.version()
                | if more { FLAG_MORE } else { 0 }
                | if length { FLAG_LENGTH } else { 0 },
        );
        if length {
            d.extend_from_slice(&(self.tx.len() as u32).to_be_bytes());
        }
        d.extend_from_slice(&self.tx[self.tx_pos..self.tx_pos + n]);
        self.tx_pos += n;
        if self.tx_pos >= self.tx.len() {
            self.tx.clear();
            self.tx_pos = 0;
        }
        Some(eap(CODE_RESPONSE, id, Some(ty), &d))
    }

    /// One decrypted phase-2 message (PEAPv0: usually without its EAP
    /// header).  The inner response to encrypt, if any.
    fn on_phase2(&mut self, app: &[u8]) -> Result<Option<Vec<u8>>, Fail> {
        // Full header forms the servers use: Identity request with header
        // (FreeRADIUS), and every EAP-TLV request.
        let full = app.len() >= 5
            && app[0] == CODE_REQUEST
            && usize::from(u16::from_be_bytes([app[2], app[3]])) == app.len()
            && (app[4] == TYPE_TLV || (app.len() == 5 && app[4] == TYPE_IDENTITY));
        let (code, id, body): (u8, u8, &[u8]) = if full {
            (app[0], app[1], &app[4..])
        } else if app.len() >= 4
            && matches!(app[0], CODE_SUCCESS | CODE_FAILURE)
            && usize::from(u16::from_be_bytes([app[2], app[3]])) == 4
        {
            (app[0], app[1], &[][..])
        } else {
            // PEAPv0 compressed request: the type first.  The id inside is
            // not on the wire; the outer one is what servers expect back,
            // and the inner header is stripped again on the way out.
            (CODE_REQUEST, 0, app)
        };
        match code {
            CODE_REQUEST => {}
            CODE_FAILURE => return Err(Fail::PhaseTwo),
            // PEAPv0 never carries an inner Success.
            _ => return Err(Fail::Protocol),
        }
        let Some((&ty, data)) = body.split_first() else {
            return Err(Fail::Protocol);
        };
        match ty {
            TYPE_IDENTITY => Ok(Some(inner_compressed(TYPE_IDENTITY, &self.cfg.identity))),
            TYPE_MSCHAPV2 => self.on_mschapv2(data).map(Some),
            TYPE_TLV => self.on_tlv(id, data).map(Some),
            _ => {
                // NAK naming MSCHAPv2 (the only inner method).
                if self.peap.started {
                    return Err(Fail::Protocol);
                }
                Ok(Some(inner_compressed(TYPE_NAK, &[TYPE_MSCHAPV2])))
            }
        }
    }

    fn on_mschapv2(&mut self, d: &[u8]) -> Result<Vec<u8>, Fail> {
        if d.len() < 4 {
            return Err(Fail::Protocol);
        }
        let (op, ms_id) = (d[0], d[1]);
        match op {
            1 => {
                // Challenge: value-size 16, challenge, server name.
                if self.peap.started || d.len() < 5 + 16 || d[4] != 16 {
                    return Err(Fail::Protocol);
                }
                self.peap.started = true;
                let mut auth = [0u8; 16];
                auth.copy_from_slice(&d[5..21]);
                let r = ms::peer_response(
                    &self.cfg.identity,
                    &self.cfg.password,
                    &auth,
                    &self.peer_challenge,
                )
                .ok_or(Fail::BadPassword)?;
                self.peap.auth_response = Some(r.auth_response);
                self.peap.isk = r.isk;
                let name = &self.cfg.identity;
                let ms_len = 4 + 1 + 49 + name.len();
                let mut v = Vec::with_capacity(1 + ms_len);
                v.push(TYPE_MSCHAPV2);
                v.extend_from_slice(&[2, ms_id]);
                v.extend_from_slice(&(ms_len as u16).to_be_bytes());
                v.push(49);
                v.extend_from_slice(&self.peer_challenge);
                v.extend_from_slice(&[0u8; 8]);
                v.extend_from_slice(&r.nt_response);
                v.push(0);
                v.extend_from_slice(name);
                Ok(v)
            }
            3 => {
                // Success: the server proves it knows the password.
                let want = self.peap.auth_response.ok_or(Fail::Protocol)?;
                if !ms::verify_success_message(&want, &d[4..]) {
                    return Err(Fail::ServerProof);
                }
                self.peap.mschap_ok = true;
                Ok(alloc::vec![TYPE_MSCHAPV2, 3])
            }
            4 => {
                // Failure "E=691 R=0 C=... V=3 M=...": no retry, no
                // password change.
                let code = parse_error_code(&d[4..]).unwrap_or(0);
                Err(Fail::Password(code))
            }
            _ => Err(Fail::Protocol),
        }
    }

    /// EAP-TLV request: Result TLV (+ Crypto-Binding TLV).
    fn on_tlv(&mut self, id: u8, mut d: &[u8]) -> Result<Vec<u8>, Fail> {
        let mut result: Option<u16> = None;
        let mut binding: Option<[u8; 60]> = None;
        while d.len() >= 4 {
            let t = u16::from_be_bytes([d[0], d[1]]);
            let mandatory = t & 0x8000 != 0;
            let ty = t & 0x3FFF;
            let l = usize::from(u16::from_be_bytes([d[2], d[3]]));
            if d.len() < 4 + l {
                return Err(Fail::Protocol);
            }
            let v = &d[4..4 + l];
            match ty {
                TLV_RESULT if l >= 2 => result = Some(u16::from_be_bytes([v[0], v[1]])),
                TLV_CRYPTO_BINDING if l == 56 => {
                    let mut b = [0u8; 60];
                    b.copy_from_slice(&d[..60]);
                    binding = Some(b);
                }
                _ if mandatory => {
                    // NAK the unknown mandatory TLV, ignore the rest.
                    let mut r = alloc::vec![0x80, TLV_NAK as u8, 0, 6, 0, 0, 0, 0];
                    r.extend_from_slice(&ty.to_be_bytes());
                    return Ok(eap(CODE_RESPONSE, id, Some(TYPE_TLV), &r));
                }
                _ => {}
            }
            d = &d[4 + l..];
        }
        if !d.is_empty() {
            return Err(Fail::Protocol);
        }
        let Some(status) = result else {
            return Err(Fail::Protocol);
        };
        if status != RESULT_SUCCESS {
            return Err(Fail::PhaseTwo);
        }
        // Success is only believed after MSCHAPv2 checked the server.
        if !self.peap.mschap_ok {
            return Err(Fail::EarlySuccess);
        }
        let reply_binding = match binding {
            Some(b) => Some(self.check_binding(&b)?),
            None => None,
        };
        self.peap.done = true;
        let kd = self.peap.key_data.ok_or(Fail::Protocol)?;
        if self.peap.binding_used {
            // MSK = first 64 octets of the Compound Session Key.
            let mut csk = [0u8; 128];
            peap_prf_plus(
                &self.peap.ipmk,
                b"Session Key Generating Function",
                &[0],
                &mut csk,
            );
            self.msk.copy_from_slice(&csk[..64]);
            csk.fill(0);
        } else {
            self.msk.copy_from_slice(&kd[..64]);
        }
        Ok(eap(
            CODE_RESPONSE,
            id,
            Some(TYPE_TLV),
            &tlv_result(RESULT_SUCCESS, reply_binding.as_ref())[5..],
        ))
    }

    /// Validate the server's Crypto-Binding TLV; our response TLV.
    fn check_binding(&mut self, b: &[u8; 60]) -> Result<[u8; 60], Fail> {
        let kd = self.peap.key_data.ok_or(Fail::Protocol)?;
        // b: type(2) len(2) reserved version recv-version subtype nonce(32) mac(20)
        if b[5] != 0 || b[7] != 0 {
            return Err(Fail::CryptoBinding);
        }
        let mut imck = [0u8; 60];
        peap_prf_plus(
            &kd[..40],
            b"Inner Methods Compound Keys",
            &self.peap.isk,
            &mut imck,
        );
        self.peap.ipmk.copy_from_slice(&imck[..40]);
        let mut cmk = [0u8; 20];
        cmk.copy_from_slice(&imck[40..]);
        imck.fill(0);
        let mut buf = [0u8; 61];
        buf[..60].copy_from_slice(b);
        buf[40..60].fill(0);
        buf[60] = TYPE_PEAP;
        let mac = hmac_sha1(&cmk, &[&buf]);
        let mut diff = 0u8;
        for i in 0..20 {
            diff |= mac[i] ^ b[40 + i];
        }
        if diff != 0 {
            return Err(Fail::CryptoBinding);
        }
        let mut r = [0u8; 60];
        r[..2].copy_from_slice(&TLV_CRYPTO_BINDING.to_be_bytes());
        r[2..4].copy_from_slice(&56u16.to_be_bytes());
        r[4] = 0;
        r[5] = 0; // version
        r[6] = 0; // received version
        r[7] = 1; // subtype: response
        r[8..40].copy_from_slice(&b[8..40]); // the server's nonce
        let mut m = [0u8; 61];
        m[..60].copy_from_slice(&r);
        m[60] = TYPE_PEAP;
        let mac = hmac_sha1(&cmk, &[&m]);
        r[40..60].copy_from_slice(&mac);
        cmk.fill(0);
        self.peap.binding_used = true;
        Ok(r)
    }
}

/// A PEAPv0 inner response without its EAP header: type + data.
fn inner_compressed(ty: u8, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(1 + data.len());
    v.push(ty);
    v.extend_from_slice(data);
    v
}

/// A full EAP-TLV Response (id 0 placeholder) carrying the Result TLV and
/// optionally the binding.  Callers that need the TLVs only take `[5..]`.
fn tlv_result(status: u16, binding: Option<&[u8; 60]>) -> Vec<u8> {
    let mut d = alloc::vec![0x80, TLV_RESULT as u8, 0, 2];
    d.extend_from_slice(&status.to_be_bytes());
    if let Some(b) = binding {
        d.extend_from_slice(b);
    }
    eap(CODE_RESPONSE, 0, Some(TYPE_TLV), &d)
}

/// `E=<decimal>` from an MSCHAPv2 failure message.
fn parse_error_code(m: &[u8]) -> Option<u16> {
    let i = m.windows(2).position(|w| w == b"E=")?;
    let mut v: u16 = 0;
    let mut any = false;
    for &c in &m[i + 2..] {
        if !c.is_ascii_digit() {
            break;
        }
        v = v.checked_mul(10)?.checked_add(u16::from(c - b'0'))?;
        any = true;
    }
    any.then_some(v)
}
