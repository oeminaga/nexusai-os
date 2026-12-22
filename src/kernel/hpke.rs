//! HPKE (RFC 9180) sender-side base mode using ML-KEM-768 / HKDF-SHA256 /
//! AES-128-GCM (draft-ietf-hpke-pq KEM 0x0041).
//!
//! Only what ECH needs: `setup_base_s` + one `seal`. No classical KEM is
//! selected implicitly; legacy X25519 requires a separate migration format.
//! Correctness is pinned against the RFC 9180 key schedule and ML-KEM vectors.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes128Gcm;
use alloc::vec::Vec;

use crate::kernel::ssh_crypto::{hkdf_expand, hkdf_extract};

/// ML-KEM-768 (draft-ietf-hpke-pq).
pub const KEM_MLKEM768: u16 = 0x0041;
/// HKDF-SHA256
pub const KDF_HKDF_SHA256: u16 = 0x0001;
/// AES-128-GCM
pub const AEAD_AES_128_GCM: u16 = 0x0001;

const NK: usize = 16; // AES-128 key
const NN: usize = 12; // GCM nonce
const NH: usize = 32; // SHA-256

/// `suite_id` for the DHKEM-internal KDF calls: "KEM" || `kem_id` (RFC 9180 §4.1).
fn kem_suite_id() -> [u8; 5] {
    let mut s = [0u8; 5];
    s[..3].copy_from_slice(b"KEM");
    s[3..].copy_from_slice(&KEM_MLKEM768.to_be_bytes());
    s
}

/// `suite_id` for the main key schedule: "HPKE" || kem || kdf || aead (§4).
fn hpke_suite_id() -> [u8; 10] {
    let mut s = [0u8; 10];
    s[..4].copy_from_slice(b"HPKE");
    s[4..6].copy_from_slice(&KEM_MLKEM768.to_be_bytes());
    s[6..8].copy_from_slice(&KDF_HKDF_SHA256.to_be_bytes());
    s[8..10].copy_from_slice(&AEAD_AES_128_GCM.to_be_bytes());
    s
}

fn labeled_extract(suite: &[u8], salt: &[u8], label: &str, ikm: &[u8]) -> [u8; 32] {
    let mut labeled = Vec::with_capacity(7 + suite.len() + label.len() + ikm.len());
    labeled.extend_from_slice(b"HPKE-v1");
    labeled.extend_from_slice(suite);
    labeled.extend_from_slice(label.as_bytes());
    labeled.extend_from_slice(ikm);
    hkdf_extract(salt, &labeled)
}

fn labeled_expand(
    suite: &[u8],
    prk: &[u8; 32],
    label: &str,
    info: &[u8],
    out_len: usize,
) -> Vec<u8> {
    // RFC 9180 §4: labeled_info = I2OSP(L, 2) || "HPKE-v1" || suite_id ||
    // label || info — the 2-byte output length prefixes the label block.
    let mut labeled = Vec::with_capacity(2 + 7 + suite.len() + label.len() + info.len());
    labeled.extend_from_slice(&(out_len as u16).to_be_bytes());
    labeled.extend_from_slice(b"HPKE-v1");
    labeled.extend_from_slice(suite);
    labeled.extend_from_slice(label.as_bytes());
    labeled.extend_from_slice(info);
    // ssh_crypto::hkdf_expand returns FULL blocks (ceil(L/32)*32 bytes);
    // truncate to L.  (Host shim truncated too, masking this — the device
    // panicked in copy_from_slice, board-debug 2026-09-11.)
    let mut out = hkdf_expand(prk, &labeled, out_len).unwrap_or_default();
    out.truncate(out_len);
    out
}

/// Sender key schedule output (base mode).
pub struct HpkeSenderContext {
    /// ML-KEM-768 ciphertext — goes on the wire as ECH `enc`.
    pub enc: [u8; 1088],
    key: [u8; NK],
    base_nonce: [u8; NN],
}

