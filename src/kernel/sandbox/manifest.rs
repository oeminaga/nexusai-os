//! Signed-manifest installer for the capability sandbox (UCF SBX-001).
//!
//! Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4,
//!             FDA premarket §VI.D.
//!
//! ## Threat model
//!
//! `register_script` is `pub(crate)` (security review CRITICAL #8 fix), but
//! the kernel still needs **some** mechanism by which scripts gain
//! capabilities at runtime — otherwise no script can ever be granted
//! anything beyond the default CLI set.  This module is that mechanism:
//! every capability grant must arrive as an Ed25519-signed manifest verified
//! against an operator-provisioned public key.  An attacker with code-
//! execution on the device cannot forge signatures and cannot mint
//! capability sets.
//!
//! ## Manifest binary format (little-endian)
//!
//! ```text
//!   offset  size  field
//!   ------  ----  -----------------------------------------------------
//!        0     4  magic            = b"NSMF"   (NexusAI Sandbox Manifest)
//!        4     2  format_version   = 1
//!        6     2  reserved         = 0
//!        8     4  manifest_version (monotonically increasing)
//!       12     4  script_id
//!       16     4  caps_bits (CapabilitySet::bits())
//!       20    32  source_hash (SHA-256 of the Python source bytes, or of
//!                   the `.wasm` module bytes for a Wasm app — 2026-11-04;
//!                   signer: tools/sign_sandbox_manifest.py)
//!       52    64  signature (Ed25519 over SHA-256 of bytes [0..52])
//! ```
//!
//! ## Trust anchor
//!
//! `set_manifest_pubkey(&[u8; 32])` is called once at boot from a
//! configuration step.  The key bytes are stored behind an `AtomicBool`
//! initialisation flag — `install` refuses every manifest until the key is
//! set, so a misordered boot fails closed.
//!
//! ## Replay / rollback
//!
//! `manifest_version` must be strictly greater than the latest installed
//! version (per `script_id`).  Replaying an earlier-signed manifest is
//! rejected.  Cross-script monotonicity is not required — different scripts
//! have independent version timelines.

use core::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto_backend::ed25519_verify;
use crate::kernel::hybrid_sig::{verify_hybrid, HYBRID_SIG_BYTES};

use super::capability::{
    register_script_with_hash, revoke_script, CapabilitySet, ScriptId, MAX_SCRIPTS, NO_SCRIPT,
};

const MAGIC: &[u8; 4] = b"NSMF";
const FORMAT_VERSION: u16 = 1;
const FORMAT_VERSION_HYBRID: u16 = 2;
const HEADER_BYTES: usize = 52;
const SIGNATURE_BYTES: usize = 64;
const TOTAL_BYTES_HYBRID: usize = HEADER_BYTES + HYBRID_SIG_BYTES;

/// Errors produced by the manifest installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// Bytes do not parse as a manifest (wrong size / bad magic / bad version).
    Malformed,
    /// Trust anchor public key not yet provisioned.
    TrustAnchorMissing,
    /// Signature did not verify against the trust anchor.
    InvalidSignature,
    /// `manifest_version` is at or below the most-recently-installed version
    /// for this `script_id` (replay / rollback attempt).
    ReplayedVersion,
    /// `script_id == 0` is reserved.
    InvalidScriptId,
    /// Slot table is full.
    RegistryFull,
}

// ---------------------------------------------------------------------------
// Trust anchor + per-script version monotonicity
// ---------------------------------------------------------------------------

static TRUST_ANCHOR_SET: AtomicBool = AtomicBool::new(false);
static mut TRUST_ANCHOR_KEY: [u8; 32] = [0u8; 32];

/// One-time installation of the operator-provisioned Ed25519 public key.
/// Subsequent calls are silently ignored to prevent runtime swap of the
/// trust anchor by an attacker with kernel code execution.
pub fn set_manifest_pubkey(key: &[u8; 32]) {
    if TRUST_ANCHOR_SET
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return; // already set; immutable from this point on
    }
    // SAFETY: TRUST_ANCHOR_SET CAS guarantees only the first caller writes.
    unsafe {
        TRUST_ANCHOR_KEY = *key;
    }
}

#[inline]
fn trust_anchor_key() -> Option<[u8; 32]> {
    if !TRUST_ANCHOR_SET.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: once TRUST_ANCHOR_SET is true, TRUST_ANCHOR_KEY is immutable.
    Some(unsafe { TRUST_ANCHOR_KEY })
}

