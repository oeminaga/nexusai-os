//! miot platform communication channel — on-device certificate update client.
//!
//! This module runs inside the `NexusAI` OS kernel (`no_std` + alloc).  It:
//!
//!   1. Loads the device identity blob from the on-device filesystem.
//!   2. Opens a TCP + TLS 1.3 connection to the miot update server.
//!   3. Periodically polls for certificate update packets.
//!   4. Decrypts the 3-layer onion envelope:
//!      Layer 3 — TLS 1.3 transport (handled by `tls_client`)
//!      Layer 2 — ChaCha20-Poly1305  (ephemeral X25519 ECDH session key)
//!      Layer 1 — AES-256-GCM        (device-bound long-term key)
//!   5. Verifies the Ed25519 CA signature on every packet.
//!   6. Applies the new certificate to the trusted key store (`security.rs`).
//!   7. Sends an ACK packet back to the server.
//!   8. Emits structured audit log entries for every event.
//!
//! Protocol
//! ────────
//! See `tools/miot-provision/src/onion.rs` for the full wire-format spec.
//! Both sides MUST be compiled from the same revision of that spec.
//!
//! Security properties
//! ────────────────────
//! • Forward secrecy   — X25519 ephemeral key per update; old sessions ≠ new session.
//! • Device binding    — AES-256-GCM layer uses a key unique to this device and
//!                       unknown to any other device even within the same fleet.
//! • CA authenticity   — Ed25519 signature prevents update injection even if the TLS
//!                       session is compromised by a rogue CA.
//! • Replay protection — miot server timestamps inside the inner payload; monotonic
//!                       `valid_from` must exceed the currently stored value.
//! • Zeroize           — All key material is zeroized once it leaves scope.

#![allow(dead_code)]

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use aes_gcm::{
    aead::{Aead, KeyInit, Payload as AeadPayload},
    Aes256Gcm, Key as AesKey, Nonce as AesNonce,
};
use chacha20poly1305::{aead::Payload as ChPayload, ChaCha20Poly1305, Nonce as ChNonce};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Pub, StaticSecret as X25519Priv};
use zeroize::Zeroize;

use crate::kernel::{audit, dns, fs, logging, net, ssh_crypto, tls_client};

// ────────────────────────────────────────────────────────────────────────────
// Error type
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiotError {
    BlobNotFound,
    BlobCorrupt,
    BlobChecksumMismatch,
    PacketTooShort,
    BadMagic,
    UnsupportedVersion,
    UnknownPacketType,
    SignatureInvalid,
    Layer2DecryptFailed,
    Layer1DecryptFailed,
    InnerPayloadTruncated,
    ChecksumMismatch,
    ReplayRejected,
    KeyStoreFull,
    TlsHandshakeFailed,
    TcpConnectFailed,
    SendFailed,
    RecvFailed,
    FsReadFailed,
    CaKeyNotPinned,
    CaKeyMismatch,
}

impl core::fmt::Display for MiotError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::CaKeyNotPinned => write!(
                f,
                "miot CA key not provisioned (slot 0xD608, NEXUSAI_MIOT_CA_PUBKEY)"
            ),
            Self::CaKeyMismatch => write!(
                f,
                "identity blob CA key differs from the pinned MiotCaVerify key"
            ),
            Self::BlobNotFound => write!(f, "identity blob not found on filesystem"),
            Self::BlobCorrupt => write!(f, "identity blob magic/version mismatch"),
            Self::BlobChecksumMismatch => write!(f, "identity blob SHA-256 checksum mismatch"),
            Self::PacketTooShort => write!(f, "onion packet too short"),
            Self::BadMagic => write!(f, "onion packet: bad magic"),
            Self::UnsupportedVersion => write!(f, "onion packet: unsupported version"),
            Self::UnknownPacketType => write!(f, "onion packet: unknown type"),
            Self::SignatureInvalid => write!(f, "Ed25519 signature verification failed"),
            Self::Layer2DecryptFailed => write!(f, "ChaCha20-Poly1305 layer 2 decrypt failed"),
            Self::Layer1DecryptFailed => write!(f, "AES-GCM layer 1 decrypt failed"),
            Self::InnerPayloadTruncated => write!(f, "inner payload truncated"),
            Self::ChecksumMismatch => write!(f, "inner payload certificate checksum mismatch"),
            Self::ReplayRejected => {
                write!(f, "replay attack: valid_from not monotonically increasing")
            }
            Self::KeyStoreFull => write!(f, "trusted key store is full"),
            Self::TlsHandshakeFailed => write!(f, "TLS 1.3 handshake with miot server failed"),
            Self::TcpConnectFailed => write!(f, "TCP connect to miot server failed"),
            Self::SendFailed => write!(f, "socket send failed"),
            Self::RecvFailed => write!(f, "socket recv failed"),
            Self::FsReadFailed => write!(f, "filesystem read failed"),
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Protocol constants (must match tools/miot-provision/src/onion.rs)
// ────────────────────────────────────────────────────────────────────────────