impl HpkeSenderContext {
    /// RFC 9180 §5.1.1 Seal with sequence 0 (ECH encrypts exactly once).
    /// Output is ciphertext || 16-byte GCM tag.
    pub fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let cipher = Aes128Gcm::new((&self.key).into());
        let nonce: &aes_gcm::Nonce<_> = (&self.base_nonce).into();
        cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .unwrap_or_default()
    }

    /// RFC 9180 §5.2 Seal for message number `seq`: the nonce is the base
    /// nonce XOR the big-endian sequence number.  The caller owns the
    /// counter and must never use one value twice under one context (the
    /// interaction log's text records, 2026-12-09: one context per boot,
    /// one number per sealed part).
    pub fn seal_seq(&self, seq: u64, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut nonce = self.base_nonce;
        for (n, s) in nonce[NN - 8..].iter_mut().zip(seq.to_be_bytes()) {
            *n ^= s;
        }
        let cipher = Aes128Gcm::new((&self.key).into());
        let nonce: &aes_gcm::Nonce<_> = (&nonce).into();
        cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .unwrap_or_default()
    }
}

/// Encapsulate to an ML-KEM-768 recipient public key with deterministic
/// coins, then run the HPKE KEM-internal `ExtractAndExpand`.
pub fn dhkem_encap_with(m: &[u8; 32], pk_r: &[u8; 1184]) -> ([u8; 1088], [u8; 32]) {
    let (enc, ss) = crate::kernel::tls_pqc::encapsulate_mlkem768(pk_r, m)
        .expect("ML-KEM public key must pass the FIPS 203 key check");

    let suite = kem_suite_id();
    let eae_prk = labeled_extract(&suite, b"", "eae_prk", &ss);
    let mut kem_ctx = Vec::with_capacity(1088 + 1184);
    kem_ctx.extend_from_slice(&enc);
    kem_ctx.extend_from_slice(pk_r);
    let shared = labeled_expand(&suite, &eae_prk, "shared_secret", &kem_ctx, NH);
    let mut shared_secret = [0u8; NH];
    shared_secret.copy_from_slice(&shared);
    (enc, shared_secret)
}

/// RFC 9180 §4 `KeySchedule` in base mode (psk = `psk_id` = "").
pub fn key_schedule_base(shared_secret: &[u8; 32], info: &[u8]) -> ([u8; NK], [u8; NN]) {
    let suite = hpke_suite_id();
    let psk_id_hash = labeled_extract(&suite, b"", "psk_id_hash", b"");
    let info_hash = labeled_extract(&suite, b"", "info_hash", info);
    let mut ks_ctx = Vec::with_capacity(1 + 32 + 32);
    ks_ctx.push(0x00); // mode_base
    ks_ctx.extend_from_slice(&psk_id_hash);
    ks_ctx.extend_from_slice(&info_hash);

    let secret = labeled_extract(&suite, shared_secret, "secret", b"");
    let key = labeled_expand(&suite, &secret, "key", &ks_ctx, NK);
    let nonce = labeled_expand(&suite, &secret, "base_nonce", &ks_ctx, NN);
    let mut key_out = [0u8; NK];
    let mut nonce_out = [0u8; NN];
    key_out.copy_from_slice(&key);
    nonce_out.copy_from_slice(&nonce);
    (key_out, nonce_out)
}

/// `SetupBaseS` (RFC 9180 §5.1) with caller-supplied ML-KEM coins.
pub fn setup_base_s_with(m: &[u8; 32], pk_r: &[u8; 1184], info: &[u8]) -> HpkeSenderContext {
    let (enc, shared_secret) = dhkem_encap_with(m, pk_r);
    let (key, base_nonce) = key_schedule_base(&shared_secret, info);
    HpkeSenderContext {
        enc,
        key,
        base_nonce,
    }
}

/// `SetupBaseS` with fresh ML-KEM coins from the kernel CSPRNG.
pub fn setup_base_s(pk_r: &[u8; 1184], info: &[u8]) -> HpkeSenderContext {
    let mut m = [0u8; 32];
    crate::kernel::rng::getrandom(&mut m);
    setup_base_s_with(&m, pk_r, info)
}
