//! Onion (layered) encryption — host-side implementation.
//!
//! Protocol: `miot-onion-v1`
//!
//! The miot server encrypts certificate updates in three nested layers so that
//! compromising any single layer does not expose the payload:
//!
//!   ┌────────────────────────────────────────────────────────────┐
//!   │ Layer 3 (transport) — TLS 1.3 + X25519, handled by the OS │
//!   │  ┌──────────────────────────────────────────────────────┐  │
//!   │  │ Layer 2 (session) — ChaCha20-Poly1305                │  │
//!   │  │   key = HKDF(X25519-ECDH(device_pub, server_eph))   │  │
//!   │  │  ┌────────────────────────────────────────────────┐  │  │
//!   │  │  │ Layer 1 (device-bound) — AES-256-GCM           │  │  │
//!   │  │  │   key = device's long-term AES key             │  │  │
//!   │  │  │  ┌──────────────────────────────────────────┐  │  │  │
//!   │  │  │  │ Inner payload + Ed25519 signature by CA  │  │  │  │
//!   │  │  │  └──────────────────────────────────────────┘  │  │  │
//!   │  │  └────────────────────────────────────────────────┘  │  │
//!   │  └──────────────────────────────────────────────────────┘  │
//!   └────────────────────────────────────────────────────────────┘
//!
//! Wire format (bytes, after TLS decryption)
//! ─────────────────────────────────────────
//!  0       4   magic           b"MION"
//!  4       1   version         0x01
//!  5       1   packet_type     0x01=cert_update  0x02=noop  0x03=ack
//!  6       1   layer_count     0x02 (layers 1+2; layer 3 = TLS)
//!  7       1   _pad            0x00
//!  8      32   device_id_hash  SHA-256("miot-device-id:" || uuid)
//!  40     32   server_ephemeral_pub  X25519 ephemeral pubkey from server
//!  72     12   layer2_nonce    ChaCha20-Poly1305 nonce (96-bit)
//!  84      4   payload_len     LE u32 — length of `payload` field
//!  88      N   payload         ChaCha20-Poly1305( AES-256-GCM( signed_inner ) )
//!  88+N   64   signature       Ed25519 sig over bytes 0..(88+N)
//!  Total: 88 + N + 64
//!
//! Inner payload (after both decryption layers)
//! ─────────────────────────────────────────────
//!  0       1   type            0x01=cert_pem
//!  1       4   cert_len        LE u32
//!  5    cert_len  cert_pem     PEM bytes
//!  5+cert_len  4  key_id       LE u32  (matches TrustedKey::key_id on device)
//!  9+cert_len  8  valid_from   LE u64  (Unix timestamp)
//!  17+cert_len  8  valid_until LE u64  (Unix timestamp)
//!  25+cert_len  32  checksum   SHA-256 of cert_pem

#![allow(unused_imports, dead_code)]

pub const MAGIC: &[u8; 4] = b"MION";
pub const VERSION: u8 = 0x01;
pub const PKT_CERT_UPDATE: u8 = 0x01;
pub const PKT_NOOP: u8 = 0x02;
pub const PKT_ACK: u8 = 0x03;
pub const HEADER_SIZE: usize = 88;
pub const SIG_SIZE: usize = 64;

use aes_gcm::{
    aead::{Aead, KeyInit, Payload as AeadPayload},
    Aes256Gcm, Key as AesKey, Nonce as AesNonce,
};
use anyhow::{bail, Context, Result};
use chacha20poly1305::{
    aead::{Aead as ChAead, KeyInit as ChKeyInit, Payload as ChPayload},
    ChaCha20Poly1305, Nonce as ChNonce,
};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use hkdf::Hkdf;
use sha2::Sha256;
use x25519_dalek::{PublicKey as X25519Pub, StaticSecret as X25519Priv};

// ── Public API ────────────────────────────────────────────────────────────────

/// An assembled onion packet ready for transmission (after TLS).
pub struct OnionPacket {
    pub packet_bytes: Vec<u8>,
}

