// TLS 1.3 outbound client session (RFC 8446)
//
// Implements the client side of a TLS 1.3 handshake for outbound HTTPS
// connections to cloud services (GCS, AWS S3, Microsoft OneDrive/Graph API).
//
// ═══════════════════════════════════════════════════════════════════════════
// COMPLIANCE
// ═══════════════════════════════════════════════════════════════════════════
//
// SOC 2 Type II  (Trust Services Criteria — CC6.6, CC6.7, CC7.2)
//   CC6.6  – Logical access: TLS 1.3 with mutual authentication support
//   CC6.7  – Data transmission encryption: ChaCha20-Poly1305 AEAD
//   CC7.2  – Anomaly detection: every handshake emits an audit entry
//
// HIPAA §164.312(e)(1)  – Transmission security
//   TLS 1.3 is the ONLY transport; plaintext fallback is explicitly rejected.
//   No TLS 1.2 or earlier allowed (forward secrecy via ephemeral X25519).
//
// HIPAA §164.312(e)(2)(ii) – Encryption of PHI in transit
//   ChaCha20-Poly1305 (FIPS 140-3 approved, NIST SP 800-52 Rev 2 §3.3)
//
// HITECH §13401(a) – Business Associate security obligations
//   All cloud API calls are audit-logged; no credential data in logs.
//
// NIST SP 800-52 Rev 2 – TLS configuration
//   Section 3.3.1: TLS_CHACHA20_POLY1305_SHA256 (0x1303) – approved.
//   Section 3.3.2: X25519 ECDHE key agreement – approved.
//   0-RTT (early data) disabled – prevents replay attacks.
//
// ═══════════════════════════════════════════════════════════════════════════
//
// Cipher suite: TLS_CHACHA20_POLY1305_SHA256  (IANA 0x1303)
// Key exchange: X25519 ECDHE (ephemeral – forward secrecy)
// Transcript:   SHA-256
//
// Server identity verification: we do NOT carry a CA bundle (bare-metal —
// every CA cert would be a moving target and an attack surface).  Instead
// we use **certificate pinning**: at provisioning time the operator
// records the SHA-256 of each expected server leaf cert (or its SPKI),
// and `kernel::server_pin::SERVER_PIN_REGISTRY` enforces the match on
// every handshake.  Strict mode (default in HIPAA) refuses unpinned
// hosts; permissive mode logs them.  See `server_pin.rs` for the full
// design.  This is the documented mitigation for outbound MITM.

use aes_gcm::Aes128Gcm;
use alloc::vec::Vec;
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Nonce,
};
use hmac::{Hmac, Mac};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{ecdh, PublicKey as P256PublicKey, SecretKey as P256SecretKey};
use sha2::{Digest, Sha256};
use x25519_dalek::PublicKey;

use crate::kernel::ssh_crypto::{hkdf_expand, hkdf_extract};
use crate::kernel::x509_spki::{
    parse_ed25519_spki, parse_mldsa65_spki, parse_p256_spki, parse_rsa_spki, MAX_RSA_MOD_BYTES,
};
use crate::kernel::{ech, hpke};
use crate::kernel::{logging, rng};

type HmacSha256 = Hmac<Sha256>;

// ── TLS 1.3 wire constants ──────────────────────────────────────────────────

const TLS_REC_CHANGE_CIPHER: u8 = 0x14;
const TLS_REC_ALERT: u8 = 0x15;
const TLS_REC_HANDSHAKE: u8 = 0x16;
const TLS_REC_APPDATA: u8 = 0x17;

const HS_CLIENT_HELLO: u8 = 0x01;
const HS_SERVER_HELLO: u8 = 0x02;
const HS_ENC_EXT: u8 = 0x08;
const HS_CERTIFICATE: u8 = 0x0B;
const HS_CERT_REQUEST: u8 = 0x0D;
const HS_CERT_VERIFY: u8 = 0x0F;
const HS_FINISHED: u8 = 0x14;
const HS_MESSAGE_HASH: u8 = 0xFE;

// All TLS 1.3 cipher suites we advertise (Azure requires AES-GCM; ChaCha20 is fallback)
const CS_AES_128_GCM: [u8; 2] = [0x13, 0x01]; // TLS_AES_128_GCM_SHA256
const CS_CHACHA20_POLY: [u8; 2] = [0x13, 0x03]; // TLS_CHACHA20_POLY1305_SHA256
const CS_AES_256_GCM: [u8; 2] = [0x13, 0x02]; // TLS_AES_256_GCM_SHA384

/// Which cipher suite the server selected for this session.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum CipherSuite {
    Aes128Gcm,
    ChaCha20Poly1305,
}
const LEGACY_VER: [u8; 2] = [0x03, 0x03]; // for record layer compat
const TLS13_VER: [u8; 2] = [0x03, 0x04]; // for supported_versions ext

const EXT_SERVER_NAME: u16 = 0x0000;
const EXT_ALPN: u16 = 0x0010;
const EXT_SUPPORTED_GROUPS: u16 = 0x000A;
const EXT_SIG_ALGS: u16 = 0x000D;
const EXT_SUPPORTED_VERSIONS: u16 = 0x002B;
const EXT_KEY_SHARE: u16 = 0x0033;

const NAMED_GROUP_X25519: [u8; 2] = [0x00, 0x1D];
const NAMED_GROUP_SECP256R1: [u8; 2] = [0x00, 0x17];
/// RFC 10024 X25519MLKEM768 (PQC-3, 2026-10-10).
const NAMED_GROUP_X25519MLKEM768: [u8; 2] = [0x11, 0xEC];
/// RFC 10024 server share: ML-KEM-768 ct (1088) ‖ X25519 pk (32).  A plain
/// constant so the `tls-pqc`-off build compiles without the module.
const HYBRID_SERVER_SHARE_LEN: usize = 1120;
const SIG_ALG_ECDSA_P256: [u8; 2] = [0x04, 0x03];
const SIG_ALG_RSA_PSS_SHA256: [u8; 2] = [0x08, 0x04];
const SIG_ALG_RSA_PKCS1_SHA256: [u8; 2] = [0x04, 0x01];

const HELLO_RETRY_REQUEST_RANDOM: [u8; 32] = [
    0xCF, 0x21, 0xAD, 0x74, 0xE5, 0x9A, 0x61, 0x11, 0xBE, 0x1D, 0x8C, 0x02, 0x1E, 0x65, 0xB8, 0x91,
    0xC2, 0xA2, 0x11, 0x16, 0x7A, 0xBB, 0x8C, 0x5E, 0x07, 0x9E, 0x09, 0xE2, 0xC8, 0xA8, 0x33, 0x9C,
];

const MAX_RECORD_LEN: usize = 16384 + 256;
const MAX_PENDING_LEN: usize = 32768;
// `feed` relies on one incomplete record always fitting the pending cap.
const _: () = assert!(MAX_RECORD_LEN + 5 < MAX_PENDING_LEN);

// ── TLS 1.3 alert descriptions (RFC 8446 §6) ───────────────────────────────
const ALERT_LEVEL_FATAL: u8 = 0x02;
const ALERT_BAD_CERTIFICATE: u8 = 42;
/// RFC 8446 section 6.2 `certificate_revoked`.
const ALERT_CERTIFICATE_REVOKED: u8 = 44;
const ALERT_DECRYPT_ERROR: u8 = 51;
const ALERT_ILLEGAL_PARAMETER: u8 = 47;
const ALERT_PROTOCOL_VERSION: u8 = 70;
const ALERT_INTERNAL_ERROR: u8 = 80;
const ALERT_DECODE_ERROR: u8 = 50;

// ── Hostname cap (RFC 1035) ────────────────────────────────────────────────
const SERVER_NAME_MAX: usize = 253;

// Ed25519 signature scheme in TLS 1.3 (RFC 8446 §4.2.3)
const SIG_SCHEME_ED25519: [u8; 2] = [0x08, 0x07];
// ECDSA-P-256 with SHA-256 (RFC 8446 §4.2.3, ecdsa_secp256r1_sha256)
const SIG_SCHEME_ECDSA_P256_SHA256: [u8; 2] = [0x04, 0x03];
const SIG_SCHEME_MLDSA65: [u8; 2] = [0x09, 0x05];

// Maximum DER-encoded ECDSA signature size:
//   SEQUENCE { INTEGER r, INTEGER s }
//   With P-256 (32-byte coordinates) the worst case is 72 bytes
//   (2 header bytes + 2 * (3 + 33)). We allow a small margin for
//   strange-but-valid encodings.
const MAX_ECDSA_DER_SIG_LEN: usize = 80;

// ── Client state machine ────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TlsClientState {
    /// `SentClientHello`, awaiting `ServerHello`
    WaitServerHello,
    /// Received `ServerHello`; processing encrypted handshake records
    WaitEncryptedHandshake,
    /// Fully established; application data may flow
    Established,
    /// Closing (sent `close_notify`, waiting for peer's `close_notify`)
    Closing,
    /// Handshake failed or session error
    Error,
}

// ── Traffic key material ────────────────────────────────────────────────────

struct TrafficKeys {
    write_key: [u8; 32],
    write_iv: [u8; 12],
    read_key: [u8; 32],
    read_iv: [u8; 12],
    write_seq: u64,
    read_seq: u64,
}

impl TrafficKeys {
    const fn zero() -> Self {
        Self {
            write_key: [0; 32],
            write_iv: [0; 12],
            read_key: [0; 32],
            read_iv: [0; 12],
            write_seq: 0,
            read_seq: 0,
        }
    }

    fn nonce(iv: &[u8; 12], seq: u64) -> [u8; 12] {
        let mut n = *iv;
        let sb = seq.to_be_bytes();
        for i in 0..8 {
            n[4 + i] ^= sb[i];
        }
        n
    }
}

// ── Transcript hash state ───────────────────────────────────────────────────
// We buffer all handshake messages and hash them for Finished verification.
//
// Azure front-ends may send a certificate flight that exceeds 8 KiB; truncating
// this transcript breaks Finished MAC verification and causes TLS handshake
// failure. Keep this growable so transcript capture remains exact.

/// RFC 9849 ECH per-connection state (present when an `ECHConfig` is set
/// via `set_ech_config` and a `ClientHello` pair was emitted).
struct EchSession {
    /// ClientHelloInner.random — feeds the accept-confirmation HMAC
    /// (HKDF-Extract(0, ClientHelloInner.random), §7.2).
    inner_random: [u8; 32],
    /// Full `ClientHelloInner` handshake message (header + body) — becomes
    /// the first transcript message when the server accepts ECH (§6.1.5).
    inner_hs: Vec<u8>,
}

/// Which `encrypted_client_hello` variant `build_client_hello_ex` emits.
enum EchHelloMode<'a> {
    /// No real ECH: the GREASE ECH extension (mainstream no-config
    /// behavior; fingerprint blending).
    Grease,
    /// `ClientHelloInner`: empty inner-variant extension (RFC 9849 §5),
    /// real SNI, no GREASE ECH.
    Inner,
    /// `ClientHelloOuter`: outer-variant extension with the real HPKE `enc`
    /// and a ZEROED payload of `payload_len` bytes — the ciphertext is
    /// patched in place after sealing (§6.1.1).  SNI = `public_name`.
    Outer {
        config_id: u8,
        enc: &'a [u8; 1088],
        payload_len: usize,
    },
}

struct Transcript {
    buf: Vec<u8>,
}

impl Transcript {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(16 * 1024),
        }
    }

    fn push(&mut self, msg: &[u8]) {
        self.buf.extend_from_slice(msg);
    }

    fn hash(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(&self.buf);
        let r = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&r);
        out
    }

    fn hash_without_tail(&self, tail_len: usize) -> [u8; 32] {
        let end = self.buf.len().saturating_sub(tail_len);
        let mut h = Sha256::new();
        h.update(&self.buf[..end]);
        let r = h.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&r);
        out
    }

    fn reset_for_hello_retry_request(&mut self, hello_retry_request: &[u8]) {
        let first_client_hello_hash = self.hash();
        self.buf.clear();
        self.buf.push(HS_MESSAGE_HASH);
        self.buf.extend_from_slice(&[0x00, 0x00, 0x20]);
        self.buf.extend_from_slice(&first_client_hello_hash);
        self.buf.extend_from_slice(hello_retry_request);
    }
}

// ── Server leaf-cert public key (post-Certificate, pre-CertificateVerify) ───
//
// We populate this from the leaf certificate's SubjectPublicKeyInfo and then
// consume it when verifying the CertificateVerify signature. The discriminant
// is matched against the SignatureScheme on the wire so a server cannot mix
// (e.g. send an Ed25519 signature alongside a P-256 cert) — that pairing is a
// fatal `decrypt_error` per RFC 8446 §4.4.3.
// 2026-10-29 (IEC 62304 §5.5.2): the Rsa arm is deliberately inline — the
// enum is a transient CertificateVerify scratch value and boxing it would put
// a fallible allocation on the mTLS handshake path.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone)]
enum ServerPubKey {
    None,
    Ed25519([u8; 32]),
    P256([u8; 65]), // SEC1 uncompressed: 0x04 || X(32) || Y(32)
    MlDsa65([u8; crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES]),
    Rsa {
        modulus: [u8; MAX_RSA_MOD_BYTES],
        modulus_len: usize,
        exponent: u32,
    },
}

/// A server `CertificateRequest` received during the handshake (RFC 8446
/// §4.3.2), kept until the server `Finished` so the client's second flight
/// can answer it.  Public bytes only: the context is echoed verbatim in our
/// `Certificate`, `sig_algs` is the raw `signature_algorithms` list
/// (2-byte `SignatureScheme`s) the identity's scheme is matched against.
struct ClientCertRequest {
    context: Vec<u8>,
    sig_algs: Vec<u8>,
}

/// Which (if any) signature scheme verified the `CertificateVerify` message.
/// Used purely for the post-handshake audit log so SOC 2 / HIPAA reviewers
/// can see whether the leaf was authenticated and with what algorithm.
#[derive(Copy, Clone, PartialEq, Eq)]
enum CvVerifiedKind {
    None,
    Ed25519,
    P256,
    MlDsa65,
    Rsa,
}

// ── QUIC mode (RFC 9001, HTTP/3 client 2026-11-16) ─────────────────────────
//
// QUIC carries the SAME TLS 1.3 handshake, but without the record layer:
// handshake bytes travel in CRYPTO frames at three encryption levels, and
// QUIC protects packets with keys it derives itself from the TLS traffic
// secrets.  In QUIC mode this session therefore
//   - emits handshake messages into per-level buffers instead of records;
//   - reassembles complete handshake messages from the CRYPTO byte stream
//     and hands each one to the unchanged certificate / pinning /
//     CertificateVerify / Finished checks;
//   - exposes the handshake and application traffic secrets once derived;
//   - sends an empty legacy_session_id (RFC 9001 §8.4), ALPN "h3", and the
//     quic_transport_parameters extension, and requires the server's
//     EncryptedExtensions to carry both (RFC 9001 §8.1-8.2).

/// QUIC encryption level a handshake byte stream belongs to.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum QuicLevel {
    Initial,
    Handshake,
    OneRtt,
}

/// TLS extension carrying QUIC transport parameters (RFC 9001 §8.2).
const EXT_QUIC_TRANSPORT_PARAMS: u16 = 0x0039;
const ALERT_MISSING_EXTENSION: u8 = 109;
const ALERT_NO_APPLICATION_PROTOCOL: u8 = 120;
const ALERT_UNEXPECTED_MESSAGE: u8 = 10;
// Internal pre-audit 2026-12-12 (docs/security/TLS_INTERNAL_REVIEW_2026-12-12.md)
// findings 4, 5, 8, 12: post-handshake and record-layer constants.
const ALERT_RECORD_OVERFLOW: u8 = 22;
const HS_NEW_SESSION_TICKET: u8 = 0x04;
const HS_KEY_UPDATE: u8 = 0x18;
/// RFC 8446 §5.4: `TLSInnerPlaintext` (content + type + padding) <= 2^14 + 1.
const MAX_INNER_PLAINTEXT: usize = 16384 + 1;
/// Most handshake bytes held while a message spans records (finding 4).
/// Bounds a peer that announces a huge message and never finishes it.
const MAX_HS_REASM: usize = 64 * 1024;
/// Records per traffic key before the session fails closed (finding 12),
/// the same cap as the server (`tls.rs` `TLS_SEQ_LIMIT)`: a wrapped sequence
/// number would reuse an AEAD nonce.
const TLS_SEQ_LIMIT: u64 = 1 << 24;
/// Cap on one reassembled handshake message (a certificate chain).
const QUIC_MAX_HS_MSG: usize = 64 * 1024;

struct QuicTls {
    local_params: Vec<u8>,
    peer_params: Option<Vec<u8>>,
    out_initial: Vec<u8>,
    out_handshake: Vec<u8>,
    /// Partial handshake message at the current read level.
    reasm: Vec<u8>,
    reasm_level: QuicLevel,
    /// (client, server) handshake traffic secrets, taken once by QUIC.
    hs_secrets: Option<([u8; 32], [u8; 32])>,
    /// (client, server) application traffic secrets, taken once by QUIC.
    app_secrets: Option<([u8; 32], [u8; 32])>,
    alert: Option<u8>,
}

// ── TLS client session ──────────────────────────────────────────────────────

/// How ONE connection authenticates its server and itself, in place of the
/// device-wide rules (2026-12-23, remote medical servers - `med_link`, for
/// `medical remote` and `medical send`; owner decision 2026-12-23).
///
/// Hospital FHIR and HL7 servers present ECDSA or RSA certificates and most
/// know no hybrid key exchange, so the PQ-only default cannot reach them.
/// The owner accepted classical TLS 1.3 for servers an Admin entered by hand
/// (2026-12-23); a session with this policy offers it, X25519MLKEM768 stays
/// first in the list, and no other session changes: the build-wide
/// `ALLOW_CLASSICAL` is not touched.  `authenticate` replaces the pin
/// registry for this connection only and must never return a permissive
/// decision; `identity` is a key made for these servers, never the board's.
pub struct PeerPolicy {
    pub authenticate: alloc::boxed::Box<PeerCheck>,
    /// Client key + certificate DER, sent only to an authenticated server
    /// that asks for one.
    pub identity: Option<(crate::kernel::identity_material::IdentityKey, Vec<u8>)>,
    /// Offer ALPN `http/1.1`.  Off for MLLP, which has no ALPN name.
    pub alpn_http: bool,
}

/// Server name and certificate chain -> verdict.
pub type PeerCheck = dyn Fn(&str, &[&[u8]]) -> crate::kernel::server_pin::PinDecision + Send;

pub struct TlsClientSession {
    peer: Option<PeerPolicy>,
    pub state: TlsClientState,