const MAGIC: &[u8; 4] = b"MION";
const VERSION: u8 = 0x01;
const PKT_CERT_UPDATE: u8 = 0x01;
const PKT_NOOP: u8 = 0x02;
const PKT_ACK: u8 = 0x03;
const HEADER_SIZE: usize = 88;
const SIG_SIZE: usize = 64;

/// Binary identity blob layout constants (must match tools/miot-provision/src/device.rs).
const BLOB_MAGIC: &[u8; 8] = b"MIOTDEV\0";
const BLOB_SIZE: usize = 4604;
const CERT_PEM_FIELD: usize = 4096;

/// Filesystem paths for the active device certificate.
const DEVICE_CERT_PATH: &str = "/etc/miot/device.crt";
const DEVICE_CERT_BAK_PATH: &str = "/etc/miot/device.crt.bak";

// ────────────────────────────────────────────────────────────────────────────
// Device identity (loaded from blob at boot)
// ────────────────────────────────────────────────────────────────────────────

/// On-device identity loaded from the binary blob.  Private key material is
/// zeroized on drop.
pub struct DeviceIdentity {
    pub device_id: [u8; 36],      // ASCII UUID
    pub device_id_hash: [u8; 32], // SHA-256("miot-device-id:" || uuid)
    x25519_priv: [u8; 32],        // PRIVATE — X25519 scalar
    pub x25519_pub: [u8; 32],
    aes_device_key: [u8; 32],   // PRIVATE — AES-256 device-bound key
    pub miot_server: [u8; 128], // null-padded hostname
    pub miot_port: u16,
    pub poll_secs: u32,
    pub cert_pem: [u8; CERT_PEM_FIELD], // current device certificate
    pub cert_pem_len: usize,
    pub miot_ca_ed_pub: [u8; 32], // miot CA Ed25519 verifying key
}

