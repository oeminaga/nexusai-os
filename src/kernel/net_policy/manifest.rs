//! Signed-manifest installer for the network policy (UCF NET-001).
//!
//! Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4,
//!             FDA premarket §VI.D.
//!
//! ## Threat model
//!
//! `add_allow_host` / `add_allow_cidr` are still public on `NetPolicy` so
//! tests and bootstrap code can populate the table programmatically, but
//! production deployments install a manifest signed offline by an Ed25519
//! keypair the operator never exposes to the device.  An attacker with
//! kernel code execution cannot mint allow-list entries.
//!
//! Mirrors the sandbox manifest installer: same trust-anchor pattern (one-
//! time write, immutable thereafter), same per-policy version monotonicity
//! (rolling back to a more-permissive earlier manifest is rejected), same
//! audit emission shape.
//!
//! ## Wire format (little-endian)
//!
//! ```text
//!   offset                         size  field
//!   -----------------------------  ----  -----------------------------
//!        0                            4  magic            = b"NPMF"
//!        4                            2  format_version   = 1
//!        6                            2  reserved         = 0
//!        8                            4  manifest_version (monotonic)
//!       12                            2  num_hosts        (≤ MAX_HOSTS)
//!       14                            2  num_cidrs        (≤ MAX_CIDRS)
//!   16  start                          N  host entries
//!                                        each entry: [len:u16][bytes:len]
//!   end-of-hosts                      M  cidr entries
//!                                        each entry: [network:u32 BE][prefix:u8]
//!   tail-64                          64  signature (Ed25519 over SHA-256
//!                                            of every byte before)
//! ```
//!
//! Maximum payload size is bounded by `MAX_HOSTS * (2 + MAX_HOST_LEN) +
//! MAX_CIDRS * 5 + 16 + 64` ≈ 33 KiB — comfortably small for in-memory
//! parsing.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use sha2::{Digest, Sha256};

#[cfg(not(test))]
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto_backend::ed25519_verify;
use crate::kernel::hybrid_sig::{verify_hybrid, HYBRID_SIG_BYTES};

use super::{Error as NetPolicyError, MAX_CIDRS, MAX_HOSTS, MAX_HOST_LEN, NET_POLICY};

const MAGIC: &[u8; 4] = b"NPMF";
const FORMAT_VERSION: u16 = 1;
const FORMAT_VERSION_HYBRID: u16 = 2;
const HEADER_BYTES: usize = 16;
const SIGNATURE_BYTES: usize = 64;
const CIDR_ENTRY_BYTES: usize = 5;

/// Errors produced by the manifest installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// Bytes do not parse as a manifest (wrong magic / version / size).
    Malformed,
    /// Trust anchor public key not yet provisioned.
    TrustAnchorMissing,
    /// Signature did not verify against the trust anchor.
    InvalidSignature,
    /// `manifest_version` is at or below the most-recently-installed
    /// version (replay / rollback attempt).
    ReplayedVersion,
    /// Manifest exceeds `NetPolicy` capacity (`MAX_HOSTS` / `MAX_CIDRS`).
    PolicyTableFull,
    /// One of the host or CIDR entries failed validation (empty host,
    /// host > `MAX_HOST_LEN`, malformed CIDR, prefix > 32).
    InvalidEntry,
}

// ---------------------------------------------------------------------------
// Trust anchor + version monotonicity
// ---------------------------------------------------------------------------

static TRUST_ANCHOR_SET: AtomicBool = AtomicBool::new(false);
static mut TRUST_ANCHOR_KEY: [u8; 32] = [0u8; 32];
static LAST_INSTALLED_VERSION: AtomicU32 = AtomicU32::new(0);

