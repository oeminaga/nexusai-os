//! Wrapped-key store with hardware-root-of-trust API (UCF CR-006).
//!
//! Frameworks: SOC2 CC6.1, ISO 27001 A.8.24, HIPAA §164.312(a)(2)(iv) +
//!             §164.312(e)(2)(ii), IEC 81001-5-1 §5.4.5,
//!             FIPS 140-3 / NIST SP 800-57 (Key Management).
//!
//! ## Design
//!
//! Every long-lived key on the device (FDE master, audit chain anchor,
//! attestation signing seed, webhook signing key, vault master) is held
//! in *wrapped* form on disk, decryptable only via a kernel-private
//! key-encryption key (KEK).  The KEK itself never leaves the secure
//! domain — software stand-in derives it from `key_hierarchy` (the
//! provisioned-seed root); production replaces the backend with the
//! TF-M Crypto Service (PSA `psa_key_id_t` handles), Apple SE, or
//! cloud-KMS RPC.
//!
//! ## Wire format (software backend)
//!
//! Wrapped blob layout:
//!
//! ```text
//!   offset  size  field
//!   ------  ----  -----------------------------------------------------
//!        0     2  format_version    = 1
//!        2     2  reserved          = 0
//!        4     4  key_purpose       (caller-supplied; pinned to the slot)
//!        8    12  nonce             (AES-GCM nonce)
//!       20     N  ciphertext+tag    (key_material XOR keystream + 16-byte tag)
//! ```
//!
//! `key_purpose` is encoded into the AES-GCM AAD so the same wrapped blob
//! cannot be replayed against a slot of a different purpose.
//!
//! ## Backend trait
//!
//! Operators replace the software backend with a hardware-rooted one by
//! calling `register_backend()` once at boot before any wrap/unwrap call.
//! The trait surface is minimal (`wrap` + `unwrap` + `id`) so a TF-M
//! Crypto Service implementation can fit in a few dozen lines.
//!
//! ## Software stand-in disclaimer
//!
//! `SoftwareBackend` provides correct *cryptographic* wrapping (AES-256-GCM
//! with a stable KEK derived from `key_hierarchy`), but the KEK lives in
//! kernel RAM — an attacker with code execution can extract it.  Real
//! IEC 81001-5-1 §5.4.5 compliance requires a hardware-rooted KEK that
//! never leaves the secure domain.

use core::sync::atomic::{AtomicBool, Ordering};

use zeroize::Zeroize;

// Audit is live under cfg(test) too (2026-09-29, CI gap plan Task 9): tests/real_modules.rs asserts the wrap/unwrap rows (UCF LOG-001).
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto::{decrypt_aes256_gcm, encrypt_aes256_gcm, AesKey};

const WRAPPED_HEADER_BYTES: usize = 20;
const FORMAT_VERSION: u16 = 1;

/// Errors produced by wrap / unwrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeystoreError {
    /// Key material exceeds the in-place buffer cap.
    TooLarge,
    /// Wrapped blob is malformed (bad header / bad version).
    Malformed,
    /// AEAD authentication failed — wrong KEK / tampered blob / wrong purpose.
    AuthFailed,
    /// Backend has not been registered yet.
    BackendMissing,
    /// Backend reported an internal error (e.g. TF-M PSA error).
    BackendError,
    /// Boot-time keystore registration window has closed — `lock_keystore`
    /// has already been called and the backend is now immutable.
    KeystoreLocked,
}

/// Backend abstraction.  Production deployments register a TF-M Crypto
/// Service / Apple SE / TPM 2.0 backend; the default `SoftwareBackend`
/// fulfils the API but does not satisfy IEC 81001-5-1 §5.4.5.
pub trait Backend: Sync {
    /// Wrap `key_material` for `purpose`.  `out` receives the wrapped
    /// blob; returns the number of bytes written.  `out` must be at
    /// least `key_material.len() + WRAPPED_HEADER_BYTES + 16` (GCM tag).
    fn wrap(
        &self,
        purpose: u32,
        key_material: &[u8],
        out: &mut [u8],
    ) -> Result<usize, KeystoreError>;

    /// Unwrap a previously-wrapped blob into `out`.  Returns the number of
    /// plaintext bytes written.  Returns `AuthFailed` for any tamper or
    /// purpose-mismatch (the AAD binds the slot purpose to the blob).
    fn unwrap(&self, purpose: u32, wrapped: &[u8], out: &mut [u8]) -> Result<usize, KeystoreError>;