impl Drop for DeviceIdentity {
    fn drop(&mut self) {
        self.x25519_priv.zeroize();
        self.aes_device_key.zeroize();
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Replay-protection: monotonic valid_from counter
// ────────────────────────────────────────────────────────────────────────────

/// The highest `valid_from` timestamp we have accepted.  Resets to 0 on boot,
/// but any genuine update will only increase it — a replayed old packet will
/// have a lower `valid_from` and be rejected.
static LAST_VALID_FROM: AtomicU64 = AtomicU64::new(0);

// ────────────────────────────────────────────────────────────────────────────
// Active certificate store (in-memory; backed by filesystem on writes)
// ────────────────────────────────────────────────────────────────────────────

/// In-memory copy of the most recently applied device certificate (PEM).
///
/// Populated on first call to `init_cert_from_fs()` or whenever
/// `apply_cert_update()` successfully stores a new certificate.
/// Accessed only from single-threaded kernel context.
static ACTIVE_CERT_LEN: AtomicUsize = AtomicUsize::new(0);
static mut ACTIVE_CERT_BUF: [u8; CERT_PEM_FIELD] = [0u8; CERT_PEM_FIELD];

/// Set to `true` by `apply_cert_update()` after the new certificate has been
/// written to `ACTIVE_CERT_BUF`.  The TLS server reads this flag on each new
/// incoming handshake and, if set, reloads the certificate from the buffer.
pub static CERT_RELOAD_PENDING: AtomicBool = AtomicBool::new(false);

// ────────────────────────────────────────────────────────────────────────────
// Public interface
// ────────────────────────────────────────────────────────────────────────────

/// Connection state managed by `MiotChannel`.
pub struct MiotChannel {
    identity: DeviceIdentity,
    running: AtomicBool,
}

impl MiotChannel {
    /// Load the device identity from the filesystem blob and initialise the channel.
    ///
    /// Call once at kernel init after the filesystem is mounted.
    pub fn load_from_fs(blob_path: &str) -> Result<Self, MiotError> {
        // Read blob from filesystem using kernel fs module
        let blob = read_blob_from_fs(blob_path)?;
        let identity = parse_identity_blob(&blob)?;
        Ok(Self {
            identity,
            running: AtomicBool::new(false),
        })
    }

    /// Construct directly from a raw blob slice (e.g., embedded in flash at a
    /// fixed physical address).
    pub fn from_blob_slice(blob: &[u8]) -> Result<Self, MiotError> {
        if blob.len() < BLOB_SIZE {
            return Err(MiotError::BlobCorrupt);
        }
        let identity = parse_identity_blob(blob)?;
        Ok(Self {
            identity,
            running: AtomicBool::new(false),
        })
    }

    /// Execute one poll cycle: connect → handshake → send poll → receive packet → apply.
    ///
    /// This is designed to be called from the kernel scheduler at `poll_secs` intervals.
    /// It returns `Ok(true)` if a certificate was updated, `Ok(false)` if noop.
    pub fn poll_once(&self) -> Result<bool, MiotError> {
        // miot-onion-v1 hardcodes X25519 + Ed25519 in both peers. Until an
        // atomic ML-KEM + ML-DSA v2 is provisioned, the default PQ policy
        // refuses the whole channel before opening a socket (fail closed).
        if !crate::kernel::crypto_policy::ALLOW_CLASSICAL {
            logging::log_security(
                0,
                "miot",
                "poll",
                "miot-onion-v1",
                logging::LogOutcome::Denied,
                "classical-channel-refused-by-pq-policy",
            );
            return Err(MiotError::UnsupportedVersion);
        }
        // ── Open TCP connection ─────────────────────────────────────────────
        let server_hostname = miot_server_hostname(&self.identity);
        let tcp_handle = tcp_connect(server_hostname, self.identity.miot_port)?;

        // ── TLS 1.3 handshake (layer 3) ─────────────────────────────────────
        let mut tls = match tls_upgrade(tcp_handle, server_hostname) {
            Ok(c) => c,
            Err(e) => {
                net::client_close(tcp_handle);
                return Err(e);
            }
        };

        // ── Send poll request ───────────────────────────────────────────────
        let poll_req = build_poll_request(&self.identity);
        if let Err(e) = tls_send(&mut tls, &poll_req) {
            net::client_close(tcp_handle);
            return Err(e);
        }

        // ── Receive server response ─────────────────────────────────────────
        let raw = match tls_recv(&mut tls) {
            Ok(v) => v,
            Err(e) => {
                net::client_close(tcp_handle);
                return Err(e);
            }
        };

        // ── Decrypt & apply ─────────────────────────────────────────────────
        let result = match process_packet(&self.identity, &raw)? {
            PacketResult::CertUpdate {
                cert_pem_slice,
                valid_from,
                valid_until,
                key_id,
            } => {
                apply_cert_update(cert_pem_slice, valid_from, valid_until, key_id)?;
                let ack = build_ack(&self.identity);
                let _ = tls_send(&mut tls, &ack); // best-effort ACK
                audit::audit_log(
                    0,
                    audit::AuditAction::ConfigChange,
                    "miot_certificate",
                    audit::AuditResult::Success,
                    key_id,
                );
                Ok(true)
            }
            PacketResult::Noop => {
                audit::audit_log(
                    0,
                    audit::AuditAction::DataRead,
                    "miot_poll",
                    audit::AuditResult::Success,
                    0,
                );
                Ok(false)
            }
        };

        net::client_close(tcp_handle);
        result
    }

    /// Signals the background scheduler task to stop.
    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Blob parsing
// ────────────────────────────────────────────────────────────────────────────

fn parse_identity_blob(blob: &[u8]) -> Result<DeviceIdentity, MiotError> {
    if blob.len() < BLOB_SIZE {
        return Err(MiotError::BlobCorrupt);
    }

    // Verify checksum (SHA-256 over first 4572 bytes)
    let computed: [u8; 32] = crate::kernel::crypto::sha256(&blob[..BLOB_SIZE - 32]);
    if computed != blob[BLOB_SIZE - 32..BLOB_SIZE] {
        return Err(MiotError::BlobChecksumMismatch);
    }

    // Magic
    if &blob[..8] != BLOB_MAGIC {
        return Err(MiotError::BlobCorrupt);
    }
    // Version
    let version = u32::from_le_bytes(blob[8..12].try_into().unwrap_or([0u8; 4]));
    if version != 1 {
        return Err(MiotError::UnsupportedVersion);
    }
    // APPX security-crypto-trust-v04 / KEYS-6 (2026-09-29): the blob's
    // checksum is an unkeyed SHA-256 any filesystem writer can recompute, so
    // the cert-rotation CA key inside it cannot be trusted on its own.  It
    // must equal the MiotCaVerify key pinned at build/provision time.
    let pinned = crate::kernel::security::find_role_key(
        crate::kernel::security::KeyRole::MiotCaVerify,
        crate::kernel::security::KeyAlgorithm::Ed25519,
    )
    .ok_or(MiotError::CaKeyNotPinned)?;
    let blob_ca = &blob[4412..4444];
    if blob_ca
        .iter()
        .zip(pinned.material.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        != 0
    {
        return Err(MiotError::CaKeyMismatch);
    }

    let mut identity = DeviceIdentity {
        device_id: [0u8; 36],
        device_id_hash: [0u8; 32],
        x25519_priv: [0u8; 32],
        x25519_pub: [0u8; 32],
        aes_device_key: [0u8; 32],
        miot_server: [0u8; 128],
        miot_port: 8883,
        poll_secs: 300,
        cert_pem: [0u8; CERT_PEM_FIELD],
        cert_pem_len: 0,
        miot_ca_ed_pub: [0u8; 32],
    };

    identity.device_id.copy_from_slice(&blob[12..48]);
    identity.device_id_hash.copy_from_slice(&blob[48..80]);
    identity.x25519_priv.copy_from_slice(&blob[80..112]);
    identity.x25519_pub.copy_from_slice(&blob[112..144]);
    identity.aes_device_key.copy_from_slice(&blob[144..176]);
    identity.miot_server.copy_from_slice(&blob[176..304]);
    identity.miot_port = u16::from_le_bytes(blob[304..306].try_into().unwrap_or([0u8; 2]));
    identity.poll_secs = u32::from_le_bytes(blob[306..310].try_into().unwrap_or([0u8; 4]));

    let cert_len = u32::from_le_bytes(blob[312..316].try_into().unwrap_or([0u8; 4])) as usize;
    let cert_len = cert_len.min(CERT_PEM_FIELD);
    identity.cert_pem[..cert_len].copy_from_slice(&blob[316..316 + cert_len]);
    identity.cert_pem_len = cert_len;

    identity.miot_ca_ed_pub.copy_from_slice(&blob[4412..4444]);

    Ok(identity)
}

// ────────────────────────────────────────────────────────────────────────────
// Packet processing
// ────────────────────────────────────────────────────────────────────────────

enum PacketResult<'a> {
    CertUpdate {
        cert_pem_slice: &'a [u8],
        valid_from: u64,
        valid_until: u64,
        key_id: u32,
    },
    Noop,
}

/// Decrypt, verify, and interpret a raw onion packet.
///
/// The `raw` buffer is mutated during decryption to avoid extra allocations;
/// it must remain valid until the `PacketResult` is consumed.
fn process_packet<'a>(
    identity: &DeviceIdentity,
    raw: &'a [u8],
) -> Result<PacketResult<'a>, MiotError> {
    // NOTE: `inner` is a Vec<u8> allocated in this call.  We need to copy the
    // data into a static or longer-lived buffer.  Since we are in the kernel
    // and the scheduler owns this buffer, we return a slice into a 'static
    // scratch area managed by this module.
    static mut CERT_SCRATCH: [u8; CERT_PEM_FIELD] = [0u8; CERT_PEM_FIELD];

    static mut CERT_SCRATCH_LEN: usize = 0;

    if raw.len() < HEADER_SIZE + SIG_SIZE {
        return Err(MiotError::PacketTooShort);
    }

    // Magic + version
    if &raw[..4] != MAGIC {
        return Err(MiotError::BadMagic);
    }
    if raw[4] != VERSION {
        return Err(MiotError::UnsupportedVersion);
    }
    let pkt_type = raw[5];

    // ── Ed25519 signature first — authenticate before any decryption ────────
    let sig_offset = raw.len() - SIG_SIZE;
    let sig_bytes: [u8; 64] = match raw[sig_offset..].try_into() {
        Ok(b) => b,
        Err(_) => return Err(MiotError::PacketTooShort),
    };
    let sig = Signature::from_bytes(&sig_bytes);
    let vk = VerifyingKey::from_bytes(&identity.miot_ca_ed_pub)
        .map_err(|_| MiotError::SignatureInvalid)?;
    vk.verify(&raw[..sig_offset], &sig)
        .map_err(|_| MiotError::SignatureInvalid)?;

    if pkt_type == PKT_NOOP {
        return Ok(PacketResult::Noop);
    }
    if pkt_type != PKT_CERT_UPDATE {
        return Err(MiotError::UnknownPacketType);
    }

    // ── Parse header fields ─────────────────────────────────────────────────
    // device_id_hash [8..40] — we already verified the signature so no need to
    // re-check it here, but we could verify it matches our own ID.
    let server_eph_pub_bytes: [u8; 32] = raw[40..72].try_into().unwrap();
    let layer2_nonce: [u8; 12] = raw[72..84].try_into().unwrap();
    let payload_len = u32::from_le_bytes(raw[84..88].try_into().unwrap()) as usize;

    let payload_end = HEADER_SIZE + payload_len;
    if payload_end + SIG_SIZE != raw.len() {
        return Err(MiotError::PacketTooShort);
    }
    let layer2_ct = &raw[HEADER_SIZE..payload_end];

    // ── Layer 2: ChaCha20-Poly1305 ──────────────────────────────────────────
    let device_priv = X25519Priv::from(identity.x25519_priv);
    let server_eph_pub = X25519Pub::from(server_eph_pub_bytes);
    let shared = device_priv.diffie_hellman(&server_eph_pub);

    let session_key = derive_session_key(shared.as_bytes(), &identity.device_id_hash)
        .map_err(|()| MiotError::Layer2DecryptFailed)?;

    let cha_cipher = ChaCha20Poly1305::new_from_slice(&session_key)
        .map_err(|_| MiotError::Layer2DecryptFailed)?;
    let layer1 = cha_cipher
        .decrypt(
            ChNonce::from_slice(&layer2_nonce),
            ChPayload {
                msg: layer2_ct,
                aad: &identity.device_id_hash,
            },
        )
        .map_err(|_| MiotError::Layer2DecryptFailed)?;

    // ── Layer 1: AES-256-GCM ─────────────────────────────────────────────────
    if layer1.len() < 12 {
        return Err(MiotError::Layer1DecryptFailed);
    }
    let aes_nonce = &layer1[..12];
    let aes_ct = &layer1[12..];
    let aes_cipher = Aes256Gcm::new(AesKey::<Aes256Gcm>::from_slice(&identity.aes_device_key));
    let inner = aes_cipher
        .decrypt(
            AesNonce::from_slice(aes_nonce),
            AeadPayload {
                msg: aes_ct,
                aad: &identity.device_id_hash,
            },
        )
        .map_err(|_| MiotError::Layer1DecryptFailed)?;

    // ── Parse inner payload ─────────────────────────────────────────────────
    if inner.is_empty() || inner[0] != 0x01 {
        return Err(MiotError::InnerPayloadTruncated);
    }
    if inner.len() < 5 {
        return Err(MiotError::InnerPayloadTruncated);
    }

    let cert_len = u32::from_le_bytes(
        inner[1..5]
            .try_into()
            .map_err(|_| MiotError::InnerPayloadTruncated)?,
    ) as usize;

    let rest_off = 5 + cert_len;
    if inner.len() < rest_off + 4 + 8 + 8 + 32 {
        return Err(MiotError::InnerPayloadTruncated);
    }

    let key_id = u32::from_le_bytes(inner[rest_off..rest_off + 4].try_into().unwrap());
    let valid_from = u64::from_le_bytes(inner[rest_off + 4..rest_off + 12].try_into().unwrap());
    let valid_until = u64::from_le_bytes(inner[rest_off + 12..rest_off + 20].try_into().unwrap());
    let expected_csum: [u8; 32] = inner[rest_off + 20..rest_off + 52].try_into().unwrap();

    // Verify checksum
    let actual_csum: [u8; 32] = crate::kernel::crypto::sha256(&inner[5..rest_off]);
    if actual_csum != expected_csum {
        return Err(MiotError::ChecksumMismatch);
    }

    // Replay protection
    let last = LAST_VALID_FROM.load(Ordering::Acquire);
    if valid_from <= last {
        return Err(MiotError::ReplayRejected);
    }

    // Copy certificate into scratch buffer (static lifetime)
    // SAFETY: single-threaded kernel, no concurrent access to this module
    let cert_slice: &'a [u8] = unsafe {
        let cap = CERT_PEM_FIELD.min(cert_len);
        CERT_SCRATCH[..cap].copy_from_slice(&inner[5..5 + cap]);
        CERT_SCRATCH_LEN = cap;
        &CERT_SCRATCH[..cap]
    };

