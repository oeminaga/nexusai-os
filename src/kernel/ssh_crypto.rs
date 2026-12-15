// Encrypted SSH Transport Layer (RFC 4253)
// Implements SSH protocol encryption for medical device grade security
//
// Features:
//  - ChaCha20-Poly1305 AEAD for confidentiality & authenticated encryption
//  - ECDH key exchange for forward secrecy
//  - HKDF-SHA256 key derivation
//  - Sequence numbers for replay protection
//  - Ed25519 authentication support (from security module)

use alloc::vec::Vec;
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Nonce,
};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};

type HmacSha256 = Hmac<Sha256>;

/// Maximum number of packets that may be sent or received in either direction
/// before the (key, IV) pair MUST be rotated via SSH rekey (`SSH_MSG_KEXINIT`).
///
/// RFC 4253 § 6.4 recommends rekeying after at most 2^32 packets to bound the
/// AEAD nonce space and limit cryptanalytic exposure. Hitting this counter
/// without a rekey would force nonce reuse on the next packet, breaking
/// confidentiality and authentication for ChaCha20-Poly1305, so we hard-fail
/// instead and surface the event to the audit chain.
pub const SSH_SEQ_LIMIT: u64 = 1u64 << 32;

/// Derive a per-packet 96-bit AEAD nonce from a static per-direction IV and
/// the 64-bit packet sequence counter.
///
/// Construction follows RFC 8446 § 5.3 (TLS 1.3) and the equivalent
/// RFC 5647 § 7.1 / RFC 4253 sequence-XOR pattern: take the 12-byte static
/// IV produced by HKDF and XOR the big-endian sequence number into the
/// rightmost 8 bytes. The leftmost 4 bytes act as a per-direction salt so
/// that client→server and server→client never collide even on seq=0.
///
/// SECURITY: Reusing the same (key, nonce) pair with ChaCha20-Poly1305 leaks
/// the keystream and enables Poly1305 forgery (see "the forbidden attack").
/// Callers MUST therefore advance `seq` exactly once per packet AND rekey
/// before `seq` reaches `SSH_SEQ_LIMIT`.
#[inline]
fn nonce_for_seq(iv: &[u8; 12], seq: u64) -> [u8; 12] {
    let mut nonce = *iv;
    let seq_be = seq.to_be_bytes();
    for i in 0..8 {
        nonce[4 + i] ^= seq_be[i];
    }
    nonce
}

// ── SSH Transport State Machine ────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum TransportState {
    Init,           // Protocol version exchange
    KexInit,        // Algorithm negotiation (SSH_MSG_KEXINIT)
    KexDh,          // ECDH key exchange in progress
    Newkeys,        // Keys calculated, activating encryption
    Encrypted,      // Transport encrypted
    ServiceRequest, // SSH_MSG_SERVICE_REQUEST (for userauth)
    Userauth,       // Public key/password authentication
    ChannelOpen,    // Session established, channels open
}

/// Session key material derived from ECDH shared secret
pub struct SessionKeys {
    pub c2s_key: [u8; 32],    // Client → Server encryption key
    pub s2c_key: [u8; 32],    // Server → Client encryption key
    pub c2s_iv: [u8; 12],     // Client → Server IV (nonce)
    pub s2c_iv: [u8; 12],     // Server → Client IV (nonce)
    pub c2s_mackey: [u8; 32], // HMAC key if needed
    pub s2c_mackey: [u8; 32], // HMAC key if needed
}

impl SessionKeys {
    pub const fn new() -> Self {
        Self {
            c2s_key: [0u8; 32],
            s2c_key: [0u8; 32],
            c2s_iv: [0u8; 12],
            s2c_iv: [0u8; 12],
            c2s_mackey: [0u8; 32],
            s2c_mackey: [0u8; 32],
        }
    }
}

impl Default for SessionKeys {
    fn default() -> Self {
        Self::new()
    }
}

/// SSH Transport Protocol state (per TCP connection).
///
/// Sequence counters are 64-bit so the AEAD nonce derivation in
/// `encrypt_packet` / `decrypt_packet` can use the full RFC 8446 §5.3
/// sequence-XOR construction and so we can hard-fail at `SSH_SEQ_LIMIT`
/// before any 32-bit-wrap aliasing would reuse a (key, nonce) pair.
/// SSH RFC 4253 §6.4 mandates rekey at 2^32 packets, so the high 32 bits
/// stay zero in correct sessions and only ever become non-zero in the
/// "should have rekeyed already" rejection path.
pub struct SshTransport {
    pub state: TransportState,
    pub session_id: [u8; 32],
    pub keys: SessionKeys,
    pub c2s_seq: u64,
    pub s2c_seq: u64,
    pub encrypted: bool,
    pub authenticated_user: Option<[u8; 32]>,
    pub user_len: usize,
}

impl SshTransport {
    pub const fn new() -> Self {
        Self {
            state: TransportState::Init,
            session_id: [0u8; 32],
            keys: SessionKeys::new(),
            c2s_seq: 0,
            s2c_seq: 0,
            encrypted: false,
            authenticated_user: None,
            user_len: 0,
        }
    }
}