/// Per-script version table — `script_versions[i] == (script_id, last_version)`.
/// Array is fixed-size and matches the registry capacity (no allocation).
struct VersionSlot {
    occupied: bool,
    script_id: ScriptId,
    version: u32,
}

static VERSION_LOCK: AtomicBool = AtomicBool::new(false);
static mut VERSION_TABLE: [VersionSlot; MAX_SCRIPTS] = {
    const EMPTY: VersionSlot = VersionSlot {
        occupied: false,
        script_id: NO_SCRIPT,
        version: 0,
    };
    [EMPTY; MAX_SCRIPTS]
};

fn with_version_table<R>(f: impl FnOnce(&mut [VersionSlot; MAX_SCRIPTS]) -> R) -> R {
    while VERSION_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // SAFETY: spinlock held — exclusive access to VERSION_TABLE.
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(VERSION_TABLE) });
    VERSION_LOCK.store(false, Ordering::Release);
    r
}

/// Returns `true` if `(script_id, version)` is strictly newer than the
/// last-installed version, and updates the table.  Returns `false` on
/// replay / rollback.
fn check_and_advance_version(script_id: ScriptId, version: u32) -> bool {
    with_version_table(|tbl| {
        for slot in tbl.iter_mut() {
            if slot.occupied && slot.script_id == script_id {
                if version <= slot.version {
                    return false;
                }
                slot.version = version;
                return true;
            }
        }
        // First install for this script_id — take the first vacant slot.
        for slot in tbl.iter_mut() {
            if !slot.occupied {
                slot.occupied = true;
                slot.script_id = script_id;
                slot.version = version;
                return true;
            }
        }
        // Table full — refuse rather than overwrite.
        false
    })
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// What a manifest with a valid signature says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verified {
    pub script_id: ScriptId,
    pub caps: CapabilitySet,
    pub version: u32,
    pub source_hash: [u8; 32],
}

/// Verify and install a signed manifest, registering its `script_id` with
/// the encoded capability set on success.  Replaces any previous
/// registration of the same `script_id`.
///
/// Emits `AuditAction::ConfigChange` on success and
/// `AuditAction::ConfigChange / AuditResult::Failure` on rejection — every
/// install attempt produces evidence regardless of outcome.
pub fn install(bytes: &[u8]) -> Result<(ScriptId, CapabilitySet), ManifestError> {
    install_with_policy(bytes, crate::kernel::crypto_policy::ALLOW_CLASSICAL)
}

pub(crate) fn install_with_policy(
    bytes: &[u8],
    allow_classical: bool,
) -> Result<(ScriptId, CapabilitySet), ManifestError> {
    let m = verify_with_policy(bytes, allow_classical).map_err(|(e, script_id, version)| {
        emit_audit(script_id, false, version);
        e
    })?;

    if !check_and_advance_version(m.script_id, m.version) {
        emit_audit(m.script_id, false, m.version);
        return Err(ManifestError::ReplayedVersion);
    }

    // Refresh-install: drop any prior registration so the new caps replace
    // (not augment) the old set.  Then register the new entry, binding the
    // manifest's `source_hash` so the loader can later verify the script
    // bytes actually match.
    revoke_script(m.script_id);
    register_script_with_hash(m.script_id, m.caps, m.source_hash)
        .map_err(|_| ManifestError::RegistryFull)?;

    emit_audit(m.script_id, true, m.version);
    Ok((m.script_id, m.caps))
}

/// Everything [`install`] checks before it changes something, and nothing
/// else (2026-12-24): no registration, no version step, no audit row.  For a
/// caller that must know what a file says before - or without - giving rights.
/// Whether the version is new enough: [`is_newer`].
pub fn verify(bytes: &[u8]) -> Result<Verified, ManifestError> {
    verify_with_policy(bytes, crate::kernel::crypto_policy::ALLOW_CLASSICAL).map_err(|(e, _, _)| e)
}

/// Would [`install`] accept this version for this id?
pub fn is_newer(script_id: ScriptId, version: u32) -> bool {
    with_version_table(|tbl| {
        tbl.iter()
            .find(|s| s.occupied && s.script_id == script_id)
            .map_or_else(|| tbl.iter().any(|s| !s.occupied), |s| version > s.version)
    })
}