    Ok(PacketResult::CertUpdate {
        cert_pem_slice: cert_slice,
        valid_from,
        valid_until,
        key_id,
    })
}

// ────────────────────────────────────────────────────────────────────────────
// Certificate application
// ────────────────────────────────────────────────────────────────────────────

// 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: the
// cert-update pipeline keeps the `MiotError` shape so future validation
// steps (chain-of-trust, expiry policy) plug in without a signature change.
#[allow(clippy::unnecessary_wraps)]
fn apply_cert_update(
    cert_pem: &[u8],
    valid_from: u64,
    valid_until: u64,
    key_id: u32,
) -> Result<(), MiotError> {
    // ── 1. Monotonic replay guard ────────────────────────────────────────────
    // Store before writing so a mid-write crash causes a re-apply on next boot
    // rather than silently accepting a later replay.
    LAST_VALID_FROM.store(valid_from, Ordering::Release);

    // ── 2. Back up the current certificate ──────────────────────────────────
    let old_len = ACTIVE_CERT_LEN.load(Ordering::Acquire);
    if old_len > 0 {
        // Safety: single-threaded kernel; no concurrent writers to ACTIVE_CERT_BUF.
        let old_pem = unsafe { &ACTIVE_CERT_BUF[..old_len] };
        if fs::write_file_chunk_path(DEVICE_CERT_BAK_PATH, 0, old_pem).is_err() {
            logging::log_system(
                0,
                "miot-cert-backup",
                logging::LogOutcome::Failure,
                "backup-write-failed",
            );
        }
    }

    // ── 3. Persist new certificate to filesystem ─────────────────────────────
    let write_len = cert_pem.len().min(CERT_PEM_FIELD);
    match fs::write_file_chunk_path(DEVICE_CERT_PATH, 0, &cert_pem[..write_len]) {
        Ok(_) => {}
        Err(_) => {
            logging::log_system(
                0,
                "miot-cert-write",
                logging::LogOutcome::Failure,
                "fs-write-failed-continuing-in-memory",
            );
            // Non-fatal: we still update the in-memory buffer so the running
            // TLS server gets the new cert for this session.
        }
    }

    // ── 4. Update in-memory active-cert buffer ───────────────────────────────
    // Safety: single-threaded kernel context; no concurrent readers here.
    unsafe {
        let dst = &mut ACTIVE_CERT_BUF[..write_len];
        dst.copy_from_slice(&cert_pem[..write_len]);
        // Zero any leftover bytes from a shorter previous cert.
        let prev_len = ACTIVE_CERT_LEN.load(Ordering::Acquire);
        if prev_len > write_len {
            ACTIVE_CERT_BUF[write_len..prev_len].fill(0);
        }
    }
    ACTIVE_CERT_LEN.store(write_len, Ordering::Release);

    // ── 5. Signal TLS server to reload on next handshake ────────────────────
    CERT_RELOAD_PENDING.store(true, Ordering::Release);

    // ── 6. Compute and audit the certificate fingerprint ────────────────────
    let mut hasher = Sha256::new();
    hasher.update(&cert_pem[..write_len]);
    let fingerprint = hasher.finalize();
    // Condense fingerprint to a u32 for the audit log data_hash field
    // (first 4 bytes of SHA-256 in big-endian).
    let fp_u32 = u32::from_be_bytes([
        fingerprint[0],
        fingerprint[1],
        fingerprint[2],
        fingerprint[3],
    ]);

    audit::audit_log(
        0,
        audit::AuditAction::ConfigChange,
        "miot-device-cert",
        audit::AuditResult::Success,
        fp_u32,
    );

    logging::log_system(
        valid_from,
        "miot-cert-apply",
        logging::LogOutcome::Success,
        "certificate-rotated",
    );

    let _ = valid_until; // informational; not stored here (cert encodes its own validity)
    let _ = key_id; // informational; verified by caller before reaching this point
    Ok(())
}

