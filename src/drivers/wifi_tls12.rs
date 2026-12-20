//! TLS 1.2 client for WPA2/3-Enterprise authentication ONLY (EAP-TLS,
//! RFC 5216; PEAP, MS-PEAP) - 2026-12-17, owner decision.
//!
//! This is NOT the kernel's TLS.  `kernel::tls_client` is TLS 1.3 with a
//! hybrid post-quantum key exchange and stays the only TLS for every other
//! connection.  RADIUS servers (FreeRADIUS defaults to TLS 1.2 for EAP,
//! Windows NPS speaks it for PEAP) authenticate with RSA or ECDSA
//! certificates and offer classical ECDHE, so the Enterprise path accepts
//! exactly that, scoped to the 802.1X exchange of the 5 Plus station and
//! compiled only with `wifi-rtl8852be`.  What it keeps strict:
//!   * the server certificate chain MUST validate (`x509_chain`) to a CA
//!     certificate the operator installed, with the configured server name
//!     in its subjectAltName, at the device clock (no clock = refused) -
//!     there is no "accept any certificate" mode;
//!   * ECDHE only (X25519, P-256), AES-GCM only, SHA-256/384 PRF; no RSA
//!     key transport, no CBC, no SHA-1, no compression, no renegotiation
//!     (RFC 5746 renegotiation_info required), no session resumption;
//!   * extended master secret (RFC 7627) offered and used when the server
//!     agrees.
//!
//! Sans-IO: records in through `feed`, records out through `take_output`.
//! Every random value comes in through `Seeds` at construction (the
//! station has its own RNG), so the leaf is host-testable.  Pure: no kernel
//! state, no logging (`tests/wifi_eap_tests.rs`).  BOARD-UNVERIFIED.

#![allow(dead_code)]

extern crate alloc;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use alloc::boxed::Box;
use alloc::vec::Vec;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha384};

use crate::kernel::x509_chain::{self, ChainError, MAX_CHAIN_CERTS};

const REC_CCS: u8 = 20;
const REC_ALERT: u8 = 21;
const REC_HANDSHAKE: u8 = 22;
const REC_APP: u8 = 23;

const HS_HELLO_REQUEST: u8 = 0;
const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_CERTIFICATE: u8 = 11;
const HS_SERVER_KEY_EXCHANGE: u8 = 12;
const HS_CERTIFICATE_REQUEST: u8 = 13;
const HS_SERVER_HELLO_DONE: u8 = 14;
const HS_CERTIFICATE_VERIFY: u8 = 15;
const HS_CLIENT_KEY_EXCHANGE: u8 = 16;
const HS_FINISHED: u8 = 20;

const VERSION: [u8; 2] = [3, 3];
/// RFC 5246 §6.2.3: ciphertext at most 2^14 + 2048.
const MAX_RECORD: usize = 16384 + 2048;
/// Largest handshake message accepted (a certificate chain).
const MAX_HANDSHAKE_MSG: usize = 65536;
const MAX_APP_PLAINTEXT: usize = 16384;

/// Offered cipher suites, preference order (ECDHE + AES-GCM only).
const SUITES: [u16; 4] = [0xC02B, 0xC02F, 0xC02C, 0xC030];
const GROUP_X25519: u16 = 0x001D;
const GROUP_P256: u16 = 0x0017;
/// Offered signature schemes, preference order.
const SIG_SCHEMES: [u16; 8] = [
    0x0403, 0x0503, 0x0804, 0x0805, 0x0806, 0x0401, 0x0501, 0x0601,
];

const EXT_SUPPORTED_GROUPS: u16 = 0x000A;
const EXT_EC_POINT_FORMATS: u16 = 0x000B;
const EXT_SIG_ALGS: u16 = 0x000D;
const EXT_EMS: u16 = 0x0017;
const EXT_RENEGOTIATION_INFO: u16 = 0xFF01;

const ALERT_CLOSE_NOTIFY: u8 = 0;
const ALERT_UNEXPECTED_MESSAGE: u8 = 10;
const ALERT_BAD_RECORD_MAC: u8 = 20;
const ALERT_RECORD_OVERFLOW: u8 = 22;
const ALERT_HANDSHAKE_FAILURE: u8 = 40;
const ALERT_BAD_CERTIFICATE: u8 = 42;
const ALERT_CERTIFICATE_EXPIRED: u8 = 45;
const ALERT_UNKNOWN_CA: u8 = 48;
const ALERT_ILLEGAL_PARAMETER: u8 = 47;
const ALERT_DECODE_ERROR: u8 = 50;
const ALERT_DECRYPT_ERROR: u8 = 51;
const ALERT_PROTOCOL_VERSION: u8 = 70;
const ALERT_INTERNAL_ERROR: u8 = 80;
const ALERT_NO_RENEGOTIATION: u8 = 100;
const ALERT_UNSUPPORTED_EXTENSION: u8 = 110;

/// Why the handshake or the session ended.  `as_str` is stable (console).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    Decode,
    Unexpected,
    /// The server sent a fatal alert (code).
    PeerAlert(u8),
    Version,
    Suite,
    Extension,
    /// No secure-renegotiation support from the server (RFC 5746).
    NoSecureRenegotiation,
    Chain(ChainError),
    /// The device clock is not set: certificate validity cannot be checked.
    NoClock,
    Signature,
    Group,
    /// The server asked for a client certificate we cannot answer with a
    /// scheme it accepts.
    ClientAuth,
    Finished,
    RecordMac,
    TooLarge,
    Closed,
}

impl Fail {
    pub fn as_str(self) -> &'static str {
        match self {
            Fail::Decode => "tls-decode-error",
            Fail::Unexpected => "tls-unexpected-message",
            Fail::PeerAlert(_) => "tls-server-alert",
            Fail::Version => "tls-version",
            Fail::Suite => "tls-cipher-suite",
            Fail::Extension => "tls-unexpected-extension",
            Fail::NoSecureRenegotiation => "tls-no-secure-renegotiation",
            Fail::Chain(e) => e.as_str(),
            Fail::NoClock => "no-clock",
            Fail::Signature => "tls-server-signature",
            Fail::Group => "tls-key-exchange-group",
            Fail::ClientAuth => "tls-client-auth-scheme",
            Fail::Finished => "tls-finished-mismatch",
            Fail::RecordMac => "tls-record-mac",
            Fail::TooLarge => "tls-message-too-large",
            Fail::Closed => "tls-closed",
        }
    }
}

