//! NXSC detached-signature records for security-relevant configuration files
//! (pure half of contract C-SIGNEDCONF; kernel loader: `signed_conf.rs`; host
//! signer: `tools/sign_config.py`).
//!
//! A detached `<path>.sig` binds (role, device path, counter, body). Version 1
//! is the legacy 152-byte Ed25519 record. Version 2 is the default 3461-byte
//! hybrid Ed25519 + ML-DSA-65 record; magic and version are inside the signed
//! prefix, so a hybrid signature cannot be re-wrapped as either legacy half.
//!
//! Record prefix (little-endian, 88 bytes):
//!   0  magic "NXSC" | 4 version = 1 or 2 | 5 role tag (`KeyRole` as u8) | 6..8 zero
//!   8  counter u64 (anti-rollback; per-boot floor in `signed_conf.rs`)
//!   16 SHA-256(device path)   — a signature cannot be moved to another file
//!   48 SHA-256(body) | 80 body length u32 | 84..88 zero
//!   88 v1: 64-byte Ed25519 signature; v2: 64 + 3309-byte hybrid block
//! Controls: IEC 81001-5-1 §5.4.5, SOC 2 CC8.1, ISO 27001 A.8.9.

#![allow(dead_code)]

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::kernel::hybrid_sig::{verify_hybrid, HYBRID_SIG_BYTES};
use crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES;

pub const SIG_MAGIC: [u8; 4] = *b"NXSC";
pub const SIG_VERSION: u8 = 1;
pub const SIG_VERSION_HYBRID: u8 = 2;
pub const SIGNED_PREFIX_BYTES: usize = 88;
pub const SIG_RECORD_BYTES: usize = SIGNED_PREFIX_BYTES + 64;
pub const SIG_RECORD_BYTES_HYBRID: usize = SIGNED_PREFIX_BYTES + HYBRID_SIG_BYTES;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SignedConfError {
    Missing,
    SigMissing,
    TooLarge,
    Io,
    Truncated,
    BadMagic,
    UnsupportedVersion,
    Malformed,
    RoleMismatch,
    PathMismatch,
    BodyMismatch,
    Rollback,
    InvalidSignature,
    KeyUnprovisioned,
    RoleNotAllowed,
}

impl SignedConfError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "file-missing",
            Self::SigMissing => "signature-missing",
            Self::TooLarge => "too-large",
            Self::Io => "io-error",
            Self::Truncated => "signature-truncated",
            Self::BadMagic => "bad-magic",
            Self::UnsupportedVersion => "unsupported-version",
            Self::Malformed => "malformed",
            Self::RoleMismatch => "role-mismatch",
            Self::PathMismatch => "path-mismatch",
            Self::BodyMismatch => "body-mismatch",
            Self::Rollback => "rollback",
            Self::InvalidSignature => "invalid-signature",
            Self::KeyUnprovisioned => "verify-key-unprovisioned",
            Self::RoleNotAllowed => "role-not-allowed",
        }
    }
}

