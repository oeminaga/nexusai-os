//! Pure encoders for SSH credential state (host-mounted by
//! `tests/kernel_unit_tests.rs`).
//!
//! KEYS-7 (2026-09-29): `/etc/ssh_authkeys.bin` was written and read with no
//! integrity protection (ssh.rs v1 format: magic, version, count, raw keys),
//! so any filesystem writer — an SFTP session, a Python script with `FsWrite` —
//! could add its own SSH login key; the gap review appendix even assumed it
//! was HMAC-tagged.  v2 appends HMAC-SHA256 under the seed-derived
//! `SshPolicyHmac` key (slot 0xA510, KEYS-6) and v1 files are refused with an
//! explicit `LegacyUnauthenticated` error.  Controls: HIPAA §164.312(c)(1),
//! IEC 62443-4-2 CR 3.4, SOC 2 CC6.1.

#![allow(dead_code)]

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const AUTH_KEY_BYTES: usize = 32;
pub const AUTH_KEY_CAP: usize = 8;
pub const AUTH_KEYS_MAGIC: [u8; 4] = *b"SSHA";
pub const AUTH_KEYS_VERSION: u8 = 2;
pub const AUTH_KEYS_HEADER_BYTES: usize = 6;
pub const AUTH_KEYS_TAG_BYTES: usize = 32;
pub const AUTH_KEYS_BYTES: usize =
    AUTH_KEYS_HEADER_BYTES + AUTH_KEY_BYTES * AUTH_KEY_CAP + AUTH_KEYS_TAG_BYTES;
const AUTH_KEYS_DOMAIN: &[u8] = b"nexusai.ssh.authkeys.v2";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum StoreError {
    Truncated,
    BadMagic,
    /// v1 file (pre-2026-09-29): no integrity tag — never trusted.
    LegacyUnauthenticated,
    UnsupportedVersion,
    TooManyKeys,
    TagMismatch,
}

impl StoreError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Truncated => "truncated",
            Self::BadMagic => "bad-magic",
            Self::LegacyUnauthenticated => "legacy-v1-unauthenticated-file-ignored",
            Self::UnsupportedVersion => "unsupported-version",
            Self::TooManyKeys => "too-many-keys",
            Self::TagMismatch => "hmac-mismatch",
        }
    }
}

fn hmac_tag(key: &[u8; 32], domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut tag = [0u8; 32];
    // HMAC accepts any key length; on the impossible error the all-zero tag
    // simply fails every comparison (fail closed).
    let Ok(mut mac) = <HmacSha256 as Mac>::new_from_slice(key) else {
        return tag;
    };
    mac.update(domain);
    for part in parts {
        mac.update(part);
    }
    tag.copy_from_slice(&mac.finalize().into_bytes());
    tag
}