/// The client's private key (EAP-TLS).
pub enum ClientKey {
    /// P-256 scalar (ECDSA, `ecdsa_secp256r1_sha256`).
    P256([u8; 32]),
    /// RSA (`rsa_pkcs1_sha256`).
    Rsa(Box<rsa::PrivateKey>),
}

impl Drop for ClientKey {
    fn drop(&mut self) {
        if let ClientKey::P256(k) = self {
            k.fill(0);
        }
    }
}

pub struct ClientIdentity {
    /// Certificate chain, leaf first (DER).
    pub chain: Vec<Vec<u8>>,
    pub key: ClientKey,
}

pub struct Config {
    /// Name the server certificate's subjectAltName must carry.
    pub server_name: alloc::string::String,
    /// CA certificates (DER) the server chain must reach.
    pub anchors: Vec<Vec<u8>>,
    pub client: Option<ClientIdentity>,
    /// Device clock (Unix seconds); 0 = not set (refused).
    pub now_unix: u64,
}

/// Random input, taken once (the station's RNG).
pub struct Seeds {
    pub client_random: [u8; 32],
    pub x25519: [u8; 32],
    pub p256: [u8; 32],
}

impl Drop for Seeds {
    fn drop(&mut self) {
        self.x25519.fill(0);
        self.p256.fill(0);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Init,
    ServerHello,
    Certificate,
    KeyExchange,
    CertReqOrDone,
    ServerCcs,
    ServerFinished,
    Established,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hash {
    Sha256,
    Sha384,
}

impl Hash {
    fn len(self) -> usize {
        match self {
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
        }
    }
    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => Sha256::digest(data).to_vec(),
            Hash::Sha384 => Sha384::digest(data).to_vec(),
        }
    }
}

struct Keys {
    key: [u8; 32],
    key_len: usize,
    salt: [u8; 4],
    seq: u64,
}

impl Drop for Keys {
    fn drop(&mut self) {
        self.key.fill(0);
    }
}

impl Keys {
    fn nonce(&self) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[..4].copy_from_slice(&self.salt);
        n[4..].copy_from_slice(&self.seq.to_be_bytes());
        n
    }
    fn seal(&self, aad: &[u8], msg: &[u8]) -> Option<Vec<u8>> {
        let n = self.nonce();
        let p = Payload { msg, aad };
        match self.key_len {
            16 => Aes128Gcm::new_from_slice(&self.key[..16])
                .ok()?
                .encrypt(Nonce::from_slice(&n), p)
                .ok(),
            _ => Aes256Gcm::new_from_slice(&self.key)
                .ok()?
                .encrypt(Nonce::from_slice(&n), p)
                .ok(),
        }
    }
    fn open(&self, explicit: &[u8], aad: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
        let mut n = [0u8; 12];
        n[..4].copy_from_slice(&self.salt);
        n[4..].copy_from_slice(explicit);
        let p = Payload { msg: ct, aad };
        match self.key_len {
            16 => Aes128Gcm::new_from_slice(&self.key[..16])
                .ok()?
                .decrypt(Nonce::from_slice(&n), p)
                .ok(),
            _ => Aes256Gcm::new_from_slice(&self.key)
                .ok()?
                .decrypt(Nonce::from_slice(&n), p)
                .ok(),
        }
    }
}

/// TLS 1.2 PRF (RFC 5246 §5) with HMAC-SHA-256 or HMAC-SHA-384.
fn prf(hash: Hash, secret: &[u8], label: &[u8], seed: &[u8], out: &mut [u8]) {
    macro_rules! p_hash {
        ($h:ty) => {{
            let mac = |data: &[&[u8]]| {
                let mut m = <Hmac<$h> as Mac>::new_from_slice(secret).expect("hmac key");
                for d in data {
                    m.update(d);
                }
                m.finalize().into_bytes()
            };
            let mut a = mac(&[label, seed]);
            let mut pos = 0;
            while pos < out.len() {
                let block = mac(&[&a, label, seed]);
                let n = (out.len() - pos).min(block.len());
                out[pos..pos + n].copy_from_slice(&block[..n]);
                pos += n;
                a = mac(&[&a]);
            }
        }};
    }
    match hash {
        Hash::Sha256 => p_hash!(Sha256),
        Hash::Sha384 => p_hash!(Sha384),
    }
}

/// Exposed for the host vector test.
pub fn prf_sha256(secret: &[u8], label: &[u8], seed: &[u8], out: &mut [u8]) {
    prf(Hash::Sha256, secret, label, seed, out);
}

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn u8(&mut self) -> Option<u8> {
        let (&b, r) = self.0.split_first()?;
        self.0 = r;
        Some(b)
    }
    fn u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u24(&mut self) -> Option<usize> {
        let b = self.take(3)?;
        Some((usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]))
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, r) = self.0.split_at(n);
        self.0 = r;
        Some(a)
    }
    fn vec8(&mut self) -> Option<&'a [u8]> {
        let n = usize::from(self.u8()?);
        self.take(n)
    }
    fn vec16(&mut self) -> Option<&'a [u8]> {
        let n = usize::from(self.u16()?);
        self.take(n)
    }
    fn vec24(&mut self) -> Option<&'a [u8]> {
        let n = self.u24()?;
        self.take(n)
    }
    fn done(&self) -> bool {
        self.0.is_empty()
    }
}

fn put_u16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_be_bytes());
}

fn put_u24(v: &mut Vec<u8>, x: usize) {
    v.extend_from_slice(&[(x >> 16) as u8, (x >> 8) as u8, x as u8]);
}

fn handshake(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(4 + body.len());
    m.push(kind);
    put_u24(&mut m, body.len());
    m.extend_from_slice(body);
    m
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    d == 0
}