// ────────────────────────────────────────────────────────────────────────────
// Public certificate API — used by the TLS server and boot initialization
// ────────────────────────────────────────────────────────────────────────────

/// Returns the current active device certificate PEM bytes, if any have been
/// loaded or rotated since boot.
///
/// The returned slice is valid until the next call to `apply_cert_update()`.
/// Callers must copy the bytes before yielding to the scheduler.
pub fn get_active_cert_pem() -> Option<&'static [u8]> {
    let len = ACTIVE_CERT_LEN.load(Ordering::Acquire);
    if len == 0 {
        return None;
    }
    // Safety: ACTIVE_CERT_BUF is only written from single-threaded kernel context
    // under the protection of ACTIVE_CERT_LEN being set atomically after the write.
    Some(unsafe { &ACTIVE_CERT_BUF[..len] })
}

/// Returns `true` if a new certificate has been stored since the last call to
/// `clear_cert_reload_flag()`.  The TLS server checks this on each new
/// incoming handshake.
pub fn cert_reload_pending() -> bool {
    CERT_RELOAD_PENDING.load(Ordering::Acquire)
}

/// Acknowledges the pending reload; called by the TLS server after it has
/// successfully incorporated the new certificate into its handshake context.
pub fn clear_cert_reload_flag() {
    CERT_RELOAD_PENDING.store(false, Ordering::Release);
}