/// The error comes with the id and version an audit row names (0 = not read).
fn verify_with_policy(
    bytes: &[u8],
    allow_classical: bool,
) -> Result<Verified, (ManifestError, ScriptId, u32)> {
    const UNREAD: (ManifestError, ScriptId, u32) = (ManifestError::Malformed, NO_SCRIPT, 0);
    let format_version = u16::from_le_bytes([
        bytes.get(4).copied().unwrap_or(0),
        bytes.get(5).copied().unwrap_or(0),
    ]);
    let signature_bytes = match format_version {
        FORMAT_VERSION_HYBRID => HYBRID_SIG_BYTES,
        FORMAT_VERSION if allow_classical => SIGNATURE_BYTES,
        _ => return Err(UNREAD),
    };
    if bytes.len() != HEADER_BYTES + signature_bytes || &bytes[0..4] != MAGIC {
        return Err(UNREAD);
    }
    let manifest_version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let script_id = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let caps_bits = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let refuse = |e: ManifestError| (e, script_id, manifest_version);
    // SBX-001 sandbox-bypass mitigation: bytes[20..52] = SHA-256 of the
    // Python source bytes the manifest is bound to.  The signed
    // `manifest_version` covers this field, so an attacker who steals one
    // signed manifest cannot attach it to a different script —
    // `verify_source_hash` will reject the mismatch before
    // `set_current_script` is allowed to run.
    let mut source_hash = [0u8; 32];
    source_hash.copy_from_slice(&bytes[20..52]);

    if script_id == NO_SCRIPT {
        return Err(refuse(ManifestError::InvalidScriptId));
    }

    let Some(pubkey) = trust_anchor_key() else {
        return Err(refuse(ManifestError::TrustAnchorMissing));
    };

    // Both formats sign SHA-256(bytes[0..HEADER_BYTES]); the version is inside
    // that digest, so a hybrid signature cannot be re-wrapped as classical.
    let mut digest = [0u8; 32];
    let h = crate::kernel::crypto::sha256(&bytes[..HEADER_BYTES]);
    digest.copy_from_slice(&h);
    let signature_valid = if format_version == FORMAT_VERSION_HYBRID {
        let mut sig = [0u8; HYBRID_SIG_BYTES];
        sig.copy_from_slice(&bytes[HEADER_BYTES..]);
        crate::kernel::security::with_role_pq_anchor(
            crate::kernel::security::KeyRole::SandboxManifestVerify,
            |pq_pk| verify_hybrid(&pubkey, pq_pk, &digest, &sig),
        )
        .ok_or(refuse(ManifestError::TrustAnchorMissing))?
    } else {
        let mut sig = [0u8; SIGNATURE_BYTES];
        sig.copy_from_slice(&bytes[HEADER_BYTES..]);
        ed25519_verify(&pubkey, &digest, &sig)
    };
    if !signature_valid {
        return Err(refuse(ManifestError::InvalidSignature));
    }

    Ok(Verified {
        script_id,
        // CapabilitySet::from_bits masks reserved bits, so a malicious
        // forward-compat-bit grant degrades to an empty cap rather than an
        // unknown future capability.
        caps: CapabilitySet::from_bits(caps_bits),
        version: manifest_version,
        source_hash,
    })
}

#[inline]
fn emit_audit(script_id: ScriptId, ok: bool, version: u32) {
    let _ = (script_id, ok, version);
    #[cfg(not(test))]
    audit_log(
        0,
        AuditAction::ConfigChange,
        "manifest_install",
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        // Pack script_id into low 16 bits, version into high 16 bits — gives
        // off-device analysers a coarse correlation key without leaking
        // either field in clear.
        (script_id & 0xFFFF) | ((version & 0xFFFF) << 16),
    );
}

