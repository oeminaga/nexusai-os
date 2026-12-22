//! Signed-file format for TLS client cert pin / revocation lists.
//!
//! Version 2 is the default: the monotonic header and fingerprints are signed
//! by both Ed25519 and ML-DSA-65, scoped to `PinManifestVerify`. Version 1 is
//! accepted only by an explicit classical-migration build. Every parse failure
//! fails closed; a hybrid signature cannot be re-wrapped because the version is
//! authenticated with the body.
//!
//! Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4,
//! FDA premarket §VI.D, NIST SP 800-57.
//!
//! Wire format (little-endian):
//!   0  magic (b"ZTPN" or b"ZTRV") | 4 `format_version` = 1 or 2 | 5..8 zero
//!   8  `monotonic_counter` u64 | 16 count u32 (≤ `MAX_ENTRIES`) | 20 32-byte entries
//!   tail: v1 = 64-byte Ed25519 signature; v2 = 64 + 3309-byte hybrid block

use core::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::VerifyingKey;

use crate::kernel::hybrid_sig::{verify_hybrid, HYBRID_SIG_BYTES};
use crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES;

/// Maximum number of 32-byte fingerprint entries in a signed pin/revoke file.
pub const MAX_ENTRIES: usize = 128;

const FORMAT_VERSION: u8 = 1;
const FORMAT_VERSION_HYBRID: u8 = 2;
const HEADER_BYTES: usize = 20;
const SIGNATURE_BYTES: usize = 64;
const ENTRY_BYTES: usize = 32;

/// Magic for the pinned-fingerprint file.
pub const PIN_MAGIC: [u8; 4] = *b"ZTPN";
/// Magic for the revoked-fingerprint file.
pub const REVOKE_MAGIC: [u8; 4] = *b"ZTRV";

/// `PinManifestVerify` slot (KEYS-6): verifies both pin and revoke files.
pub const PIN_VERIFY_KEY_ID: u32 = crate::kernel::security::SLOT_PIN_MANIFEST_VERIFY;

/// Failure reasons for the signed pin/revoke parser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinFileError {
    Truncated,
    BadMagic,
    UnsupportedVersion,
    TooManyEntries,
    LengthMismatch,
    Rollback,
    InvalidSignature,
    KeyUnprovisioned,
}

/// Parse and verify a signed pin/revoke file against role-scoped keys. V2 is
/// mandatory unless `NEXUSAI_ALLOW_CLASSICAL` enabled an N-1 migration build.
pub fn load_signed_pin_file(
    contents: &[u8],
    expected_magic: [u8; 4],
    last_counter: u64,
) -> Result<(alloc::vec::Vec<[u8; 32]>, u64), PinFileError> {
    load_signed_pin_file_with_policy(
        contents,
        expected_magic,
        last_counter,
        crate::kernel::crypto_policy::ALLOW_CLASSICAL,
    )
}

pub(crate) fn load_signed_pin_file_with_policy(
    contents: &[u8],
    expected_magic: [u8; 4],
    last_counter: u64,
    allow_classical: bool,
) -> Result<(alloc::vec::Vec<[u8; 32]>, u64), PinFileError> {
    let Some(key) = crate::kernel::security::find_key_for_role(
        crate::kernel::security::KeyRole::PinManifestVerify,
        PIN_VERIFY_KEY_ID,
        crate::kernel::security::KeyAlgorithm::Ed25519,
    ) else {
        return Err(PinFileError::KeyUnprovisioned);
    };
    let verifying_key =
        VerifyingKey::from_bytes(&key.material).map_err(|_| PinFileError::KeyUnprovisioned)?;
    match contents.get(4) {
        Some(&FORMAT_VERSION_HYBRID) => crate::kernel::security::with_role_pq_anchor(
            crate::kernel::security::KeyRole::PinManifestVerify,
            |pq_pk| {
                verify_pin_file_hybrid_with(
                    contents,
                    expected_magic,
                    last_counter,
                    &verifying_key,
                    pq_pk,
                )
            },
        )
        .ok_or(PinFileError::KeyUnprovisioned)?,
        Some(&FORMAT_VERSION) if allow_classical => {
            verify_pin_file_with(contents, expected_magic, last_counter, &verifying_key)
        }
        _ => Err(PinFileError::UnsupportedVersion),
    }
}

