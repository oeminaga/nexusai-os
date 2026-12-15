//! Cryptography — AES-256-GCM, HMAC-SHA256, PBKDF2, CSPRNG nonces.
//!
//! Production implementations using `RustCrypto` crates:
//! - hmac 0.12  + sha2 0.10  → HMAC-SHA256 (RFC 2104 / FIPS 198)
//! - aes-gcm 0.10             → AES-256-GCM (NIST SP 800-38D)
//! - pbkdf2 0.12              → PBKDF2-HMAC-SHA256 (RFC 8018)
//! - `rng::getrandom`           → ARM `FEAT_RNG` + `ChaCha20` CSPRNG for nonces

use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroize;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};

/// AES-256 key size in bytes.
pub const AES_KEY_SIZE: usize = 32;
/// AES-256 block size.
pub const AES_BLOCK_SIZE: usize = 16;
/// HMAC-SHA256 output size.
pub const HMAC_SIZE: usize = 32;
/// GCM nonce (IV) size in bytes (96-bit per NIST recommendation).
pub const GCM_IV_SIZE: usize = 12;
/// GCM authentication tag size.
pub const GCM_TAG_SIZE: usize = 16;
/// Maximum plaintext size (100 MB — supports large DICOM volumes).
pub const MAX_ENCRYPTED_SIZE: usize = 100 * 1024 * 1024;

/// Internal HMAC-SHA256 type alias.
type HmacSha256 = Hmac<Sha256>;

static INVALID_SHA_INPUT_LOGGED: AtomicBool = AtomicBool::new(false);
const MIN_VALID_SLICE_ADDR: usize = 0x1000;

#[inline]
fn invalid_nonempty_slice(data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    let ptr = data.as_ptr() as usize;
    ptr == 0 || ptr < MIN_VALID_SLICE_ADDR
}

#[inline]
fn log_invalid_sha_input_once(label: &str, len: usize) {
    if INVALID_SHA_INPUT_LOGGED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "nexusai: {label} rejected invalid non-empty slice len={len}"
        ));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CryptoError {
    InvalidKeySize,
    InvalidIvSize,
    AuthenticationTagMismatch,
    InvalidCiphertext,
    InvalidPlaintextSize,
    OutOfMemory,
    /// Key derivation parameters are too weak (e.g., too few PBKDF2 iterations).
    WeakParameters,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::InvalidKeySize => write!(f, "Invalid AES key size (must be 32 for AES-256)"),
            Self::InvalidIvSize => write!(f, "Invalid IV/nonce size (must be 12 for GCM)"),
            Self::AuthenticationTagMismatch => {
                write!(f, "Authentication tag mismatch — data may be tampered")
            }
            Self::InvalidCiphertext => write!(f, "Invalid ciphertext format"),
            Self::InvalidPlaintextSize => write!(f, "Plaintext exceeds maximum size"),
            Self::OutOfMemory => write!(f, "Out of memory"),
            Self::WeakParameters => write!(f, "Key derivation parameters are too weak"),
        }
    }
}

/// A validated AES-256 key.
///
/// Key bytes are zeroed in memory on drop via the `Zeroize` impl to prevent
/// accidental leakage through stack residue or heap reuse.
#[derive(Clone)]
pub struct AesKey {
    bytes: [u8; AES_KEY_SIZE],
}

impl AesKey {
    /// Create from a 32-byte slice; returns `InvalidKeySize` for any other length.
    pub fn new(key_bytes: &[u8]) -> Result<Self, CryptoError> {
        if key_bytes.len() != AES_KEY_SIZE {
            return Err(CryptoError::InvalidKeySize);
        }
        let mut bytes = [0u8; AES_KEY_SIZE];
        bytes.copy_from_slice(key_bytes);
        Ok(Self { bytes })
    }

    /// Returns the raw key bytes.
    pub fn as_bytes(&self) -> &[u8; AES_KEY_SIZE] {
        &self.bytes
    }
}