    /// Identifier emitted in audit events so off-device analysers can tell
    /// whether a wrap happened against a hardware-rooted KEK.
    fn backend_id(&self) -> &'static str;
}

// ---------------------------------------------------------------------------
// Software backend — AES-256-GCM with a KEK derived from key_hierarchy
// ---------------------------------------------------------------------------

/// Default backend.  Derives a KEK via `key_hierarchy::derive_key_32` with
/// the well-known label `"keystore-kek-v1"` (so a `ProvisionedSeed` boot
/// produces a stable KEK across reboots, while `EphemeralRandom` produces
/// a per-boot KEK that invalidates wrapped blobs at reboot — fine for
/// dev, NOT acceptable for production FDE).
pub struct SoftwareBackend;

const KEK_LABEL: &[u8] = b"keystore-kek-v1";

impl SoftwareBackend {
    // 2026-10-29 (IEC 62304 §5.5.2): `SoftwareBackend` mirrors the hardware-backend method shape so callers dispatch uniformly.
    #[allow(clippy::unused_self)]
    fn kek_bytes(&self) -> [u8; 32] {
        crate::kernel::key_hierarchy::derive_key_32(KEK_LABEL)
    }
}

impl Backend for SoftwareBackend {
    fn wrap(
        &self,
        purpose: u32,
        key_material: &[u8],
        out: &mut [u8],
    ) -> Result<usize, KeystoreError> {
        if key_material.is_empty() {
            return Err(KeystoreError::Malformed);
        }
        let need = WRAPPED_HEADER_BYTES + key_material.len() + 16;
        if out.len() < need {
            return Err(KeystoreError::TooLarge);
        }
        let mut kek = self.kek_bytes();
        let aes_key = AesKey::new(&kek).map_err(|_| KeystoreError::BackendError)?;
        kek.zeroize();

        // Build AAD: format-version(2) + reserved(2) + purpose(4).
        let mut aad = [0u8; 8];
        aad[..2].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        // bytes 2..4 reserved zero
        aad[4..8].copy_from_slice(&purpose.to_le_bytes());

        let ct = encrypt_aes256_gcm(&aes_key, key_material, &aad)
            .map_err(|_| KeystoreError::BackendError)?;
        // ct is `[nonce:12] || [ciphertext + tag:N+16]`.
        if ct.len() != 12 + key_material.len() + 16 {
            return Err(KeystoreError::BackendError);
        }
        out[0..2].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        out[2..4].copy_from_slice(&[0u8, 0u8]);
        out[4..8].copy_from_slice(&purpose.to_le_bytes());
        out[8..20].copy_from_slice(&ct[0..12]);
        out[20..20 + key_material.len() + 16].copy_from_slice(&ct[12..]);
        Ok(need)
    }

    fn unwrap(&self, purpose: u32, wrapped: &[u8], out: &mut [u8]) -> Result<usize, KeystoreError> {
        if wrapped.len() < WRAPPED_HEADER_BYTES + 16 {
            return Err(KeystoreError::Malformed);
        }
        let format_version = u16::from_le_bytes([wrapped[0], wrapped[1]]);
        if format_version != FORMAT_VERSION {
            return Err(KeystoreError::Malformed);
        }
        let header_purpose = u32::from_le_bytes([wrapped[4], wrapped[5], wrapped[6], wrapped[7]]);
        if header_purpose != purpose {
            return Err(KeystoreError::AuthFailed);
        }
        let mut kek = self.kek_bytes();
        let aes_key = AesKey::new(&kek).map_err(|_| KeystoreError::BackendError)?;
        kek.zeroize();

        let mut aad = [0u8; 8];
        aad[..2].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        aad[4..8].copy_from_slice(&purpose.to_le_bytes());

        // Reconstruct `[nonce:12] || ciphertext+tag` for aes_gcm_decrypt.
        let mut combined =
            alloc::vec::Vec::with_capacity(wrapped.len() - WRAPPED_HEADER_BYTES + 12);
        combined.extend_from_slice(&wrapped[8..20]);
        combined.extend_from_slice(&wrapped[20..]);
        let pt =
            decrypt_aes256_gcm(&aes_key, &combined, &aad).map_err(|_| KeystoreError::AuthFailed)?;
        if out.len() < pt.len() {
            return Err(KeystoreError::TooLarge);
        }
        out[..pt.len()].copy_from_slice(&pt);
        Ok(pt.len())
    }