pub struct Tls12Client {
    cfg: Config,
    seeds: Seeds,
    st: St,
    fail: Option<Fail>,
    tx: Vec<u8>,
    rx: Vec<u8>,
    hs: Vec<u8>,
    app_in: Vec<u8>,
    transcript: Vec<u8>,
    server_random: [u8; 32],
    suite: u16,
    hash: Hash,
    ems: bool,
    /// Server certificates as received (DER), leaf first.
    server_chain: Vec<Vec<u8>>,
    group: u16,
    server_point: Vec<u8>,
    /// Client certificate requested; the scheme we will sign with.
    cert_requested: bool,
    client_scheme: Option<u16>,
    master: [u8; 48],
    write: Option<Keys>,
    read: Option<Keys>,
    pending_read: Option<Keys>,
}

impl Drop for Tls12Client {
    fn drop(&mut self) {
        self.master.fill(0);
    }
}

impl Tls12Client {
    pub fn new(cfg: Config, seeds: Seeds) -> Self {
        Tls12Client {
            cfg,
            seeds,
            st: St::Init,
            fail: None,
            tx: Vec::new(),
            rx: Vec::new(),
            hs: Vec::new(),
            app_in: Vec::new(),
            transcript: Vec::new(),
            server_random: [0; 32],
            suite: 0,
            hash: Hash::Sha256,
            ems: false,
            server_chain: Vec::new(),
            group: 0,
            server_point: Vec::new(),
            cert_requested: false,
            client_scheme: None,
            master: [0; 48],
            write: None,
            read: None,
            pending_read: None,
        }
    }

    /// Queue the ClientHello.
    pub fn start(&mut self) {
        if self.st != St::Init {
            return;
        }
        let mut b = Vec::new();
        b.extend_from_slice(&VERSION);
        b.extend_from_slice(&self.seeds.client_random);
        b.push(0); // no session id: no resumption
        put_u16(&mut b, (SUITES.len() * 2) as u16);
        for s in SUITES {
            put_u16(&mut b, s);
        }
        b.extend_from_slice(&[1, 0]); // null compression only
        let mut ext = Vec::new();
        put_u16(&mut ext, EXT_SUPPORTED_GROUPS);
        put_u16(&mut ext, 6);
        put_u16(&mut ext, 4);
        put_u16(&mut ext, GROUP_X25519);
        put_u16(&mut ext, GROUP_P256);
        put_u16(&mut ext, EXT_EC_POINT_FORMATS);
        put_u16(&mut ext, 2);
        ext.extend_from_slice(&[1, 0]);
        put_u16(&mut ext, EXT_SIG_ALGS);
        put_u16(&mut ext, (2 + SIG_SCHEMES.len() * 2) as u16);
        put_u16(&mut ext, (SIG_SCHEMES.len() * 2) as u16);
        for s in SIG_SCHEMES {
            put_u16(&mut ext, s);
        }
        put_u16(&mut ext, EXT_EMS);
        put_u16(&mut ext, 0);
        put_u16(&mut ext, EXT_RENEGOTIATION_INFO);
        put_u16(&mut ext, 1);
        ext.push(0);
        put_u16(&mut b, ext.len() as u16);
        b.extend_from_slice(&ext);
        let m = handshake(HS_CLIENT_HELLO, &b);
        self.transcript.extend_from_slice(&m);
        self.send_record(REC_HANDSHAKE, &m);
        self.st = St::ServerHello;
    }