impl Zeroize for AesKey {
    fn zeroize(&mut self) {
        self.bytes.zeroize();
    }
}

impl Drop for AesKey {
    fn drop(&mut self) {
        self.zeroize();
    }
}

// ---------------------------------------------------------------------------
// HMAC-SHA256  (RFC 2104 / FIPS 198-1)
// ---------------------------------------------------------------------------

/// Compute HMAC-SHA256 authentication tag.
///
/// This is a **production** implementation backed by the `hmac` + `sha2` crates.
/// The key may be any length — HMAC handles key sizing internally.
#[inline]
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; HMAC_SIZE] {
    if invalid_nonempty_slice(key) || invalid_nonempty_slice(message) {
        log_invalid_sha_input_once("hmac-sha256", key.len().saturating_add(message.len()));
        return [0u8; HMAC_SIZE];
    }
    // Explicitly use `Mac::new_from_slice` to disambiguate from `KeyInit::new_from_slice`.
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; HMAC_SIZE];
    out.copy_from_slice(&result);
    out
}

/// Compute SHA-256 over `data`, returning the 32-byte digest.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::Digest;

    if invalid_nonempty_slice(data) {
        log_invalid_sha_input_once("sha256", data.len());
        return [0u8; 32];
    }
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

// ---------------------------------------------------------------------------
// CRC32 — non-cryptographic; used only for audit-log hash correlation.
// ---------------------------------------------------------------------------

/// IEEE 802.3 CRC32.  NOT a cryptographic hash.
/// Suitable only for quickly correlating / corrupted-data detection in audit logs.
#[inline]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// PBKDF2-HMAC-SHA256  (RFC 8018 §5.2)
// ---------------------------------------------------------------------------

/// Minimum PBKDF2 iteration count (NIST SP 800-132 / OWASP 2024 recommendation).
pub const MIN_PBKDF2_ITERATIONS: u32 = 600_000;

/// Derive a 256-bit AES key from `password` and `salt` using PBKDF2-HMAC-SHA256.
///
/// `iterations` must be ≥ `MIN_PBKDF2_ITERATIONS` (600 000) for medical device use.
pub fn derive_key(password: &[u8], salt: &[u8], iterations: u32) -> Result<AesKey, CryptoError> {
    if password.is_empty() || salt.is_empty() || iterations < MIN_PBKDF2_ITERATIONS {
        // Return a precise error: empty password/salt is a key-size/usage
        // problem; too-few iterations is a weak-parameters problem.
        if iterations < MIN_PBKDF2_ITERATIONS {
            return Err(CryptoError::WeakParameters);
        }
        return Err(CryptoError::InvalidKeySize);
    }

    let mut key_bytes = [0u8; AES_KEY_SIZE];
    pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, iterations, &mut key_bytes);
    AesKey::new(&key_bytes)
}

// ---------------------------------------------------------------------------
// AES-256-GCM  (NIST SP 800-38D)
// ---------------------------------------------------------------------------
//
// Wire format (compatible with leading-nonce convention used in TLS 1.3):
//
//   [12-byte random nonce] || [ciphertext + 16-byte GCM tag]
//
// Total overhead per message: 28 bytes (nonce 12 + tag 16).

/// Encrypt `plaintext` with AES-256-GCM.
///
/// `aad` is Additional Authenticated Data that is MAC-checked but not encrypted
/// (pass `&[]` when not needed).
///
/// Returns `nonce (12) || ciphertext (plaintext.len()) || tag (16)`.
pub fn encrypt_aes256_gcm(
    key: &AesKey,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if plaintext.len() > MAX_ENCRYPTED_SIZE {
        return Err(CryptoError::InvalidPlaintextSize);
    }

    // Build a fresh random nonce from the kernel CSPRNG.
    let mut nonce_bytes = [0u8; GCM_IV_SIZE];
    crate::kernel::rng::getrandom(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key.as_bytes()));

    // cipher.encrypt() returns ciphertext | tag
    let ciphertext_with_tag = if aad.is_empty() {
        cipher.encrypt(nonce, plaintext)
    } else {
        cipher.encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
    }
    .map_err(|_| CryptoError::InvalidCiphertext)?;

    // Prepend nonce so the receiver can reconstruct it.
    let mut result = Vec::with_capacity(GCM_IV_SIZE + ciphertext_with_tag.len());
    result.extend_from_slice(&nonce_bytes);
    result.extend_from_slice(&ciphertext_with_tag);
    Ok(result)
}