/// Contents of a successfully decrypted cert-update packet.
pub struct CertUpdatePayload {
    pub cert_pem: Vec<u8>,
    pub key_id: u32,
    pub valid_from: u64,
    pub valid_until: u64,
    pub checksum_sha256: [u8; 32],
}

// ── Server-side: wrap (host emulation / test) ─────────────────────────────────

/// Encrypt a certificate update as an onion packet.
///
/// Called by the test harness or by a server-emulation helper in `miot_client`.
///
/// # Arguments
/// * `cert_pem`         – Updated certificate PEM
/// * `key_id`           – Key slot ID on the device
/// * `valid_from/until` – Certificate validity window (Unix timestamps)
/// * `device_id_hash`   – SHA-256("miot-device-id:" || uuid)
/// * `device_x25519_pub`– Device's X25519 public key (from registration)
/// * `device_aes_key`   – Device's AES-256 long-term key (known to server)
/// * `ca_signing_key`   – miot CA's Ed25519 signing key (64-byte expanded)
/// * `packet_type`      – `PKT_CERT_UPDATE` etc.
#[allow(clippy::too_many_arguments)]
pub fn wrap_cert_update(
    cert_pem: &[u8],
    key_id: u32,
    valid_from: u64,
    valid_until: u64,
    device_id_hash: &[u8; 32],
    device_x25519_pub: &[u8; 32],
    device_aes_key: &[u8; 32],
    ca_signing_key: &ed25519_dalek::SigningKey,
) -> Result<OnionPacket> {
    use sha2::Digest;

    // ── Build inner payload ─────────────────────────────────────────────────
    let checksum: [u8; 32] = Sha256::digest(cert_pem).into();
    let mut inner: Vec<u8> = Vec::new();
    inner.push(0x01); // type = cert_pem
    inner.extend_from_slice(&(cert_pem.len() as u32).to_le_bytes());
    inner.extend_from_slice(cert_pem);
    inner.extend_from_slice(&key_id.to_le_bytes());
    inner.extend_from_slice(&valid_from.to_le_bytes());
    inner.extend_from_slice(&valid_until.to_le_bytes());
    inner.extend_from_slice(&checksum);

    // ── Layer 1: AES-256-GCM (device-bound key) ────────────────────────────
    let aes_nonce_bytes = rng_impl::random_bytes::<12>();
    let aes_cipher = Aes256Gcm::new(AesKey::<Aes256Gcm>::from_slice(device_aes_key));
    let aes_ct = aes_cipher
        .encrypt(
            AesNonce::from_slice(&aes_nonce_bytes),
            AeadPayload {
                msg: &inner,
                aad: device_id_hash,
            },
        )
        .map_err(|_| anyhow::anyhow!("AES-GCM layer 1 encryption failed"))?;

    // Prepend nonce so receiver can reconstruct: [nonce(12)] || [ciphertext+tag]
    let mut layer1: Vec<u8> = Vec::with_capacity(12 + aes_ct.len());
    layer1.extend_from_slice(&aes_nonce_bytes);
    layer1.extend_from_slice(&aes_ct);

    // ── Layer 2: ChaCha20-Poly1305 (ephemeral session key via X25519 ECDH) ──
    let server_eph_priv = X25519Priv::random_from_rng(rand::thread_rng());
    let server_eph_pub = X25519Pub::from(&server_eph_priv);
    let device_pub = X25519Pub::from(*device_x25519_pub);
    let shared = server_eph_priv.diffie_hellman(&device_pub);

    let session_key = derive_session_key(shared.as_bytes(), device_id_hash)?;
    let layer2_nonce_bytes = rng_impl::random_bytes::<12>();

    let cha_cipher = ChaCha20Poly1305::new_from_slice(&session_key)
        .map_err(|_| anyhow::anyhow!("ChaCha20 key init failed"))?;
    let layer2_ct = cha_cipher
        .encrypt(
            ChNonce::from_slice(&layer2_nonce_bytes),
            ChPayload {
                msg: &layer1,
                aad: device_id_hash,
            },
        )
        .map_err(|_| anyhow::anyhow!("ChaCha20-Poly1305 layer 2 encryption failed"))?;

    // ── Assemble header + payload ───────────────────────────────────────────
    let mut pkt: Vec<u8> = Vec::new();
    pkt.extend_from_slice(MAGIC);             // [0..4]
    pkt.push(VERSION);                        // [4]
    pkt.push(PKT_CERT_UPDATE);               // [5]
    pkt.push(0x02);                           // [6] layer_count
    pkt.push(0x00);                           // [7] pad
    pkt.extend_from_slice(device_id_hash);    // [8..40]
    pkt.extend_from_slice(server_eph_pub.as_bytes()); // [40..72]
    pkt.extend_from_slice(&layer2_nonce_bytes);  // [72..84]
    pkt.extend_from_slice(&(layer2_ct.len() as u32).to_le_bytes()); // [84..88]
    pkt.extend_from_slice(&layer2_ct);        // [88..88+N]

    // ── Ed25519 signature over everything assembled so far ──────────────────
    use ed25519_dalek::Signer;
    let sig: Signature = ca_signing_key.sign(&pkt);
    pkt.extend_from_slice(sig.to_bytes().as_ref());

    Ok(OnionPacket { packet_bytes: pkt })
}