/// What a verified record established (fed back as the next floor).
#[derive(Copy, Clone, Debug)]
pub struct Accepted {
    pub counter: u64,
    pub body_hash: [u8; 32],
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn build_prefix_version(
    body: &[u8],
    device_path: &str,
    role_tag: u8,
    counter: u64,
    version: u8,
) -> [u8; SIGNED_PREFIX_BYTES] {
    let mut p = [0u8; SIGNED_PREFIX_BYTES];
    p[0..4].copy_from_slice(&SIG_MAGIC);
    p[4] = version;
    p[5] = role_tag;
    p[8..16].copy_from_slice(&counter.to_le_bytes());
    p[16..48].copy_from_slice(&sha256(device_path.as_bytes()));
    p[48..80].copy_from_slice(&sha256(body));
    p[80..84].copy_from_slice(&(body.len() as u32).to_le_bytes());
    p
}

pub fn build_signed_prefix(
    body: &[u8],
    device_path: &str,
    role_tag: u8,
    counter: u64,
) -> [u8; SIGNED_PREFIX_BYTES] {
    build_prefix_version(body, device_path, role_tag, counter, SIG_VERSION)
}

pub fn build_signed_prefix_hybrid(
    body: &[u8],
    device_path: &str,
    role_tag: u8,
    counter: u64,
) -> [u8; SIGNED_PREFIX_BYTES] {
    build_prefix_version(body, device_path, role_tag, counter, SIG_VERSION_HYBRID)
}

fn verify_detached_impl(
    body: &[u8],
    sig: &[u8],
    device_path: &str,
    role_tag: u8,
    floor: Option<(u64, [u8; 32])>,
    version: u8,
    record_bytes: usize,
    verify: impl FnOnce(&[u8]) -> bool,
) -> Result<Accepted, SignedConfError> {
    if sig.len() != record_bytes {
        return Err(SignedConfError::Truncated);
    }
    if sig[0..4] != SIG_MAGIC[..] {
        return Err(SignedConfError::BadMagic);
    }
    if sig[4] != version {
        return Err(SignedConfError::UnsupportedVersion);
    }
    if sig[6] != 0 || sig[7] != 0 || sig[84..88] != [0u8; 4][..] {
        return Err(SignedConfError::Malformed);
    }
    if sig[5] != role_tag {
        return Err(SignedConfError::RoleMismatch);
    }
    if sig[16..48] != sha256(device_path.as_bytes())[..] {
        return Err(SignedConfError::PathMismatch);
    }
    let body_hash = sha256(body);
    let body_len = u32::from_le_bytes([sig[80], sig[81], sig[82], sig[83]]) as usize;
    if body_len != body.len() || sig[48..80] != body_hash[..] {
        return Err(SignedConfError::BodyMismatch);
    }
    if !verify(sig) {
        return Err(SignedConfError::InvalidSignature);
    }
    let mut counter_bytes = [0u8; 8];
    counter_bytes.copy_from_slice(&sig[8..16]);
    let counter = u64::from_le_bytes(counter_bytes);
    if let Some((floor_counter, floor_hash)) = floor {
        if counter < floor_counter || (counter == floor_counter && body_hash != floor_hash) {
            return Err(SignedConfError::Rollback);
        }
    }
    Ok(Accepted { counter, body_hash })
}

/// Verify a legacy Ed25519 record. The production loader accepts this only in
/// an explicit classical-migration build.
pub fn verify_detached(
    body: &[u8],
    sig: &[u8],
    device_path: &str,
    role_tag: u8,
    floor: Option<(u64, [u8; 32])>,
    vk: &VerifyingKey,
) -> Result<Accepted, SignedConfError> {
    verify_detached_impl(
        body,
        sig,
        device_path,
        role_tag,
        floor,
        SIG_VERSION,
        SIG_RECORD_BYTES,
        |sig| {
            let mut sig_bytes = [0u8; 64];
            sig_bytes.copy_from_slice(&sig[SIGNED_PREFIX_BYTES..SIG_RECORD_BYTES]);
            vk.verify_strict(
                &sig[..SIGNED_PREFIX_BYTES],
                &Signature::from_bytes(&sig_bytes),
            )
            .is_ok()
        },
    )
}

/// Verify a version-2 hybrid Ed25519 + ML-DSA-65 record. Both halves must pass.
pub fn verify_detached_hybrid(
    body: &[u8],
    sig: &[u8],
    device_path: &str,
    role_tag: u8,
    floor: Option<(u64, [u8; 32])>,
    vk: &VerifyingKey,
    pq_pk: &[u8; MLDSA65_PUBKEY_BYTES],
) -> Result<Accepted, SignedConfError> {
    verify_detached_impl(
        body,
        sig,
        device_path,
        role_tag,
        floor,
        SIG_VERSION_HYBRID,
        SIG_RECORD_BYTES_HYBRID,
        |sig| {
            let ed_pk = vk.to_bytes();
            let mut hybrid = [0u8; HYBRID_SIG_BYTES];
            hybrid.copy_from_slice(&sig[SIGNED_PREFIX_BYTES..]);
            verify_hybrid(&ed_pk, pq_pk, &sig[..SIGNED_PREFIX_BYTES], &hybrid)
        },
    )
}