/// Decrypt an AES-256-GCM blob produced by `encrypt_aes256_gcm`.
///
/// `aad` must match the Additional Authenticated Data passed to `encrypt_aes256_gcm`;
/// pass `&[]` when no AAD was used.
///
/// The authentication tag is verified before any plaintext is returned.
/// Returns `AuthenticationTagMismatch` if the data has been tampered with or
/// if `aad` does not match.
pub fn decrypt_aes256_gcm(
    key: &AesKey,
    encrypted: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    // Minimum size: nonce (12) + empty ciphertext (0) + tag (16)
    let min_size = GCM_IV_SIZE + GCM_TAG_SIZE;
    if encrypted.len() < min_size {
        return Err(CryptoError::InvalidCiphertext);
    }

    let nonce = Nonce::from_slice(&encrypted[..GCM_IV_SIZE]);
    let ciphertext_with_tag = &encrypted[GCM_IV_SIZE..];

    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key.as_bytes()));

    if aad.is_empty() {
        cipher.decrypt(nonce, ciphertext_with_tag)
    } else {
        cipher.decrypt(
            nonce,
            Payload {
                msg: ciphertext_with_tag,
                aad,
            },
        )
    }
    .map_err(|_| CryptoError::AuthenticationTagMismatch)
}

// ---------------------------------------------------------------------------
// Signing / verification helpers
// ---------------------------------------------------------------------------

/// Compute HMAC-SHA256 signature of `message` under `key`.
#[inline]
pub fn sign(key: &[u8], message: &[u8]) -> [u8; HMAC_SIZE] {
    hmac_sha256(key, message)
}

/// Verify an HMAC-SHA256 `signature` in **constant time** to prevent timing attacks.
#[must_use]
pub fn verify_signature(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    if signature.len() != HMAC_SIZE {
        return false;
    }
    let computed = hmac_sha256(key, message);
    // Constant-time comparison — do not short-circuit.
    const_time_cmp(&computed, signature)
}

// ---------------------------------------------------------------------------
// Secure random bytes
// ---------------------------------------------------------------------------

/// Fill `size` bytes from the kernel CSPRNG (ARM `FEAT_RNG` → `ChaCha20` DRNG).
pub fn random_bytes(size: usize) -> Vec<u8> {
    debug_assert!(size > 0, "random_bytes: size must be > 0");
    let mut result = alloc::vec![0u8; size];
    crate::kernel::rng::getrandom(&mut result);
    result
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Byte-level constant-time equality.  Folds the length mismatch into the
/// accumulator rather than returning early, so the branch timing does not
/// reveal the secret length to timing-oracle attackers.
#[inline]
fn const_time_cmp(a: &[u8], b: &[u8]) -> bool {
    // Length mismatch is immediately folded into `diff` — no early return.
    let mut diff = u8::from(a.len() != b.len());
    // Iterate over the MAXIMUM length so the loop count does not leak
    // information when the caller controls one of the slice lengths.
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let a_byte = if i < a.len() { a[i] } else { 0 };
        let b_byte = if i < b.len() { b[i] } else { 0 };
        diff |= a_byte ^ b_byte;
    }
    diff == 0
}