    // Pending outbound TLS record bytes (post-handshake: encrypted)
    pub tx_buf: Vec<u8>,
    // Decrypted application data received from server
    pub rx_buf: Vec<u8>,

    // Handshake keys (active during handshake, zeroed after)
    hs_keys: TrafficKeys,
    // Application traffic keys
    app_keys: TrafficKeys,

    // Ephemeral X25519 key pair (secret dropped after key derivation)
    private_key_bytes: [u8; 32],
    public_key_bytes: [u8; 32],
    // Ephemeral P-256 key pair used if the server sends HelloRetryRequest.
    p256_private_key_bytes: [u8; 32],
    p256_public_key_bytes: [u8; 65],
    client_random: [u8; 32],
    session_id: [u8; 32],
    client_key_share_group: [u8; 2],
    // Key-agreement output used as HKDF-Extract IKM: 32 bytes for X25519 /
    // P-256, 64 for X25519MLKEM768 (RFC 10024: ML-KEM ss ‖ X25519 ss).
    // Zeroed right after derive_handshake_keys.
    shared_secret: [u8; 64],
    shared_secret_len: usize,
    // Handshake secret kept for derive_app_keys (was aliased onto
    // shared_secret before PQC-3), zeroed with the rest at Finished.
    hs_secret: [u8; 32],
    // ML-KEM-768 decapsulation key between ClientHello and ServerHello.
    #[cfg(feature = "tls-pqc")]
    pq: Option<alloc::boxed::Box<crate::kernel::tls_pqc::ClientKem>>,
    // NamedGroup the server selected (audit label + offered-group check).
    negotiated_group: [u8; 2],

    // Handshake transcript
    transcript: Transcript,

    // Pending raw incoming bytes (across record framing boundaries)
    pending: Vec<u8>,

    // Negotiated cipher suite (set from ServerHello)
    chosen_cipher: CipherSuite,

    // Server leaf-cert public key (Ed25519 or ECDSA-P256).
    // Populated when HS_CERTIFICATE is received; consumed in HS_CERT_VERIFY.
    // The discriminant is checked against the on-wire SignatureScheme — a
    // mismatch (e.g. Ed25519 sig over a P-256 cert) is a fatal alert.
    server_pubkey: ServerPubKey,

    // Tracks whether ServerHello carried supported_versions == 0x0304.
    saw_tls13_versions: bool,

    // Snapshot of the transcript hash taken just before the CertificateVerify
    // message body is consumed. RFC 8446 §4.4.3 says the signature covers the
    // transcript THROUGH (and including) the Certificate message, NOT through
    // the CertificateVerify itself. We capture this in process_encrypted_hs
    // before the CV body is hashed.
    cv_transcript_snapshot: [u8; 32],
    cv_transcript_snapshot_set: bool,
    // Algorithm that verified the CertificateVerify (audit only).
    cv_verified_kind: CvVerifiedKind,

    // Audit
    pub handshake_ok: bool,
    pub server_name: [u8; SERVER_NAME_MAX],
    pub server_name_len: usize,
    pub last_alert_code: u8, // Diagnostic: capture TLS alert for logging

    // RFC 9849 ECH: operator-supplied config (out-of-band for v1), the
    // per-connection state once a ClientHello pair is emitted, and the
    // rejection flag surfaced to https_client for error mapping.
    ech_config: Option<ech::EchConfig>,
    ech: Option<EchSession>,
    pub ech_rejected: bool,

    // QUIC mode (None = ordinary TLS over TCP).
    quic: Option<alloc::boxed::Box<QuicTls>>,

    // TLS 1.3 client authentication (Plan D Task 1, 2026-11-26).
    // `client_auth` = the caller opted this connection in to presenting the
    // device identity (`set_client_auth`); `cert_request` = the server asked
    // (CertificateRequest seen in the encrypted handshake, TCP mode only).
    client_auth: bool,
    cert_request: Option<ClientCertRequest>,
    // True only when `verify_handshake_pin` returned `Allow` — a REAL pin
    // match for this host.  The identity is gated on it (Plan D Task 2,
    // review M1, 2026-11-26): `AllowUnpinnedPermissive` lets the handshake
    // continue for default callers, but must never be enough to disclose
    // the board's certificate (it names the board) to an unpinned server.
    server_pinned: bool,

    // Handshake bytes of a message that spans records (TCP; finding 4,
    // 2026-12-12).  Messages are processed only when complete; a key change
    // with bytes still here is `unexpected_message` (RFC 8446 §5.1).
    hs_reasm: Vec<u8>,
    // EncryptedExtensions seen (finding 3): it must come first in the
    // encrypted flight, before CertificateRequest / Certificate / Finished.
    seen_enc_ext: bool,
    // Application traffic secrets, kept for KeyUpdate (finding 5,
    // RFC 8446 §7.2).  Zeroized with the session.
    client_app_ts: [u8; 32],
    server_app_ts: [u8; 32],
}

impl TlsClientSession {
    pub fn new() -> Self {
        // Generate ephemeral X25519 key pair using the FEAT_RNG-backed CSPRNG.
        // Forward secrecy depends on this; never use simple_prng (LCG).
        let mut secret_bytes = [0u8; 32];
        rng::getrandom(&mut secret_bytes);
        // Clamp per RFC 7748
        secret_bytes[0] &= 0xF8;
        secret_bytes[31] &= 127;
        secret_bytes[31] |= 64;

        // Compute public key: X25519(secret, base point)
        let pub_bytes = x25519_raw_public(&secret_bytes);

        Self {
            peer: None,
            state: TlsClientState::WaitServerHello,
            tx_buf: Vec::new(),
            rx_buf: Vec::new(),
            hs_keys: TrafficKeys::zero(),
            app_keys: TrafficKeys::zero(),
            private_key_bytes: secret_bytes,
            public_key_bytes: pub_bytes,
            p256_private_key_bytes: [0; 32],
            p256_public_key_bytes: [0; 65],
            client_random: [0; 32],
            session_id: [0; 32],
            client_key_share_group: NAMED_GROUP_X25519,
            shared_secret: [0; 64],
            shared_secret_len: 0,
            hs_secret: [0; 32],
            #[cfg(feature = "tls-pqc")]
            pq: Self::generate_pq(),
            negotiated_group: [0; 2],
            transcript: Transcript::new(),
            pending: Vec::new(),
            chosen_cipher: CipherSuite::Aes128Gcm, // Updated from ServerHello
            server_pubkey: ServerPubKey::None,
            saw_tls13_versions: false,
            cv_transcript_snapshot: [0; 32],
            cv_transcript_snapshot_set: false,
            cv_verified_kind: CvVerifiedKind::None,
            handshake_ok: false,
            server_name: [0; SERVER_NAME_MAX],
            server_name_len: 0,
            last_alert_code: 0,
            ech_config: None,
            ech: None,
            ech_rejected: false,
            quic: None,
            client_auth: false,
            cert_request: None,
            server_pinned: false,
            hs_reasm: Vec::new(),
            seen_enc_ext: false,
            client_app_ts: [0; 32],
            server_app_ts: [0; 32],
        }
    }

    /// Opt this connection in to TLS 1.3 client-certificate authentication
    /// (RFC 8446 §4.4.2; Plan D Task 1, 2026-11-26).  Default OFF.
    ///
    /// Only matters when the server sends a `CertificateRequest`.  Every
    /// such request is answered (RFC 8446 §4.4.2 requires a `Certificate`
    /// message once one was received), but the device identity is sent ONLY
    /// when (a) this flag is set, (b) `device_identity` is Ready, and (c) the
    /// identity's `SignatureScheme` is in the request's
    /// `signature_algorithms`.  Otherwise the `Certificate` carries an EMPTY
    /// list and no `CertificateVerify` follows — the server decides whether
    /// that is acceptable; we never abort locally.  Privacy: the device
    /// certificate names the board, so only the cert-sync check-in opts in;
    /// every other outbound user (LLM remote, cloud storage, webhooks, OTA,
    /// gRPC, DICOM) keeps the default and never discloses it.
    ///
    /// QUIC sessions (`new_quic`, HTTP/3) ignore the opt-in: client auth is
    /// not offered there and their behaviour is unchanged.
    pub fn set_client_auth(&mut self, enabled: bool) {
        self.client_auth = enabled && self.quic.is_none();
    }

    /// Use `policy` for this connection (see [`PeerPolicy`]).  Call before
    /// `start_handshake`.  Ignored in QUIC mode.
    pub fn set_peer_policy(&mut self, policy: PeerPolicy) {
        if self.quic.is_none() {
            self.peer = Some(policy);
        }
    }

    /// Classical key exchange and signatures: a migration build, or a
    /// connection with its own [`PeerPolicy`].
    fn classical(&self) -> bool {
        crate::kernel::crypto_policy::ALLOW_CLASSICAL || self.peer.is_some()
    }

    /// A session for QUIC (RFC 9001).  `transport_params` is this client's
    /// encoded `quic_transport_parameters` extension body.
    pub fn new_quic(transport_params: Vec<u8>) -> Self {
        let mut s = Self::new();
        s.quic = Some(alloc::boxed::Box::new(QuicTls {
            local_params: transport_params,
            peer_params: None,
            out_initial: Vec::new(),
            out_handshake: Vec::new(),
            reasm: Vec::new(),
            reasm_level: QuicLevel::Initial,
            hs_secrets: None,
            app_secrets: None,
            alert: None,
        }));
        s
    }

    pub fn is_quic(&self) -> bool {
        self.quic.is_some()
    }

    /// Queue a plaintext handshake message: a record on TCP, or the
    /// per-level CRYPTO stream in QUIC mode.
    fn emit_handshake(&mut self, level: QuicLevel, hs: &[u8]) {
        if let Some(q) = self.quic.as_mut() {
            match level {
                QuicLevel::Initial => q.out_initial.extend_from_slice(hs),
                _ => q.out_handshake.extend_from_slice(hs),
            }
        } else {
            let rec = tls_record(TLS_REC_HANDSHAKE, hs);
            self.tx_buf.extend_from_slice(&rec);
        }
    }

    /// QUIC: take the handshake bytes queued for `level` (CRYPTO frame data).
    pub fn quic_take_output(&mut self, level: QuicLevel) -> Vec<u8> {
        let Some(q) = self.quic.as_mut() else {
            return Vec::new();
        };
        match level {
            QuicLevel::Initial => core::mem::take(&mut q.out_initial),
            QuicLevel::Handshake => core::mem::take(&mut q.out_handshake),
            QuicLevel::OneRtt => Vec::new(),
        }
    }

    /// QUIC: the negotiated cipher suite (valid once handshake secrets exist).
    pub fn quic_suite(&self) -> CipherSuite {
        self.chosen_cipher
    }

    /// QUIC: (client, server) handshake traffic secrets, once.
    pub fn quic_take_handshake_secrets(&mut self) -> Option<([u8; 32], [u8; 32])> {
        self.quic.as_mut()?.hs_secrets.take()
    }

    /// QUIC: (client, server) application traffic secrets, once.
    pub fn quic_take_app_secrets(&mut self) -> Option<([u8; 32], [u8; 32])> {
        self.quic.as_mut()?.app_secrets.take()
    }

    /// QUIC: the server's `quic_transport_parameters` body (after `EncryptedExtensions`).
    pub fn quic_peer_params(&self) -> Option<&[u8]> {
        self.quic.as_ref()?.peer_params.as_deref()
    }

    /// QUIC: the TLS alert that ended the handshake, for `CONNECTION_CLOSE`
    /// error 0x0100 + alert (RFC 9001 §4.8).  Internal error when the
    /// session failed without naming one.
    pub fn quic_alert(&self) -> Option<u8> {
        if self.state != TlsClientState::Error {
            return None;
        }
        Some(
            self.quic
                .as_ref()
                .and_then(|q| q.alert)
                .unwrap_or(ALERT_INTERNAL_ERROR),
        )
    }

    /// QUIC: feed in-order CRYPTO stream bytes received at `level`.
    /// Complete handshake messages go through the same checks as on TCP.
    pub fn quic_feed(&mut self, level: QuicLevel, data: &[u8]) {
        let Some(q) = self.quic.as_mut() else {
            return;
        };
        if level == QuicLevel::OneRtt {
            // Post-handshake messages (NewSessionTicket): no resumption
            // support, so they are read and discarded.
            return;
        }
        if q.reasm_level != level {
            // A level change with a partial message pending means the peer
            // split a message across encryption levels (RFC 9001 §4.1.3).
            if !q.reasm.is_empty() {
                self.quic_fail(ALERT_UNEXPECTED_MESSAGE);
                return;
            }
            q.reasm_level = level;
        }
        if q.reasm.len().saturating_add(data.len()) > QUIC_MAX_HS_MSG + 4 {
            self.quic_fail(ALERT_INTERNAL_ERROR);
            return;
        }
        q.reasm.extend_from_slice(data);
        loop {
            let Some(q) = self.quic.as_mut() else { return };
            if q.reasm.len() < 4 {
                return;
            }
            let len = u32::from_be_bytes([0, q.reasm[1], q.reasm[2], q.reasm[3]]) as usize;
            if len > QUIC_MAX_HS_MSG {
                self.quic_fail(ALERT_INTERNAL_ERROR);
                return;
            }
            if q.reasm.len() < 4 + len {
                return;
            }
            let msg: Vec<u8> = q.reasm.drain(..4 + len).collect();
            self.quic_handle_message(level, &msg);
            if self.state == TlsClientState::Error {
                return;
            }
        }
    }

    fn quic_fail(&mut self, alert: u8) {
        if let Some(q) = self.quic.as_mut() {
            q.alert.get_or_insert(alert);
        }
        self.state = TlsClientState::Error;
    }

    fn quic_handle_message(&mut self, level: QuicLevel, msg: &[u8]) {
        match (self.state, level, msg[0]) {
            (TlsClientState::WaitServerHello, QuicLevel::Initial, HS_SERVER_HELLO) => {
                self.process_server_hello(msg);
            }
            (TlsClientState::WaitEncryptedHandshake, QuicLevel::Handshake, _) => {
                self.transcript.push(msg);
                self.process_encrypted_hs(msg);
            }
            _ => self.quic_fail(ALERT_UNEXPECTED_MESSAGE),
        }
    }

    /// QUIC: `EncryptedExtensions` must select ALPN "h3" and carry the
    /// server's transport parameters.
    fn quic_check_encrypted_extensions(&mut self, body: &[u8]) {
        if body.len() < 2 {
            self.quic_fail(ALERT_DECODE_ERROR);
            return;
        }
        let total = u16::from_be_bytes([body[0], body[1]]) as usize;
        let Some(exts) = body.get(2..2 + total) else {
            self.quic_fail(ALERT_DECODE_ERROR);
            return;
        };
        let mut params: Option<Vec<u8>> = None;
        let mut alpn_h3 = false;
        let mut i = 0;
        while i + 4 <= exts.len() {
            let ty = u16::from_be_bytes([exts[i], exts[i + 1]]);
            let len = u16::from_be_bytes([exts[i + 2], exts[i + 3]]) as usize;
            let Some(data) = exts.get(i + 4..i + 4 + len) else {
                self.quic_fail(ALERT_DECODE_ERROR);
                return;
            };
            i += 4 + len;
            if ty == EXT_QUIC_TRANSPORT_PARAMS {
                params = Some(data.to_vec());
            } else if ty == EXT_ALPN {
                // list_len(2) name_len(1) "h3" — exactly one protocol.
                alpn_h3 = data == [0x00, 0x03, 0x02, b'h', b'3'];
            }
        }
        if !alpn_h3 {
            self.quic_fail(ALERT_NO_APPLICATION_PROTOCOL);
            return;
        }
        let Some(p) = params else {
            self.quic_fail(ALERT_MISSING_EXTENSION);
            return;
        };
        if let Some(q) = self.quic.as_mut() {
            q.peer_params = Some(p);
        }
    }

    /// Install an RFC 9849 `ECHConfig` (out-of-band v1 path — the operator
    /// pastes it via `web-search ech-config`; DNS SVCB/HTTPS is not
    /// implemented).  Takes effect on the next `start_handshake`.
    pub fn set_ech_config(&mut self, cfg: ech::EchConfig) {
        self.ech_config = Some(cfg);
        self.ech = None;
        self.ech_rejected = false;
    }

    /// Record the SNI hostname for this connection (used in `ClientHello` + audit).
    ///
    /// Per RFC 1035 §2.3.4, DNS names are at most 253 octets. We cap at that
    /// length and emit a Warning audit entry on truncation rather than silently
    /// chopping at 63 bytes (the previous behavior).
    pub fn set_server_name(&mut self, name: &[u8]) {
        let n = name.len().min(SERVER_NAME_MAX);
        if name.len() > SERVER_NAME_MAX {
            // No `Warning` outcome exists in LogOutcome; use Failure to surface
            // the truncation as a non-Info anomaly worth attention.
            logging::log_network(
                0,
                "tls",
                "set-server-name",
                "config",
                logging::LogOutcome::Failure,
                "sni-host-truncated-over-253-bytes",
            );
        }
        self.server_name[..n].copy_from_slice(&name[..n]);
        self.server_name_len = n;
    }

    /// Generate and queue a TLS 1.3 `ClientHello` record into `tx_buf`.
    pub fn start_handshake(&mut self) {
        // CSPRNG only — these feed the TLS 1.3 ClientHello and any predictable
        // bytes here weaken downgrade-protection and session-id randomness.
        rng::getrandom(&mut self.client_random);
        rng::getrandom(&mut self.session_id);
        self.client_key_share_group = NAMED_GROUP_X25519;
        self.refresh_client_key_share();

        // RFC 9849 ECH (2026-09-11): when an ECHConfig is installed, emit a
        // ClientHello pair instead of a single hello —
        //   ClientHelloInner  (real SNI) → encoded, padded, HPKE-sealed;
        //   ClientHelloOuter  (public_name SNI) → carries the ciphertext.
        // Transcript deferral: NEITHER hello is hashed yet; the ServerHello
        // acceptance signal (§6.1.4) decides whether the transcript starts
        // with the inner (accepted) hello — on rejection we fail closed.
        if let Some(cfg) = self.ech_config.clone().filter(|_| self.quic.is_none()) {
            let mut inner_random = [0u8; 32];
            rng::getrandom(&mut inner_random);
            let inner_hs = self.build_client_hello_ex(
                &inner_random,
                &self.session_id,
                None,
                EchHelloMode::Inner,
            );
            // Encode + pad (§5.1/§6.1.3): empty session id, SNI pad, /32 pad.
            let sni_len = self.server_name_len;
            let Some(inner_encoded) =
                ech::encode_inner_hello(&inner_hs[4..], cfg.maximum_name_length, sni_len)
            else {
                self.state = TlsClientState::Error;
                return;
            };
            let payload_len = inner_encoded.len() + 16; // GCM tag overhead
                                                        // HPKE context first: the AAD carries the real `enc` already.
            let info = ech::hpke_info(&cfg);
            let ctx = hpke::setup_base_s(&cfg.public_key, &info);
            let public_name = cfg.public_name.clone();
            let mut outer_hs = self.build_client_hello_ex(
                &self.client_random,
                &self.session_id,
                Some(public_name.as_bytes()),
                EchHelloMode::Outer {
                    config_id: cfg.config_id,
                    enc: &ctx.enc,
                    payload_len,
                },
            );
            // Seal with the zero-payload outer body as AAD (§5.2), then
            // patch the ciphertext over the zeros in place.
            let payload = ctx.seal(&outer_hs[4..], &inner_encoded);
            let n = outer_hs.len();
            outer_hs[n - payload_len..].copy_from_slice(&payload);

            let rec = tls_record(TLS_REC_HANDSHAKE, &outer_hs);
            self.tx_buf.extend_from_slice(&rec);
            self.ech = Some(EchSession {
                inner_random,
                inner_hs,
            });
            return;
        }

        let hello = self.build_client_hello(&self.client_random, &self.session_id);

        // Wrap in TLS record and append to tx_buf (QUIC: Initial CRYPTO)
        self.emit_handshake(QuicLevel::Initial, &hello);

        // Feed into transcript (HS message only, not record header)
        self.transcript.push(&hello);
    }