    pub fn established(&self) -> bool {
        self.st == St::Established
    }
    /// Give the configuration back (a new attempt starts a new client);
    /// this client is left without anchors or a client key and fails any
    /// further handshake.
    pub fn take_config(&mut self) -> Config {
        self.fail.get_or_insert(Fail::Closed);
        core::mem::replace(
            &mut self.cfg,
            Config {
                server_name: alloc::string::String::new(),
                anchors: Vec::new(),
                client: None,
                now_unix: 0,
            },
        )
    }
    pub fn failed(&self) -> Option<Fail> {
        self.fail
    }
    /// Extended master secret in use (RFC 7627).
    pub fn ems(&self) -> bool {
        self.ems
    }
    pub fn cipher_suite(&self) -> u16 {
        self.suite
    }
    /// Records to send.
    pub fn take_output(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.tx)
    }
    /// Decrypted application data received.
    pub fn take_app(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.app_in)
    }

    /// Encrypt application data (established only).
    pub fn send_app(&mut self, mut data: &[u8]) -> bool {
        if self.st != St::Established {
            return false;
        }
        while !data.is_empty() {
            let n = data.len().min(MAX_APP_PLAINTEXT);
            self.send_record(REC_APP, &data[..n]);
            data = &data[n..];
        }
        true
    }

    /// RFC 5705-style keying material without context, as RFC 5216 and
    /// MS-PEAP use it: PRF(master, label, client_random || server_random).
    pub fn export(&self, label: &[u8], out: &mut [u8]) -> bool {
        if self.st != St::Established {
            return false;
        }
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&self.seeds.client_random);
        seed[32..].copy_from_slice(&self.server_random);
        prf(self.hash, &self.master, label, &seed, out);
        true
    }

    /// Feed received bytes (any split of the record stream).
    pub fn feed(&mut self, data: &[u8]) {
        if self.st == St::Failed {
            return;
        }
        if self.rx.len() + data.len() > MAX_RECORD * 4 {
            self.abort(Fail::TooLarge, ALERT_RECORD_OVERFLOW);
            return;
        }
        self.rx.extend_from_slice(data);
        while self.st != St::Failed && self.rx.len() >= 5 {
            let len = usize::from(u16::from_be_bytes([self.rx[3], self.rx[4]]));
            if len > MAX_RECORD {
                self.abort(Fail::TooLarge, ALERT_RECORD_OVERFLOW);
                return;
            }
            if self.rx.len() < 5 + len {
                return;
            }
            let rec: Vec<u8> = self.rx.drain(..5 + len).collect();
            if rec[1] != 3 {
                self.abort(Fail::Version, ALERT_PROTOCOL_VERSION);
                return;
            }
            self.on_record(rec[0], &rec[5..]);
        }
    }

    fn on_record(&mut self, kind: u8, payload: &[u8]) {
        let plain = match self.read.as_mut() {
            None => Some(payload.to_vec()),
            Some(_) if payload.len() < 8 + 16 => None,
            Some(k) => {
                let plen = payload.len() - 24;
                let mut aad = [0u8; 13];
                aad[..8].copy_from_slice(&k.seq.to_be_bytes());
                aad[8] = kind;
                aad[9..11].copy_from_slice(&VERSION);
                aad[11..13].copy_from_slice(&(plen as u16).to_be_bytes());
                let p = k.open(&payload[..8], &aad, &payload[8..]);
                if p.is_some() {
                    k.seq += 1;
                }
                p
            }
        };
        let Some(plain) = plain else {
            self.abort(Fail::RecordMac, ALERT_BAD_RECORD_MAC);
            return;
        };
        match kind {
            REC_ALERT => self.on_alert(&plain),
            REC_CCS => {
                if self.st != St::ServerCcs || plain != [1] || !self.hs.is_empty() {
                    self.abort(Fail::Unexpected, ALERT_UNEXPECTED_MESSAGE);
                    return;
                }
                self.read = self.pending_read.take();
                self.st = St::ServerFinished;
            }
            REC_HANDSHAKE => {
                if plain.is_empty() {
                    self.abort(Fail::Decode, ALERT_DECODE_ERROR);
                    return;
                }
                self.hs.extend_from_slice(&plain);
                while self.st != St::Failed && self.hs.len() >= 4 {
                    let n = (usize::from(self.hs[1]) << 16)
                        | (usize::from(self.hs[2]) << 8)
                        | usize::from(self.hs[3]);
                    if n > MAX_HANDSHAKE_MSG {
                        self.abort(Fail::TooLarge, ALERT_DECODE_ERROR);
                        return;
                    }
                    if self.hs.len() < 4 + n {
                        break;
                    }
                    let msg: Vec<u8> = self.hs.drain(..4 + n).collect();
                    self.on_handshake(&msg);
                }
            }
            REC_APP => {
                if self.st != St::Established {
                    self.abort(Fail::Unexpected, ALERT_UNEXPECTED_MESSAGE);
                    return;
                }
                self.app_in.extend_from_slice(&plain);
            }
            _ => self.abort(Fail::Unexpected, ALERT_UNEXPECTED_MESSAGE),
        }
    }

    fn on_alert(&mut self, a: &[u8]) {
        if a.len() != 2 {
            self.abort(Fail::Decode, ALERT_DECODE_ERROR);
            return;
        }
        if a[1] == ALERT_CLOSE_NOTIFY {
            self.st = St::Failed;
            self.fail = Some(Fail::Closed);
        } else if a[0] == 2 {
            self.st = St::Failed;
            self.fail = Some(Fail::PeerAlert(a[1]));
        }
        // Other warnings (no_renegotiation, user_canceled) are ignored.
    }

    fn on_handshake(&mut self, msg: &[u8]) {
        let kind = msg[0];
        let body = &msg[4..];
        if kind == HS_HELLO_REQUEST {
            // Renegotiation is never done (RFC 5746 / RFC 5246 §7.4.1.1):
            // answer with a warning, as the RFC allows.
            if self.st == St::Established {
                self.send_alert(1, ALERT_NO_RENEGOTIATION);
                return;
            }
            self.abort(Fail::Unexpected, ALERT_UNEXPECTED_MESSAGE);
            return;
        }
        let r = match (self.st, kind) {
            (St::ServerHello, HS_SERVER_HELLO) => self.on_server_hello(body),
            (St::Certificate, HS_CERTIFICATE) => self.on_certificate(body),
            (St::KeyExchange, HS_SERVER_KEY_EXCHANGE) => self.on_key_exchange(body),
            (St::CertReqOrDone, HS_CERTIFICATE_REQUEST) if !self.cert_requested => {
                self.on_cert_request(body)
            }
            (St::CertReqOrDone, HS_SERVER_HELLO_DONE) => {
                if !body.is_empty() {
                    Err((Fail::Decode, ALERT_DECODE_ERROR))
                } else {
                    self.transcript.extend_from_slice(msg);
                    self.client_flight()
                }
            }
            (St::ServerFinished, HS_FINISHED) => self.on_finished(body),
            _ => Err((Fail::Unexpected, ALERT_UNEXPECTED_MESSAGE)),
        };
        match r {
            Err((f, alert)) => self.abort(f, alert),
            Ok(()) => {
                if !matches!(kind, HS_SERVER_HELLO_DONE | HS_FINISHED) {
                    self.transcript.extend_from_slice(msg);
                }
            }
        }
    }

    fn on_server_hello(&mut self, body: &[u8]) -> Result<(), (Fail, u8)> {
        let dec = (Fail::Decode, ALERT_DECODE_ERROR);
        let mut r = Rd(body);
        if r.take(2).ok_or(dec)? != VERSION {
            return Err((Fail::Version, ALERT_PROTOCOL_VERSION));
        }
        self.server_random.copy_from_slice(r.take(32).ok_or(dec)?);
        let sid = r.vec8().ok_or(dec)?;
        if sid.len() > 32 {
            return Err(dec);
        }
        let suite = r.u16().ok_or(dec)?;
        if !SUITES.contains(&suite) {
            return Err((Fail::Suite, ALERT_ILLEGAL_PARAMETER));
        }
        if r.u8().ok_or(dec)? != 0 {
            return Err((Fail::Suite, ALERT_ILLEGAL_PARAMETER));
        }
        let mut reneg = false;
        if !r.done() {
            let mut e = Rd(r.vec16().ok_or(dec)?);
            if !r.done() {
                return Err(dec);
            }
            let mut seen: Vec<u16> = Vec::new();
            while !e.done() {
                let t = e.u16().ok_or(dec)?;
                let d = e.vec16().ok_or(dec)?;
                if seen.contains(&t) {
                    return Err(dec);
                }
                seen.push(t);
                match t {
                    EXT_RENEGOTIATION_INFO => {
                        // Initial handshake: an empty renegotiated_connection.
                        if d != [0] {
                            return Err((Fail::NoSecureRenegotiation, ALERT_HANDSHAKE_FAILURE));
                        }
                        reneg = true;
                    }
                    EXT_EMS => {
                        if !d.is_empty() {
                            return Err(dec);
                        }
                        self.ems = true;
                    }
                    EXT_EC_POINT_FORMATS => {
                        let f = Rd(d).vec8().ok_or(dec)?;
                        if !f.contains(&0) {
                            return Err((Fail::Group, ALERT_ILLEGAL_PARAMETER));
                        }
                    }
                    // An extension we did not offer (RFC 5246 §7.4.1.4).
                    _ => return Err((Fail::Extension, ALERT_UNSUPPORTED_EXTENSION)),
                }
            }
        }
        if !reneg {
            return Err((Fail::NoSecureRenegotiation, ALERT_HANDSHAKE_FAILURE));
        }
        self.suite = suite;
        self.hash = if matches!(suite, 0xC02C | 0xC030) {
            Hash::Sha384
        } else {
            Hash::Sha256
        };
        self.st = St::Certificate;
        Ok(())
    }

    fn on_certificate(&mut self, body: &[u8]) -> Result<(), (Fail, u8)> {
        let dec = (Fail::Decode, ALERT_DECODE_ERROR);
        let mut r = Rd(body);
        let mut list = Rd(r.vec24().ok_or(dec)?);
        if !r.done() {
            return Err(dec);
        }
        let mut chain: Vec<Vec<u8>> = Vec::new();
        while !list.done() {
            let c = list.vec24().ok_or(dec)?;
            if c.is_empty() || c.len() > x509_chain::MAX_CERT_BYTES {
                return Err((Fail::Chain(ChainError::Malformed), ALERT_BAD_CERTIFICATE));
            }
            chain.push(c.to_vec());
        }
        if chain.is_empty() {
            return Err((Fail::Chain(ChainError::Empty), ALERT_BAD_CERTIFICATE));
        }
        if self.cfg.now_unix == 0 {
            return Err((Fail::NoClock, ALERT_CERTIFICATE_EXPIRED));
        }
        // The anchors go after the server's certificates: RADIUS servers
        // usually do not send their root.  Surplus server certificates are
        // dropped so the anchors always fit (x509_chain's search ignores
        // certificates that are not on a path).
        let anchors = self.cfg.anchors.len().min(MAX_CHAIN_CERTS - 1);
        let keep = chain.len().min(MAX_CHAIN_CERTS - anchors);
        let mut refs: Vec<&[u8]> = chain[..keep].iter().map(|c| c.as_slice()).collect();
        let fps: Vec<[u8; 32]> = self.cfg.anchors[..anchors]
            .iter()
            .map(|a| Sha256::digest(a).into())
            .collect();
        for a in &self.cfg.anchors[..anchors] {
            refs.push(a);
        }
        let is_anchor = |fp: &[u8; 32]| fps.iter().any(|f| f == fp);
        if let Err(e) = x509_chain::validate_server_chain(
            &refs,
            &self.cfg.server_name,
            self.cfg.now_unix,
            true,
            &is_anchor,
        ) {
            let alert = match e {
                ChainError::Expired | ChainError::NotYetValid => ALERT_CERTIFICATE_EXPIRED,
                ChainError::NoTrustAnchor => ALERT_UNKNOWN_CA,
                _ => ALERT_BAD_CERTIFICATE,
            };
            return Err((Fail::Chain(e), alert));
        }
        self.server_chain = chain;
        self.st = St::KeyExchange;
        Ok(())
    }

    fn on_key_exchange(&mut self, body: &[u8]) -> Result<(), (Fail, u8)> {
        let dec = (Fail::Decode, ALERT_DECODE_ERROR);
        let mut r = Rd(body);
        if r.u8().ok_or(dec)? != 3 {
            return Err((Fail::Group, ALERT_ILLEGAL_PARAMETER));
        }
        let group = r.u16().ok_or(dec)?;
        let point = r.vec8().ok_or(dec)?;
        let params_len = body.len() - r.0.len();
        let scheme = r.u16().ok_or(dec)?;
        let sig = r.vec16().ok_or(dec)?;
        if !r.done() {
            return Err(dec);
        }
        match group {
            GROUP_X25519 if point.len() == 32 => {}
            GROUP_P256 if point.len() == 65 && point[0] == 4 => {}
            _ => return Err((Fail::Group, ALERT_ILLEGAL_PARAMETER)),
        }
        // The suite fixes the key type that signs.
        let ecdsa_suite = matches!(self.suite, 0xC02B | 0xC02C);
        let ecdsa_scheme = matches!(scheme, 0x0403 | 0x0503);
        if !SIG_SCHEMES.contains(&scheme) || ecdsa_suite != ecdsa_scheme {
            return Err((Fail::Signature, ALERT_ILLEGAL_PARAMETER));
        }
        let mut signed = Vec::with_capacity(64 + params_len);
        signed.extend_from_slice(&self.seeds.client_random);
        signed.extend_from_slice(&self.server_random);
        signed.extend_from_slice(&body[..params_len]);
        if !x509_chain::verify_tls12_signature(&self.server_chain[0], scheme, &signed, sig) {
            return Err((Fail::Signature, ALERT_DECRYPT_ERROR));
        }
        self.group = group;
        self.server_point = point.to_vec();
        self.st = St::CertReqOrDone;
        Ok(())
    }

    fn on_cert_request(&mut self, body: &[u8]) -> Result<(), (Fail, u8)> {
        let dec = (Fail::Decode, ALERT_DECODE_ERROR);
        let mut r = Rd(body);
        let types = r.vec8().ok_or(dec)?;
        let mut algs = Rd(r.vec16().ok_or(dec)?);
        let _cas = r.vec16().ok_or(dec)?;
        if !r.done() {
            return Err(dec);
        }
        let mut offered: Vec<u16> = Vec::new();
        while !algs.done() {
            offered.push(algs.u16().ok_or(dec)?);
        }
        self.cert_requested = true;
        // Our answer; with no identity (PEAP) an empty Certificate is sent
        // and the server decides.
        self.client_scheme = match self.cfg.client.as_ref().map(|c| &c.key) {
            Some(ClientKey::P256(_)) if types.contains(&64) && offered.contains(&0x0403) => {
                Some(0x0403)
            }
            Some(ClientKey::Rsa(_)) if types.contains(&1) && offered.contains(&0x0401) => {
                Some(0x0401)
            }
            Some(_) => return Err((Fail::ClientAuth, ALERT_HANDSHAKE_FAILURE)),
            None => None,
        };
        Ok(())
    }

    fn shared_secret(&self) -> Option<([u8; 32], Vec<u8>)> {
        match self.group {
            GROUP_X25519 => {
                let sk = x25519_dalek::StaticSecret::from(self.seeds.x25519);
                let pk = x25519_dalek::PublicKey::from(&sk);
                let mut peer = [0u8; 32];
                peer.copy_from_slice(&self.server_point);
                let s = sk.diffie_hellman(&x25519_dalek::PublicKey::from(peer));
                // A low-order server point gives the all-zero secret.
                if !s.was_contributory() {
                    return None;
                }
                Some((*s.as_bytes(), pk.as_bytes().to_vec()))
            }
            _ => {
                use p256::elliptic_curve::sec1::ToSec1Point;
                let mut d = self.seeds.p256;
                let sk = match p256::SecretKey::from_slice(&d) {
                    Ok(k) => k,
                    Err(_) => {
                        // Above the group order (p ~ 2^-32): clear the top
                        // bit, which puts it below n.
                        d[0] &= 0x7F;
                        d[31] |= 1;
                        p256::SecretKey::from_slice(&d).ok()?
                    }
                };
                d.fill(0);
                let peer = p256::PublicKey::from_sec1_bytes(&self.server_point).ok()?;
                let s = p256::ecdh::diffie_hellman(sk.to_nonzero_scalar(), peer.as_affine());
                let mut out = [0u8; 32];
                out.copy_from_slice(s.raw_secret_bytes());
                let pub_point = sk.public_key().to_sec1_point(false);
                Some((out, pub_point.as_bytes().to_vec()))
            }
        }
    }

    fn client_flight(&mut self) -> Result<(), (Fail, u8)> {
        let mut flight: Vec<Vec<u8>> = Vec::new();
        if self.cert_requested {
            let mut list = Vec::new();
            if self.client_scheme.is_some() {
                if let Some(id) = &self.cfg.client {
                    for c in &id.chain {
                        put_u24(&mut list, c.len());
                        list.extend_from_slice(c);
                    }
                }
            }
            let mut b = Vec::new();
            put_u24(&mut b, list.len());
            b.extend_from_slice(&list);
            let m = handshake(HS_CERTIFICATE, &b);
            self.transcript.extend_from_slice(&m);
            flight.push(m);
        }
        let Some((mut pms, point)) = self.shared_secret() else {
            return Err((Fail::Group, ALERT_ILLEGAL_PARAMETER));
        };
        let mut b = Vec::new();
        b.push(point.len() as u8);
        b.extend_from_slice(&point);
        let m = handshake(HS_CLIENT_KEY_EXCHANGE, &b);
        self.transcript.extend_from_slice(&m);
        flight.push(m);

        // Master secret (RFC 7627 §4 / RFC 5246 §8.1).
        if self.ems {
            let session_hash = self.hash.digest(&self.transcript);
            prf(
                self.hash,
                &pms,
                b"extended master secret",
                &session_hash,
                &mut self.master,
            );
        } else {
            let mut seed = [0u8; 64];
            seed[..32].copy_from_slice(&self.seeds.client_random);
            seed[32..].copy_from_slice(&self.server_random);
            prf(self.hash, &pms, b"master secret", &seed, &mut self.master);
        }
        pms.fill(0);

        if let (Some(scheme), Some(id)) = (self.client_scheme, self.cfg.client.as_ref()) {
            let sig =
                sign(&id.key, &self.transcript).ok_or((Fail::ClientAuth, ALERT_INTERNAL_ERROR))?;
            let mut b = Vec::new();
            put_u16(&mut b, scheme);
            put_u16(&mut b, sig.len() as u16);
            b.extend_from_slice(&sig);
            let m = handshake(HS_CERTIFICATE_VERIFY, &b);
            self.transcript.extend_from_slice(&m);
            flight.push(m);
        }

        // Key block (RFC 5246 §6.3): AEAD suites have no MAC keys.
        let key_len = if matches!(self.suite, 0xC02C | 0xC030) {
            32
        } else {
            16
        };
        let mut kb = [0u8; 2 * 32 + 2 * 4];
        let need = 2 * key_len + 8;
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&self.server_random);
        seed[32..].copy_from_slice(&self.seeds.client_random);
        prf(
            self.hash,
            &self.master,
            b"key expansion",
            &seed,
            &mut kb[..need],
        );
        let mut cw = Keys {
            key: [0; 32],
            key_len,
            salt: [0; 4],
            seq: 0,
        };
        let mut sw = Keys {
            key: [0; 32],
            key_len,
            salt: [0; 4],
            seq: 0,
        };
        cw.key[..key_len].copy_from_slice(&kb[..key_len]);
        sw.key[..key_len].copy_from_slice(&kb[key_len..2 * key_len]);
        cw.salt.copy_from_slice(&kb[2 * key_len..2 * key_len + 4]);
        sw.salt.copy_from_slice(&kb[2 * key_len + 4..need]);
        kb.fill(0);

        for m in &flight {
            self.send_record(REC_HANDSHAKE, m);
        }
        self.send_record(REC_CCS, &[1]);
        self.write = Some(cw);
        self.pending_read = Some(sw);

        let mut vd = [0u8; 12];
        let h = self.hash.digest(&self.transcript);
        prf(self.hash, &self.master, b"client finished", &h, &mut vd);
        let m = handshake(HS_FINISHED, &vd);
        self.transcript.extend_from_slice(&m);
        self.send_record(REC_HANDSHAKE, &m);
        self.st = St::ServerCcs;
        Ok(())
    }

    fn on_finished(&mut self, body: &[u8]) -> Result<(), (Fail, u8)> {
        let mut vd = [0u8; 12];
        let h = self.hash.digest(&self.transcript);
        prf(self.hash, &self.master, b"server finished", &h, &mut vd);
        if !ct_eq(&vd, body) {
            return Err((Fail::Finished, ALERT_DECRYPT_ERROR));
        }
        self.st = St::Established;
        Ok(())
    }

    fn send_record(&mut self, kind: u8, payload: &[u8]) {
        match self.write.as_mut() {
            None => {
                self.tx.push(kind);
                self.tx.extend_from_slice(&VERSION);
                put_u16(&mut self.tx, payload.len() as u16);
                self.tx.extend_from_slice(payload);
            }
            Some(k) => {
                let mut aad = [0u8; 13];
                aad[..8].copy_from_slice(&k.seq.to_be_bytes());
                aad[8] = kind;
                aad[9..11].copy_from_slice(&VERSION);
                aad[11..13].copy_from_slice(&(payload.len() as u16).to_be_bytes());
                let Some(ct) = k.seal(&aad, payload) else {
                    self.st = St::Failed;
                    self.fail = Some(Fail::RecordMac);
                    return;
                };
                let explicit = k.seq.to_be_bytes();
                k.seq += 1;
                self.tx.push(kind);
                self.tx.extend_from_slice(&VERSION);
                put_u16(&mut self.tx, (8 + ct.len()) as u16);
                self.tx.extend_from_slice(&explicit);
                self.tx.extend_from_slice(&ct);
            }
        }
    }

    fn send_alert(&mut self, level: u8, code: u8) {
        self.send_record(REC_ALERT, &[level, code]);
    }

    fn abort(&mut self, f: Fail, alert: u8) {
        if self.st == St::Failed {
            return;
        }
        self.send_alert(2, alert);
        self.st = St::Failed;
        self.fail = Some(f);
    }
}