    fn backend_id(&self) -> &'static str {
        "software-stand-in"
    }
}

// ---------------------------------------------------------------------------
// Backend registration
// ---------------------------------------------------------------------------

static BACKEND_REGISTERED: AtomicBool = AtomicBool::new(false);
/// Boot-time gate: once the boot path calls `lock_keystore()` this flag
/// flips to `true`, after which any further `register_backend` attempt
/// returns `KeystoreError::KeystoreLocked`.  Defends against a malicious
/// late caller installing a logging backend after the legitimate
/// hardware backend, or — more subtly — exploiting a missing-backend
/// state to install one of their own.
static KEYSTORE_LOCKED: AtomicBool = AtomicBool::new(false);
static mut BACKEND: Option<&'static dyn Backend> = None;

/// Boot-time installation of the keystore backend.  Marked `unsafe` to
/// signal that this must only be invoked from the trusted boot path —
/// after `lock_keystore()` runs, all future calls return
/// `Err(KeystoreError::KeystoreLocked)` so a late attacker cannot
/// install a logging shim.
///
/// # Safety
/// Caller must guarantee:
///   - This is invoked from the early boot sequence on a single CPU.
///   - The supplied backend is the trusted one for the platform (TF-M /
///     SE / TPM in production, software stand-in only in dev).
///   - `lock_keystore()` is called before any user code runs.
pub unsafe fn register_backend(backend: &'static dyn Backend) -> Result<(), KeystoreError> {
    if KEYSTORE_LOCKED.load(Ordering::Acquire) {
        return Err(KeystoreError::KeystoreLocked);
    }
    if BACKEND_REGISTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // First-caller-wins: surface the already-registered state so the
        // boot path can audit-log the attempt instead of silently
        // accepting it.
        return Err(KeystoreError::KeystoreLocked);
    }
    // Safety: first-caller-wins registration — the LOCKED check above ran
    // on the single-threaded boot path before any backend existed.
    unsafe { BACKEND = Some(backend) };
    Ok(())
}

/// Permanently close the keystore-registration window.  Idempotent.
/// Call from the boot path immediately after the legitimate backend is
/// installed and the seed-provisioning checks have passed.
pub fn lock_keystore() {
    KEYSTORE_LOCKED.store(true, Ordering::Release);
}

/// Returns `true` once `lock_keystore` has been called.  Useful for
/// tests / boot-info diagnostics.
pub fn is_locked() -> bool {
    KEYSTORE_LOCKED.load(Ordering::Acquire)
}

#[inline]
fn current_backend() -> Option<&'static dyn Backend> {
    if !BACKEND_REGISTERED.load(Ordering::Acquire) {
        return None;
    }
    unsafe { BACKEND }
}

/// Boot-time helper: register the software stand-in backend if no hardware
/// backend has been installed.  Safe to call repeatedly — only the first
/// invocation actually installs.  Returns the same error set as
/// `register_backend` so callers can audit-log; the helper itself
/// silently treats `KeystoreLocked` as a benign no-op when the lock was
/// already set by a legitimate prior caller.
pub fn register_default_software_backend() {
    static INSTANCE: SoftwareBackend = SoftwareBackend;
    // SAFETY: the software backend is internal trusted code; we only
    // call this from boot paths and tests.  Any locking error is
    // ignored on purpose — the policy is "do not overwrite a real
    // backend".
    let _ = unsafe { register_backend(&INSTANCE) };
}

// ---------------------------------------------------------------------------
// Public façade
// ---------------------------------------------------------------------------

/// Wrap `key_material` under the kernel KEK, binding the wrap to `purpose`.
/// Returns the wrapped blob (header + nonce + ciphertext + tag).
///
/// The `purpose` argument is operator-defined — typical values are
/// CRC32 hashes of stable label strings ("fde-master", "audit-anchor",
/// etc.).  An unwrap with a different purpose fails with `AuthFailed`.
pub fn wrap(purpose: u32, key_material: &[u8]) -> Result<alloc::vec::Vec<u8>, KeystoreError> {
    let backend = current_backend().ok_or(KeystoreError::BackendMissing)?;
    let need = WRAPPED_HEADER_BYTES + key_material.len() + 16;
    let mut out = alloc::vec![0u8; need];
    let n = backend.wrap(purpose, key_material, &mut out)?;
    out.truncate(n);
    audit_log(
        0,
        AuditAction::ConfigChange,
        "keystore_wrap",
        AuditResult::Success,
        purpose,
    );
    Ok(out)
}