/// Build a NOOP / keep-alive packet (signed, no payload change).
pub fn wrap_noop(
    device_id_hash: &[u8; 32],
    ca_signing_key: &ed25519_dalek::SigningKey,
) -> Result<OnionPacket> {
    let mut pkt: Vec<u8> = Vec::new();
    pkt.extend_from_slice(MAGIC);
    pkt.push(VERSION);
    pkt.push(PKT_NOOP);
    pkt.push(0x00); // layer_count
    pkt.push(0x00);
    pkt.extend_from_slice(device_id_hash);
    pkt.extend_from_slice(&[0u8; 32]); // no ephemeral key
    pkt.extend_from_slice(&[0u8; 12]); // no nonce
    pkt.extend_from_slice(&0u32.to_le_bytes()); // no payload

    use ed25519_dalek::Signer;
    let sig: Signature = ca_signing_key.sign(&pkt);
    pkt.extend_from_slice(sig.to_bytes().as_ref());
    Ok(OnionPacket { packet_bytes: pkt })
}

// ── Device-side: unwrap ────────────────────────────────────────────────────────

/// Decrypt and verify an onion packet received from the miot server.
///
/// # Arguments
/// * `raw`              – Raw bytes received after TLS (layer 3 already stripped)
/// * `device_x25519_priv`– Device's X25519 private key
/// * `device_aes_key`   – Device's AES-256 long-term key
/// * `ca_verify_key`    – miot CA's Ed25519 verifying key (32 bytes)
pub fn unwrap_packet(
    raw: &[u8],
    device_x25519_priv: &[u8; 32],
    device_aes_key: &[u8; 32],
    ca_verify_key: &[u8; 32],
) -> Result<UnwrapResult> {
    use sha2::Digest;

    if raw.len() < HEADER_SIZE + SIG_SIZE {
        bail!("Packet too short: {} bytes", raw.len());
    }

    // ── Verify magic + version ──────────────────────────────────────────────
    if &raw[..4] != MAGIC {
        bail!("Bad packet magic");
    }
    if raw[4] != VERSION {
        bail!("Unsupported protocol version {}", raw[4]);
    }
    let pkt_type = raw[5];

    // ── Verify Ed25519 signature before doing any crypto ───────────────────
    let sig_offset = raw.len() - SIG_SIZE;
    let signed_data = &raw[..sig_offset];
    let sig_bytes: [u8; 64] = raw[sig_offset..].try_into().unwrap();
    let sig = Signature::from_bytes(&sig_bytes);
    let vk = VerifyingKey::from_bytes(ca_verify_key)
        .map_err(|_| anyhow::anyhow!("Invalid CA Ed25519 verifying key"))?;
    vk.verify(signed_data, &sig)
        .context("Ed25519 signature verification failed — packet may be tampered or from wrong CA")?;

    if pkt_type == PKT_NOOP {
        return Ok(UnwrapResult::Noop);
    }
    if pkt_type == PKT_ACK {
        return Ok(UnwrapResult::Ack);
    }
    if pkt_type != PKT_CERT_UPDATE {
        bail!("Unknown packet type 0x{pkt_type:02x}");
    }

    // ── Parse header ───────────────────────────────────────────────────────
    let device_id_hash: [u8; 32] = raw[8..40].try_into().unwrap();
    let server_eph_pub_bytes: [u8; 32] = raw[40..72].try_into().unwrap();
    let layer2_nonce: [u8; 12] = raw[72..84].try_into().unwrap();
    let payload_len = u32::from_le_bytes(raw[84..88].try_into().unwrap()) as usize;

    let payload_end = HEADER_SIZE + payload_len;
    if payload_end + SIG_SIZE != raw.len() {
        bail!("Payload length mismatch");
    }
    let layer2_ct = &raw[HEADER_SIZE..payload_end];

    // ── Layer 2: ChaCha20-Poly1305 (ECDH session key) ──────────────────────
    let device_priv = X25519Priv::from(*device_x25519_priv);
    let server_eph_pub = X25519Pub::from(server_eph_pub_bytes);
    let shared = device_priv.diffie_hellman(&server_eph_pub);
    let session_key = derive_session_key(shared.as_bytes(), &device_id_hash)?;

    let cha_cipher = ChaCha20Poly1305::new_from_slice(&session_key)
        .map_err(|_| anyhow::anyhow!("ChaCha20 key init failed"))?;
    let layer1 = cha_cipher
        .decrypt(
            ChNonce::from_slice(&layer2_nonce),
            ChPayload {
                msg: layer2_ct,
                aad: &device_id_hash,
            },
        )
        .map_err(|_| anyhow::anyhow!("ChaCha20-Poly1305 layer 2 decryption failed"))?;

    // ── Layer 1: AES-256-GCM (device-bound key) ────────────────────────────
    if layer1.len() < 12 {
        bail!("Layer 1 data too short");
    }
    let aes_nonce = &layer1[..12];
    let aes_ct = &layer1[12..];
    let aes_cipher = Aes256Gcm::new(AesKey::<Aes256Gcm>::from_slice(device_aes_key));
    let inner = aes_cipher
        .decrypt(
            AesNonce::from_slice(aes_nonce),
            AeadPayload {
                msg: aes_ct,
                aad: &device_id_hash,
            },
        )
        .map_err(|_| anyhow::anyhow!("AES-GCM layer 1 decryption failed"))?;

    // ── Parse inner payload ─────────────────────────────────────────────────
    if inner.is_empty() || inner[0] != 0x01 {
        bail!("Unknown inner payload type");
    }
    if inner.len() < 5 {
        bail!("Inner payload truncated");
    }
    let cert_len = u32::from_le_bytes(inner[1..5].try_into().unwrap()) as usize;
    let rest_off = 5 + cert_len;
    if inner.len() < rest_off + 4 + 8 + 8 + 32 {
        bail!("Inner payload too short for metadata");
    }
    let cert_pem = inner[5..rest_off].to_vec();
    let key_id = u32::from_le_bytes(inner[rest_off..rest_off + 4].try_into().unwrap());
    let valid_from = u64::from_le_bytes(inner[rest_off + 4..rest_off + 12].try_into().unwrap());
    let valid_until = u64::from_le_bytes(inner[rest_off + 12..rest_off + 20].try_into().unwrap());
    let mut expected_checksum = [0u8; 32];
    expected_checksum.copy_from_slice(&inner[rest_off + 20..rest_off + 52]);

    // Verify inner checksum
    let actual_checksum: [u8; 32] = Sha256::digest(&cert_pem).into();
    if actual_checksum != expected_checksum {
        bail!("Inner payload checksum mismatch — certificate bytes may be corrupt");
    }

    Ok(UnwrapResult::CertUpdate(CertUpdatePayload {
        cert_pem,
        key_id,
        valid_from,
        valid_until,
        checksum_sha256: actual_checksum,
    }))
}