/// Sign the handshake messages for CertificateVerify.
fn sign(key: &ClientKey, msg: &[u8]) -> Option<Vec<u8>> {
    match key {
        ClientKey::P256(d) => {
            use p256::ecdsa::signature::Signer;
            let sk = p256::ecdsa::SigningKey::from_slice(d).ok()?;
            let sig: p256::ecdsa::Signature = sk.try_sign(msg).ok()?;
            Some(sig.to_der().as_bytes().to_vec())
        }
        ClientKey::Rsa(k) => {
            use rsa::signature::{SignatureEncoding, Signer};
            let sk = rsa::pkcs1v15::SigningKey::<sha2_11::Sha256>::new((**k).clone());
            let sig = sk.try_sign(msg).ok()?;
            Some(sig.to_vec())
        }
    }
}

// ─── Client key import (EAP-TLS) ─────────────────────────────────────────────

/// DER TLV: (tag, content, rest).
fn tlv(d: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, r) = d.split_first()?;
    let (&l0, mut r) = r.split_first()?;
    let len = if l0 < 0x80 {
        usize::from(l0)
    } else {
        let n = usize::from(l0 & 0x7F);
        if n == 0 || n > 3 || r.len() < n {
            return None;
        }
        let mut len = 0usize;
        for &b in &r[..n] {
            len = (len << 8) | usize::from(b);
        }
        r = &r[n..];
        len
    };
    if r.len() < len {
        return None;
    }
    Some((tag, &r[..len], &r[len..]))
}