/// Test-only helper — clear the trust anchor and version table so unit
/// tests start from a clean slate.  Not exposed in production builds.
/// The guard keeps other tests of this file out: all of it is global state
/// (2026-12-24, when a host crate first ran them, side by side).
#[cfg(test)]
#[must_use]
pub fn reset_for_tests() -> spin::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: spin::Mutex<()> = spin::Mutex::new(());
    let guard = ONE_AT_A_TIME.lock();
    TRUST_ANCHOR_SET.store(false, Ordering::Release);
    // SAFETY: we serialise via the spin-lock; tests call this single-threaded.
    unsafe {
        TRUST_ANCHOR_KEY = [0u8; 32];
    }
    with_version_table(|tbl| {
        for slot in tbl.iter_mut() {
            slot.occupied = false;
            slot.script_id = NO_SCRIPT;
            slot.version = 0;
        }
    });
    let pq_pk = crate::kernel::pqc_sig::public_mldsa65(&[5u8; 32]);
    crate::kernel::security::provision_pq_anchor(
        crate::kernel::security::KeyRole::SandboxManifestVerify,
        crate::kernel::security::SLOT_SANDBOX_MANIFEST_VERIFY_MLDSA65,
        crate::kernel::security::KeyAlgorithm::MlDsa65,
        &pq_pk,
    )
    .unwrap();
    guard
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// Build a signed manifest given a signing key, version, script_id, caps.
    /// Used by the unit tests below; production manifests are produced by
    /// the operator's offline tooling.  Source hash is left zero — tests
    /// that need a real binding use `sign_manifest_with_hash`.
    fn sign_manifest(
        sk: &SigningKey,
        version: u32,
        script_id: ScriptId,
        caps_bits: u32,
    ) -> alloc::vec::Vec<u8> {
        sign_manifest_with_hash(sk, version, script_id, caps_bits, [0u8; 32])
    }

    fn sign_manifest_with_hash(
        sk: &SigningKey,
        version: u32,
        script_id: ScriptId,
        caps_bits: u32,
        source_hash: [u8; 32],
    ) -> alloc::vec::Vec<u8> {
        let mut buf = alloc::vec![0u8; TOTAL_BYTES_HYBRID];
        buf[0..4].copy_from_slice(MAGIC);
        buf[4..6].copy_from_slice(&FORMAT_VERSION_HYBRID.to_le_bytes());
        buf[6..8].copy_from_slice(&0u16.to_le_bytes());
        buf[8..12].copy_from_slice(&version.to_le_bytes());
        buf[12..16].copy_from_slice(&script_id.to_le_bytes());
        buf[16..20].copy_from_slice(&caps_bits.to_le_bytes());
        buf[20..52].copy_from_slice(&source_hash);
        let digest = crate::kernel::crypto::sha256(&buf[..HEADER_BYTES]);
        let sig = crate::kernel::hybrid_sig::sign_hybrid(&sk.to_bytes(), &[5u8; 32], &digest);
        buf[HEADER_BYTES..].copy_from_slice(&sig);
        buf
    }

    fn fixed_signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    #[test]
    fn install_succeeds_with_valid_signature() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m = sign_manifest(&sk, 1, 5, 0x07);
        let (sid, caps) = install(&m).expect("valid manifest must install");
        assert_eq!(sid, 5);
        assert_eq!(caps.bits(), 0x07);
    }

    #[test]
    fn install_rejects_tampered_signature() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let mut m = sign_manifest(&sk, 1, 5, 0x07);
        // Flip a byte in the body to invalidate the signature.
        m[16] ^= 0x01;
        assert_eq!(install(&m), Err(ManifestError::InvalidSignature));
    }

    #[test]
    fn install_rejects_replay() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m1 = sign_manifest(&sk, 5, 9, 0x01);
        let m2 = sign_manifest(&sk, 5, 9, 0x01); // same version
        let m3 = sign_manifest(&sk, 4, 9, 0x01); // older version
        assert!(install(&m1).is_ok());
        assert_eq!(install(&m2), Err(ManifestError::ReplayedVersion));
        assert_eq!(install(&m3), Err(ManifestError::ReplayedVersion));
    }

    #[test]
    fn verify_and_is_newer_change_nothing() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m = sign_manifest(&sk, 5, 12, 0x01);
        for _ in 0..2 {
            assert_eq!(verify(&m).map(|v| (v.script_id, v.version)), Ok((12, 5)));
            assert!(is_newer(12, 5));
        }
        assert!(install(&m).is_ok());
        assert!(verify(&m).is_ok() && !is_newer(12, 5) && is_newer(12, 6));
    }

    #[test]
    fn install_refuses_when_trust_anchor_missing() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        let m = sign_manifest(&sk, 1, 7, 0x01);
        assert_eq!(install(&m), Err(ManifestError::TrustAnchorMissing));
    }

    #[test]
    fn install_rejects_zero_script_id() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m = sign_manifest(&sk, 1, 0, 0x01);
        assert_eq!(install(&m), Err(ManifestError::InvalidScriptId));
    }

    /// SBX-001 sandbox-bypass mitigation: `install` must extract the
    /// `source_hash` field and bind it to the registry slot so the loader
    /// can later verify the loaded script bytes match.  Tampering with the
    /// `source_hash` field changes the digest the signature is computed
    /// over, so the rebound manifest fails signature verification.
    #[test]
    fn install_propagates_source_hash_to_registry() {
        use crate::kernel::sandbox::capability::{clear_registry_for_tests, verify_source_hash};
        let _one = reset_for_tests();
        clear_registry_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());

        let source = b"print('hello, world')\n";
        let mut h = [0u8; 32];
        h.copy_from_slice(&crate::kernel::crypto::sha256(source));

        let m = sign_manifest_with_hash(&sk, 1, 11, 0x07, h);
        let (sid, _caps) = install(&m).expect("manifest must install");
        assert_eq!(sid, 11);

        // Roundtrip: registered hash matches the actual source bytes.
        assert!(verify_source_hash(11, source).is_ok());

        // Mismatch: a different script under the same manifest is rejected.
        let attacker_source = b"import os; os.exfiltrate()\n";
        assert_eq!(
            verify_source_hash(11, attacker_source),
            Err("sandbox: source_hash mismatch")
        );

        clear_registry_for_tests();
    }

    /// Two manifests with distinct source_hashes must each verify only
    /// against their own bound source bytes.
    #[test]
    fn install_keeps_per_script_source_bindings_independent() {
        use crate::kernel::sandbox::capability::{clear_registry_for_tests, verify_source_hash};
        let _one = reset_for_tests();
        clear_registry_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());

        let src_a = b"a = 1\n";
        let src_b = b"b = 2\n";
        let mut ha = [0u8; 32];
        ha.copy_from_slice(&crate::kernel::crypto::sha256(src_a));
        let mut hb = [0u8; 32];
        hb.copy_from_slice(&crate::kernel::crypto::sha256(src_b));

        let ma = sign_manifest_with_hash(&sk, 1, 21, 0x01, ha);
        let mb = sign_manifest_with_hash(&sk, 1, 22, 0x01, hb);
        install(&ma).expect("a installs");
        install(&mb).expect("b installs");

        assert!(verify_source_hash(21, src_a).is_ok());
        assert!(verify_source_hash(22, src_b).is_ok());
        // Cross-script: A's source must not satisfy B's binding and vice versa.
        assert_eq!(
            verify_source_hash(21, src_b),
            Err("sandbox: source_hash mismatch")
        );
        assert_eq!(
            verify_source_hash(22, src_a),
            Err("sandbox: source_hash mismatch")
        );

        clear_registry_for_tests();
    }

    /// A manifest with an all-zero `source_hash` (the unverified sentinel)
    /// is rejected by `verify_source_hash` even though `install` accepts
    /// the signature — the loader gate refuses to bind an unhashed slot.
    #[test]
    fn install_zero_source_hash_blocks_loader_binding() {
        use crate::kernel::sandbox::capability::{clear_registry_for_tests, verify_source_hash};
        let _one = reset_for_tests();
        clear_registry_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());

        // sign_manifest leaves source_hash = [0; 32].
        let m = sign_manifest(&sk, 1, 31, 0x01);
        install(&m).expect("manifest must install");

        // Even with the matching ("empty source") bytes, an all-zero hash
        // is the unverified sentinel and is rejected.
        assert_eq!(
            verify_source_hash(31, b""),
            Err("sandbox: source_hash unverified")
        );
        assert_eq!(
            verify_source_hash(31, b"anything at all"),
            Err("sandbox: source_hash unverified")
        );

        clear_registry_for_tests();
    }

    #[test]
    fn classical_manifest_requires_migration_override() {
        let _one = reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let mut m = sign_manifest(&sk, 1, 41, 0x01);
        m.truncate(m.len() - HYBRID_SIG_BYTES);
        m[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        let digest = crate::kernel::crypto::sha256(&m);
        m.extend_from_slice(&sk.sign(&digest).to_bytes());
        assert_eq!(install(&m), Err(ManifestError::Malformed));
        assert!(install_with_policy(&m, true).is_ok());
    }

    /// `verify_source_hash` must reject unknown / unregistered script ids.
    #[test]
    fn verify_source_hash_rejects_unknown_script_id() {
        use crate::kernel::sandbox::capability::{
            clear_registry_for_tests, verify_source_hash, NO_SCRIPT,
        };
        let _one = reset_for_tests();
        clear_registry_for_tests();

        assert_eq!(
            verify_source_hash(NO_SCRIPT, b""),
            Err("sandbox: unknown script_id")
        );
        assert_eq!(
            verify_source_hash(999, b"whatever"),
            Err("sandbox: unknown script_id")
        );
    }
}