    /// PQC-3: one ML-KEM-768 key pair from DRBG coins (FIPS 203 Alg. 19).
    /// Called from `new()` (so any hello built from a fresh session carries
    /// the hybrid share) and again per `refresh_client_key_share`.
    #[cfg(feature = "tls-pqc")]
    fn generate_pq() -> Option<alloc::boxed::Box<crate::kernel::tls_pqc::ClientKem>> {
        let mut d = [0u8; 32];
        let mut z = [0u8; 32];
        rng::getrandom(&mut d);
        rng::getrandom(&mut z);
        let kem = crate::kernel::tls_pqc::ClientKem::generate(&d, &z);
        zeroize_slice(&mut d);
        zeroize_slice(&mut z);
        Some(alloc::boxed::Box::new(kem))
    }

    fn refresh_client_key_share(&mut self) {
        match self.client_key_share_group {
            NAMED_GROUP_X25519 => {
                // Ephemeral ECDHE private key — forward secrecy depends on
                // a real CSPRNG, never simple_prng.
                rng::getrandom(&mut self.private_key_bytes);
                self.private_key_bytes[0] &= 0xF8;
                self.private_key_bytes[31] &= 127;
                self.private_key_bytes[31] |= 64;
                self.public_key_bytes = x25519_raw_public(&self.private_key_bytes);
                // PQC-3: fresh ML-KEM-768 key per ClientHello (FIPS 203
                // Alg. 19 coins from the DRBG, never reused).
                #[cfg(feature = "tls-pqc")]
                {
                    self.pq = Self::generate_pq();
                }
            }
            NAMED_GROUP_SECP256R1 => {
                // HelloRetryRequest to P-256: the hybrid offer is withdrawn.
                #[cfg(feature = "tls-pqc")]
                {
                    self.pq = None;
                }
                // Bound the rejection-sampling loop. A working RNG should
                // produce a valid scalar within 1–2 attempts; 32 tries is far
                // beyond any plausible run. If we fail this many times the
                // entropy source is broken and we must abort the handshake
                // rather than spin indefinitely.
                let mut ok = false;
                for _ in 0..32 {
                    // P-256 rejection sampling — uses CSPRNG; non-CSPRNG would
                    // make the resulting scalar predictable and break ECDHE.
                    rng::getrandom(&mut self.p256_private_key_bytes);
                    if let Ok(secret) = P256SecretKey::from_slice(&self.p256_private_key_bytes) {
                        let public = secret.public_key();
                        let encoded = public.to_sec1_point(false);
                        if encoded.as_bytes().len() == self.p256_public_key_bytes.len() {
                            self.p256_public_key_bytes
                                .copy_from_slice(encoded.as_bytes());
                            ok = true;
                            break;
                        }
                    }
                }
                if !ok {
                    logging::log_network(
                        0,
                        "tls",
                        "refresh-key-share",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "p256-keygen-exceeded-32-attempts",
                    );
                    self.state = TlsClientState::Error;
                }
            }
            _ => {}
        }
    }