fn uint(b: &[u8]) -> &[u8] {
    let mut b = b;
    while b.len() > 1 && b[0] == 0 {
        b = &b[1..];
    }
    b
}

const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// Why a client key file was refused.  Stable strings (console).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// Not DER or PEM we understand.
    Format,
    /// `ENCRYPTED PRIVATE KEY` / a passphrase-protected key.
    Encrypted,
    /// Not RSA or P-256.
    Algorithm,
    /// RSA below 2048 or above 4096 bits.
    RsaSize,
    /// The key is not the certificate's.
    Mismatch,
}

impl KeyError {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyError::Format => "key-format",
            KeyError::Encrypted => "key-encrypted-unsupported",
            KeyError::Algorithm => "key-algorithm-unsupported",
            KeyError::RsaSize => "key-rsa-size",
            KeyError::Mismatch => "key-does-not-match-certificate",
        }
    }
}

/// RSAPrivateKey (RFC 8017 A.1.2).
fn parse_rsa_private(der: &[u8]) -> Result<ClientKey, KeyError> {
    let f = KeyError::Format;
    let (t, seq, _) = tlv(der).ok_or(f)?;
    if t != 0x30 {
        return Err(f);
    }
    let mut r = seq;
    let mut ints: Vec<&[u8]> = Vec::new();
    for _ in 0..9 {
        let (t, c, rest) = tlv(r).ok_or(f)?;
        if t != 0x02 {
            return Err(f);
        }
        ints.push(uint(c));
        r = rest;
    }
    if ints[0] != [0] {
        // Multi-prime (version 1) keys are not supported.
        return Err(KeyError::Algorithm);
    }
    let (n, e, d, p, q) = (ints[1], ints[2], ints[3], ints[4], ints[5]);
    let bits = n.len() * 8 - n[0].leading_zeros() as usize;
    if !(2048..=4096).contains(&bits) {
        return Err(KeyError::RsaSize);
    }
    let bu = |b: &[u8], width: usize| rsa::BoxedUint::from_be_slice(b, (width * 8) as u32).ok();
    let w = n.len();
    let key = rsa::PrivateKey::from_components(
        bu(n, w).ok_or(f)?,
        bu(e, e.len().max(4)).ok_or(f)?,
        bu(d, w).ok_or(f)?,
        alloc::vec![bu(p, p.len()).ok_or(f)?, bu(q, q.len()).ok_or(f)?],
    )
    .map_err(|_| f)?;
    Ok(ClientKey::Rsa(Box::new(key)))
}

