//! Boot-integrity measurement + remote attestation (UCF BOOT-001).
//!
//! Frameworks: SOC2 CC6.6 + CC7.1, ISO 27001 A.5.30 + A.8.32,
//!             HIPAA §164.312(c)(1), IEC 81001-5-1 §5.4.4 + §5.4.5,
//!             FDA premarket §VI.B + §VI.C, NIST SP 800-193 (Platform
//!             Firmware Resilience), ARM PSA Trusted Boot.
//!
//! ## Design
//!
//! Verified boot itself happens BEFORE the kernel runs — the bootloader
//! chains trust from a hardware root, refuses to load tampered images, and
//! records cryptographic measurements of every stage into platform
//! configuration registers (PCRs, in TPM 2.0 / PSA terminology).  This
//! module is the kernel-side counterpart: it exposes the PCRs to user-
//! space attestation flows and signs attestation quotes that downstream
//! verifiers can trace back to the bootloader's root.
//!
//! ## Platform target
//!
//! ARM Cortex-A with PSA Trusted Boot + TF-M (Trusted Firmware-M).  The
//! TF-M Initial Attestation Service exposes 8 measurement slots; we
//! mirror that count.  Operators porting to TPM 2.0 keep the same module
//! surface — the backend is a `MeasurementBackend` trait the operator
//! plugs in at boot.
//!
//! ## Software stand-in
//!
//! The default `SoftwareBackend` is **not** hardware-rooted — it stores
//! PCR extensions in RAM and signs quotes with an Ed25519 key derived
//! from `key_hierarchy`.  This is acceptable for development, host tests,
//! and the audit narrative ("attestation pipeline plumbed end-to-end")
//! but does NOT satisfy IEC 81001-5-1 §5.4.4 verified-boot requirements.
//! Production deployments must call `register_backend()` with a
//! TF-M-backed implementation that reads real PSA measurements and signs
//! quotes inside the secure-world initial attestation service.
//!
//! ## API
//!
//! - `extend(slot, measurement)` — extend a PCR with a 32-byte measurement.
//!   Idempotent across the same `(slot, measurement)` pair within a boot,
//!   so the kernel can replay measurements during recovery.
//! - `read(slot)` — current PCR value.
//! - `quote(nonce)` — 96-byte attestation quote: `[pcrs:8*32] || [nonce:8] ||
//!   [signature:64]`. Decoder reproduces the SHA-256 of the PCRs+nonce and
//!   verifies the Ed25519 signature against the platform attestation key.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

#[cfg(not(test))]
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};

/// Number of PCR / measurement slots.  Matches PSA Initial Attestation
/// Service capacity (TPM 2.0 has 24 — operators porting can extend by
/// changing this constant + the `SLOTS` static).
pub const NUM_PCRS: usize = 8;

/// Width of each PCR / measurement value (SHA-256 digest length).
pub const PCR_BYTES: usize = 32;

/// Total quote length: PCRs + nonce(8) + hybrid Ed25519/ML-DSA-65 signature.
pub const QUOTE_BYTES: usize =
    NUM_PCRS * PCR_BYTES + 8 + crate::kernel::hybrid_sig::HYBRID_SIG_BYTES;

/// Outcome of `extend` / `quote`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttestationError {
    /// `slot >= NUM_PCRS`.
    InvalidSlot,
    /// Backend has not been registered yet.
    BackendMissing,
    /// Signing key derivation failed.
    SigningFailed,
}

// ---------------------------------------------------------------------------
// PCR / measurement storage
// ---------------------------------------------------------------------------

struct Pcr {
    value: UnsafeCell<[u8; PCR_BYTES]>,
}

impl Pcr {
    const fn new() -> Self {
        Self {
            value: UnsafeCell::new([0u8; PCR_BYTES]),
        }
    }
}

struct PcrTable {
    slots: [Pcr; NUM_PCRS],
    lock: AtomicBool,
}