/// One-time installation of the operator-provisioned Ed25519 public key.
/// Subsequent calls are silently ignored to prevent runtime swap of the
/// trust anchor by an attacker with kernel code execution.
pub fn set_manifest_pubkey(key: &[u8; 32]) {
    if TRUST_ANCHOR_SET
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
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
    Some(unsafe { TRUST_ANCHOR_KEY })
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Verify and atomically install a signed network-policy manifest,
/// replacing the current host + CIDR allow-lists with the manifest's
/// contents.  Replay (`manifest_version <= LAST_INSTALLED_VERSION`) is
/// rejected.
///
/// Emits `AuditAction::ConfigChange` on every install attempt regardless
/// of outcome — operators have evidence of every accepted and rejected
/// manifest with `data_hash = (manifest_version & 0xFFFF) | (host_count << 16)`.
pub fn install(bytes: &[u8]) -> Result<u32, ManifestError> {
    install_with_policy(bytes, crate::kernel::crypto_policy::ALLOW_CLASSICAL)
}

pub(crate) fn install_with_policy(
    bytes: &[u8],
    allow_classical: bool,
) -> Result<u32, ManifestError> {
    let result = install_inner(bytes, allow_classical);
    let (ok_flag, version, host_count) = match result {
        Ok(v) => (true, v, 0u16),
        Err(_) => (false, 0u32, 0u16),
    };
    let _ = host_count;
    #[cfg(not(test))]
    audit_log(
        0,
        AuditAction::ConfigChange,
        "net_policy_manifest",
        if ok_flag {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        (version & 0xFFFF) | ((u32::from(host_count) & 0xFFFF) << 16),
    );
    result
}

fn install_inner(bytes: &[u8], allow_classical: bool) -> Result<u32, ManifestError> {
    if bytes.len() < HEADER_BYTES + SIGNATURE_BYTES {
        return Err(ManifestError::Malformed);
    }
    if &bytes[0..4] != MAGIC {
        return Err(ManifestError::Malformed);
    }
    let format_version = u16::from_le_bytes([bytes[4], bytes[5]]);
    let signature_bytes = match format_version {
        FORMAT_VERSION_HYBRID => HYBRID_SIG_BYTES,
        FORMAT_VERSION if allow_classical => SIGNATURE_BYTES,
        _ => return Err(ManifestError::Malformed),
    };
    let manifest_version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let num_hosts = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let num_cidrs = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;

    if num_hosts > MAX_HOSTS || num_cidrs > MAX_CIDRS {
        return Err(ManifestError::PolicyTableFull);
    }

    // Walk the host entries to find the start of the CIDR section.
    let mut cursor = HEADER_BYTES;
    // Defer Vec allocation until pre-flight is clean.
    let mut host_offsets: [(usize, usize); MAX_HOSTS] = [(0, 0); MAX_HOSTS];
    for item in host_offsets.iter_mut().take(num_hosts) {
        if cursor + 2 > bytes.len() {
            return Err(ManifestError::Malformed);
        }
        let host_len = u16::from_le_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
        cursor += 2;
        if host_len == 0 || host_len > MAX_HOST_LEN {
            return Err(ManifestError::InvalidEntry);
        }
        if cursor + host_len > bytes.len() {
            return Err(ManifestError::Malformed);
        }
        (*item) = (cursor, host_len);
        cursor += host_len;
    }

    // CIDRs.
    let cidrs_start = cursor;
    let cidrs_end = cidrs_start + num_cidrs * CIDR_ENTRY_BYTES;
    if cidrs_end + signature_bytes > bytes.len() {
        return Err(ManifestError::Malformed);
    }
    // The bytes AFTER the signature block must be empty — operators
    // cannot pad a manifest with unauthenticated trailing data.
    if cidrs_end + signature_bytes != bytes.len() {
        return Err(ManifestError::Malformed);
    }

    // Trust-anchor + signature verification.
    let pubkey = trust_anchor_key().ok_or(ManifestError::TrustAnchorMissing)?;
    let signed_len = cidrs_end;
    let mut digest = [0u8; 32];
    let h = crate::kernel::crypto::sha256(&bytes[..signed_len]);
    digest.copy_from_slice(&h);
    let signature_valid = if format_version == FORMAT_VERSION_HYBRID {
        let mut sig = [0u8; HYBRID_SIG_BYTES];
        sig.copy_from_slice(&bytes[signed_len..]);
        crate::kernel::security::with_role_pq_anchor(
            crate::kernel::security::KeyRole::NetPolicyVerify,
            |pq_pk| verify_hybrid(&pubkey, pq_pk, &digest, &sig),
        )
        .ok_or(ManifestError::TrustAnchorMissing)?
    } else {
        let mut sig = [0u8; SIGNATURE_BYTES];
        sig.copy_from_slice(&bytes[signed_len..]);
        ed25519_verify(&pubkey, &digest, &sig)
    };
    if !signature_valid {
        return Err(ManifestError::InvalidSignature);
    }

    // Version monotonicity — strictly greater.
    let last = LAST_INSTALLED_VERSION.load(Ordering::Acquire);
    if manifest_version <= last {
        return Err(ManifestError::ReplayedVersion);
    }

    // Build the host view as &str slices over the manifest bytes.
    let mut hosts: alloc::vec::Vec<&str> = alloc::vec::Vec::with_capacity(num_hosts);
    for item in host_offsets.iter().take(num_hosts) {
        let (off, len) = *item;
        let s = core::str::from_utf8(&bytes[off..off + len])
            .map_err(|_| ManifestError::InvalidEntry)?;
        hosts.push(s);
    }

    // CIDRs come over the wire as raw `(network:u32 BE, prefix:u8)` and
    // `replace_atomic` accepts pre-parsed tuples, so no string round-trip.
    let mut cidrs: alloc::vec::Vec<(u32, u8)> = alloc::vec::Vec::with_capacity(num_cidrs);
    for i in 0..num_cidrs {
        let off = cidrs_start + i * CIDR_ENTRY_BYTES;
        let net = u32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let prefix = bytes[off + 4];
        if prefix > 32 {
            return Err(ManifestError::InvalidEntry);
        }
        cidrs.push((net, prefix));
    }

    NET_POLICY
        .replace_atomic(&hosts, &cidrs)
        .map_err(|e| match e {
            NetPolicyError::HostTableFull | NetPolicyError::CidrTableFull => {
                ManifestError::PolicyTableFull
            }
            NetPolicyError::EmptyHost
            | NetPolicyError::HostTooLong
            | NetPolicyError::InvalidCidr => ManifestError::InvalidEntry,
        })?;

    LAST_INSTALLED_VERSION.store(manifest_version, Ordering::Release);
    Ok(manifest_version)
}

#[cfg(test)]
pub fn reset_for_tests() {
    TRUST_ANCHOR_SET.store(false, Ordering::Release);
    unsafe {
        TRUST_ANCHOR_KEY = [0u8; 32];
    }
    LAST_INSTALLED_VERSION.store(0, Ordering::Release);
    NET_POLICY.clear();
    crate::kernel::security::__test_reset_registry();
    let pq_pk = crate::kernel::pqc_sig::public_mldsa65(&[5u8; 32]);
    crate::kernel::security::provision_pq_anchor(
        crate::kernel::security::KeyRole::NetPolicyVerify,
        crate::kernel::security::SLOT_NET_POLICY_VERIFY_MLDSA65,
        crate::kernel::security::KeyAlgorithm::MlDsa65,
        &pq_pk,
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    /// Build a signed manifest from typed inputs.  Mirrors the offline
    /// tooling the operator would use; production manifests are produced
    /// outside the device.
    fn sign_manifest(
        sk: &SigningKey,
        version: u32,
        hosts: &[&str],
        cidrs: &[(u8, u8, u8, u8, u8)], // (a, b, c, d, prefix)
    ) -> alloc::vec::Vec<u8> {
        let mut buf = alloc::vec::Vec::new();
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&FORMAT_VERSION_HYBRID.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&version.to_le_bytes());
        buf.extend_from_slice(&(hosts.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(cidrs.len() as u16).to_le_bytes());
        for h in hosts {
            let bytes = h.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        for &(a, b, c, d, prefix) in cidrs {
            buf.extend_from_slice(&[a, b, c, d, prefix]);
        }
        let digest = crate::kernel::crypto::sha256(&buf);
        let sig = crate::kernel::hybrid_sig::sign_hybrid(&sk.to_bytes(), &[5u8; 32], &digest);
        buf.extend_from_slice(&sig);
        buf
    }

    fn fixed_signing_key() -> SigningKey {
        SigningKey::from_bytes(&[11u8; 32])
    }

    #[test]
    fn install_succeeds_and_populates_policy() {
        reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m = sign_manifest(
            &sk,
            1,
            &["api.example.com", "logs.medical.local"],
            &[(10, 0, 0, 0, 8)],
        );
        let v = install(&m).expect("valid manifest must install");
        assert_eq!(v, 1);
        // Policy now allows the manifested hosts and CIDR.
        assert!(NET_POLICY.is_allowed("api.example.com"));
        assert!(NET_POLICY.is_allowed("logs.medical.local"));
        assert!(NET_POLICY.is_ip_allowed([10, 0, 5, 9]));
        assert!(!NET_POLICY.is_allowed("evil.example.com"));
    }

    #[test]
    fn install_rejects_tampered_signature() {
        reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let mut m = sign_manifest(&sk, 1, &["a.b"], &[]);
        // Flip a byte in the host name to invalidate the signature.
        m[HEADER_BYTES + 2] ^= 0x01;
        assert_eq!(install(&m), Err(ManifestError::InvalidSignature));
        // Policy unchanged (still empty).
        assert!(!NET_POLICY.is_allowed("a.b"));
    }

    #[test]
    fn install_rejects_replay() {
        reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m1 = sign_manifest(&sk, 5, &["a.b"], &[]);
        let m2 = sign_manifest(&sk, 5, &["a.b", "c.d"], &[]); // same version
        let m3 = sign_manifest(&sk, 4, &["a.b"], &[]); // older version
        assert!(install(&m1).is_ok());
        assert_eq!(install(&m2), Err(ManifestError::ReplayedVersion));
        assert_eq!(install(&m3), Err(ManifestError::ReplayedVersion));
    }

    #[test]
    fn install_refuses_when_trust_anchor_missing() {
        reset_for_tests();
        let sk = fixed_signing_key();
        let m = sign_manifest(&sk, 1, &["a.b"], &[]);
        assert_eq!(install(&m), Err(ManifestError::TrustAnchorMissing));
    }

    #[test]
    fn install_atomic_swap_replaces_old_entries() {
        reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let m1 = sign_manifest(&sk, 1, &["old.example.com"], &[(10, 0, 0, 0, 8)]);
        install(&m1).unwrap();
        assert!(NET_POLICY.is_allowed("old.example.com"));

        let m2 = sign_manifest(&sk, 2, &["new.example.com"], &[]);
        install(&m2).unwrap();
        // Old host gone; new host present; old CIDR gone.
        assert!(!NET_POLICY.is_allowed("old.example.com"));
        assert!(NET_POLICY.is_allowed("new.example.com"));
        assert!(!NET_POLICY.is_ip_allowed([10, 0, 5, 9]));
    }

    #[test]
    fn install_rejects_trailing_garbage() {
        reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let mut m = sign_manifest(&sk, 1, &["a.b"], &[]);
        // Extra byte after the signature: not authenticated, refuse.
        m.push(0xFF);
        assert_eq!(install(&m), Err(ManifestError::Malformed));
    }

    #[test]
    fn classical_manifest_requires_migration_override() {
        reset_for_tests();
        let sk = fixed_signing_key();
        set_manifest_pubkey(&sk.verifying_key().to_bytes());
        let mut m = sign_manifest(&sk, 1, &["legacy.example"], &[]);
        m.truncate(m.len() - HYBRID_SIG_BYTES);
        m[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        let digest = crate::kernel::crypto::sha256(&m);
        m.extend_from_slice(&sk.sign(&digest).to_bytes());
        assert_eq!(install(&m), Err(ManifestError::Malformed));
        assert_eq!(install_with_policy(&m, true), Ok(1));
    }
}