/// ECPrivateKey (RFC 5915) on P-256.
fn parse_ec_private(der: &[u8], curve_known: bool) -> Result<ClientKey, KeyError> {
    let f = KeyError::Format;
    let (t, seq, _) = tlv(der).ok_or(f)?;
    if t != 0x30 {
        return Err(f);
    }
    let (t, ver, r) = tlv(seq).ok_or(f)?;
    if t != 0x02 || ver != [1] {
        return Err(f);
    }
    let (t, d, mut r) = tlv(r).ok_or(f)?;
    if t != 0x04 || d.len() != 32 {
        return Err(KeyError::Algorithm);
    }
    let mut curve_ok = curve_known;
    while let Some((t, c, rest)) = tlv(r) {
        if t == 0xA0 {
            let (t, oid, _) = tlv(c).ok_or(f)?;
            if t != 0x06 || oid != OID_P256 {
                return Err(KeyError::Algorithm);
            }
            curve_ok = true;
        }
        r = rest;
    }
    if !curve_ok {
        return Err(KeyError::Algorithm);
    }
    let mut k = [0u8; 32];
    k.copy_from_slice(d);
    if p256::ecdsa::SigningKey::from_slice(&k).is_err() {
        return Err(f);
    }
    Ok(ClientKey::P256(k))
}