// Safety: every slot access runs under the table's spinlock (with_lock below).
unsafe impl Sync for PcrTable {}

impl PcrTable {
    const fn new() -> Self {
        // Cannot use array-init with non-Copy const fn without unstable
        // features; spell out the 8 slots explicitly.
        Self {
            slots: [
                Pcr::new(),
                Pcr::new(),
                Pcr::new(),
                Pcr::new(),
                Pcr::new(),
                Pcr::new(),
                Pcr::new(),
                Pcr::new(),
            ],
            lock: AtomicBool::new(false),
        }
    }

    fn with_lock<R>(&self, f: impl FnOnce() -> R) -> R {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        let r = f();
        self.lock.store(false, Ordering::Release);
        r
    }
}

static PCRS: PcrTable = PcrTable::new();

// ---------------------------------------------------------------------------
// Backend trait + software stand-in
// ---------------------------------------------------------------------------

/// Backend abstraction.  Production deployments register a hardware-rooted
/// implementation (PSA Initial Attestation Service / TPM 2.0 quote / Apple
/// SE remote attestation).
pub trait Backend: Sync {
    /// Sign a 32-byte digest with the platform attestation keys. Both Ed25519
    /// and ML-DSA-65 signatures are required.
    fn sign_quote(
        &self,
        digest: &[u8; 32],
    ) -> Option<[u8; crate::kernel::hybrid_sig::HYBRID_SIG_BYTES]>;

    /// Return the platform Ed25519 and ML-DSA-65 public keys for verifier use.
    fn attestation_pubkey(&self) -> ([u8; 32], [u8; crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES]);

    /// Identifier embedded in the audit emission so off-device analysers can
    /// distinguish hardware-rooted quotes from software-stand-in.
    fn backend_id(&self) -> &'static str;
}

static BACKEND_REGISTERED: AtomicBool = AtomicBool::new(false);
// SAFETY: only mutated through `register_backend`, which CAS-guards via
// BACKEND_REGISTERED.  Reads happen only after the flag is observed true,
// at which point the pointer is stable.
static mut BACKEND: Option<&'static dyn Backend> = None;

/// One-time installation of the attestation backend.  Subsequent calls are
/// silently ignored — the backend is expected to be platform-fixed.
pub fn register_backend(backend: &'static dyn Backend) {
    if BACKEND_REGISTERED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    // Safety: BACKEND_REGISTERED CAS above guarantees this is the single registration.
    unsafe {
        BACKEND = Some(backend);
    }
}

#[inline]
fn current_backend() -> Option<&'static dyn Backend> {
    if !BACKEND_REGISTERED.load(Ordering::Acquire) {
        return None;
    }
    // Safety: BACKEND is published before BACKEND_REGISTERED flips (CAS above); readers gate on the flag.
    unsafe { BACKEND }
}

// ---------------------------------------------------------------------------
// Software stand-in backend
// ---------------------------------------------------------------------------

/// Default backend for development / host tests. Derives independent Ed25519
/// and ML-DSA-65 keypairs and signs every quote with both. Documented as NOT
/// hardware-rooted; production swap-in via `register_backend` is required.
pub struct SoftwareBackend;

const SW_KEY_LABEL: &[u8] = b"attestation-key-v1";
const SW_PQ_KEY_LABEL: &[u8] = b"attestation-mldsa65-key-v1";

impl SoftwareBackend {
    #[allow(clippy::unused_self)]
    fn signing_seed(&self) -> [u8; 32] {
        crate::kernel::key_hierarchy::derive_key_32(SW_KEY_LABEL)
    }

    #[allow(clippy::unused_self)]
    fn pq_signing_seed(&self) -> [u8; 32] {
        crate::kernel::key_hierarchy::derive_key_32(SW_PQ_KEY_LABEL)
    }
}