/// Constant-time equality of two 32-byte values.
pub fn ct_eq_32(a: &[u8], b: &[u8]) -> bool {
    if a.len() != 32 || b.len() != 32 {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// Tag over the header + key area of an authkeys v2 blob.
pub fn auth_keys_tag(hmac_key: &[u8; 32], body: &[u8]) -> [u8; 32] {
    hmac_tag(hmac_key, AUTH_KEYS_DOMAIN, &[body])
}

pub fn encode_auth_keys(
    keys: &[[u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP],
    count: usize,
    hmac_key: &[u8; 32],
) -> [u8; AUTH_KEYS_BYTES] {
    let count = count.min(AUTH_KEY_CAP);
    let mut out = [0u8; AUTH_KEYS_BYTES];
    out[..4].copy_from_slice(&AUTH_KEYS_MAGIC);
    out[4] = AUTH_KEYS_VERSION;
    out[5] = count as u8;
    for (i, key) in keys.iter().take(count).enumerate() {
        let off = AUTH_KEYS_HEADER_BYTES + i * AUTH_KEY_BYTES;
        out[off..off + AUTH_KEY_BYTES].copy_from_slice(key);
    }
    let body_end = AUTH_KEYS_BYTES - AUTH_KEYS_TAG_BYTES;
    let tag = auth_keys_tag(hmac_key, &out[..body_end]);
    out[body_end..].copy_from_slice(&tag);
    out
}

pub fn decode_auth_keys(
    payload: &[u8],
    hmac_key: &[u8; 32],
) -> Result<([[u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP], usize), StoreError> {
    if payload.len() < AUTH_KEYS_HEADER_BYTES {
        return Err(StoreError::Truncated);
    }
    if payload[..4] != AUTH_KEYS_MAGIC[..] {
        return Err(StoreError::BadMagic);
    }
    if payload[4] == 1 {
        return Err(StoreError::LegacyUnauthenticated);
    }
    if payload[4] != AUTH_KEYS_VERSION {
        return Err(StoreError::UnsupportedVersion);
    }
    if payload.len() != AUTH_KEYS_BYTES {
        return Err(StoreError::Truncated);
    }
    let body_end = AUTH_KEYS_BYTES - AUTH_KEYS_TAG_BYTES;
    let expected = auth_keys_tag(hmac_key, &payload[..body_end]);
    if !ct_eq_32(&expected, &payload[body_end..]) {
        return Err(StoreError::TagMismatch);
    }
    let count = payload[5] as usize;
    if count > AUTH_KEY_CAP {
        return Err(StoreError::TooManyKeys);
    }
    let mut keys = [[0u8; AUTH_KEY_BYTES]; AUTH_KEY_CAP];
    for (i, slot) in keys.iter_mut().take(count).enumerate() {
        let off = AUTH_KEYS_HEADER_BYTES + i * AUTH_KEY_BYTES;
        slot.copy_from_slice(&payload[off..off + AUTH_KEY_BYTES]);
    }
    Ok((keys, count))
}

// ── sshd password verifier (KEYS-8, 2026-09-29 [security-crypto-trust-15]) ──
//
// The console password used to live in kernel memory as plaintext (≤63
// bytes, no policy) and was copied into an un-zeroized stack buffer on every
// poll.  Now only HMAC-SHA256(boot-random key, domain ‖ salt ‖ password) is
// kept, key/salt/tag are zeroized on drop, and a minimum policy applies.
// NIST SP 800-63B-4 §3.1.1.2: single-factor passwords ≥ 15 characters.
// PBKDF2 is deliberately not used: the value is RAM-only (never persisted),
// and a ~1 s KDF per attempt on the single cooperative core would let any
// remote client stall every service (see owner decision in the KEYS plan).

use zeroize::Zeroize;

pub const PASSWORD_MIN_LEN: usize = 15;
pub const PASSWORD_MAX_LEN: usize = 64;
const PASSWORD_DOMAIN: &[u8] = b"nexusai.sshd.password.v1";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PasswordPolicyError {
    TooShort,
    TooLong,
    SingleRepeatedCharacter,
    ServiceUnavailable,
}

impl PasswordPolicyError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TooShort => "too-short (minimum 15 characters, NIST SP 800-63B-4)",
            Self::TooLong => "too-long (maximum 64 bytes)",
            Self::SingleRepeatedCharacter => "single-repeated-character",
            Self::ServiceUnavailable => "sshd-not-initialised",
        }
    }
}

pub fn password_policy_check(password: &[u8]) -> Result<(), PasswordPolicyError> {
    if password.len() < PASSWORD_MIN_LEN {
        return Err(PasswordPolicyError::TooShort);
    }
    if password.len() > PASSWORD_MAX_LEN {
        return Err(PasswordPolicyError::TooLong);
    }
    if password.iter().all(|&b| b == password[0]) {
        return Err(PasswordPolicyError::SingleRepeatedCharacter);
    }
    Ok(())
}

#[derive(Clone)]
pub struct PasswordVerifier {
    key: [u8; 32],
    salt: [u8; 16],
    tag: [u8; 32],
}

impl PasswordVerifier {
    pub fn new(key: [u8; 32], salt: [u8; 16], password: &[u8]) -> Self {
        let tag = hmac_tag(&key, PASSWORD_DOMAIN, &[&salt, password]);
        Self { key, salt, tag }
    }

    pub fn verify(&self, attempt: &[u8]) -> bool {
        let mut candidate = hmac_tag(&self.key, PASSWORD_DOMAIN, &[&self.salt, attempt]);
        let ok = ct_eq_32(&candidate, &self.tag);
        candidate.zeroize();
        ok
    }
}

impl Drop for PasswordVerifier {
    fn drop(&mut self) {
        self.key.zeroize();
        self.salt.zeroize();
        self.tag.zeroize();
    }
}