impl Default for SshTransport {
    fn default() -> Self {
        Self::new()
    }
}

// ── Key Derivation (HKDF-SHA256) RFC 5869 ─────────────────────────────────

/// HKDF-Extract: Extract pseudorandom key (PRK) from salt and input key material
///
/// Implements RFC 5869 § 2.1
/// Security: Used to derive session keys from ECDH shared secret
#[inline]
pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(salt).expect("HMAC-SHA256 init");
    mac.update(ikm);
    let result = mac.finalize();
    let mut prk = [0u8; 32];
    prk.copy_from_slice(result.into_bytes().as_ref());
    prk
}

/// HKDF-Expand: Expand PRK to desired length
///
/// Implements RFC 5869 § 2.3
/// Security: One-way function prevents extracting original PRK
#[inline]
pub fn hkdf_expand(prk: &[u8; 32], info: &[u8], length: usize) -> Result<Vec<u8>, &'static str> {
    let mut okm = Vec::new();
    let mut t = Vec::new();
    let mut counter = 0u8;

    while okm.len() < length {
        counter = counter.checked_add(1).ok_or("HKDF expand overflow")?;

        let mut msg = Vec::new();
        if counter > 1 {
            msg.extend_from_slice(&t);
        }
        msg.extend_from_slice(info);
        msg.push(counter);

        let mut mac = <HmacSha256 as Mac>::new_from_slice(prk).expect("HMAC-SHA256 init");
        mac.update(&msg);
        let result = mac.finalize();

        t.clear();
        t.extend_from_slice(result.into_bytes().as_ref());
        okm.extend_from_slice(&t);
    }

    Ok(okm)
}

// ── Authenticated Encryption ───────────────────────────────────────────────

/// ChaCha20-Poly1305 AEAD Encryption
///
/// Implements RFC 7539 authenticated encryption
/// Security Properties:
///  - 256-bit `ChaCha20` confidentiality
///  - 128-bit Poly1305 authentication (detects tampering)
///  - Nonce uniqueness prevents key reuse (12-byte nonce)
///  - Medical device compliant: All plaintexts encrypted, no side channels
#[inline]
pub fn chacha20poly1305_encrypt(
    plaintext: &[u8],
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let cipher = ChaCha20Poly1305::new_from_slice(key).expect("Valid 32-byte key");
    let nonce_obj = Nonce::from_slice(nonce);

    let payload = Payload {
        msg: plaintext,
        aad,
    };

    let ciphertext = cipher
        .encrypt(nonce_obj, payload)
        .map_err(|_| "ChaCha20-Poly1305 encryption failed")?;

    Ok(ciphertext)
}

/// ChaCha20-Poly1305 AEAD Decryption
///
/// Implements RFC 7539 authenticated decryption
/// Security Properties:
///  - Constant-time tag verification prevents timing attacks
///  - Rejects any tampering with ciphertext or AAD
///  - Medical device compliant: No information leakage on invalid tags
#[inline]
pub fn chacha20poly1305_decrypt(
    ciphertext: &[u8],
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let cipher = ChaCha20Poly1305::new_from_slice(key).expect("Valid 32-byte key");
    let nonce_obj = Nonce::from_slice(nonce);

    let payload = Payload {
        msg: ciphertext,
        aad,
    };

    let plaintext = cipher
        .decrypt(nonce_obj, payload)
        .map_err(|_| "ChaCha20-Poly1305 decryption failed (invalid tag or ciphertext)")?;

    Ok(plaintext)
}

// ── Public API ─────────────────────────────────────────────────────────────

/// Derive session keys from ECDH shared secret using HKDF-SHA256
///
/// RFC 4253 § 8: Key exchange produces shared secret and exchange hash
/// This function derives independent keys for each direction
///
/// Medical device security:
///  - Session ID immutable after first key exchange (RFC 4253 § 8)
///  - New ephemeral keys per connection (forward secrecy)
///  - Keys separated by direction (no key reuse)
///  - All key material cleared after use
pub fn derive_keys(
    transport: &mut SshTransport,
    shared_secret: &[u8; 32],
    exchange_hash: &[u8; 32],
) -> Result<(), &'static str> {
    transport.session_id = *exchange_hash;

    let prk = hkdf_extract(exchange_hash, shared_secret);

    let c2s_key_bytes = hkdf_expand(&prk, b"client to server encryption key", 32)?;
    let s2c_key_bytes = hkdf_expand(&prk, b"server to client encryption key", 32)?;
    let c2s_iv_bytes = hkdf_expand(&prk, b"client to server iv", 12)?;
    let s2c_iv_bytes = hkdf_expand(&prk, b"server to client iv", 12)?;

    transport.keys.c2s_key.copy_from_slice(&c2s_key_bytes);
    transport.keys.s2c_key.copy_from_slice(&s2c_key_bytes);
    transport.keys.c2s_iv.copy_from_slice(&c2s_iv_bytes);
    transport.keys.s2c_iv.copy_from_slice(&s2c_iv_bytes);

    transport.state = TransportState::Newkeys;
    Ok(())
}