/// Unwrap a previously-wrapped blob.  Returns the plaintext key material as
/// a `Vec<u8>` so the caller can `Zeroize` on drop.
pub fn unwrap(purpose: u32, wrapped: &[u8]) -> Result<alloc::vec::Vec<u8>, KeystoreError> {
    let backend = current_backend().ok_or(KeystoreError::BackendMissing)?;
    if wrapped.len() < WRAPPED_HEADER_BYTES + 16 {
        return Err(KeystoreError::Malformed);
    }
    let mut out = alloc::vec![0u8; wrapped.len() - WRAPPED_HEADER_BYTES - 16];
    let n = backend.unwrap(purpose, wrapped, &mut out)?;
    out.truncate(n);
    audit_log(
        0,
        AuditAction::DataRead,
        "keystore_unwrap",
        AuditResult::Success,
        purpose,
    );
    Ok(out)
}

#[cfg(test)]
pub fn reset_for_tests() {
    BACKEND_REGISTERED.store(false, Ordering::Release);
    KEYSTORE_LOCKED.store(false, Ordering::Release);
    unsafe {
        BACKEND = None;
    }
}

/// Serialises host tests that touch the global backend registration
/// (BACKEND / BACKEND_REGISTERED / KEYSTORE_LOCKED).  cfg(test) only — never
/// in the kernel image.  2026-09-29 (CI gap plan Task 9): these inline tests
/// had never run and race under libtest's parallel threads.
#[cfg(test)]
pub fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_MAT: &[u8] = b"\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0A\x0B\x0C\x0D\x0E\x0F\x10\x11\x12\x13\x14\x15\x16\x17\x18\x19\x1A\x1B\x1C\x1D\x1E\x1F\x20";
    const PURPOSE: u32 = 0xDEAD_BEEF;

    #[test]
    fn wrap_then_unwrap_round_trip() {
        let _s = test_serial();
        reset_for_tests();
        register_default_software_backend();
        let blob = wrap(PURPOSE, KEY_MAT).expect("wrap");
        let plain = unwrap(PURPOSE, &blob).expect("unwrap");
        assert_eq!(plain.as_slice(), KEY_MAT);
    }

    #[test]
    fn unwrap_with_wrong_purpose_fails() {
        let _s = test_serial();
        reset_for_tests();
        register_default_software_backend();
        let blob = wrap(PURPOSE, KEY_MAT).unwrap();
        assert_eq!(unwrap(0xCAFE_BABE, &blob), Err(KeystoreError::AuthFailed));
    }

    #[test]
    fn unwrap_of_tampered_blob_fails() {
        let _s = test_serial();
        reset_for_tests();
        register_default_software_backend();
        let mut blob = wrap(PURPOSE, KEY_MAT).unwrap();
        // Flip a bit in the ciphertext region.
        blob[WRAPPED_HEADER_BYTES + 5] ^= 0x01;
        assert_eq!(unwrap(PURPOSE, &blob), Err(KeystoreError::AuthFailed));
    }

    #[test]
    fn wrap_without_backend_errors() {
        let _s = test_serial();
        reset_for_tests();
        assert_eq!(wrap(PURPOSE, KEY_MAT), Err(KeystoreError::BackendMissing));
    }

    #[test]
    fn register_after_lock_rejected() {
        let _s = test_serial();
        reset_for_tests();
        register_default_software_backend();
        lock_keystore();
        // SAFETY: only invoked from the test path; we expect an error
        // because the lock is set.
        let result = unsafe { register_backend(&SoftwareBackend) };
        assert_eq!(result, Err(KeystoreError::KeystoreLocked));
    }

    #[test]
    fn double_register_rejected() {
        let _s = test_serial();
        reset_for_tests();
        // First call wins.
        register_default_software_backend();
        // SAFETY: testing the double-register guard.
        let result = unsafe { register_backend(&SoftwareBackend) };
        assert!(matches!(result, Err(KeystoreError::KeystoreLocked)));
    }
}