/// Result of `unwrap_packet`.
pub enum UnwrapResult {
    CertUpdate(CertUpdatePayload),
    Noop,
    Ack,
}

// ── Shared helpers ────────────────────────────────────────────────────────────

/// Derive a 32-byte ChaCha20 session key from the X25519 shared secret.
fn derive_session_key(shared_secret: &[u8; 32], device_id_hash: &[u8; 32]) -> Result<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(
        Some(device_id_hash.as_ref()), // salt = device identity
        shared_secret,
    );
    let mut okm = [0u8; 32];
    hk.expand(b"miot-session-chacha20-v1", &mut okm)
        .map_err(|_| anyhow::anyhow!("HKDF session key expand failed"))?;
    Ok(okm)
}

// ── Random bytes helper (re-uses `rand` on host side) ─────────────────────────
mod rng {
    pub fn random_bytes<const N: usize>() -> [u8; N] {
        use rand::RngCore;
        let mut buf = [0u8; N];
        rand::thread_rng().fill_bytes(&mut buf);
        buf
    }
}

use rng as rng_impl; // used in wrap_cert_update

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn make_test_keys() -> (
        [u8; 32], // device x25519 priv
        [u8; 32], // device x25519 pub
        [u8; 32], // device aes key
        [u8; 32], // device_id_hash
        SigningKey, // CA signing key
    ) {
        use rand::RngCore;
        let mut rng = rand::thread_rng();

        let x25519_priv = X25519Priv::random_from_rng(&mut rng);
        let x25519_pub = X25519Pub::from(&x25519_priv);

        let mut aes_key = [0u8; 32];
        rng.fill_bytes(&mut aes_key);

        let mut id_hash = [0u8; 32];
        rng.fill_bytes(&mut id_hash);

        let ca_key = SigningKey::generate(&mut rng);

        (
            *x25519_priv.as_bytes(),
            *x25519_pub.as_bytes(),
            aes_key,
            id_hash,
            ca_key,
        )
    }

    #[test]
    fn round_trip_cert_update() {
        let (priv_key, pub_key, aes_key, id_hash, ca_key) = make_test_keys();

        let cert_pem = b"-----BEGIN CERTIFICATE-----\nfake\n-----END CERTIFICATE-----\n";
        let pkt = wrap_cert_update(
            cert_pem,
            0xA501,
            1_000_000,
            1_100_000,
            &id_hash,
            &pub_key,
            &aes_key,
            &ca_key,
        )
        .expect("wrap failed");

        let result =
            unwrap_packet(&pkt.packet_bytes, &priv_key, &aes_key, ca_key.verifying_key().as_bytes())
                .expect("unwrap failed");

        match result {
            UnwrapResult::CertUpdate(c) => {
                assert_eq!(&c.cert_pem, cert_pem);
                assert_eq!(c.key_id, 0xA501);
                assert_eq!(c.valid_from, 1_000_000);
                assert_eq!(c.valid_until, 1_100_000);
            }
            _ => panic!("Expected CertUpdate"),
        }
    }

    #[test]
    fn tampered_signature_is_rejected() {
        let (priv_key, pub_key, aes_key, id_hash, ca_key) = make_test_keys();
        let cert_pem = b"fake cert";
        let mut pkt = wrap_cert_update(cert_pem, 1, 0, 1, &id_hash, &pub_key, &aes_key, &ca_key)
            .unwrap();
        // Flip a byte in the signature
        let n = pkt.packet_bytes.len();
        pkt.packet_bytes[n - 1] ^= 0xFF;

        let err = unwrap_packet(&pkt.packet_bytes, &priv_key, &aes_key, ca_key.verifying_key().as_bytes());
        assert!(err.is_err());
    }
}