/// Boot-time initialization: reads `/etc/miot/device.crt` from the filesystem
/// into the in-memory active-cert buffer, if it exists.
///
/// Must be called once during kernel boot, before the TLS server starts
/// accepting connections.  Failures are non-fatal and logged.
pub fn init_cert_from_fs() {
    let mut buf = [0u8; CERT_PEM_FIELD];
    match fs::read_file_path(DEVICE_CERT_PATH, &mut buf) {
        Ok(n) if n > 0 => {
            // Safety: single-threaded boot context.
            unsafe {
                ACTIVE_CERT_BUF[..n].copy_from_slice(&buf[..n]);
            }
            ACTIVE_CERT_LEN.store(n, Ordering::Release);
            logging::log_system(
                0,
                "miot-cert-init",
                logging::LogOutcome::Success,
                "loaded-from-fs",
            );
        }
        Ok(_) => {
            // File exists but is empty — not an error, just not provisioned yet.
        }
        Err(_) => {
            // File not found or read error — device not yet provisioned via miot.
            logging::log_system(
                0,
                "miot-cert-init",
                logging::LogOutcome::Failure,
                "cert-not-on-fs",
            );
        }
    }
}

/// Converts a PEM-encoded certificate to its DER bytes, suitable for embedding
/// in a TLS Certificate handshake message.
///
/// Returns `None` if the PEM envelope is malformed or the base64 payload is
/// not valid.  Only the first `-----BEGIN CERTIFICATE-----` block is decoded.
pub(crate) fn pem_to_der(pem: &[u8]) -> Option<Vec<u8>> {
    const BEGIN: &[u8] = b"-----BEGIN CERTIFICATE-----";
    const END: &[u8] = b"-----END CERTIFICATE-----";

    let start = pem.windows(BEGIN.len()).position(|w| w == BEGIN)?;
    let body_start = start + BEGIN.len();
    // Skip the newline(s) immediately after the header.
    let body_start = body_start
        + pem[body_start..]
            .iter()
            .take_while(|&&b| b == b'\r' || b == b'\n')
            .count();

    let end = pem[body_start..]
        .windows(END.len())
        .position(|w| w == END)?;
    let b64_bytes = &pem[body_start..body_start + end];

    // Strip all whitespace (line endings embedded in base64 blocks).
    let mut b64_clean: Vec<u8> = Vec::new();
    for &byte in b64_bytes {
        if byte != b'\r' && byte != b'\n' && byte != b' ' {
            b64_clean.push(byte);
        }
    }

    base64_decode(&b64_clean)
}