/// PKCS#8 PrivateKeyInfo (RFC 5208).
fn parse_pkcs8(der: &[u8]) -> Result<ClientKey, KeyError> {
    let f = KeyError::Format;
    let (t, seq, _) = tlv(der).ok_or(f)?;
    if t != 0x30 {
        return Err(f);
    }
    let (t, _ver, r) = tlv(seq).ok_or(f)?;
    if t != 0x02 {
        return Err(f);
    }
    let (t, alg, r) = tlv(r).ok_or(f)?;
    if t != 0x30 {
        // EncryptedPrivateKeyInfo starts with a SEQUENCE AlgorithmIdentifier
        // and no version INTEGER.
        return Err(KeyError::Encrypted);
    }
    let (t, oid, params) = tlv(alg).ok_or(f)?;
    if t != 0x06 {
        return Err(f);
    }
    let (t, inner, _) = tlv(r).ok_or(f)?;
    if t != 0x04 {
        return Err(f);
    }
    if oid == OID_RSA {
        parse_rsa_private(inner)
    } else if oid == OID_EC {
        let (t, curve, _) = tlv(params).ok_or(f)?;
        if t != 0x06 || curve != OID_P256 {
            return Err(KeyError::Algorithm);
        }
        parse_ec_private(inner, true)
    } else {
        Err(KeyError::Algorithm)
    }
}

fn b64_val(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// The DER inside the first PEM block with a label ending in `suffix`
/// (or the input itself when it is not PEM).  Returns (label, der).
pub fn pem_blocks(input: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let mut rest = input;
    while let Some(i) = find(rest, b"-----BEGIN ") {
        let after = &rest[i + 11..];
        let Some(j) = find(after, b"-----") else {
            break;
        };
        let label = after[..j].to_vec();
        let body_start = &after[j + 5..];
        let mut end_marker = b"-----END ".to_vec();
        end_marker.extend_from_slice(&label);
        let Some(k) = find(body_start, &end_marker) else {
            break;
        };
        let body = &body_start[..k];
        let mut der = Vec::new();
        let (mut acc, mut nbits) = (0u32, 0u32);
        let mut ok = true;
        for &c in body {
            if c == b'=' || c.is_ascii_whitespace() {
                continue;
            }
            let Some(v) = b64_val(c) else {
                ok = false;
                break;
            };
            acc = (acc << 6) | u32::from(v);
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                der.push((acc >> nbits) as u8);
            }
        }
        if ok {
            out.push((label, der));
        }
        rest = &body_start[k + end_marker.len()..];
    }
    out
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// Certificates from a PEM bundle or one DER certificate.
pub fn parse_certificates(input: &[u8]) -> Vec<Vec<u8>> {
    let blocks = pem_blocks(input);
    if blocks.is_empty() {
        return if input.first() == Some(&0x30) {
            alloc::vec![input.to_vec()]
        } else {
            Vec::new()
        };
    }
    blocks
        .into_iter()
        .filter(|(l, _)| l == b"CERTIFICATE")
        .map(|(_, d)| d)
        .collect()
}

/// A client private key: PEM (`PRIVATE KEY`, `RSA PRIVATE KEY`,
/// `EC PRIVATE KEY`) or DER (PKCS#8, PKCS#1, SEC1).  Encrypted keys are
/// refused: decrypt them on a workstation first.
pub fn parse_client_key(input: &[u8]) -> Result<ClientKey, KeyError> {
    let blocks = pem_blocks(input);
    if blocks.is_empty() {
        return parse_pkcs8(input)
            .or_else(|_| parse_rsa_private(input))
            .or_else(|_| parse_ec_private(input, false));
    }
    for (label, der) in &blocks {
        match label.as_slice() {
            b"PRIVATE KEY" => return parse_pkcs8(der),
            b"RSA PRIVATE KEY" => {
                if find(input, b"ENCRYPTED").is_some() {
                    return Err(KeyError::Encrypted);
                }
                return parse_rsa_private(der);
            }
            b"EC PRIVATE KEY" => {
                if find(input, b"ENCRYPTED").is_some() {
                    return Err(KeyError::Encrypted);
                }
                return parse_ec_private(der, false);
            }
            b"ENCRYPTED PRIVATE KEY" => return Err(KeyError::Encrypted),
            _ => {}
        }
    }
    Err(KeyError::Format)
}

/// The key signs for the certificate (proof that the files belong
/// together, so a mismatch is reported before the network refuses it).
pub fn key_matches_certificate(key: &ClientKey, cert_der: &[u8]) -> bool {
    let probe = b"nexusai wifi enterprise key check";
    let Some(sig) = sign(key, probe) else {
        return false;
    };
    let scheme = match key {
        ClientKey::P256(_) => 0x0403,
        ClientKey::Rsa(_) => 0x0401,
    };
    x509_chain::verify_tls12_signature(cert_der, scheme, probe, &sig)
}