/// Pure parser + legacy Ed25519 verifier exposed for unit-testing and explicit
/// migration builds.
pub fn verify_pin_file_with(
    contents: &[u8],
    expected_magic: [u8; 4],
    last_counter: u64,
    verifying_key: &VerifyingKey,
) -> Result<(alloc::vec::Vec<[u8; 32]>, u64), PinFileError> {
    verify_pin_file_impl(
        contents,
        expected_magic,
        last_counter,
        FORMAT_VERSION,
        SIGNATURE_BYTES,
        |signed_body, sig| {
            let mut sig_bytes = [0u8; SIGNATURE_BYTES];
            sig_bytes.copy_from_slice(sig);
            verifying_key
                .verify_strict(
                    signed_body,
                    &ed25519_dalek::Signature::from_bytes(&sig_bytes),
                )
                .is_ok()
        },
    )
}

/// Pure parser + hybrid verifier. Both Ed25519 and ML-DSA-65 must verify.
pub fn verify_pin_file_hybrid_with(
    contents: &[u8],
    expected_magic: [u8; 4],
    last_counter: u64,
    verifying_key: &VerifyingKey,
    pq_pk: &[u8; MLDSA65_PUBKEY_BYTES],
) -> Result<(alloc::vec::Vec<[u8; 32]>, u64), PinFileError> {
    verify_pin_file_impl(
        contents,
        expected_magic,
        last_counter,
        FORMAT_VERSION_HYBRID,
        HYBRID_SIG_BYTES,
        |signed_body, sig| {
            let mut hybrid = [0u8; HYBRID_SIG_BYTES];
            hybrid.copy_from_slice(sig);
            verify_hybrid(&verifying_key.to_bytes(), pq_pk, signed_body, &hybrid)
        },
    )
}

fn verify_pin_file_impl(
    contents: &[u8],
    expected_magic: [u8; 4],
    last_counter: u64,
    version: u8,
    signature_bytes: usize,
    verify: impl FnOnce(&[u8], &[u8]) -> bool,
) -> Result<(alloc::vec::Vec<[u8; 32]>, u64), PinFileError> {
    if contents.len() < HEADER_BYTES + signature_bytes {
        return Err(PinFileError::Truncated);
    }
    if contents[0..4] != expected_magic {
        return Err(PinFileError::BadMagic);
    }
    if contents[4] != version {
        return Err(PinFileError::UnsupportedVersion);
    }

    let counter = u64::from_le_bytes([
        contents[8],
        contents[9],
        contents[10],
        contents[11],
        contents[12],
        contents[13],
        contents[14],
        contents[15],
    ]);
    let count =
        u32::from_le_bytes([contents[16], contents[17], contents[18], contents[19]]) as usize;
    if count > MAX_ENTRIES {
        return Err(PinFileError::TooManyEntries);
    }

    let body_end = HEADER_BYTES + count * ENTRY_BYTES;
    let expected_total = body_end + signature_bytes;
    if contents.len() != expected_total {
        return Err(PinFileError::LengthMismatch);
    }
    if counter <= last_counter {
        return Err(PinFileError::Rollback);
    }

    let signed_body = &contents[..body_end];
    if !verify(signed_body, &contents[body_end..]) {
        return Err(PinFileError::InvalidSignature);
    }

    // Copy out the fingerprints only after signature has verified.
    let mut entries = alloc::vec::Vec::with_capacity(count);
    for i in 0..count {
        let off = HEADER_BYTES + i * ENTRY_BYTES;
        let mut fp = [0u8; ENTRY_BYTES];
        fp.copy_from_slice(&contents[off..off + ENTRY_BYTES]);
        entries.push(fp);
    }

    Ok((entries, counter))
}

/// Tracks the highest `monotonic_counter` seen in a verified pin file.
pub static LAST_PIN_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Same role as `LAST_PIN_COUNTER`, but for the revocation file.
pub static LAST_REVOKE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub fn reset_counters_for_tests() {
    LAST_PIN_COUNTER.store(0, Ordering::Release);
    LAST_REVOKE_COUNTER.store(0, Ordering::Release);
}