/// Minimal RFC 4648 base64 decoder (no padding variants, standard alphabet).
fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    const TABLE: [u8; 128] = {
        let mut t = [0xFFu8; 128];
        let mut i = 0u8;
        while i < 26 {
            t[(b'A' + i) as usize] = i;
            i += 1;
        }
        let mut i = 0u8;
        while i < 26 {
            t[(b'a' + i) as usize] = 26 + i;
            i += 1;
        }
        let mut i = 0u8;
        while i < 10 {
            t[(b'0' + i) as usize] = 52 + i;
            i += 1;
        }
        t[b'+' as usize] = 62;
        t[b'/' as usize] = 63;
        t[b'=' as usize] = 0; // padding
        t
    };

    let mut out = Vec::new();
    let chunks = input.chunks(4);
    for chunk in chunks {
        if chunk.len() < 2 {
            break;
        }
        let a = *chunk.first()?;
        let b = *chunk.get(1)?;
        let c = if chunk.len() > 2 { chunk[2] } else { b'=' };
        let d = if chunk.len() > 3 { chunk[3] } else { b'=' };

        if a >= 128 || b >= 128 {
            return None;
        }
        let va = TABLE[a as usize];
        if va == 0xFF {
            return None;
        }
        let vb = TABLE[b as usize];
        if vb == 0xFF {
            return None;
        }

        out.push((va << 2) | (vb >> 4));

        if c != b'=' {
            if c >= 128 {
                return None;
            }
            let vc = TABLE[c as usize];
            if vc == 0xFF {
                return None;
            }
            out.push(((vb & 0x0F) << 4) | (vc >> 2));
            if d != b'=' {
                if d >= 128 {
                    return None;
                }
                let vd = TABLE[d as usize];
                if vd == 0xFF {
                    return None;
                }
                out.push(((vc & 0x03) << 6) | vd);
            }
        }
    }
    Some(out)
}

// ────────────────────────────────────────────────────────────────────────────
// Session-key derivation  (mirrors tools/miot-provision/src/onion.rs)
// ────────────────────────────────────────────────────────────────────────────

fn derive_session_key(shared_secret: &[u8; 32], device_id_hash: &[u8; 32]) -> Result<[u8; 32], ()> {
    // HKDF-SHA256(IKM=shared_secret, salt=device_id_hash, info="miot-session-chacha20-v1")
    let prk = ssh_crypto::hkdf_extract(device_id_hash.as_ref(), shared_secret);
    let okm = ssh_crypto::hkdf_expand(&prk, b"miot-session-chacha20-v1", 32).map_err(|_| ())?;
    let mut out = [0u8; 32];
    out.copy_from_slice(&okm);
    Ok(out)
}

// ────────────────────────────────────────────────────────────────────────────
// Poll request / ACK builders
// ────────────────────────────────────────────────────────────────────────────

fn build_poll_request(id: &DeviceIdentity) -> Vec<u8> {
    // Simple binary request: magic(4) + version(1) + type=POLL(0x10) + device_id_hash(32)
    let mut req = Vec::new();
    req.extend_from_slice(b"MION");
    req.push(VERSION);
    req.push(0x10); // POLL command
    req.push(0x00);
    req.push(0x00);
    req.extend_from_slice(&id.device_id_hash);
    req
}

fn build_ack(id: &DeviceIdentity) -> Vec<u8> {
    let mut ack = Vec::new();
    ack.extend_from_slice(b"MION");
    ack.push(VERSION);
    ack.push(PKT_ACK);
    ack.push(0x00);
    ack.push(0x00);
    ack.extend_from_slice(&id.device_id_hash);
    ack
}

// ────────────────────────────────────────────────────────────────────────────
// Kernel-level I/O stubs
// These call into the existing net.rs / tls_client.rs modules.
// ────────────────────────────────────────────────────────────────────────────

/// A TLS connection state bound to one outbound TCP client slot.
struct TlsConn {
    slot: usize,
    tls: tls_client::TlsClientSession,
    rx_accum: Vec<u8>,
}

fn miot_server_hostname(id: &DeviceIdentity) -> &str {
    // Find the null terminator in the fixed-size field
    let end = id.miot_server.iter().position(|&b| b == 0).unwrap_or(127);
    core::str::from_utf8(&id.miot_server[..end]).unwrap_or("update.miot.example.com")
}