/// Public constant-time equality check — for password / key comparison.
#[inline]
pub fn bytes_equal_ct(a: &[u8], b: &[u8]) -> bool {
    const_time_cmp(a, b)
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_crc32_consistency() {
        let data = b"hello medical device";
        assert_eq!(crc32(data), crc32(data));
        // Different data → different hash
        assert_ne!(crc32(b"hello"), crc32(b"world"));
    }

    #[test]
    fn test_hmac_sha256_deterministic() {
        let key = b"secret-key-for-hmac";
        let msg = b"patient record";
        let tag1 = hmac_sha256(key, msg);
        let tag2 = hmac_sha256(key, msg);
        assert_eq!(tag1, tag2);
    }

    #[test]
    fn test_hmac_sha256_key_sensitivity() {
        let msg = b"message";
        let tag1 = hmac_sha256(b"key-a", msg);
        let tag2 = hmac_sha256(b"key-b", msg);
        assert_ne!(tag1, tag2);
    }

    #[test]
    fn test_hmac_sha256_message_sensitivity() {
        let key = b"key";
        let tag1 = hmac_sha256(key, b"msg-a");
        let tag2 = hmac_sha256(key, b"msg-b");
        assert_ne!(tag1, tag2);
    }

    #[test]
    fn test_aes_key_valid_32_bytes() {
        let k = [0u8; AES_KEY_SIZE];
        assert!(AesKey::new(&k).is_ok());
    }

    #[test]
    fn test_aes_key_invalid_size() {
        assert!(AesKey::new(&[0u8; 16]).is_err());
        assert!(AesKey::new(&[0u8; 24]).is_err());
        assert!(AesKey::new(&[]).is_err());
    }

    #[test]
    fn test_derive_key_output_size() {
        let key = derive_key(b"password", b"salt", MIN_PBKDF2_ITERATIONS).unwrap();
        assert_eq!(key.as_bytes().len(), AES_KEY_SIZE);
    }

    #[test]
    fn test_derive_key_deterministic() {
        let k1 = derive_key(b"pass", b"salt", MIN_PBKDF2_ITERATIONS).unwrap();
        let k2 = derive_key(b"pass", b"salt", MIN_PBKDF2_ITERATIONS).unwrap();
        assert_eq!(k1.as_bytes(), k2.as_bytes());
    }

    #[test]
    fn test_derive_key_salt_sensitivity() {
        let k1 = derive_key(b"pass", b"salt1", MIN_PBKDF2_ITERATIONS).unwrap();
        let k2 = derive_key(b"pass", b"salt2", MIN_PBKDF2_ITERATIONS).unwrap();
        assert_ne!(k1.as_bytes(), k2.as_bytes());
    }

    #[test]
    fn test_derive_key_invalid_inputs() {
        assert!(derive_key(&[], b"salt", MIN_PBKDF2_ITERATIONS).is_err());
        assert!(derive_key(b"pass", &[], MIN_PBKDF2_ITERATIONS).is_err());
        assert!(derive_key(b"pass", b"salt", 0).is_err());
        assert!(derive_key(b"pass", b"salt", MIN_PBKDF2_ITERATIONS - 1).is_err());
    }

    #[test]
    fn test_sign_verify_roundtrip() {
        let key = b"signing-key";
        let msg = b"protected message";
        let sig = sign(key, msg);
        assert!(verify_signature(key, msg, &sig));
    }

    #[test]
    fn test_verify_signature_wrong_key() {
        let msg = b"message";
        let sig = sign(b"key-a", msg);
        assert!(!verify_signature(b"key-b", msg, &sig));
    }

    #[test]
    fn test_verify_signature_tampered_message() {
        let key = b"key";
        let sig = sign(key, b"original");
        assert!(!verify_signature(key, b"tampered!", &sig));
    }

    #[test]
    fn test_const_time_cmp_equal() {
        assert!(const_time_cmp(b"abc", b"abc"));
    }

    #[test]
    fn test_const_time_cmp_different() {
        assert!(!const_time_cmp(b"abc", b"abd"));
    }

    #[test]
    fn test_const_time_cmp_different_length() {
        assert!(!const_time_cmp(b"ab", b"abc"));
    }
}