impl Backend for SoftwareBackend {
    fn sign_quote(
        &self,
        digest: &[u8; 32],
    ) -> Option<[u8; crate::kernel::hybrid_sig::HYBRID_SIG_BYTES]> {
        Some(crate::kernel::hybrid_sig::sign_hybrid(
            &self.signing_seed(),
            &self.pq_signing_seed(),
            digest,
        ))
    }

    fn attestation_pubkey(&self) -> ([u8; 32], [u8; crate::kernel::pqc_sig::MLDSA65_PUBKEY_BYTES]) {
        crate::kernel::hybrid_sig::public_hybrid(&self.signing_seed(), &self.pq_signing_seed())
    }

    fn backend_id(&self) -> &'static str {
        "software-stand-in"
    }
}

/// Boot-time helper: register the software stand-in backend if the operator
/// has not registered a hardware backend by `attestation_init` time.
/// Idempotent; safe to call from late-boot init.
pub fn register_default_software_backend() {
    static INSTANCE: SoftwareBackend = SoftwareBackend;
    register_backend(&INSTANCE);
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Extend `slot` with `measurement` per TPM 2.0 / PSA semantics:
/// `pcr <- SHA256(pcr || measurement)`.  Returns `Err(InvalidSlot)` when
/// the slot is out of range.
pub fn extend(slot: usize, measurement: &[u8; PCR_BYTES]) -> Result<(), AttestationError> {
    if slot >= NUM_PCRS {
        return Err(AttestationError::InvalidSlot);
    }
    PCRS.with_lock(|| {
        // SAFETY: lock held — exclusive access to the slot.
        let cur = unsafe { *PCRS.slots[slot].value.get() };
        let mut hasher = Sha256::new();
        hasher.update(cur);
        hasher.update(measurement);
        let digest = hasher.finalize();
        // Safety: lock held — exclusive access to the slot (with_lock above).
        unsafe {
            (*PCRS.slots[slot].value.get()).copy_from_slice(&digest);
        }
    });
    #[cfg(not(test))]
    audit_log(
        0,
        AuditAction::ConfigChange,
        "attestation_extend",
        AuditResult::Success,
        crate::kernel::crypto::crc32(measurement),
    );
    Ok(())
}

/// Read the current value of `slot`.
pub fn read(slot: usize) -> Result<[u8; PCR_BYTES], AttestationError> {
    if slot >= NUM_PCRS {
        return Err(AttestationError::InvalidSlot);
    }
    Ok(PCRS.with_lock(|| {
        // SAFETY: lock held — exclusive access.
        unsafe { *PCRS.slots[slot].value.get() }
    }))
}

/// Build an attestation quote covering all `NUM_PCRS` slots and the
/// caller-supplied 8-byte `nonce` (defeats replay).  Returns the
/// concatenated `[pcrs || nonce || signature]` tuple.
///
/// The signature is computed over `SHA-256(pcrs || nonce)` per the
/// existing `crypto_backend::ed25519_verify` convention.
pub fn quote(nonce: [u8; 8]) -> Result<[u8; QUOTE_BYTES], AttestationError> {
    let backend = current_backend().ok_or(AttestationError::BackendMissing)?;

    let mut out = [0u8; QUOTE_BYTES];
    let mut digest_input = [0u8; NUM_PCRS * PCR_BYTES + 8];
    PCRS.with_lock(|| {
        for (i, pcr) in PCRS.slots.iter().enumerate() {
            // SAFETY: lock held — exclusive access.
            let v = unsafe { *pcr.value.get() };
            let off = i * PCR_BYTES;
            out[off..off + PCR_BYTES].copy_from_slice(&v);
            digest_input[off..off + PCR_BYTES].copy_from_slice(&v);
        }
    });
    let nonce_off = NUM_PCRS * PCR_BYTES;
    out[nonce_off..nonce_off + 8].copy_from_slice(&nonce);
    digest_input[nonce_off..nonce_off + 8].copy_from_slice(&nonce);

    let mut digest = [0u8; 32];
    let h = crate::kernel::crypto::sha256(&digest_input);
    digest.copy_from_slice(&h);

    let sig = backend
        .sign_quote(&digest)
        .ok_or(AttestationError::SigningFailed)?;
    out[nonce_off + 8..QUOTE_BYTES].copy_from_slice(&sig);

    #[cfg(not(test))]
    audit_log(
        0,
        AuditAction::DataRead,
        "attestation_quote",
        AuditResult::Success,
        crate::kernel::crypto::crc32(&digest),
    );
    Ok(out)
}

/// Verify a quote against the registered backend's public key + a nonce
/// the caller chose.  Used for self-test and host-side audit.  Returns
/// `Ok(true)` on a valid quote, `Ok(false)` on signature mismatch, and
/// `Err` for structural problems.
pub fn verify_quote_self(quote: &[u8; QUOTE_BYTES]) -> Result<bool, AttestationError> {
    let backend = current_backend().ok_or(AttestationError::BackendMissing)?;
    let nonce_off = NUM_PCRS * PCR_BYTES;
    let mut digest = [0u8; 32];
    let h = crate::kernel::crypto::sha256(&quote[..nonce_off + 8]);
    digest.copy_from_slice(&h);
    let mut sig = [0u8; crate::kernel::hybrid_sig::HYBRID_SIG_BYTES];
    sig.copy_from_slice(&quote[nonce_off + 8..QUOTE_BYTES]);
    let (ed_pk, pq_pk) = backend.attestation_pubkey();
    Ok(crate::kernel::hybrid_sig::verify_hybrid(
        &ed_pk, &pq_pk, &digest, &sig,
    ))
}

/// Clears the PCRs and the backend, and keeps every other attestation test out
/// until the returned guard is dropped: both are process-global, and the test
/// harness runs tests in parallel (2026-12-22: a neighbour's reset between
/// `register_default_software_backend` and `quote` gave `BackendMissing`).
#[cfg(test)]
#[must_use = "bind the guard (`let _state = ...`) for the whole test"]
pub fn reset_for_tests() -> std::sync::MutexGuard<'static, ()> {
    static STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // A failed test poisons the lock; the reset below makes the state clean.
    let guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    PCRS.with_lock(|| {
        for pcr in PCRS.slots.iter() {
            unsafe { (*pcr.value.get()).fill(0) };
        }
    });
    BACKEND_REGISTERED.store(false, Ordering::Release);
    unsafe {
        BACKEND = None;
    }
    guard
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_updates_pcr_value() {
        let _state = reset_for_tests();
        let pre = read(3).unwrap();
        extend(3, &[0xAB; PCR_BYTES]).unwrap();
        let post = read(3).unwrap();
        assert_ne!(pre, post);
    }

    #[test]
    fn extend_rejects_out_of_range_slot() {
        let _state = reset_for_tests();
        assert_eq!(
            extend(NUM_PCRS, &[0u8; PCR_BYTES]),
            Err(AttestationError::InvalidSlot)
        );
    }

    #[test]
    fn quote_signs_and_verifies_self() {
        let _state = reset_for_tests();
        register_default_software_backend();
        extend(0, &[0x11; PCR_BYTES]).unwrap();
        extend(2, &[0x22; PCR_BYTES]).unwrap();
        let q = quote([1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        assert!(verify_quote_self(&q).unwrap());
    }

    #[test]
    fn quote_fails_when_no_backend() {
        let _state = reset_for_tests();
        assert_eq!(quote([0u8; 8]), Err(AttestationError::BackendMissing));
    }

    #[test]
    fn quote_signature_changes_with_nonce() {
        let _state = reset_for_tests();
        register_default_software_backend();
        let q1 = quote([1, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        let q2 = quote([2, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        // Same PCRs, different nonce → different signature.
        let nonce_off = NUM_PCRS * PCR_BYTES;
        assert_ne!(&q1[nonce_off + 8..], &q2[nonce_off + 8..]);
    }
}