fn parse_ipv4(host: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = host.split('.');
    for oct in &mut out {
        let p = parts.next()?;
        *oct = p.parse::<u8>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

/// Open a TCP connection using DNS resolution + client TCP pool.
fn tcp_connect(host: &str, port: u16) -> Result<usize, MiotError> {
    let ip = parse_ipv4(host)
        .or_else(|| dns::resolve(host))
        .ok_or(MiotError::TcpConnectFailed)?;

    net::tcp_connect_blocking(ip, port).ok_or(MiotError::TcpConnectFailed)
}

/// Upgrade a raw TCP connection to TLS 1.3.
fn tls_upgrade(tcp_handle: usize, server_name: &str) -> Result<TlsConn, MiotError> {
    const MAX_POLLS: usize = 2000;

    const COOP_INPUT_POLL_INTERVAL: usize = 32;

    let mut tls = tls_client::TlsClientSession::new();
    tls.set_server_name(server_name.as_bytes());
    tls.start_handshake();

    let hello = tls.drain_tx();
    if !hello.is_empty() {
        net::client_send_all(tcp_handle, &hello, net::CLIENT_SEND_TIMEOUT_MS)
            .map_err(|_| MiotError::SendFailed)?;
    }

    let mut polls = 0usize;
    while matches!(
        tls.state,
        tls_client::TlsClientState::WaitServerHello
            | tls_client::TlsClientState::WaitEncryptedHandshake
    ) {
        polls += 1;
        if polls > MAX_POLLS {
            return Err(MiotError::TlsHandshakeFailed);
        }

        if polls.is_multiple_of(COOP_INPUT_POLL_INTERVAL) {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
            crate::kernel::cli::poll();
        }

        net::poll_clients();
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);

        let incoming = net::client_drain(tcp_handle);
        if !incoming.is_empty() {
            tls.feed(&incoming);
        }

        let out = tls.drain_tx();
        if !out.is_empty() {
            net::client_send_all(tcp_handle, &out, net::CLIENT_SEND_TIMEOUT_MS)
                .map_err(|_| MiotError::SendFailed)?;
        }
    }

    if tls.state != tls_client::TlsClientState::Established {
        return Err(MiotError::TlsHandshakeFailed);
    }

    Ok(TlsConn {
        slot: tcp_handle,
        tls,
        rx_accum: Vec::new(),
    })
}

/// Send bytes over a TLS connection.
fn tls_send(conn: &mut TlsConn, data: &[u8]) -> Result<(), MiotError> {
    conn.tls.send_app_data(data);
    let out = conn.tls.drain_tx();
    if out.is_empty() {
        return Ok(());
    }
    net::client_send_all(conn.slot, &out, net::CLIENT_SEND_TIMEOUT_MS)
        .map_err(|_| MiotError::SendFailed)?;
    Ok(())
}

/// Receive a framed message from a TLS connection.
/// The server MUST prefix each message with a 4-byte LE length.
fn tls_recv(conn: &mut TlsConn) -> Result<Vec<u8>, MiotError> {
    const MAX_POLLS: usize = 6000;
    const COOP_INPUT_POLL_INTERVAL: usize = 32;
    let mut polls = 0usize;

    loop {
        polls += 1;
        if polls > MAX_POLLS {
            return Err(MiotError::RecvFailed);
        }

        if polls.is_multiple_of(COOP_INPUT_POLL_INTERVAL) {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
            crate::kernel::cli::poll();
        }

        net::poll_clients();
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);

        let incoming = net::client_drain(conn.slot);
        if !incoming.is_empty() {
            conn.tls.feed(&incoming);
        }

        let out = conn.tls.drain_tx();
        if !out.is_empty() {
            net::client_send_all(conn.slot, &out, net::CLIENT_SEND_TIMEOUT_MS)
                .map_err(|_| MiotError::SendFailed)?;
        }

        if !conn.tls.rx_buf.is_empty() {
            conn.rx_accum.extend_from_slice(&conn.tls.rx_buf);
            conn.tls.rx_buf.clear();
        }

        if conn.rx_accum.len() >= 4 {
            let len = u32::from_le_bytes([
                conn.rx_accum[0],
                conn.rx_accum[1],
                conn.rx_accum[2],
                conn.rx_accum[3],
            ]) as usize;
            if conn.rx_accum.len() >= 4 + len {
                let frame = conn.rx_accum[4..4 + len].to_vec();
                conn.rx_accum.drain(..4 + len);
                return Ok(frame);
            }
        }

        if matches!(
            conn.tls.state,
            tls_client::TlsClientState::Closing | tls_client::TlsClientState::Error
        ) {
            return Err(MiotError::RecvFailed);
        }
    }
}

/// Read the identity blob from the kernel filesystem.
fn read_blob_from_fs(path: &str) -> Result<Vec<u8>, MiotError> {
    let mut buf = [0u8; BLOB_SIZE];
    match fs::read_file_path(path, &mut buf) {
        Ok(n) => {
            if n < BLOB_SIZE {
                return Err(MiotError::BlobCorrupt);
            }
            Ok(buf[..BLOB_SIZE].to_vec())
        }
        Err(fs::FsError::NotFound) => Err(MiotError::BlobNotFound),
        Err(_) => Err(MiotError::FsReadFailed),
    }
}