    /// Feed raw incoming bytes from the network into this session.
    /// Call this whenever bytes arrive over TCP.
    ///
    /// Caps the unprocessed-input buffer at `MAX_PENDING_LEN` to prevent a
    /// slow-loris peer from forcing unbounded heap growth before we can drain
    /// a complete record.  The input is consumed in slices that fit the cap,
    /// processing complete records after each one, so a large BURST of
    /// complete records (one TCP drain of a fast server's response — Plan D
    /// Task 4 e2e, 2026-11-26: a ~290 KiB response arrived as one drain and
    /// killed the session with `pending-buffer-cap-exceeded`) is accepted,
    /// while what is left unprocessed — at most one incomplete record, which
    /// `MAX_RECORD_LEN + 5 < MAX_PENDING_LEN` bounds — still never exceeds
    /// the cap.
    pub fn feed(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            // Closing too (fix round 2, 2026-11-26, review m-1):
            // `process_pending` stops after a close_notify, so bytes a peer
            // sends after it would pile up in `pending` until the cap
            // tripped and turned a clean close — with the whole response
            // already in `rx_buf` — into `Error`.  Data after close_notify
            // is ignored (RFC 8446 §6.1).  `Closing` is reached only by a
            // PROTECTED close_notify since fix round 3 (review I-C); an
            // unprotected one after the handshake is `Error`.
            if matches!(self.state, TlsClientState::Error | TlsClientState::Closing) {
                return;
            }
            let room = MAX_PENDING_LEN.saturating_sub(self.pending.len());
            if room == 0 {
                logging::log_network(
                    0,
                    "tls",
                    "feed",
                    "transport",
                    logging::LogOutcome::Failure,
                    "pending-buffer-cap-exceeded",
                );
                self.queue_fatal_alert(ALERT_INTERNAL_ERROR);
                self.state = TlsClientState::Error;
                return;
            }
            let take = room.min(data.len());
            // Use try_reserve_exact so we surface allocator failure instead
            // of panicking on OOM.
            if self.pending.try_reserve_exact(take).is_err() {
                self.queue_fatal_alert(ALERT_INTERNAL_ERROR);
                self.state = TlsClientState::Error;
                return;
            }
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];
            self.process_pending();
        }
    }

    /// Take all queued outbound bytes (TLS records to send over TCP).
    pub fn drain_tx(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        core::mem::swap(&mut out, &mut self.tx_buf);
        out
    }

    /// Encrypt `plaintext` as TLS `application_data` records and queue them in
    /// `tx_buf`.  Only valid after handshake is Established.
    ///
    /// RFC 8446 §5.1: at most 2^14 bytes in one record.  One record for all of
    /// it made servers end the connection on longer requests (2026-12-23).
    pub fn send_app_data(&mut self, plaintext: &[u8]) {
        if self.state != TlsClientState::Established {
            return;
        }
        let (first, rest) = plaintext.split_at(plaintext.len().min(MAX_INNER_PLAINTEXT - 1));
        let queued = self.tx_buf.len();
        let mut parts = core::iter::once(first).chain(rest.chunks(MAX_INNER_PLAINTEXT - 1));
        if !parts.all(|part| self.queue_app_record(part)) {
            // All of it or nothing: the peer must not get a beginning whose
            // end is missing.  The session is over, so the sequence numbers
            // used up do not matter.
            self.tx_buf.truncate(queued);
            logging::log_network(
                0,
                "tls",
                "send-app-data",
                "session",
                logging::LogOutcome::Failure,
                "aead-encrypt-failed",
            );
            self.state = TlsClientState::Error;
        }
    }

    #[must_use]
    fn queue_app_record(&mut self, plaintext: &[u8]) -> bool {
        let rec = self.encrypt_app_data(plaintext);
        if let Some(rec) = &rec {
            self.tx_buf.extend_from_slice(rec);
        }
        rec.is_some()
    }

    // ── Internal handshake processing ─────────────────────────────────────

    fn process_pending(&mut self) {
        loop {
            // TLS record header = 5 bytes
            if self.pending.len() < 5 {
                break;
            }
            let rec_type = self.pending[0];
            let rec_len = u16::from_be_bytes([self.pending[3], self.pending[4]]) as usize;
            if rec_len > MAX_RECORD_LEN {
                self.state = TlsClientState::Error;
                return;
            }
            if self.pending.len() < 5 + rec_len {
                break;
            }

            // Wire-driven allocation: use try_reserve_exact so we treat
            // allocator failure as a session error, not a panic.
            let mut payload: Vec<u8> = Vec::new();
            if payload.try_reserve_exact(rec_len).is_err() {
                self.queue_fatal_alert(ALERT_INTERNAL_ERROR);
                self.state = TlsClientState::Error;
                return;
            }
            payload.extend_from_slice(&self.pending[5..5 + rec_len]);
            // Drain consumed bytes
            let total = 5 + rec_len;
            self.pending.drain(..total);

            // Unprotected records once handshake keys are installed
            // (2026-11-26, cert-sync review I-C).  Before this, an outer
            // type-21 record was honoured in ANY state, so 7 injected bytes
            // (`15 03 03 00 02 01 00`, a plaintext warning close_notify) from
            // anyone on the path ended an Established session "cleanly" and
            // `https_client` returned a truncated body as success.  RFC 8446
            // §5: after ServerHello every record but a compat
            // change_cipher_spec (§5 / D.4, only until the handshake is done)
            // is protected; anything else is `unexpected_message`.  Plaintext
            // alerts stay legal only while waiting for ServerHello (a server
            // refusing the ClientHello has no keys yet).
            let keys_installed = self.state != TlsClientState::WaitServerHello;
            let unprotected_after_keys = keys_installed
                && match rec_type {
                    TLS_REC_ALERT | TLS_REC_HANDSHAKE => true,
                    TLS_REC_CHANGE_CIPHER => self.state == TlsClientState::Established,
                    _ => false,
                };
            if unprotected_after_keys {
                logging::log_network(
                    0,
                    "tls",
                    "record",
                    "transport",
                    logging::LogOutcome::Failure,
                    "unprotected-record-after-handshake-keys",
                );
                self.queue_fatal_alert(ALERT_UNEXPECTED_MESSAGE);
                self.state = TlsClientState::Error;
                return;
            }

            match rec_type {
                TLS_REC_CHANGE_CIPHER => { /* ignore CCS compat records */ }
                TLS_REC_ALERT => {
                    self.handle_alert(&payload);
                }
                TLS_REC_HANDSHAKE => {
                    self.handle_hs_record_plain(&payload);
                }
                TLS_REC_APPDATA => {
                    self.handle_appdata_record(&payload);
                }
                _ => {
                    self.state = TlsClientState::Error;
                }
            }

            if matches!(self.state, TlsClientState::Error | TlsClientState::Closing) {
                break;
            }
        }
    }

    /// Queue a fatal TLS alert record onto `tx_buf`.
    ///
    /// During the handshake before traffic keys are derived, this is a
    /// plaintext alert. After we are in `WaitEncryptedHandshake` or
    /// `Established`, the alert is encrypted with whichever traffic keys are
    /// currently active so the peer can actually parse it. We deliberately
    /// keep the helper simple: even a malformed plaintext alert post-keys
    /// only causes the peer to drop the connection, which is the same outcome
    /// as silently disconnecting.
    fn queue_fatal_alert(&mut self, desc: u8) {
        if let Some(q) = self.quic.as_mut() {
            // QUIC has no alert records: the alert becomes the
            // CONNECTION_CLOSE error code (RFC 9001 §4.8).
            q.alert.get_or_insert(desc);
            return;
        }
        let body = [ALERT_LEVEL_FATAL, desc];
        let rec_opt: Option<Vec<u8>> = match self.state {
            TlsClientState::WaitEncryptedHandshake => encrypt_tls_record(
                self.chosen_cipher,
                &self.hs_keys.write_key,
                &self.hs_keys.write_iv,
                &mut self.hs_keys.write_seq,
                &body,
                TLS_REC_ALERT,
            ),
            TlsClientState::Established => encrypt_tls_record(
                self.chosen_cipher,
                &self.app_keys.write_key,
                &self.app_keys.write_iv,
                &mut self.app_keys.write_seq,
                &body,
                TLS_REC_ALERT,
            ),
            _ => Some(tls_record(TLS_REC_ALERT, &body)),
        };
        if let Some(rec) = rec_opt {
            self.tx_buf.extend_from_slice(&rec);
        }
        // If encryption failed we silently drop the alert: the session is
        // already heading to Error state and the peer will time out cleanly.
    }

    fn handle_alert(&mut self, payload: &[u8]) {
        const ALERT_CLOSE_NOTIFY: u8 = 0;
        const ALERT_USER_CANCELED: u8 = 90;
        // Capture alert code for diagnostic logging
        if payload.len() >= 2 {
            self.last_alert_code = payload[1];
            // Plan D fix3 review m-2 (2026-11-26): since protected alerts
            // reach this function, every ordinary close_notify printed a raw
            // `tls: alert level=1 desc=0` UART line per request (weather,
            // pip, FHIR pings, the background cert check-in writing into a
            // foreground app's console), bypassing the quiet-console policy.
            // close_notify / user_canceled are the normal end of a session
            // and are not logged; any other alert goes to the network log
            // (`log show`), and `last_alert_code` still feeds the caller's
            // error mapping (`https-tls-*`).
            if !matches!(payload[1], ALERT_CLOSE_NOTIFY | ALERT_USER_CANCELED) {
                logging::log_network(
                    0,
                    "tls",
                    "alert",
                    "peer",
                    logging::LogOutcome::Failure,
                    &alloc::format!("alert level={} desc={}", payload[0], payload[1]),
                );
            }
        }
        // 2026-11-26 (cert-sync review I-C): this is now reached for
        // PROTECTED alerts too (inner content type 21, see
        // `handle_appdata_record`) — before, those were dropped, so the
        // authenticated close_notify never ended a session and every
        // post-handshake fatal alert was ignored.  The only unprotected alert
        // that still gets here is one before ServerHello (`process_pending`).
        //
        // close_notify is a clean end only on an Established session; during
        // the handshake it is a failed handshake.  TLS 1.3 ignores the level
        // byte (RFC 8446 §6), so the description alone decides.
        // user_canceled (90) is a warning that a close_notify follows (§6.1):
        // keep the session as it is.  Every other alert is fatal.
        let desc = payload.get(1).copied();
        let established = self.state == TlsClientState::Established;
        self.state = match desc {
            Some(ALERT_CLOSE_NOTIFY) if established && payload.len() == 2 => {
                TlsClientState::Closing
            }
            Some(ALERT_USER_CANCELED) if established && payload.len() == 2 => self.state,
            _ => TlsClientState::Error,
        };
    }

    fn handle_hs_record_plain(&mut self, record: &[u8]) {
        // Plain handshake: only expected before keys are set (WaitServerHello)
        if self.state == TlsClientState::WaitServerHello {
            if !record.is_empty() && record[0] == HS_SERVER_HELLO {
                self.process_server_hello(record);
            } else {
                self.transcript.push(record);
            }
        }
    }

    fn handle_appdata_record(&mut self, ciphertext: &[u8]) {
        // Decrypt with appropriate keys
        let plaintext = match self.state {
            TlsClientState::WaitEncryptedHandshake => self.decrypt_hs(ciphertext),
            TlsClientState::Established => self.decrypt_app(ciphertext),
            _ => return,
        };
        let Some(plain) = plaintext else {
            crate::drivers::uart::Uart::new().write_line("tls: encrypted record decrypt failed");
            self.state = TlsClientState::Error;
            return;
        };

        // RFC 8446 §5.4 (finding 8, 2026-12-12): the inner plaintext is
        // content || type || zero padding, at most 2^14 + 1 bytes.  The
        // type is the last NON-ZERO byte; before this the last byte was
        // taken as the type, so a peer that pads (rustls, BoringSSL can) had
        // every record read as type 0 and dropped.  All zeros = no type.
        if plain.len() > MAX_INNER_PLAINTEXT {
            self.fail(ALERT_RECORD_OVERFLOW);
            return;
        }
        let Some(type_at) = plain.iter().rposition(|&b| b != 0) else {
            self.fail(ALERT_UNEXPECTED_MESSAGE);
            return;
        };
        let inner_type = plain[type_at];
        let inner_data = &plain[..type_at];

        // Handshake bytes may not be interleaved with other content while a
        // message is incomplete (RFC 8446 §5.1).
        if inner_type != TLS_REC_HANDSHAKE && !self.hs_reasm.is_empty() {
            self.fail(ALERT_UNEXPECTED_MESSAGE);
            return;
        }

        match inner_type {
            TLS_REC_HANDSHAKE => {
                if inner_data.is_empty() {
                    // Zero-length handshake fragments are forbidden (§5.1).
                    self.fail(ALERT_UNEXPECTED_MESSAGE);
                    return;
                }
                self.feed_encrypted_handshake(inner_data);
            }
            TLS_REC_APPDATA if self.state == TlsClientState::Established => {
                self.rx_buf.extend_from_slice(inner_data);
            }
            // Protected alert (2026-11-26, review I-C): the authenticated
            // close_notify ends the session cleanly, a fatal alert fails it.
            TLS_REC_ALERT => self.handle_alert(inner_data),
            // Application data before the handshake is done, or an unknown
            // inner type (finding 3/8): `unexpected_message`, never dropped.
            _ => self.fail(ALERT_UNEXPECTED_MESSAGE),
        }
    }

    /// Queue a fatal alert and end the session.
    fn fail(&mut self, alert: u8) {
        self.queue_fatal_alert(alert);
        self.state = TlsClientState::Error;
    }

    /// Encrypted handshake bytes from one TCP record (finding 4,
    /// 2026-12-12).  A message may span records: bytes are held in
    /// `hs_reasm` until the message is complete.  Complete messages of the
    /// server's flight are added to the transcript and processed as one
    /// batch (so `process_encrypted_hs` still sees the transcript end where
    /// the batch ends); after the handshake they are post-handshake
    /// messages.  Before this a partial message was dropped and the next
    /// record parsed from its middle, so an ML-DSA-65 chain over 16 KiB
    /// (always split by the server) could never complete a handshake.
    fn feed_encrypted_handshake(&mut self, data: &[u8]) {
        if self.hs_reasm.len().saturating_add(data.len()) > MAX_HS_REASM {
            self.hs_reasm.clear();
            self.fail(ALERT_INTERNAL_ERROR);
            return;
        }
        self.hs_reasm.extend_from_slice(data);
        // Length of the prefix made of complete messages.
        let mut complete = 0usize;
        while complete + 4 <= self.hs_reasm.len() {
            let r = &self.hs_reasm[complete..];
            let len = u32::from_be_bytes([0, r[1], r[2], r[3]]) as usize;
            if 4 + len > r.len() {
                break;
            }
            complete += 4 + len;
        }
        if complete == 0 {
            return;
        }
        let batch: Vec<u8> = self.hs_reasm.drain(..complete).collect();
        match self.state {
            TlsClientState::WaitEncryptedHandshake => {
                self.transcript.push(&batch);
                self.process_encrypted_hs(&batch);
            }
            TlsClientState::Established => self.process_post_handshake(&batch),
            _ => {}
        }
    }

    /// Post-handshake messages (TCP, finding 5, 2026-12-12).
    /// `NewSessionTicket`: no resumption, read and discarded.  `KeyUpdate`:
    /// rotate the read key and answer `update_requested` (RFC 8446 §4.6.3).
    /// Anything else (a post-handshake `CertificateRequest` included - we
    /// never offer `post_handshake_auth`) is `unexpected_message`.
    fn process_post_handshake(&mut self, batch: &[u8]) {
        let mut pos = 0usize;
        while pos + 4 <= batch.len() {
            let msg_type = batch[pos];
            let len =
                u32::from_be_bytes([0, batch[pos + 1], batch[pos + 2], batch[pos + 3]]) as usize;
            let body = &batch[pos + 4..pos + 4 + len];
            pos += 4 + len;
            match msg_type {
                HS_NEW_SESSION_TICKET => {}
                HS_KEY_UPDATE => {
                    let requested = match body {
                        [0] => false,
                        [1] => true,
                        [_] => {
                            self.fail(ALERT_ILLEGAL_PARAMETER);
                            return;
                        }
                        _ => {
                            self.fail(ALERT_DECODE_ERROR);
                            return;
                        }
                    };
                    // A key change must end its record (RFC 8446 §5.1):
                    // later bytes would be under the old key.
                    if pos != batch.len() || !self.hs_reasm.is_empty() {
                        self.fail(ALERT_UNEXPECTED_MESSAGE);
                        return;
                    }
                    self.rotate_read_keys();
                    if requested && !self.send_key_update() {
                        return;
                    }
                }
                _ => {
                    self.fail(ALERT_UNEXPECTED_MESSAGE);
                    return;
                }
            }
        }
    }

    fn rotate_read_keys(&mut self) {
        let next = hkdf_expand_label(&self.server_app_ts, b"traffic upd", b"", 32);
        let key_len = cipher_key_len(self.chosen_cipher);
        self.server_app_ts = next;
        self.app_keys.read_key = derive_traffic_key(&next, key_len);
        self.app_keys.read_iv = derive_traffic_iv(&next);
        self.app_keys.read_seq = 0;
    }

    /// Answer a `KeyUpdate(update_requested)`: send `KeyUpdate(update_not_requested)`
    /// under the CURRENT write key, then rotate it (RFC 8446 §4.6.3).
    fn send_key_update(&mut self) -> bool {
        let msg = [HS_KEY_UPDATE, 0, 0, 1, 0];
        let Some(rec) = encrypt_tls_record(
            self.chosen_cipher,
            &self.app_keys.write_key,
            &self.app_keys.write_iv,
            &mut self.app_keys.write_seq,
            &msg,
            TLS_REC_HANDSHAKE,
        ) else {
            self.state = TlsClientState::Error;
            return false;
        };
        self.tx_buf.extend_from_slice(&rec);
        let next = hkdf_expand_label(&self.client_app_ts, b"traffic upd", b"", 32);
        let key_len = cipher_key_len(self.chosen_cipher);
        self.client_app_ts = next;
        self.app_keys.write_key = derive_traffic_key(&next, key_len);
        self.app_keys.write_iv = derive_traffic_iv(&next);
        self.app_keys.write_seq = 0;
        true
    }

    /// RFC 9849 §6.1.4/§7.2: verify the backend server's ECH acceptance
    /// signal — the last 8 bytes of ServerHello.random equal
    /// HKDF-Expand-Label(HKDF-Extract(0, ClientHelloInner.random),
    /// "ech accept confirmation", Transcript-Hash(CHI || `SH_zeroed`), 8),
    /// where `SH_zeroed` is the received `ServerHello` with those 8 bytes
    /// zeroed.  (`ClientHelloInner` is the first transcript message, so a
    /// fresh SHA-256 over the two messages IS the transcript hash — no
    /// `HRR/message_hash` can precede it on this path.)
    fn check_ech_acceptance(&self, record: &[u8], server_random: &[u8]) -> bool {
        let Some(state) = self.ech.as_ref() else {
            return false;
        };
        if record.len() < 38 || server_random.len() < 32 {
            return false;
        }
        let mut sh_zeroed = record.to_vec();
        // random occupies record[6..38]; its last 8 bytes are [30..38].
        for b in &mut sh_zeroed[30..38] {
            *b = 0;
        }
        let mut h = Sha256::new();
        h.update(&state.inner_hs);
        h.update(&sh_zeroed);
        let tconf: [u8; 32] = h.finalize().into();
        let prk = hkdf_extract(&[0u8; 32], &state.inner_random);
        let conf = hkdf_expand_label(&prk, b"ech accept confirmation", &tconf, 8);
        conf[..8] == server_random[24..32]
    }

    // `unused_assignments` on the whole body: `server_hybrid` is parsed but
    // never consumed when `tls-pqc` is off (the hybrid arm is compiled out),
    // so both its initializer and the key-share assignment read as dead there.
    #[allow(unused_assignments)]
    fn process_server_hello(&mut self, record: &[u8]) {
        // ServerHello layout: type(1) len(3) legacy_ver(2) random(32)
        //   legacy_session_id_echo_len(1) ... cipher_suite(2) legacy_comp(1)
        //   extensions_len(2) extensions...
        if record.len() < 1 + 3 + 2 + 32 + 1 + 2 + 1 + 2 {
            return;
        }
        // Parse: extract server's X25519 key share from extensions
        let hs_msg = &record[4..]; // skip type+length
                                   // hs_msg: legacy_ver(2) random(32) session_id_len(1) session_id(...) cipher(2) comp(1) ext_len(2) exts...
        let server_random = &hs_msg[2..34];

        // RFC 9849 ECH acceptance check (§6.1.4, 2026-09-11): the
        // ServerHello reveals whether the backend accepted ECH.
        if self.ech.is_some() {
            if server_random == HELLO_RETRY_REQUEST_RANDOM {
                // HRR with ECH needs the second-flight HPKE sequence
                // (§6.1.5, empty enc, sequence 1) — out of v1 scope;
                // fail closed instead of half-implementing it.
                logging::log_network(
                    0,
                    "tls",
                    "hello-retry-request",
                    "handshake",
                    logging::LogOutcome::Failure,
                    "ech-hrr-unsupported",
                );
                self.state = TlsClientState::Error;
                return;
            }
            if !self.check_ech_acceptance(record, server_random) {
                // ECH rejected: fail closed.  §6.1.6 would complete the
                // outer handshake and then abort with ech_required after
                // validating retry_configs; v1 stops here — strictly more
                // conservative, no application data can ever flow.
                logging::log_network(
                    0,
                    "tls",
                    "server-hello",
                    "handshake",
                    logging::LogOutcome::Failure,
                    "ech-rejected",
                );
                self.ech_rejected = true;
                self.state = TlsClientState::Error;
                return;
            }
            // Accepted (§6.1.5): the transcript continues with
            // ClientHelloInner followed by the ServerHello as received.
            let inner_hs = match self.ech.as_ref() {
                Some(e) => e.inner_hs.clone(),
                None => Vec::new(),
            };
            self.transcript.push(&inner_hs);
            self.transcript.push(record);
        }
        let session_id_len = hs_msg.get(34).copied().unwrap_or(0) as usize;
        let after_session_id = 35 + session_id_len;
        if hs_msg.len() < after_session_id + 5 {
            return;
        }
        // Detect which cipher suite the server chose
        if hs_msg.len() >= after_session_id + 2 {
            let cs = [hs_msg[after_session_id], hs_msg[after_session_id + 1]];
            let detail = alloc::format!("server-selected-cipher={:02x}{:02x}", cs[0], cs[1]);
            logging::log_network(
                0,
                "tls",
                "server-hello",
                "handshake",
                logging::LogOutcome::Info,
                &detail,
            );
            self.chosen_cipher = match cs {
                [0x13, 0x01] => CipherSuite::Aes128Gcm,
                [0x13, 0x03] => CipherSuite::ChaCha20Poly1305,
                _ => {
                    logging::log_network(
                        0,
                        "tls",
                        "server-hello",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "unsupported-server-cipher-suite",
                    );
                    self.state = TlsClientState::Error;
                    return;
                }
            };
        }
        // extensions:
        let ext_block_start = after_session_id + 5; // cipher(2) + comp(1) + ext_len(2)
        if hs_msg.len() < ext_block_start {
            return;
        }

        let mut server_x25519 = [0u8; 32];
        let mut server_p256 = [0u8; 65];
        // tls-pqc off: parsed but never consumed (the hybrid arm is compiled
        // out); the fn-level allow covers that cfg pair.
        let mut server_hybrid: Vec<u8> = Vec::new();
        let mut found_group: Option<[u8; 2]> = None;
        let mut retry_group: Option<[u8; 2]> = None;

        let ext_total =
            u16::from_be_bytes([hs_msg[after_session_id + 3], hs_msg[after_session_id + 4]])
                as usize;
        let ext_block_end = (ext_block_start + ext_total).min(hs_msg.len());
        let exts = &hs_msg[ext_block_start..ext_block_end];

        let mut i = 0;
        while i + 4 <= exts.len() {
            let ext_type = u16::from_be_bytes([exts[i], exts[i + 1]]);
            let ext_len = u16::from_be_bytes([exts[i + 2], exts[i + 3]]) as usize;
            i += 4;
            if i + ext_len > exts.len() {
                break;
            }
            let ext_data = &exts[i..i + ext_len];
            i += ext_len;

            if ext_type == EXT_SUPPORTED_VERSIONS {
                // RFC 8446 §4.2.1: in ServerHello, the extension body is the
                // single 2-byte selected version. Anything other than
                // {0x03,0x04} (TLS 1.3) is a downgrade attempt.
                if ext_data.len() != 2 || ext_data[0] != TLS13_VER[0] || ext_data[1] != TLS13_VER[1]
                {
                    logging::log_network(
                        0,
                        "tls",
                        "server-hello",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "supported-versions-not-tls13",
                    );
                    self.queue_fatal_alert(ALERT_PROTOCOL_VERSION);
                    self.state = TlsClientState::Error;
                    return;
                }
                self.saw_tls13_versions = true;
            } else if ext_type == EXT_KEY_SHARE {
                // PQC-3: bounds first — a <2-byte extension used to index
                // ext_data[0..2] unconditionally (remote panic → reset).
                if ext_data.len() < 2 {
                    self.queue_fatal_alert(ALERT_DECODE_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                let group = [ext_data[0], ext_data[1]];
                if server_random == HELLO_RETRY_REQUEST_RANDOM {
                    if ext_data.len() == 2 {
                        let detail = alloc::format!(
                            "server-requested-retry-group={:02x}{:02x}",
                            group[0],
                            group[1]
                        );
                        logging::log_network(
                            0,
                            "tls",
                            "hello-retry-request",
                            "handshake",
                            logging::LogOutcome::Info,
                            &detail,
                        );
                        retry_group = Some(group);
                    }
                } else {
                    if ext_data.len() < 4 {
                        self.queue_fatal_alert(ALERT_DECODE_ERROR);
                        self.state = TlsClientState::Error;
                        return;
                    }
                    // key_share: group(2) key_len(2) key(...)
                    let kl = u16::from_be_bytes([ext_data[2], ext_data[3]]) as usize;
                    if ext_data.len() != 4 + kl {
                        self.queue_fatal_alert(ALERT_DECODE_ERROR);
                        self.state = TlsClientState::Error;
                        return;
                    }
                    let key = &ext_data[4..];
                    let detail = alloc::format!(
                        "server-key-share-group={:02x}{:02x} len={}",
                        group[0],
                        group[1],
                        kl
                    );
                    logging::log_network(
                        0,
                        "tls",
                        "server-key-share",
                        "handshake",
                        logging::LogOutcome::Info,
                        &detail,
                    );
                    if group == NAMED_GROUP_X25519 && kl == 32 {
                        server_x25519.copy_from_slice(key);
                        found_group = Some(group);
                    } else if group == NAMED_GROUP_SECP256R1 && kl == 65 {
                        server_p256.copy_from_slice(key);
                        found_group = Some(group);
                    } else if group == NAMED_GROUP_X25519MLKEM768 {
                        // RFC 10024 §3.1: the client MUST check the length.
                        if kl != HYBRID_SERVER_SHARE_LEN {
                            self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                            self.state = TlsClientState::Error;
                            return;
                        }
                        server_hybrid = key.to_vec();
                        found_group = Some(group);
                    }
                }
            }
        }

        // Enforce: ServerHello (and HRR) MUST carry supported_versions = TLS 1.3
        // (RFC 8446 §4.1.3 / §4.2.1). Without this signal a TLS 1.2 server
        // could otherwise interop, which we explicitly disallow.
        if !self.saw_tls13_versions {
            logging::log_network(
                0,
                "tls",
                "server-hello",
                "handshake",
                logging::LogOutcome::Failure,
                "missing-supported-versions-extension",
            );
            self.queue_fatal_alert(ALERT_PROTOCOL_VERSION);
            self.state = TlsClientState::Error;
            return;
        }

        if server_random == HELLO_RETRY_REQUEST_RANDOM {
            let Some(group) = retry_group else {
                logging::log_network(
                    0,
                    "tls",
                    "hello-retry-request",
                    "handshake",
                    logging::LogOutcome::Failure,
                    "hrr-missing-key-share-group",
                );
                self.state = TlsClientState::Error;
                return;
            };
            if group != NAMED_GROUP_SECP256R1 {
                logging::log_network(
                    0,
                    "tls",
                    "hello-retry-request",
                    "handshake",
                    logging::LogOutcome::Failure,
                    "unsupported-hrr-group",
                );
                self.state = TlsClientState::Error;
                return;
            }

            self.client_key_share_group = group;
            self.refresh_client_key_share();
            self.transcript.reset_for_hello_retry_request(record);
            let hello = self.build_client_hello(&self.client_random, &self.session_id);
            self.emit_handshake(QuicLevel::Initial, &hello);
            self.transcript.push(&hello);
            return;
        }

        // On the ECH path the acceptance block above already pushed
        // ClientHelloInner + this record; the non-ECH path pushes here.
        if self.ech.is_none() {
            self.transcript.push(record);
        }

        // RFC 8446 §4.2.8: the server MUST select a group we sent a share
        // for in the latest ClientHello (PQC-3 adds the hybrid and the check).
        let Some(group) = found_group else {
            crate::drivers::uart::Uart::new().write_line("tls: no usable server key_share found");
            self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
            self.state = TlsClientState::Error;
            return;
        };
        let offered = match group {
            NAMED_GROUP_X25519 => {
                self.classical() && self.client_key_share_group == NAMED_GROUP_X25519
            }
            NAMED_GROUP_SECP256R1 => {
                self.classical() && self.client_key_share_group == NAMED_GROUP_SECP256R1
            }
            #[cfg(feature = "tls-pqc")]
            NAMED_GROUP_X25519MLKEM768 => {
                self.client_key_share_group == NAMED_GROUP_X25519 && self.pq.is_some()
            }
            _ => false,
        };
        if !offered {
            self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
            self.state = TlsClientState::Error;
            return;
        }
        match group {
            NAMED_GROUP_X25519 => {
                let ss = x25519_raw_dh(&self.private_key_bytes, &server_x25519);
                // RFC 8446 §7.4.2 all-zero check.
                if ss == [0u8; 32] {
                    self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                    self.state = TlsClientState::Error;
                    return;
                }
                self.shared_secret[..32].copy_from_slice(&ss);
                self.shared_secret_len = 32;
                #[cfg(feature = "tls-pqc")]
                {
                    self.pq = None;
                }
            }
            NAMED_GROUP_SECP256R1 => {
                let Ok(peer) = P256PublicKey::from_sec1_bytes(&server_p256) else {
                    crate::drivers::uart::Uart::new()
                        .write_line("tls: invalid P-256 server key_share");
                    self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                    self.state = TlsClientState::Error;
                    return;
                };
                let Ok(secret) = P256SecretKey::from_slice(&self.p256_private_key_bytes) else {
                    crate::drivers::uart::Uart::new()
                        .write_line("tls: invalid P-256 client key_share");
                    self.state = TlsClientState::Error;
                    return;
                };
                let shared = ecdh::diffie_hellman(secret.to_nonzero_scalar(), peer.as_affine());
                self.shared_secret[..32].copy_from_slice(shared.raw_secret_bytes());
                self.shared_secret_len = 32;
            }
            #[cfg(feature = "tls-pqc")]
            NAMED_GROUP_X25519MLKEM768 => {
                let pq = self.pq.take().expect("offered check");
                match pq.finish(&server_hybrid, &self.private_key_bytes) {
                    Ok(secret) => {
                        self.shared_secret.copy_from_slice(&secret[..]);
                        self.shared_secret_len = 64;
                    }
                    Err(e) => {
                        self.queue_fatal_alert(e.alert());
                        self.state = TlsClientState::Error;
                        return;
                    }
                }
            }
            _ => {
                self.queue_fatal_alert(ALERT_ILLEGAL_PARAMETER);
                self.state = TlsClientState::Error;
                return;
            }
        }
        self.negotiated_group = group;

        // Derive handshake keys
        let transcript_hash = self.transcript.hash();
        self.derive_handshake_keys(&transcript_hash);
        self.state = TlsClientState::WaitEncryptedHandshake;
    }

    fn process_encrypted_hs(&mut self, inner: &[u8]) {
        // EncryptedExtensions, Certificate, CertificateVerify, Finished
        // We process each HS message inside the record
        //
        // NOTE on transcript snapshotting (RFC 8446 §4.4.3):
        //   The CertificateVerify signature covers the transcript hash AS OF
        //   the end of the Certificate message — i.e. NOT including the
        //   CertificateVerify message itself.
        //   By the time we get here, the entire `inner` block has already
        //   been pushed onto `self.transcript` by `handle_appdata_record`.
        //   To get the correct hash, we use `hash_without_tail(tail_len)`
        //   where `tail_len` is the number of inner bytes from the start of
        //   the CV header through the end of the inner block.
        let mut pos = 0;
        while pos + 4 <= inner.len() {
            let msg_type = inner[pos];
            let msg_len =
                u32::from_be_bytes([0, inner[pos + 1], inner[pos + 2], inner[pos + 3]]) as usize;
            // `pos` here is the offset of the message header within `inner`.
            let msg_header_offset = pos;
            pos += 4;
            if pos + msg_len > inner.len() {
                break;
            }
            let msg_body = &inner[pos..pos + msg_len];
            pos += msg_len;

            // Message order of the server's encrypted flight (finding 3,
            // 2026-12-12; RFC 8446 §4): EncryptedExtensions exactly once and
            // first, then [CertificateRequest], Certificate,
            // CertificateVerify, Finished.  Before this EncryptedExtensions
            // was never required on TCP and unknown messages were ignored.
            let in_order = match msg_type {
                HS_ENC_EXT => !self.seen_enc_ext,
                HS_CERT_REQUEST | HS_CERTIFICATE | HS_CERT_VERIFY | HS_FINISHED => {
                    self.seen_enc_ext
                }
                _ => false,
            };
            // A second Certificate (or one after CertificateVerify) would
            // replace the key the signature was checked against.
            let cert_again = msg_type == HS_CERTIFICATE
                && (self.cv_transcript_snapshot_set
                    || !matches!(self.server_pubkey, ServerPubKey::None));
            if !in_order || cert_again {
                if self.quic.is_some() {
                    self.quic_fail(ALERT_UNEXPECTED_MESSAGE);
                } else {
                    self.fail(ALERT_UNEXPECTED_MESSAGE);
                }
                return;
            }

            match msg_type {
                HS_ENC_EXT => {
                    self.seen_enc_ext = true;
                    if self.quic.is_some() {
                        self.quic_check_encrypted_extensions(msg_body);
                        if self.state == TlsClientState::Error {
                            return;
                        }
                    }
                }
                // RFC 8446 §4.3.2 (Plan D Task 1, 2026-11-26): recorded here,
                // answered after the server Finished.  TCP only — in QUIC
                // mode a CertificateRequest still falls through to `_` and
                // is ignored exactly as before (HTTP/3 offers no client
                // auth).  A CertificateRequest AFTER the handshake
                // (post-handshake auth, §4.6.2) arrives in Established and
                // is dropped by handle_appdata_record — not supported, and
                // we never send `post_handshake_auth`, so a conforming
                // server never sends one.
                HS_CERT_REQUEST if self.quic.is_none() => {
                    self.process_certificate_request(msg_body);
                    if self.state == TlsClientState::Error {
                        return;
                    }
                }
                HS_CERTIFICATE => {
                    self.process_server_certificate(msg_body);
                    if self.state == TlsClientState::Error {
                        return;
                    }
                }
                HS_CERT_VERIFY => {
                    // tail_len = bytes from start of CV header to end of inner.
                    let tail_len = inner.len().saturating_sub(msg_header_offset);
                    self.process_server_cert_verify(msg_body, tail_len);
                    if self.state == TlsClientState::Error {
                        return;
                    }
                }
                HS_FINISHED => {
                    // The key change after Finished must fall on a record
                    // boundary (RFC 8446 §5.1): nothing may follow it in
                    // this batch or wait in the reassembly buffer.
                    if pos != inner.len() || !self.hs_reasm.is_empty() {
                        if self.quic.is_some() {
                            self.quic_fail(ALERT_UNEXPECTED_MESSAGE);
                        } else {
                            self.fail(ALERT_UNEXPECTED_MESSAGE);
                        }
                        return;
                    }
                    self.process_server_finished(msg_body, inner);
                    return;
                }
                // QUIC: a CertificateRequest is read and ignored exactly as
                // before (HTTP/3 offers no client auth).
                HS_CERT_REQUEST => {}
                _ => {}
            }
        }
    }

    /// Parse and record a server `CertificateRequest` (RFC 8446 §4.3.2):
    /// `opaque certificate_request_context<0..2^8-1>;`
    /// `Extension extensions<2..2^16-1>;` (`signature_algorithms` REQUIRED).
    /// It must precede the server `Certificate` and arrive at most once
    /// (§4: `EncryptedExtensions`, `CertificateRequest`, `Certificate`, ...).
    /// Malformed → `decode_error`; no `signature_algorithms` →
    /// `missing_extension`.
    fn process_certificate_request(&mut self, body: &[u8]) {
        if self.cert_request.is_some() || !matches!(self.server_pubkey, ServerPubKey::None) {
            self.queue_fatal_alert(ALERT_UNEXPECTED_MESSAGE);
            self.state = TlsClientState::Error;
            return;
        }
        match parse_certificate_request(body) {
            Ok(req) => self.cert_request = Some(req),
            Err(alert) => {
                self.queue_fatal_alert(alert);
                self.state = TlsClientState::Error;
            }
        }
    }

    /// Queue one handshake message under the client handshake traffic key,
    /// fragmented at the 2^14-byte record limit (RFC 8446 §5.1 allows a
    /// handshake message to span records).  False (session → Error) when
    /// AEAD sealing fails.
    fn queue_encrypted_handshake(&mut self, msg: &[u8]) -> bool {
        for chunk in msg.chunks(16384) {
            let Some(rec) = self.encrypt_hs(chunk) else {
                logging::log_network(
                    0,
                    "tls",
                    "client-auth",
                    "handshake",
                    logging::LogOutcome::Failure,
                    "aead-encrypt-failed",
                );
                self.state = TlsClientState::Error;
                return false;
            };
            self.tx_buf.extend_from_slice(&rec);
        }
        true
    }

    /// The client's answer to a `CertificateRequest`: `Certificate` (context
    /// echoed; the device certificate or an EMPTY list, see
    /// `set_client_auth`), then `CertificateVerify` only when a certificate
    /// was sent.  Both are appended to the transcript, so the client
    /// Finished computed afterwards covers them (RFC 8446 §4.4.4), while the
    /// application traffic secrets — derived by the caller BEFORE this runs,
    /// from H(ClientHello .. server Finished) — do not (§7.1).  The private
    /// key never leaves `device_identity`; we receive a signature only.
    /// False (session → Error, alert queued) on failure.
    fn send_client_auth_flight(&mut self, req: &ClientCertRequest) -> bool {
        // (a) opted in? (b) identity Ready? (c) scheme offered?  The identity
        // is not consulted at all unless (a) holds.
        // (d) the server leaf matched a registered pin (review M1): an
        // unpinned-permissive server gets the empty list like a not-opted-in
        // caller, and the identity is not consulted at all.
        // 2026-12-23: with a `PeerPolicy` the key is the policy's own; the
        // board identity is not consulted.
        let own = self.peer.as_ref().map(|p| p.identity.as_ref());
        let identity_scheme = if self.client_auth && self.server_pinned {
            match own {
                Some(id) => id.map(|(key, _)| key.scheme()),
                None => crate::kernel::device_identity::scheme(),
            }
        } else {
            None
        };
        let offered = identity_scheme.filter(|s| req.sig_algs.chunks_exact(2).any(|c| c == s));
        let cert_der = offered
            .and_then(|_| match own {
                Some(id) => id.map(|(_, cert)| cert.clone()),
                None => crate::kernel::device_identity::with_served_cert(<[u8]>::to_vec),
            })
            .filter(|d| !d.is_empty());
        let reason = if !self.client_auth {
            "client-cert-empty:not-opted-in"
        } else if !self.server_pinned {
            "client-cert-empty:server-not-pinned"
        } else if identity_scheme.is_none() {
            "client-cert-empty:identity-not-ready"
        } else if offered.is_none() {
            "client-cert-empty:scheme-not-offered"
        } else if cert_der.is_none() {
            "client-cert-empty:identity-not-ready"
        } else if offered == Some(SIG_SCHEME_MLDSA65) {
            "client-cert-sent:mldsa65"
        } else if offered == Some(SIG_SCHEME_ED25519) {
            "client-cert-sent:ed25519"
        } else {
            "client-cert-sent:ecdsa-p256"
        };

        // Certificate (RFC 8446 §4.4.2), committed to the transcript first:
        // the CertificateVerify signs H(ClientHello .. client Certificate).
        let Some(cert_msg) = client_certificate_message(&req.context, cert_der.as_deref()) else {
            return self.fail_client_auth("client-certificate-encode-failed");
        };
        self.transcript.push(&cert_msg);

        // CertificateVerify (§4.4.3), "TLS 1.3, client CertificateVerify"
        // context, only when a certificate was sent.
        let mut cv_msg = Vec::new();
        if let (Some(scheme), Some(_)) = (offered, &cert_der) {
            let th = self.transcript.hash();
            let signature = match self.peer.as_ref() {
                Some(p) => p.identity.as_ref().and_then(|(key, _)| {
                    crate::kernel::identity_material::sign_client_cert_verify(key, &th)
                }),
                None => crate::kernel::device_identity::sign_client_cert_verify(&th),
            };
            let signed = signature
                .filter(|(signed_scheme, _)| *signed_scheme == scheme)
                .and_then(|(_, sig)| client_cert_verify_message(scheme, &sig));
            let Some(msg) = signed else {
                // A certificate is already committed to the transcript;
                // without a signature the flight cannot be completed.
                return self.fail_client_auth("client-cert-verify-sign-failed");
            };
            self.transcript.push(&msg);
            cv_msg = msg;
        }

        if !self.queue_encrypted_handshake(&cert_msg)
            || (!cv_msg.is_empty() && !self.queue_encrypted_handshake(&cv_msg))
        {
            return false;
        }
        // SOC 2 CC6.6 / Review Focus 1: every answer to a CertificateRequest
        // is logged with what was disclosed (never key material).
        logging::log_security(
            0,
            "tls-client",
            "client-auth",
            self.host_label(),
            if cert_der.is_some() {
                logging::LogOutcome::Success
            } else {
                logging::LogOutcome::Info
            },
            reason,
        );
        true
    }

    fn fail_client_auth(&mut self, detail: &str) -> bool {
        logging::log_security(
            0,
            "tls-client",
            "client-auth",
            self.host_label(),
            logging::LogOutcome::Failure,
            detail,
        );
        self.queue_fatal_alert(ALERT_INTERNAL_ERROR);
        self.state = TlsClientState::Error;
        false
    }

    fn host_label(&self) -> &str {
        core::str::from_utf8(&self.server_name[..self.server_name_len]).unwrap_or("unknown")
    }

    /// Parse the server's Certificate message and capture the leaf `SubjectPublicKeyInfo`.
    ///
    /// RFC 8446 §4.4.2 message body layout:
    ///   opaque `certificate_request_context`<0..2^8-1>;
    ///   `CertificateEntry` `certificate_list`<0..2^24-1>;
    /// where each `CertificateEntry` is:
    ///   opaque `cert_data`<1..2^24-1>;
    ///   Extension extensions<0..2^16-1>;
    ///
    /// We currently only consume the FIRST entry (the leaf certificate) and
    /// extract either an Ed25519 or an ECDSA-P256 `SubjectPublicKeyInfo`.
    /// Other SPKI algorithms (RSA, P-384, etc.) are rejected with
    /// `bad_certificate`.
    fn process_server_certificate(&mut self, body: &[u8]) {
        // ctx_len(1)
        if body.is_empty() {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        let ctx_len = body[0] as usize;
        let mut p = 1usize;
        if p + ctx_len > body.len() {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        p += ctx_len;
        // certificate_list length (3 bytes)
        if p + 3 > body.len() {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        let list_len =
            ((body[p] as usize) << 16) | ((body[p + 1] as usize) << 8) | (body[p + 2] as usize);
        p += 3;
        if p + list_len > body.len() {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        // First CertificateEntry: cert_data length (3 bytes) + cert_data
        if list_len < 3 {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        let cert_len =
            ((body[p] as usize) << 16) | ((body[p + 1] as usize) << 8) | (body[p + 2] as usize);
        p += 3;
        if cert_len == 0 || p + cert_len > body.len() {
            self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
            self.state = TlsClientState::Error;
            return;
        }
        let cert_der = &body[p..p + cert_len];

        // 2026-12-06: keep every CertificateEntry, not only the leaf — a
        // host with a CA trust anchor is authenticated by validating the
        // whole chain (`x509_chain.rs` via `server_pin`).  One slot more
        // than the validator accepts, so an over-long list is REFUSED there
        // rather than silently truncated here.  A malformed later entry
        // ends the list: the leaf-pin path never needed those bytes, and a
        // chain that lost its issuer fails validation on its own.
        let mut chain: [&[u8]; crate::kernel::server_pin::MAX_CHAIN_ENTRIES] =
            [&[]; crate::kernel::server_pin::MAX_CHAIN_ENTRIES];
        let mut chain_len = 0usize;
        {
            let list = &body[p - 3..p - 3 + list_len];
            let mut q = 0usize;
            while chain_len < chain.len() && q + 3 <= list.len() {
                let len = ((list[q] as usize) << 16)
                    | ((list[q + 1] as usize) << 8)
                    | (list[q + 2] as usize);
                q += 3;
                if len == 0 || q + len > list.len() {
                    break;
                }
                chain[chain_len] = &list[q..q + len];
                chain_len += 1;
                q += len;
                // Extension extensions<0..2^16-1>
                if q + 2 > list.len() {
                    break;
                }
                q += 2 + (((list[q] as usize) << 8) | (list[q + 1] as usize));
            }
        }

        if let Some(pk) = parse_mldsa65_spki(cert_der) {
            self.server_pubkey = ServerPubKey::MlDsa65(pk);
            logging::log_network(
                0,
                "tls",
                "server-certificate",
                "handshake",
                logging::LogOutcome::Info,
                "leaf-spki=mldsa65",
            );
        } else if !self.classical() {
            logging::log_network(
                0,
                "tls",
                "server-certificate",
                "handshake",
                logging::LogOutcome::Failure,
                "leaf-spki-not-mldsa65",
            );
            self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
            self.state = TlsClientState::Error;
            return;
        } else if let Some(pk) = parse_ed25519_spki(cert_der) {
            self.server_pubkey = ServerPubKey::Ed25519(pk);
            logging::log_network(
                0,
                "tls",
                "server-certificate",
                "handshake",
                logging::LogOutcome::Info,
                "leaf-spki=ed25519",
            );
        } else if let Some(pk) = parse_p256_spki(cert_der) {
            self.server_pubkey = ServerPubKey::P256(pk);
            logging::log_network(
                0,
                "tls",
                "server-certificate",
                "handshake",
                logging::LogOutcome::Info,
                "leaf-spki=ecdsa-p256",
            );
        } else if let Some((modulus, modulus_len, exponent)) = parse_rsa_spki(cert_der) {
            self.server_pubkey = ServerPubKey::Rsa {
                modulus,
                modulus_len,
                exponent,
            };
            logging::log_network(
                0,
                "tls",
                "server-certificate",
                "handshake",
                logging::LogOutcome::Info,
                "leaf-spki=rsa",
            );
        } else {
            logging::log_network(
                0,
                "tls",
                "server-certificate",
                "handshake",
                logging::LogOutcome::Failure,
                "leaf-spki-unsupported-or-malformed",
            );
            self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
            self.state = TlsClientState::Error;
            return;
        }

        // Server-cert pin verification.  The pin registry is keyed on
        // SNI host; the registry's strict/permissive mode is set at boot
        // from `security_config.hipaa_mode`.  Mismatch + strict-mode
        // unpinned cases both fail closed with `bad_certificate`.  We
        // pin against the SHA-256 of the leaf certificate DER — the
        // most conservative form (cert rotations require a pin update,
        // but no cert other than the exact pinned bytes is accepted).
        let host_bytes = &self.server_name[..self.server_name_len];
        let Ok(host) = core::str::from_utf8(host_bytes) else {
            // SNI was set with non-UTF-8 — already malformed; refuse.
            self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
            self.state = TlsClientState::Error;
            return;
        };
        let decision = match self.peer.as_ref() {
            Some(peer) => (peer.authenticate)(host, &chain[..chain_len]),
            None => crate::kernel::server_pin::verify_handshake_chain(host, &chain[..chain_len]),
        };
        match decision {
            crate::kernel::server_pin::PinDecision::Allow => {
                self.server_pinned = true;
                logging::log_network(
                    0,
                    "tls",
                    "server-pin-match",
                    host,
                    logging::LogOutcome::Success,
                    "pinned-leaf-or-spki",
                );
            }
            crate::kernel::server_pin::PinDecision::DenyMismatch => {
                logging::log_network(
                    0,
                    "tls",
                    "server-pin-mismatch",
                    host,
                    logging::LogOutcome::Denied,
                    "leaf-or-spki-hash-mismatch",
                );
                self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                self.state = TlsClientState::Error;
            }
            crate::kernel::server_pin::PinDecision::DenyUnpinnedStrict => {
                logging::log_network(
                    0,
                    "tls",
                    "server-pin-strict-unpinned",
                    host,
                    logging::LogOutcome::Denied,
                    "no-pin-entry-strict-mode",
                );
                self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                self.state = TlsClientState::Error;
            }
            crate::kernel::server_pin::PinDecision::AllowUnpinnedPermissive => {
                logging::log_network(
                    0,
                    "tls",
                    "server-pin-permissive-unpinned",
                    host,
                    logging::LogOutcome::Info,
                    "no-pin-entry-non-strict-mode",
                );
            }
            // 2026-12-06: the host has a CA trust anchor and no leaf pin.
            // A validated chain authenticates the server exactly as a pin
            // match does (`server_pinned` gates the client certificate and
            // the identity scheme below); a refused chain is fatal in every
            // mode.
            crate::kernel::server_pin::PinDecision::AllowChain => {
                self.server_pinned = true;
                logging::log_network(
                    0,
                    "tls",
                    "server-chain-valid",
                    host,
                    logging::LogOutcome::Success,
                    "chain-to-trust-anchor",
                );
            }
            crate::kernel::server_pin::PinDecision::DenyChain(reason) => {
                logging::log_network(
                    0,
                    "tls",
                    "server-chain-invalid",
                    host,
                    logging::LogOutcome::Denied,
                    reason,
                );
                self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                self.state = TlsClientState::Error;
            }
            // 2026-12-12: a certificate of the chain is on the operator's
            // revocation list.  Fatal in every mode; RFC 8446 section 6.2
            // names the alert.
            crate::kernel::server_pin::PinDecision::DenyRevoked => {
                logging::log_network(
                    0,
                    "tls",
                    "server-cert-revoked",
                    host,
                    logging::LogOutcome::Denied,
                    "operator-revocation-list",
                );
                self.queue_fatal_alert(ALERT_CERTIFICATE_REVOKED);
                self.state = TlsClientState::Error;
            }
        }
    }

    /// Verify the server's `CertificateVerify` signature.
    ///
    /// RFC 8446 §4.4.3 body layout:
    ///   `SignatureScheme` algorithm;     // 2 bytes
    ///   opaque signature<0..2^16-1>;
    ///
    /// The signed content is:
    ///   64 spaces || "TLS 1.3, server `CertificateVerify`" || 0x00 ||
    ///   `transcript_hash(through` Certificate)
    ///
    /// We support two signature schemes:
    ///   - Ed25519 (0x0807): pure signature over the signed-content blob.
    ///   - `ecdsa_secp256r1_sha256` (0x0403): DER-encoded ECDSA where the
    ///     verifier hashes the signed-content blob with SHA-256 internally.
    ///
    /// The wire `scheme` MUST match the public-key type carried in the leaf
    /// certificate; a mismatch is a fatal `decrypt_error`.
    ///
    /// `tail_len` is the number of bytes in the current `inner` block from
    /// the start of the CV message header onward; we use it to roll back the
    /// transcript hash to "as of end of Certificate".
    ///
    /// TODO(test): a host-side round-trip test for the P-256 path would mint
    /// an ephemeral P-256 keypair, build a synthetic SPKI, drive
    /// `process_server_certificate` with that DER, sign the RFC 8446 §4.4.3
    /// signed-content blob, and feed the DER signature into
    /// `process_server_cert_verify`. The session struct's fields are private
    /// today, so this requires either a `#[cfg(test)]` accessor or a small
    /// pub helper — left as follow-up so we don't leak handshake state.
    fn process_server_cert_verify(&mut self, body: &[u8], tail_len: usize) {
        // Snapshot the leaf pubkey first so we can match its discriminant.
        let pubkey = match self.server_pubkey {
            ServerPubKey::None => {
                // CV before Certificate.
                self.queue_fatal_alert(ALERT_DECODE_ERROR);
                self.state = TlsClientState::Error;
                return;
            }
            other => other,
        };
        if body.len() < 4 {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        let scheme = [body[0], body[1]];
        let sig_len = u16::from_be_bytes([body[2], body[3]]) as usize;
        if body.len() < 4 + sig_len {
            self.queue_fatal_alert(ALERT_DECODE_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        let sig_bytes = &body[4..4 + sig_len];

        // Cross-check: scheme must match the leaf-cert public-key type.
        // A server presenting an Ed25519 cert with an ECDSA signature (or
        // vice versa) is signalling cipher confusion / downgrade — bail.
        let scheme_matches_pubkey = cv_scheme_allowed(&pubkey, scheme);
        if !scheme_matches_pubkey {
            logging::log_network(
                0,
                "tls",
                "server-cert-verify",
                "handshake",
                logging::LogOutcome::Failure,
                "scheme-pubkey-mismatch-or-unsupported",
            );
            self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
            self.state = TlsClientState::Error;
            return;
        }

        // Build the signed-content blob (RFC 8446 §4.4.3).
        let transcript_hash = self.transcript.hash_without_tail(tail_len);
        let mut signed = Vec::new();
        if signed.try_reserve_exact(64 + 33 + 1 + 32).is_err() {
            self.queue_fatal_alert(ALERT_INTERNAL_ERROR);
            self.state = TlsClientState::Error;
            return;
        }
        // 64 spaces of padding (0x20).
        signed.extend(core::iter::repeat_n(0x20, 64));
        signed.extend_from_slice(b"TLS 1.3, server CertificateVerify");
        signed.push(0x00);
        signed.extend_from_slice(&transcript_hash);

        let verified_label: &str = match pubkey {
            ServerPubKey::MlDsa65(pk_bytes) => {
                if sig_len != crate::kernel::pqc_sig::MLDSA65_SIG_BYTES {
                    self.queue_fatal_alert(ALERT_DECODE_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                let mut fixed = [0u8; crate::kernel::pqc_sig::MLDSA65_SIG_BYTES];
                fixed.copy_from_slice(sig_bytes);
                if !crate::kernel::pqc_sig::verify_mldsa65(&pk_bytes, &signed, &fixed) {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "cert-verify-failed-mldsa65",
                    );
                    self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                "cert-verified-mldsa65"
            }
            ServerPubKey::Ed25519(pk_bytes) => {
                if sig_len != 64 {
                    self.queue_fatal_alert(ALERT_DECODE_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                let mut fixed = [0u8; 64];
                fixed.copy_from_slice(sig_bytes);
                let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&pk_bytes) else {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "ed25519-pubkey-decode-failed",
                    );
                    self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                    self.state = TlsClientState::Error;
                    return;
                };
                let sig = ed25519_dalek::Signature::from_bytes(&fixed);
                // verify_strict rejects malleable / non-canonical signatures.
                if vk.verify_strict(&signed, &sig).is_err() {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "cert-verify-failed",
                    );
                    self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                "cert-verified-ed25519"
            }
            ServerPubKey::P256(pk_bytes) => {
                use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};

                // ECDSA signatures on the wire are DER-encoded
                // (RFC 8446 §4.2.3). Length is variable; cap at a sane
                // upper bound to refuse obvious garbage early.
                if sig_len == 0 || sig_len > MAX_ECDSA_DER_SIG_LEN {
                    self.queue_fatal_alert(ALERT_DECODE_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                let Ok(vk) = VerifyingKey::from_sec1_bytes(&pk_bytes) else {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "p256-pubkey-decode-failed",
                    );
                    self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                    self.state = TlsClientState::Error;
                    return;
                };
                let Ok(sig) = Signature::from_der(sig_bytes) else {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "p256-sig-der-decode-failed",
                    );
                    self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                };
                // p256 0.14's `Verifier` impl on `VerifyingKey` for the
                // concrete `Signature` type hashes `signed` with SHA-256
                // internally — exactly what RFC 8446 §4.4.3 requires for
                // ecdsa_secp256r1_sha256.
                if vk.verify(&signed, &sig).is_err() {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "cert-verify-failed",
                    );
                    self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
                    self.state = TlsClientState::Error;
                    return;
                }
                "cert-verified-p256"
            }
            ServerPubKey::Rsa {
                modulus,
                modulus_len,
                exponent,
            } => {
                if modulus_len == 0 || modulus_len > modulus.len() {
                    self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                    self.state = TlsClientState::Error;
                    return;
                }
                let vk = rsa::BoxedUint::from_be_slice(
                    &modulus[..modulus_len],
                    (modulus_len * 8) as u32,
                )
                .ok()
                .and_then(|n| {
                    rsa::BoxedUint::from_be_slice(&exponent.to_be_bytes(), 32)
                        .ok()
                        .and_then(|e| rsa::PublicKey::new(n, e).ok())
                });
                let Some(vk) = vk else {
                    logging::log_network(
                        0,
                        "tls",
                        "server-cert-verify",
                        "handshake",
                        logging::LogOutcome::Failure,
                        "rsa-pubkey-invalid",
                    );
                    self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
                    self.state = TlsClientState::Error;
                    return;
                };

                // PSS only — cv_scheme_allowed() refused 0x0401 above (KEYS-1).
                {
                    use rsa::pss::{
                        Signature as RsaPssSignature, VerifyingKey as RsaPssVerifyingKey,
                    };
                    use rsa::signature::Verifier;

                    let verifying_key = RsaPssVerifyingKey::<sha2_11::Sha256>::new(vk);
                    let Ok(sig) = RsaPssSignature::try_from(sig_bytes) else {
                        logging::log_network(
                            0,
                            "tls",
                            "server-cert-verify",
                            "handshake",
                            logging::LogOutcome::Failure,
                            "rsa-pss-sig-decode-failed",
                        );
                        self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
                        self.state = TlsClientState::Error;
                        return;
                    };
                    if verifying_key.verify(&signed, &sig).is_err() {
                        logging::log_network(
                            0,
                            "tls",
                            "server-cert-verify",
                            "handshake",
                            logging::LogOutcome::Failure,
                            "cert-verify-failed",
                        );
                        self.queue_fatal_alert(ALERT_DECRYPT_ERROR);
                        self.state = TlsClientState::Error;
                        return;
                    }
                }

                "cert-verified-rsa"
            }
            ServerPubKey::None => unreachable!("guarded above"),
        };

        // Capture the snapshot for later auditing if useful; primarily a
        // signal to the Finished path that CV was verified.
        self.cv_transcript_snapshot
            .copy_from_slice(&transcript_hash);
        self.cv_transcript_snapshot_set = true;

        // Stash which key type verified for the post-handshake audit log.
        self.cv_verified_kind = match pubkey {
            ServerPubKey::Ed25519(_) => CvVerifiedKind::Ed25519,
            ServerPubKey::P256(_) => CvVerifiedKind::P256,
            ServerPubKey::MlDsa65(_) => CvVerifiedKind::MlDsa65,
            ServerPubKey::Rsa { .. } => CvVerifiedKind::Rsa,
            ServerPubKey::None => CvVerifiedKind::None,
        };

        logging::log_network(
            0,
            "tls",
            "server-cert-verify",
            "handshake",
            logging::LogOutcome::Success,
            verified_label,
        );
    }

    fn process_server_finished(&mut self, verify_data: &[u8], _full_inner: &[u8]) {
        // SECURITY (RFC 8446 §4.4): a certificate-based (non-PSK) TLS 1.3 client
        // MUST receive and cryptographically verify the server's
        // CertificateVerify before the handshake may complete.  The server
        // Finished MAC is keyed by the ECDHE-derived handshake secret, so it
        // proves only that the peer completed the key exchange — NOT that it
        // holds the private key bound to the pinned/authenticated certificate.
        // Without this gate a network MITM can complete X25519, OMIT the
        // Certificate + CertificateVerify messages, send a valid Finished, and
        // reach `Established` with `server_pubkey == None` and the server-cert
        // pin check (`process_server_certificate`) never run — defeating
        // certificate authentication AND pinning on every outbound channel
        // (LLM/cloud, FHIR/HL7, gRPC, webhooks), all of which carry PHI.
        // This client never negotiates PSK/resumption, so CertificateVerify is
        // mandatory.  `cv_transcript_snapshot_set` is set true ONLY after the
        // CV signature verifies (see `process_server_cert_verify`, every
        // failure path errors out first), so it is the authoritative
        // "server proved possession of the pinned key" signal.
        if !self.cv_transcript_snapshot_set {
            crate::drivers::uart::Uart::new().write_line(
                "tls: server Finished without verified CertificateVerify — refusing handshake",
            );
            logging::log_network(
                0,
                "tls",
                "server-finished",
                "handshake",
                logging::LogOutcome::Denied,
                "no-certificate-verify-proof-of-possession",
            );
            self.queue_fatal_alert(ALERT_BAD_CERTIFICATE);
            self.state = TlsClientState::Error;
            return;
        }

        // Verify ServerFinished HMAC
        //   verify_data = HMAC-SHA256(server_finished_key, transcript_hash)
        //   server_finished_key = HKDF-Expand-Label(server_hs_ts, "finished", "", 32)
        let server_finished_key = hkdf_expand_label(&self.private_key_bytes, b"finished", b"", 32);
        let server_finished_msg_len = 4 + verify_data.len();
        let expected = hmac_sha256(
            &server_finished_key,
            &self.transcript.hash_without_tail(server_finished_msg_len),
        );
        // Exact length and a constant-time compare (finding 7, 2026-12-12):
        // before, a longer verify_data passed on its first 32 bytes and the
        // compare was a variable-time slice `!=`.
        if verify_data.len() != 32 {
            crate::drivers::uart::Uart::new().write_line("tls: server Finished wrong length");
            self.fail(ALERT_DECODE_ERROR);
            return;
        }
        let diff = verify_data
            .iter()
            .zip(expected.iter())
            .fold(0u8, |d, (a, b)| d | (a ^ b));
        if core::hint::black_box(diff) != 0 {
            crate::drivers::uart::Uart::new()
                .write_line("tls: server Finished verify_data mismatch");
            self.state = TlsClientState::Error;
            return;
        }

        // Derive application traffic keys BEFORE sending our Finished
        // (transcript must include server Finished)
        let transcript_hash_full = self.transcript.hash();
        self.derive_app_keys(&transcript_hash_full);

        // Client authentication (Plan D Task 1, 2026-11-26): answer a
        // CertificateRequest with Certificate [+ CertificateVerify] BEFORE
        // Finished.  The app keys above already used H(.. server Finished);
        // the client Finished below covers the extended transcript
        // (RFC 8446 §4.4.1/§4.4.4).  `cert_request` is never set in QUIC
        // mode.  No request → transcript and flight exactly as before.
        let finished_transcript = match self.cert_request.take() {
            Some(req) => {
                if !self.send_client_auth_flight(&req) {
                    return;
                }
                self.transcript.hash()
            }
            None => transcript_hash_full,
        };

        // Send ClientFinished
        let client_finished_key = hkdf_expand_label(&self.public_key_bytes, b"finished", b"", 32);
        let client_verify = hmac_sha256(&client_finished_key, &finished_transcript);
        let mut finished_msg = [0u8; 4 + 32];
        finished_msg[0] = HS_FINISHED;
        finished_msg[1] = 0;
        finished_msg[2] = 0;
        finished_msg[3] = 32;
        finished_msg[4..].copy_from_slice(&client_verify);

        // Wrap ClientFinished as encrypted HS record
        if self.quic.is_some() {
            if self.quic_peer_params().is_none() {
                self.quic_fail(ALERT_MISSING_EXTENSION);
                return;
            }
            self.emit_handshake(QuicLevel::Handshake, &finished_msg);
        } else if let Some(enc_finished) = self.encrypt_hs(&finished_msg) {
            self.tx_buf.extend_from_slice(&enc_finished);
        } else {
            logging::log_network(
                0,
                "tls",
                "client-finished",
                "handshake",
                logging::LogOutcome::Failure,
                "aead-encrypt-failed",
            );
            self.state = TlsClientState::Error;
            return;
        }

        // Zeroize ephemeral key material
        zeroize_slice(&mut self.private_key_bytes);
        zeroize_slice(&mut self.public_key_bytes);
        zeroize_slice(&mut self.p256_private_key_bytes);
        zeroize_slice(&mut self.shared_secret);
        zeroize_slice(&mut self.hs_secret);
        #[cfg(feature = "tls-pqc")]
        {
            self.pq = None;
        }
        self.hs_keys = TrafficKeys::zero();

        self.state = TlsClientState::Established;
        self.handshake_ok = true;

        // SOC2 / HIPAA audit: log that an outbound TLS 1.3 channel was established
        let sn = &self.server_name[..self.server_name_len];
        let host = core::str::from_utf8(sn).unwrap_or("unknown");
        let cipher_name = match self.chosen_cipher {
            CipherSuite::Aes128Gcm => "aes128gcm",
            CipherSuite::ChaCha20Poly1305 => "chacha20poly1305",
        };
        let mut detail_buf = [0u8; 64];
        // PQC-3: the label carries the negotiated group (the old constant
        // also mislabelled P-256-after-HRR sessions as x25519).
        let prefix: &[u8] = match (self.quic.is_some(), self.negotiated_group) {
            (false, NAMED_GROUP_X25519MLKEM768) => b"tls13:x25519mlkem768:",
            (false, NAMED_GROUP_SECP256R1) => b"tls13:p256:",
            (false, _) => b"tls13:x25519:",
            (true, NAMED_GROUP_X25519MLKEM768) => b"quic:x25519mlkem768:",
            (true, NAMED_GROUP_SECP256R1) => b"quic:p256:",
            (true, _) => b"quic:x25519:",
        };
        let cn = cipher_name.as_bytes();
        // Reflect cert-verify outcome in the audit string. We only reach here
        // (Established) if Finished MAC matched; if CV was also verified the
        // session is fully authenticated. Otherwise (no Certificate or no
        // CertificateVerify message arrived) we mark it as unauthenticated
        // — though in practice the state machine will already have errored
        // out via process_server_cert_verify if CV was sent and bad.
        let suffix: &[u8] = match (self.cv_transcript_snapshot_set, self.cv_verified_kind) {
            (true, CvVerifiedKind::Ed25519) => b":cert-verified-ed25519",
            (true, CvVerifiedKind::P256) => b":cert-verified-p256",
            (true, CvVerifiedKind::MlDsa65) => b":cert-verified-mldsa65",
            (true, CvVerifiedKind::Rsa) => b":cert-verified-rsa",
            _ => b":cert-not-verified",
        };
        let mut dlen = 0;
        for &b in prefix.iter().chain(cn).chain(suffix.iter()) {
            if dlen < detail_buf.len() {
                detail_buf[dlen] = b;
                dlen += 1;
            }
        }
        let detail = core::str::from_utf8(&detail_buf[..dlen]).unwrap_or("tls13");
        logging::log_security(
            0,
            "tls-client",
            "handshake-complete",
            host,
            logging::LogOutcome::Success,
            detail,
        );
    }

    // ── Key derivation ────────────────────────────────────────────────────

    fn derive_handshake_keys(&mut self, transcript_hash: &[u8; 32]) {
        let zeros_32 = [0u8; 32];
        let empty_hash = sha256_empty();

        // early_secret = HKDF-Extract(0x00..., PSK=0x00...)
        let early_secret = hkdf_extract(&zeros_32, &zeros_32);
        // derived = HKDF-Expand-Label(early_secret, "derived", SHA256(""), 32)
        let derived = hkdf_expand_label(&early_secret, b"derived", &empty_hash, 32);
        // handshake_secret = HKDF-Extract(derived, ECDHE)
        let hs_secret = hkdf_extract(&derived, &self.shared_secret[..self.shared_secret_len]);

        // Traffic secrets
        let client_hs_ts = hkdf_expand_label(&hs_secret, b"c hs traffic", transcript_hash, 32);
        let server_hs_ts = hkdf_expand_label(&hs_secret, b"s hs traffic", transcript_hash, 32);

        let key_len = cipher_key_len(self.chosen_cipher);
        // Derive write key+IV from client_hs_ts (we write; server reads)
        self.hs_keys.write_key = derive_traffic_key(&client_hs_ts, key_len);
        self.hs_keys.write_iv = derive_traffic_iv(&client_hs_ts);
        // Derive read key+IV from server_hs_ts (server writes; we read)
        self.hs_keys.read_key = derive_traffic_key(&server_hs_ts, key_len);
        self.hs_keys.read_iv = derive_traffic_iv(&server_hs_ts);
        self.hs_keys.write_seq = 0;
        self.hs_keys.read_seq = 0;

        if let Some(q) = self.quic.as_mut() {
            q.hs_secrets = Some((client_hs_ts, server_hs_ts));
        }
        // Preserve the handshake traffic secrets for Finished verification/generation.
        self.private_key_bytes = server_hs_ts;
        self.public_key_bytes = client_hs_ts;

        // Keep hs_secret for derive_app_keys; the IKM is no longer needed.
        self.hs_secret = hs_secret;
        zeroize_slice(&mut self.shared_secret);
        self.shared_secret_len = 0;
    }

    fn derive_app_keys(&mut self, transcript_hash: &[u8; 32]) {
        let zeros_32 = [0u8; 32];
        let empty_hash = sha256_empty();

        let hs_secret = self.hs_secret;

        // derived = HKDF-Expand-Label(hs_secret, "derived", SHA256(""), 32)
        let derived2 = hkdf_expand_label(&hs_secret, b"derived", &empty_hash, 32);
        // master_secret = HKDF-Extract(derived2, 0x00...)
        let master = hkdf_extract(&derived2, &zeros_32);

        let client_app_ts = hkdf_expand_label(&master, b"c ap traffic", transcript_hash, 32);
        let server_app_ts = hkdf_expand_label(&master, b"s ap traffic", transcript_hash, 32);

        if let Some(q) = self.quic.as_mut() {
            q.app_secrets = Some((client_app_ts, server_app_ts));
        }
        self.client_app_ts = client_app_ts;
        self.server_app_ts = server_app_ts;
        let key_len = cipher_key_len(self.chosen_cipher);
        self.app_keys.write_key = derive_traffic_key(&client_app_ts, key_len);
        self.app_keys.write_iv = derive_traffic_iv(&client_app_ts);
        self.app_keys.read_key = derive_traffic_key(&server_app_ts, key_len);
        self.app_keys.read_iv = derive_traffic_iv(&server_app_ts);
        self.app_keys.write_seq = 0;
        self.app_keys.read_seq = 0;
    }

    // ── Encryption / Decryption ───────────────────────────────────────────

    fn encrypt_hs(&mut self, plaintext: &[u8]) -> Option<Vec<u8>> {
        // Inner content type for handshake = 0x16
        encrypt_tls_record(
            self.chosen_cipher,
            &self.hs_keys.write_key,
            &self.hs_keys.write_iv,
            &mut self.hs_keys.write_seq,
            plaintext,
            TLS_REC_HANDSHAKE,
        )
    }

    fn decrypt_hs(&mut self, ciphertext: &[u8]) -> Option<Vec<u8>> {
        decrypt_tls_record(
            self.chosen_cipher,
            &self.hs_keys.read_key,
            &self.hs_keys.read_iv,
            &mut self.hs_keys.read_seq,
            ciphertext,
        )
    }

    fn encrypt_app_data(&mut self, plaintext: &[u8]) -> Option<Vec<u8>> {
        encrypt_tls_record(
            self.chosen_cipher,
            &self.app_keys.write_key,
            &self.app_keys.write_iv,
            &mut self.app_keys.write_seq,
            plaintext,
            TLS_REC_APPDATA,
        )
    }

    fn decrypt_app(&mut self, ciphertext: &[u8]) -> Option<Vec<u8>> {
        decrypt_tls_record(
            self.chosen_cipher,
            &self.app_keys.read_key,
            &self.app_keys.read_iv,
            &mut self.app_keys.read_seq,
            ciphertext,
        )
    }

    // ── ClientHello builder ───────────────────────────────────────────────

    /// GREASE value for slot `i` derived from a per-handshake random base
    /// (RFC 8701: 0x0A0A..0xFAFA; the four slots stride by 3/7/11 so they
    /// land on distinct values).  Servers MUST ignore GREASE — it exists
    /// purely so the `ClientHello` fingerprint varies per handshake and is
    /// not a static "this is `NexusAI` OS" JA3/JA4 signature (hide-agent-
    /// behavior work, 2026-09-11).
    fn grease_pair(base: u8, stride: u8) -> [u8; 2] {
        let nibble = (base.wrapping_add(stride)) & 0x0F;
        let b = 0x0A | (nibble << 4);
        [b, b]
    }

    fn build_client_hello(&self, random: &[u8; 32], session_id: &[u8; 32]) -> Vec<u8> {
        self.build_client_hello_ex(random, session_id, None, EchHelloMode::Grease)
    }

    /// Full builder: `sni` overrides the session `server_name` (`ClientHelloOuter`
    /// uses the `ECHConfig` `public_name`), `mode` selects the
    /// `encrypted_client_hello` variant (RFC 9849).
    // 2026-10-29 (IEC 62304 §5.5.2): `EchHelloMode` is a borrowed-view
    // selector enum; the by-value `match` dispatch is the idiomatic form and
    // the view is cheaper to move than to reborrow.
    #[allow(clippy::needless_pass_by_value)]
    fn build_client_hello_ex(
        &self,
        random: &[u8; 32],
        session_id: &[u8; 32],
        sni: Option<&[u8]>,
        mode: EchHelloMode,
    ) -> Vec<u8> {
        let mut grease_seed = [0u8; 1];
        rng::getrandom(&mut grease_seed);
        let gbase = grease_seed[0];
        let grease_cipher = Self::grease_pair(gbase, 0);
        let grease_group = Self::grease_pair(gbase, 3);
        let grease_ext = Self::grease_pair(gbase, 7);
        // The key_share GREASE entry MUST reuse the supported_groups GREASE
        // value: RFC 8446 forbids key_share entries for groups not listed
        // in supported_groups, and strict servers (OpenSSL 4.0.2,
        // extract_keyshares) FATAL the handshake on a mismatch — lenient
        // stacks let the stride-11 variant slide (board-debug 2026-09-11).
        let grease_ks = grease_group;

        let mut exts: Vec<u8> = Vec::new();

        // GREASE extension first (Chrome ordering), 4 bytes of random data.
        let mut grease_payload = [0u8; 4];
        rng::getrandom(&mut grease_payload);
        push_ext(&mut exts, u16::from_be_bytes(grease_ext), &grease_payload);

        // extension: server_name (SNI) — first among real extensions, as
        // mainstream clients emit it.
        let sn: &[u8] = sni.unwrap_or(&self.server_name[..self.server_name_len]);
        if !sn.is_empty() {
            let mut sni_list: Vec<u8> = Vec::new();
            sni_list.push(0x00); // host_name type
            let nl = sn.len() as u16;
            sni_list.extend_from_slice(&nl.to_be_bytes());
            sni_list.extend_from_slice(sn);
            let list_len = sni_list.len() as u16;
            let mut sni_ext: Vec<u8> = Vec::new();
            sni_ext.extend_from_slice(&list_len.to_be_bytes());
            sni_ext.extend_from_slice(&sni_list);
            push_ext(&mut exts, EXT_SERVER_NAME, &sni_ext);
        }

        // extension: extended_master_secret (empty — RFC 7627, required by many enterprise servers)
        push_ext(&mut exts, 0x0017, &[]);

        // extension: renegotiation_info (empty renegotiated_connection — RFC 5746)
        push_ext(&mut exts, 0xFF01, &[0x00]);

        // extension: supported_groups = GREASE, x25519, P-256.
        // Deliberately honest past GREASE: only groups we can actually key-
        // share for.  Advertising P-384/x448 without the ECDH to back them
        // would turn a tolerated HelloRetryRequest into a handshake failure.
        // PQC-3 (2026-10-10): X25519MLKEM768 (RFC 10024) first, as browsers
        // and OpenSSL >= 3.5 do; its share is in key_share below.
        let mut groups: Vec<u8> = Vec::new();
        groups.extend_from_slice(&grease_group);
        #[cfg(feature = "tls-pqc")]
        groups.extend_from_slice(&NAMED_GROUP_X25519MLKEM768);
        if self.classical() {
            groups.extend_from_slice(&NAMED_GROUP_X25519);
            groups.extend_from_slice(&NAMED_GROUP_SECP256R1);
        }
        let mut sg: Vec<u8> = (groups.len() as u16).to_be_bytes().to_vec();
        sg.extend_from_slice(&groups);
        push_ext(&mut exts, EXT_SUPPORTED_GROUPS, &sg);

        // extension: ec_point_formats = uncompressed (inert under TLS 1.3;
        // mainstream 1.3 clients still send it — its absence is a tell).
        push_ext(&mut exts, 0x000B, &[0x01, 0x00]);

        // extension: session_ticket (empty — no cached ticket, signals TLS 1.2 compat)
        push_ext(&mut exts, 0x0023, &[]);

        // extension: ALPN (required by many Azure endpoints)
        // Advertise only HTTP/1.1 because this client does not implement
        // HTTP/2 framing/preface after the TLS handshake.
        // ProtocolName uses a 1-byte length prefix (RFC 7301).
        let alpn: Vec<u8> = if self.quic.is_some() {
            // HTTP/3 only (RFC 9114 §3.1); QUIC requires ALPN (RFC 9001 §8.1).
            alloc::vec![0x02, b'h', b'3']
        } else {
            let mut v = alloc::vec![0x08]; // "http/1.1" (len=8)
            v.extend_from_slice(b"http/1.1");
            v
        };
        if let Some(q) = self.quic.as_ref() {
            push_ext(&mut exts, EXT_QUIC_TRANSPORT_PARAMS, &q.local_params);
        }
        if self.peer.as_ref().is_none_or(|p| p.alpn_http) {
            let alpn_list_len = alpn.len() as u16;
            let mut alpn_ext: Vec<u8> = Vec::new();
            alpn_ext.extend_from_slice(&alpn_list_len.to_be_bytes());
            alpn_ext.extend_from_slice(&alpn);
            push_ext(&mut exts, EXT_ALPN, &alpn_ext);
        }

        // extension: signature_algorithms — exactly the schemes our
        // CertificateVerify path verifies (tls_cv_verify.rs): ECDSA P-256
        // SHA-256, RSA-PSS SHA-256, RSA PKCS#1 SHA-256 (cert sigs only),
        // and Ed25519.  Ed25519 was added 2026-09-11: the verifier accepted
        // Ed25519 leaves but the old list never advertised 0x0807, so
        // Ed25519-only servers could never complete a handshake.  (The old
        // trailing 0x0404 entry claimed rsa_pss_rsae_sha384 but encoded
        // rsa_pkcs1_sha384; dropped — we cannot verify SHA-384 anything.)
        let mut schemes = Vec::new();
        schemes.extend_from_slice(&SIG_SCHEME_MLDSA65);
        if self.classical() {
            schemes.extend_from_slice(&SIG_ALG_ECDSA_P256);
            schemes.extend_from_slice(&SIG_ALG_RSA_PSS_SHA256);
            schemes.extend_from_slice(&SIG_ALG_RSA_PKCS1_SHA256);
            schemes.extend_from_slice(&SIG_SCHEME_ED25519);
        }
        let mut sa: Vec<u8> = (schemes.len() as u16).to_be_bytes().to_vec();
        sa.extend_from_slice(&schemes);
        push_ext(&mut exts, EXT_SIG_ALGS, &sa);

        // extension: key_share = GREASE dummy entry + our real shares
        // (Chrome sends a 1-byte GREASE key first; servers ignore it).
        // PQC-3: in X25519 mode the X25519MLKEM768 share (ek ‖ pk, 1216 B)
        // precedes the X25519 share so an RFC 10024 server picks the hybrid
        // and a classical one still finds X25519; after HRR only P-256.
        let mut entries: Vec<u8> = Vec::new();
        entries.extend_from_slice(&grease_ks);
        entries.extend_from_slice(&1u16.to_be_bytes());
        entries.push(0x00);
        let mut push_share = |group: &[u8; 2], key: &[u8]| {
            entries.extend_from_slice(group);
            entries.extend_from_slice(&(key.len() as u16).to_be_bytes());
            entries.extend_from_slice(key);
        };
        match self.client_key_share_group {
            NAMED_GROUP_SECP256R1 => {
                push_share(&NAMED_GROUP_SECP256R1, &self.p256_public_key_bytes[..]);
            }
            _ => {
                #[cfg(feature = "tls-pqc")]
                if let Some(pq) = self.pq.as_ref() {
                    let hybrid =
                        crate::kernel::tls_pqc::client_share(pq.ek_bytes(), &self.public_key_bytes);
                    push_share(&NAMED_GROUP_X25519MLKEM768, &hybrid[..]);
                }
                if self.classical() {
                    push_share(&NAMED_GROUP_X25519, &self.public_key_bytes[..]);
                }
            }
        }
        let mut ks: Vec<u8> = (entries.len() as u16).to_be_bytes().to_vec();
        ks.extend_from_slice(&entries);
        push_ext(&mut exts, EXT_KEY_SHARE, &ks);

        // extension: supported_versions = TLS 1.3
        let sv: &[u8] = &[0x02, 0x03, 0x04]; // versions_len=2, TLS_13
        push_ext(&mut exts, EXT_SUPPORTED_VERSIONS, sv);

        // extension: encrypted_client_hello — variant selected by `mode`.
        match mode {
            EchHelloMode::Grease => {
                // GREASE ECH (RFC 8701 / RFC 9849 §6.2 shape, 2026-09-11):
                // no ECHConfig for this peer, so — exactly like mainstream
                // browsers in that situation — emit a correctly-shaped but
                // fake extension.  Servers without a matching config_id
                // MUST ignore it; "no ECH extension at all" is itself a
                // fingerprint tell.  NOT real ECH: SNI remains plaintext.
                let mut ech_ext: Vec<u8> = Vec::new();
                ech_ext.push(0x00); // ECHClientHello type: outer
                ech_ext.extend_from_slice(&[0x00, 0x01]); // kdf_id: HKDF-SHA256
                ech_ext.extend_from_slice(&[0x00, 0x01]); // aead_id: AES-128-GCM
                let mut ech_rand = [0u8; 1 + 32 + 64];
                rng::getrandom(&mut ech_rand);
                ech_ext.push(ech_rand[0]); // config_id (random)
                ech_ext.extend_from_slice(&32u16.to_be_bytes()); // enc len
                ech_ext.extend_from_slice(&ech_rand[1..33]); // enc (random)
                ech_ext.extend_from_slice(&64u16.to_be_bytes()); // payload len
                ech_ext.extend_from_slice(&ech_rand[33..]); // payload (random)
                push_ext(&mut exts, 0xFE0D, &ech_ext);
            }
            EchHelloMode::Inner => {
                // RFC 9849 §5: the inner-variant extension carries ONLY the
                // ECHClientHelloType discriminant byte (0x01 = inner) — the
                // variant body is Empty, but the type byte is always
                // present.  (Interop debug 2026-09-12: an elen=0 inner
                // extension trips OpenSSL's "elen == 0 → bad extension"
                // fatal in ossl_ech_helper_get_ch_offsets; byte-diffed
                // against a reference openssl s_client inner CH to pin
                // this down.)
                push_ext(&mut exts, 0xFE0D, &[0x01]);
            }
            EchHelloMode::Outer {
                config_id,
                enc,
                payload_len,
            } => {
                // RFC 9849 §6.1.1: outer variant with the REAL HPKE enc and
                // a zeroed payload placeholder — sealed ciphertext is
                // patched over the zeros after this body is serialized
                // (lengths are unchanged, so no re-framing is needed).
                let mut ech_ext: Vec<u8> = Vec::new();
                ech_ext.push(0x00); // ECHClientHello type: outer
                ech_ext.extend_from_slice(&[0x00, 0x01]); // kdf_id: HKDF-SHA256
                ech_ext.extend_from_slice(&[0x00, 0x01]); // aead_id: AES-128-GCM
                ech_ext.push(config_id);
                ech_ext.extend_from_slice(&(enc.len() as u16).to_be_bytes());
                ech_ext.extend_from_slice(enc);
                ech_ext.extend_from_slice(&(payload_len as u16).to_be_bytes());
                ech_ext.resize(ech_ext.len() + payload_len, 0u8);
                push_ext(&mut exts, 0xFE0D, &ech_ext);
            }
        }

        // Build ClientHello body
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(&LEGACY_VER); // legacy_version
        body.extend_from_slice(random); // random
                                        // legacy_session_id: 32 random bytes (TLS 1.3 middlebox compatibility mode, RFC 8446 §D.4)
        if self.quic.is_some() {
            // RFC 9001 §8.4: no middlebox compatibility mode over QUIC.
            body.push(0x00);
        } else {
            body.push(0x20); // session_id_length = 32
            body.extend_from_slice(session_id);
        }
        // Cipher suites: GREASE + our two real TLS 1.3 suites + four common
        // TLS 1.2 ECDHE suites.  The 1.2 entries are INERT — the
        // supported_versions extension above pins the negotiation to 1.3,
        // so they can never be selected — but their presence makes the
        // cipher-list fingerprint look like an ordinary mainstream client
        // instead of a 2-suite custom stack.
        let suites: &[u8] = &[
            grease_cipher[0],
            grease_cipher[1],
            CS_AES_128_GCM[0],
            CS_AES_128_GCM[1],
            CS_CHACHA20_POLY[0],
            CS_CHACHA20_POLY[1],
            0xC0,
            0x2F, // TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
            0xC0,
            0x2B, // TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
            0xC0,
            0x30, // TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
            0xC0,
            0x2C, // TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        ];
        body.extend_from_slice(&(suites.len() as u16).to_be_bytes());
        body.extend_from_slice(suites);
        body.extend_from_slice(&[0x01, 0x00]); // compression_methods: 1 method, null
        let ext_len = exts.len() as u16;
        body.extend_from_slice(&ext_len.to_be_bytes());
        body.extend_from_slice(&exts);

        // Wrap as HS message: type(1) len(3)
        let mut hs: Vec<u8> = Vec::new();
        hs.push(HS_CLIENT_HELLO);
        let body_len = body.len() as u32;
        hs.push(((body_len >> 16) & 0xFF) as u8);
        hs.push(((body_len >> 8) & 0xFF) as u8);
        hs.push((body_len & 0xFF) as u8);
        hs.extend_from_slice(&body);
        hs
    }
}

// ── Test hooks ──────────────────────────────────────────────────────────────
// Minimal `pub(crate)` accessors so the host integration test
// (`tests/tls_client_certverify.rs`) can drive the private
// certificate / certificate-verify / finished state machine and assert the
// CertificateVerify-enforcement fix.  They expose only what that test needs;
// `#[allow(dead_code)]` because they are unused in the bare-metal build.
impl TlsClientSession {
    #[allow(dead_code)]
    pub(crate) fn test_set_write_seq(&mut self, seq: u64) {
        self.app_keys.write_seq = seq;
    }
    #[allow(dead_code)]
    pub(crate) fn test_state(&self) -> TlsClientState {
        self.state
    }
    #[allow(dead_code)]
    pub(crate) fn test_cv_verified(&self) -> bool {
        self.cv_transcript_snapshot_set
    }
    #[allow(dead_code)]
    pub(crate) fn test_handshake_secret(&self) -> [u8; 32] {
        self.hs_secret
    }
    #[allow(dead_code)]
    pub(crate) fn test_set_ed25519_pubkey(&mut self, pk: [u8; 32]) {
        self.server_pubkey = ServerPubKey::Ed25519(pk);
    }
    #[allow(dead_code)]
    pub(crate) fn test_set_mldsa65_pubkey(
        &mut self,
        pk: [u8; crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES],
    ) {
        self.server_pubkey = ServerPubKey::MlDsa65(pk);
    }
    #[allow(dead_code)]
    pub(crate) fn test_transcript_hash(&self, tail_len: usize) -> [u8; 32] {
        self.transcript.hash_without_tail(tail_len)
    }
    #[allow(dead_code)]
    pub(crate) fn test_drive_cert_verify(&mut self, body: &[u8], tail_len: usize) {
        self.process_server_cert_verify(body, tail_len);
    }
    #[allow(dead_code)]
    pub(crate) fn test_force_finished(&mut self, verify_data: &[u8]) {
        self.process_server_finished(verify_data, &[]);
    }
    #[allow(dead_code)]
    pub(crate) fn test_build_client_hello(
        &self,
        random: &[u8; 32],
        session_id: &[u8; 32],
    ) -> Vec<u8> {
        self.build_client_hello(random, session_id)
    }

    #[allow(dead_code)]
    pub(crate) fn test_client_auth(&self) -> bool {
        self.client_auth
    }

    /// Internal pre-audit hooks (2026-12-12): put the session in `state`
    /// with `server_ts` / `client_ts` as the read / write traffic secrets of
    /// the current phase (handshake keys while `WaitEncryptedHandshake`,
    /// application keys while `Established`), ChaCha20-Poly1305.
    #[allow(dead_code)]
    pub(crate) fn test_set_traffic(
        &mut self,
        state: TlsClientState,
        server_ts: [u8; 32],
        client_ts: [u8; 32],
    ) {
        self.state = state;
        self.chosen_cipher = CipherSuite::ChaCha20Poly1305;
        let k = if state == TlsClientState::Established {
            self.server_app_ts = server_ts;
            self.client_app_ts = client_ts;
            &mut self.app_keys
        } else {
            &mut self.hs_keys
        };
        k.read_key = derive_traffic_key(&server_ts, 32);
        k.read_iv = derive_traffic_iv(&server_ts);
        k.write_key = derive_traffic_key(&client_ts, 32);
        k.write_iv = derive_traffic_iv(&client_ts);
        k.read_seq = 0;
        k.write_seq = 0;
    }
    /// One TLS 1.3 record sealed under traffic secret `ts` at `seq`
    /// (ChaCha20-Poly1305), `inner` = content || type || padding as given.
    #[allow(dead_code)]
    pub(crate) fn test_seal(ts: &[u8; 32], seq: u64, inner: &[u8]) -> Vec<u8> {
        let key = derive_traffic_key(ts, 32);
        let iv = derive_traffic_iv(ts);
        let nonce = TrafficKeys::nonce(&iv, seq);
        let len = inner.len() + 16;
        let header = [TLS_REC_APPDATA, 3, 3, (len >> 8) as u8, len as u8];
        let ct = ChaCha20Poly1305::new_from_slice(&key)
            .unwrap()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: inner,
                    aad: &header,
                },
            )
            .unwrap();
        let mut rec = header.to_vec();
        rec.extend_from_slice(&ct);
        rec
    }
    /// Open one record from `tx_buf` under `ts` at `seq`: the inner plaintext.
    #[allow(dead_code)]
    pub(crate) fn test_open(ts: &[u8; 32], seq: u64, rec: &[u8]) -> Option<Vec<u8>> {
        let key = derive_traffic_key(ts, 32);
        let iv = derive_traffic_iv(ts);
        let nonce = TrafficKeys::nonce(&iv, seq);
        ChaCha20Poly1305::new_from_slice(&key)
            .ok()?
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &rec[5..],
                    aad: &rec[..5],
                },
            )
            .ok()
    }
    #[allow(dead_code)]
    pub(crate) fn test_set_read_seq(&mut self, seq: u64) {
        self.app_keys.read_seq = seq;
        self.hs_keys.read_seq = seq;
    }
    #[allow(dead_code)]
    pub(crate) fn test_cert_request_seen(&self) -> bool {
        self.cert_request.is_some()
    }
    #[allow(dead_code)]
    pub(crate) fn test_mark_enc_ext_seen(&mut self) {
        self.seen_enc_ext = true;
    }
    /// `traffic upd` of a secret (RFC 8446 §7.2), for the `KeyUpdate` test.
    #[allow(dead_code)]
    pub(crate) fn test_next_secret(ts: &[u8; 32]) -> [u8; 32] {
        hkdf_expand_label(ts, b"traffic upd", b"", 32)
    }
    /// The server Finished `verify_data` this session expects after
    /// `tail_len` bytes (the Finished message) are in the transcript.
    #[allow(dead_code)]
    pub(crate) fn test_expected_server_finished(&self, tail_len: usize) -> [u8; 32] {
        let k = hkdf_expand_label(&self.private_key_bytes, b"finished", b"", 32);
        hmac_sha256(&k, &self.transcript.hash_without_tail(tail_len))
    }
    #[allow(dead_code)]
    pub(crate) fn test_push_transcript(&mut self, msg: &[u8]) {
        self.transcript.push(msg);
    }
    #[allow(dead_code)]
    pub(crate) fn test_set_cv_verified(&mut self) {
        self.cv_transcript_snapshot_set = true;
    }

    #[allow(dead_code)]
    pub(crate) fn test_negotiated_group(&self) -> [u8; 2] {
        self.negotiated_group
    }

    #[allow(dead_code)]
    pub(crate) fn test_cv_scheme_allowed_for_rsa(scheme: [u8; 2]) -> bool {
        cv_scheme_allowed(
            &ServerPubKey::Rsa {
                modulus: [0u8; MAX_RSA_MOD_BYTES],
                modulus_len: 256,
                exponent: 65537,
            },
            scheme,
        )
    }
}

/// Which `CertificateVerify` `SignatureScheme` is acceptable for a given leaf
/// key type.  KEYS-1 (2026-09-29 gap review [security-crypto-trust-16]):
/// RFC 8446 §4.4.3 forbids RSASSA-PKCS1-v1_5 in `CertificateVerify` — 0x0401
/// stays in our `signature_algorithms` list only because it describes
/// certificate signatures — so an RSA leaf must sign with RSA-PSS-SHA256.
/// A scheme/key-type mismatch still signals downgrade / cipher confusion.
fn cv_scheme_allowed(pubkey: &ServerPubKey, scheme: [u8; 2]) -> bool {
    match pubkey {
        ServerPubKey::Ed25519(_) => scheme == SIG_SCHEME_ED25519,
        ServerPubKey::P256(_) => scheme == SIG_SCHEME_ECDSA_P256_SHA256,
        ServerPubKey::MlDsa65(_) => scheme == SIG_SCHEME_MLDSA65,
        ServerPubKey::Rsa { .. } => scheme == SIG_ALG_RSA_PSS_SHA256,
        ServerPubKey::None => false,
    }
}

// ── Free functions: TLS record helpers ─────────────────────────────────────

fn tls_record(rec_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut rec = Vec::with_capacity(5 + payload.len());
    rec.push(rec_type);
    rec.extend_from_slice(&LEGACY_VER);
    let len = payload.len() as u16;
    rec.extend_from_slice(&len.to_be_bytes());
    rec.extend_from_slice(payload);
    rec
}

fn cipher_key_len(cs: CipherSuite) -> usize {
    match cs {
        CipherSuite::Aes128Gcm => 16,
        CipherSuite::ChaCha20Poly1305 => 32,
    }
}

fn encrypt_tls_record(
    cipher_suite: CipherSuite,
    key: &[u8; 32],
    iv: &[u8; 12],
    seq: &mut u64,
    plaintext: &[u8],
    inner_type: u8,
) -> Option<Vec<u8>> {
    // TLSInnerPlaintext = plaintext || content_type
    let mut inner = Vec::new();
    inner.try_reserve_exact(plaintext.len() + 1).ok()?;
    inner.extend_from_slice(plaintext);
    inner.push(inner_type);

    // Record header as AAD: type=0x17, legacy_ver, length
    let ciphertext_len = inner.len() + 16; // + AEAD tag
    let mut header = [0u8; 5];
    header[0] = TLS_REC_APPDATA; // outer type is always application_data
    header[1] = LEGACY_VER[0];
    header[2] = LEGACY_VER[1];
    header[3] = ((ciphertext_len >> 8) & 0xFF) as u8;
    header[4] = (ciphertext_len & 0xFF) as u8;

    // Fail closed at the sequence cap (finding 12, 2026-12-12).
    if *seq >= TLS_SEQ_LIMIT {
        return None;
    }
    let nonce = TrafficKeys::nonce(iv, *seq);
    // Increment the sequence counter ONLY after we know we'll emit a record.
    // Bumping it on encrypt failure desyncs us from the peer permanently.
    let n = Nonce::from_slice(&nonce);

    let ciphertext = match cipher_suite {
        CipherSuite::Aes128Gcm => {
            let payload = Payload {
                msg: &inner,
                aad: &header,
            };
            // None on AEAD failure → caller must move to Error state.
            Aes128Gcm::new_from_slice(&key[..16])
                .ok()?
                .encrypt(n, payload)
                .ok()?
        }
        CipherSuite::ChaCha20Poly1305 => {
            let payload = Payload {
                msg: &inner,
                aad: &header,
            };
            ChaCha20Poly1305::new_from_slice(key)
                .ok()?
                .encrypt(n, payload)
                .ok()?
        }
    };

    *seq += 1;
    let mut rec = Vec::new();
    rec.try_reserve_exact(5 + ciphertext.len()).ok()?;
    rec.extend_from_slice(&header);
    rec.extend_from_slice(&ciphertext);
    Some(rec)
}

fn decrypt_tls_record(
    cipher_suite: CipherSuite,
    key: &[u8; 32],
    iv: &[u8; 12],
    seq: &mut u64,
    ciphertext: &[u8],
) -> Option<Vec<u8>> {
    // Header (5 bytes) was stripped by the caller; ciphertext = payload
    // But we need the header for AAD.  The outer record type is always 0x17.
    let mut aad_header = [0u8; 5];
    aad_header[0] = TLS_REC_APPDATA;
    aad_header[1] = LEGACY_VER[0];
    aad_header[2] = LEGACY_VER[1];
    aad_header[3] = ((ciphertext.len() >> 8) & 0xFF) as u8;
    aad_header[4] = (ciphertext.len() & 0xFF) as u8;

    if *seq >= TLS_SEQ_LIMIT {
        return None;
    }
    let nonce = TrafficKeys::nonce(iv, *seq);
    *seq += 1;
    let n = Nonce::from_slice(&nonce);

    match cipher_suite {
        CipherSuite::Aes128Gcm => {
            let payload = Payload {
                msg: ciphertext,
                aad: &aad_header,
            };
            Aes128Gcm::new_from_slice(&key[..16])
                .ok()?
                .decrypt(n, payload)
                .ok()
        }
        CipherSuite::ChaCha20Poly1305 => {
            let payload = Payload {
                msg: ciphertext,
                aad: &aad_header,
            };
            ChaCha20Poly1305::new_from_slice(key)
                .ok()?
                .decrypt(n, payload)
                .ok()
        }
    }
}

/// Big-endian 24-bit length, `None` when `v` does not fit.
fn u24(v: usize) -> Option<[u8; 3]> {
    let b = u32::try_from(v).ok()?.to_be_bytes();
    (b[0] == 0).then_some([b[1], b[2], b[3]])
}

/// Handshake message header (type + u24 length) followed by `body`.
fn handshake_message(msg_type: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut m = Vec::with_capacity(4 + body.len());
    m.push(msg_type);
    m.extend_from_slice(&u24(body.len())?);
    m.extend_from_slice(body);
    Some(m)
}

/// Client `Certificate` (RFC 8446 §4.4.2): the request context echoed, then
/// either one `CertificateEntry` (no extensions) or an EMPTY list.
fn client_certificate_message(context: &[u8], cert_der: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    body.push(u8::try_from(context.len()).ok()?);
    body.extend_from_slice(context);
    match cert_der {
        Some(der) => {
            body.extend_from_slice(&u24(3 + der.len() + 2)?);
            body.extend_from_slice(&u24(der.len())?);
            body.extend_from_slice(der);
            body.extend_from_slice(&[0, 0]);
        }
        None => body.extend_from_slice(&[0, 0, 0]),
    }
    handshake_message(HS_CERTIFICATE, &body)
}

/// Client `CertificateVerify` (RFC 8446 §4.4.3): scheme, u16 length, signature.
fn client_cert_verify_message(scheme: [u8; 2], sig: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::with_capacity(4 + sig.len());
    body.extend_from_slice(&scheme);
    body.extend_from_slice(&u16::try_from(sig.len()).ok()?.to_be_bytes());
    body.extend_from_slice(sig);
    handshake_message(HS_CERT_VERIFY, &body)
}

/// RFC 8446 §4.3.2 `CertificateRequest` body → recorded request, or the
/// fatal alert to send.  Bounds-checked throughout (wire input from a peer
/// that has not yet proven its identity — the server `CertificateVerify`
/// comes later in the same flight).
fn parse_certificate_request(body: &[u8]) -> Result<ClientCertRequest, u8> {
    let (&ctx_len, rest) = body.split_first().ok_or(ALERT_DECODE_ERROR)?;
    let ctx_len = ctx_len as usize;
    let context = rest.get(..ctx_len).ok_or(ALERT_DECODE_ERROR)?;
    let rest = &rest[ctx_len..];
    if rest.len() < 2 {
        return Err(ALERT_DECODE_ERROR);
    }
    let total = u16::from_be_bytes([rest[0], rest[1]]) as usize;
    if rest.len() != 2 + total {
        return Err(ALERT_DECODE_ERROR);
    }
    let exts = &rest[2..];
    let mut sig_algs: Option<Vec<u8>> = None;
    let mut i = 0;
    while i < exts.len() {
        let hdr = exts.get(i..i + 4).ok_or(ALERT_DECODE_ERROR)?;
        let ty = u16::from_be_bytes([hdr[0], hdr[1]]);
        let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
        let data = exts.get(i + 4..i + 4 + len).ok_or(ALERT_DECODE_ERROR)?;
        i += 4 + len;
        if ty == EXT_SIG_ALGS {
            // supported_signature_algorithms<2..2^16-2>, 2-byte entries.
            if sig_algs.is_some() || data.len() < 2 {
                return Err(ALERT_DECODE_ERROR);
            }
            let list_len = u16::from_be_bytes([data[0], data[1]]) as usize;
            if list_len == 0 || !list_len.is_multiple_of(2) || data.len() != 2 + list_len {
                return Err(ALERT_DECODE_ERROR);
            }
            sig_algs = Some(data[2..].to_vec());
        }
        // signature_algorithms_cert, certificate_authorities, oid_filters:
        // not used to pick among identities (we hold exactly one).
    }
    let sig_algs = sig_algs.ok_or(ALERT_MISSING_EXTENSION)?;
    Ok(ClientCertRequest {
        context: context.to_vec(),
        sig_algs,
    })
}

fn push_ext(exts: &mut Vec<u8>, ext_type: u16, data: &[u8]) {
    exts.extend_from_slice(&ext_type.to_be_bytes());
    exts.extend_from_slice(&(data.len() as u16).to_be_bytes());
    exts.extend_from_slice(data);
}

// ── Key derivation helpers ──────────────────────────────────────────────────

/// HKDF-Expand-Label as defined in RFC 8446 §7.1
pub fn hkdf_expand_label(secret: &[u8], label: &[u8], context: &[u8], length: usize) -> [u8; 32] {
    // HkdfLabel: length(2) label(1+len) context(1+len)
    let full_label_prefix = b"tls13 ";
    let full_label_len = full_label_prefix.len() + label.len();
    let mut hkdf_label: Vec<u8> = Vec::new();
    hkdf_label.extend_from_slice(&(length as u16).to_be_bytes());
    hkdf_label.push(full_label_len as u8);
    hkdf_label.extend_from_slice(full_label_prefix);
    hkdf_label.extend_from_slice(label);
    hkdf_label.push(context.len() as u8);
    hkdf_label.extend_from_slice(context);

    let mut prk_fixed = [0u8; 32];
    let prk_slice = secret;
    let copy_len = prk_slice.len().min(32);
    prk_fixed[..copy_len].copy_from_slice(&prk_slice[..copy_len]);
    let result =
        hkdf_expand(&prk_fixed, &hkdf_label, length).unwrap_or_else(|_| alloc::vec![0u8; length]);
    let mut out = [0u8; 32];
    let n = result.len().min(32);
    out[..n].copy_from_slice(&result[..n]);
    out
}

fn derive_traffic_key(ts: &[u8], key_len: usize) -> [u8; 32] {
    hkdf_expand_label(ts, b"key", b"", key_len)
}

fn derive_traffic_iv(ts: &[u8]) -> [u8; 12] {
    let full = hkdf_expand_label(ts, b"iv", b"", 12);
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&full[..12]);
    iv
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac key");
    mac.update(data);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

/// SHA-256("") – used in HKDF-Expand-Label context for "derived" secret.
fn sha256_empty() -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"");
    let r = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&r);
    out
}

// ── X25519 raw arithmetic ───────────────────────────────────────────────────

/// Compute X25519(scalar, `base_point`) — generate public key from secret.
fn x25519_raw_public(secret: &[u8; 32]) -> [u8; 32] {
    // Use x25519-dalek's StaticSecret via raw bytes
    // Safety: we clamp properly in new()
    let sk = x25519_dalek::StaticSecret::from(*secret);
    let pk = PublicKey::from(&sk);
    *pk.as_bytes()
}

/// Compute X25519(scalar, `peer_public`) — DH key agreement.
fn x25519_raw_dh(secret: &[u8; 32], peer_pub: &[u8; 32]) -> [u8; 32] {
    let sk = x25519_dalek::StaticSecret::from(*secret);
    let pk = PublicKey::from(*peer_pub);
    let shared = sk.diffie_hellman(&pk);
    *shared.as_bytes()
}

// ── Misc security helpers ───────────────────────────────────────────────────

/// Zeroize a fixed-size byte array.
fn zeroize_slice(s: &mut [u8]) {
    for b in s.iter_mut() {
        *b = 0;
    }
    // Compiler fence to prevent optimization
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}