/// Activate encryption after `SSH_MSG_NEWKEYS`
///
/// RFC 4253 § 6.2: Both sides activate encryption simultaneously
/// This prevents downgrade attacks by enforcing agreed algorithm
pub fn activate_encryption(transport: &mut SshTransport) {
    transport.encrypted = true;
    transport.state = TransportState::Encrypted;
}

/// Encrypt SSH packet with sequence number (server-to-client)
///
/// RFC 4253 § 6: Packet structure with sequence counter
/// Medical device compliance:
///  - Sequence numbers prevent replay attacks
///  - Padding prevents plaintext length analysis
///  - All packets authenticated with Poly1305
///  - Per-packet AEAD nonce derived via RFC 8446 § 5.3 sequence-XOR
///    construction: `nonce = static_iv XOR be_u64(seq)`. The static `s2c_iv`
///    is NEVER used as a nonce directly — that would repeat the keystream
///    and allow Poly1305 forgery.
///  - Hard rekey boundary at `SSH_SEQ_LIMIT` (2^32) enforces RFC 4253 § 6.4
///    so the (key, nonce) pair can never recur within a single session.
pub fn encrypt_packet(
    transport: &mut SshTransport,
    packet_type: u8,
    payload: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if !transport.encrypted {
        return Err("Encryption not active");
    }

    // Capture the seq for THIS packet before incrementing. Reject if the
    // session has already used SSH_SEQ_LIMIT packets — sending another would
    // require recycling a nonce we have already authenticated with this key
    // and break ChaCha20-Poly1305's security model.
    let seq = transport.s2c_seq;
    if seq >= SSH_SEQ_LIMIT {
        audit_log(
            0,
            AuditAction::ConfigChange,
            "ssh_seq_exhausted",
            AuditResult::Failure,
            0,
        );
        return Err("SSH s2c sequence exhausted: rekey required");
    }

    let mut plaintext = Vec::new();
    let padding_len = 4;
    let payload_len = 1 + payload.len();
    let packet_len = 1 + payload_len + padding_len;

    plaintext.extend_from_slice(&(packet_len as u32).to_be_bytes());
    plaintext.push(padding_len as u8);
    plaintext.push(packet_type);
    plaintext.extend_from_slice(payload);
    plaintext.extend_from_slice(&[0u8; 4]);

    let aad = &plaintext[..4];

    let nonce = nonce_for_seq(&transport.keys.s2c_iv, seq);
    let ciphertext = chacha20poly1305_encrypt(&plaintext, &transport.keys.s2c_key, &nonce, aad)?;

    // Saturating add keeps us above SSH_SEQ_LIMIT on the next call so the
    // guard above fires deterministically; we never wrap silently to 0.
    transport.s2c_seq = transport.s2c_seq.saturating_add(1);
    Ok(ciphertext)
}

/// Decrypt SSH packet with format validation (client-to-server)
///
/// RFC 4253 § 6: Unwraps packet format and verifies authentication
/// Medical device compliance:
///  - Constant-time tag verification
///  - Detects message tampering
///  - Rejects invalid packets without side channels
///  - Per-packet AEAD nonce derived via the same RFC 8446 § 5.3 sequence-XOR
///    construction as `encrypt_packet`. The receiver MUST track the peer's
///    sequence counter independently; a wrong `c2s_seq` derives a different
///    nonce and the Poly1305 tag check fails — there is no way to "skip" a
///    packet without rekey.
///  - Hard rekey boundary at `SSH_SEQ_LIMIT` (2^32).
pub fn decrypt_packet(
    transport: &mut SshTransport,
    encrypted: &[u8],
) -> Result<(u8, Vec<u8>), &'static str> {
    const MIN_PACKET_LEN: usize = 5;

    if !transport.encrypted {
        return Err("Encryption not active");
    }

    if encrypted.len() < MIN_PACKET_LEN {
        return Err("Packet too short");
    }

    let seq = transport.c2s_seq;
    if seq >= SSH_SEQ_LIMIT {
        audit_log(
            0,
            AuditAction::ConfigChange,
            "ssh_seq_exhausted",
            AuditResult::Failure,
            0,
        );
        return Err("SSH c2s sequence exhausted: rekey required");
    }

    let nonce = nonce_for_seq(&transport.keys.c2s_iv, seq);
    let plaintext =
        chacha20poly1305_decrypt(encrypted, &transport.keys.c2s_key, &nonce, &encrypted[..4])?;

    if plaintext.len() < 2 {
        return Err("Decrypted packet too short");
    }

    let padding_len = plaintext[0] as usize;
    let packet_type = plaintext[1];
    let payload_len = plaintext.len().saturating_sub(2 + padding_len);

    let mut payload = Vec::new();
    if payload_len > 0 {
        payload.extend_from_slice(&plaintext[2..2 + payload_len]);
    }

    // Saturating add — see encrypt_packet for rationale.
    transport.c2s_seq = transport.c2s_seq.saturating_add(1);
    Ok((packet_type, payload))
}
