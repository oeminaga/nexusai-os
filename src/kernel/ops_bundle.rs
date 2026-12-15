//! Boot-time reader for the operator-supplied ops-bundle.
//!
//! Frameworks: SOC2 CC8.1, ISO 27001 A.5.10 + A.8.32, IEC 81001-5-1 §5.4.4.
//!
//! ## What this module does
//!
//! At early boot, after `fs::init()` has mounted the FAT root, the kernel
//! looks for a `nexusai-ops/` directory shipped alongside the kernel image
//! by `scripts/package_boot_media.sh --ops-bundle`.  Contents are loaded in
//! a fixed order:
//!
//!   nexusai-ops/manifest.toml             — bundle metadata + index
//!   nexusai-ops/keys/net_policy.pub.raw   — 32-byte trust anchor for NET-001
//!   nexusai-ops/keys/sandbox.pub.raw      — 32-byte trust anchor for SBX-001
//!   nexusai-ops/manifests/net_policy.bin  — first signed allow-list manifest
//!   nexusai-ops/manifests/sandbox/*.bin   — first signed sandbox manifests
//!
//! Each piece is optional — a partial bundle is fine.  Failures are logged
//! to `AUDIT_LOG` and the kernel continues with default-deny (the secure
//! posture).  The OS does NOT panic on a malformed bundle; it just refuses
//! to lift the corresponding control out of default-deny.
//!
//! ## Why a separate module
//!
//! The actual installers (`net_policy::manifest::install`,
//! `sandbox::manifest::install`) are unchanged.  This module is the
//! orchestration layer: read the FAT, validate trust-anchor lengths, hand
//! the manifest blob to the installer, emit audit on every step.  Keeping
//! it separate means ops-bundle reading can be skipped or stubbed in tests
//! and host targets without affecting the kernel security primitives.
//!
//! ## Failure modes
//!
//! - Missing `nexusai-ops/` directory  → no-op (default-deny holds).
//! - Trust anchor file with wrong length → audit DENIED, skip.
//! - Manifest install error              → audit DENIED with the
//!   `ManifestError` variant, skip.
//!
//! All four cases keep the kernel in a known-secure state — they never
//! relax policy below default-deny.

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto;

/// Top-level FAT directory the operator's ops-bundle is shipped under.
pub const BUNDLE_DIR: &str = "nexusai-ops";

const NET_POLICY_PUBKEY_PATH: &str = "/nexusai-ops/keys/net_policy.pub.raw";
const NET_POLICY_MLDSA65_PATH: &str = "/nexusai-ops/keys/net_policy_mldsa65.pub";
const SANDBOX_PUBKEY_PATH: &str = "/nexusai-ops/keys/sandbox.pub.raw";
const SANDBOX_MLDSA65_PATH: &str = "/nexusai-ops/keys/sandbox_mldsa65.pub";
const NET_POLICY_MANIFEST_PATH: &str = "/nexusai-ops/manifests/net_policy.bin";

/// Maximum bytes we'll read from a manifest file.  ~33 KiB covers the
/// largest possible net-policy manifest (`MAX_HOSTS` hosts of `MAX_HOST_LEN`
/// each + `MAX_CIDRS` CIDRs + signature).  Caps fail-closed against a
/// malicious bundle that points us at a multi-megabyte file.
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// Bootstrap entry point — call once from kernel init after `fs::init()`.
///
/// Idempotent: re-running has no effect because the kernel-side trust
/// anchors are one-time-write and manifest installs are version-monotonic.
pub fn load_from_fat() {
    match crate::kernel::fs::stat_path("/nexusai-ops") {
        Ok((crate::kernel::fs::NodeType::Directory, _)) => {}
        Ok(_) | Err(crate::kernel::fs::FsError::NotFound | _) => return,
    }

    audit_log(
        0,
        AuditAction::ConfigChange,
        "ops_bundle_load",
        AuditResult::Success,
        crypto::crc32(BUNDLE_DIR.as_bytes()),
    );

    // 1. Trust anchors first — without them the manifest installs below
    //    would fail with TrustAnchorMissing.
    load_pubkey(NET_POLICY_PUBKEY_PATH, "net_policy_pubkey", |k| {
        crate::kernel::net_policy::manifest::set_manifest_pubkey(k);
    });
    load_pubkey(SANDBOX_PUBKEY_PATH, "sandbox_pubkey", |k| {
        crate::kernel::sandbox::manifest::set_manifest_pubkey(k);
    });
    load_pq_anchor(
        NET_POLICY_MLDSA65_PATH,
        "net_policy_mldsa65",
        crate::kernel::security::KeyRole::NetPolicyVerify,
    );
    load_pq_anchor(
        SANDBOX_MLDSA65_PATH,
        "sandbox_mldsa65",
        crate::kernel::security::KeyRole::SandboxManifestVerify,
    );

    // 2. First-boot manifests.  Each is independent — a missing or
    //    malformed sandbox manifest must not block the net-policy one.
    load_net_policy_manifest();
    // Sandbox manifests are typically per-script; the first-boot bundle
    // can ship one or more under nexusai-ops/manifests/sandbox/.  We do
    // not enumerate the directory here because that requires fs API
    // surface that today returns errors on bare-metal; deferred until the
    // kernel exposes a stable directory iterator.  Operators that need a
    // first-boot sandbox manifest can ship `manifests/sandbox/default.bin`
    // and the bootstrap below picks it up.
    load_sandbox_manifest_if_present("/nexusai-ops/manifests/sandbox/default.bin");
}

// ---------------------------------------------------------------------------
// Pubkey loader
// ---------------------------------------------------------------------------

fn load_pubkey(path: &'static str, audit_resource: &'static str, install: impl FnOnce(&[u8; 32])) {
    let mut buf = [0u8; 32];
    let n = match read_fixed_size_file(path, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            audit_load_failure(audit_resource, e);
            return;
        }
    };
    if n != 32 {
        audit_log(
            0,
            AuditAction::ConfigChange,
            audit_resource,
            AuditResult::Denied,
            n as u32,
        );
        return;
    }
    install(&buf);
    audit_log(
        0,
        AuditAction::ConfigChange,
        audit_resource,
        AuditResult::Success,
        crypto::crc32(&buf),
    );
}

fn load_pq_anchor(
    path: &'static str,
    audit_resource: &'static str,
    role: crate::kernel::security::KeyRole,
) {
    let mut buf = alloc::vec![0u8; crate::kernel::security::MLDSA65_PUBKEY_BYTES];
    let n = match read_into_buffer(path, &mut buf) {
        Ok(n) => n,
        Err(e) => {
            audit_load_failure(audit_resource, e);
            return;
        }
    };
    if n != crate::kernel::security::MLDSA65_PUBKEY_BYTES {
        audit_log(
            0,
            AuditAction::ConfigChange,
            audit_resource,
            AuditResult::Denied,
            n as u32,
        );
        return;
    }
    let slot = role.pq_anchor_slot().expect("PQ signing role");
    let key: &[u8; crate::kernel::security::MLDSA65_PUBKEY_BYTES] = buf
        .as_slice()
        .try_into()
        .expect("length checked ML-DSA public key");
    let result = crate::kernel::security::provision_pq_anchor(
        role,
        slot,
        crate::kernel::security::KeyAlgorithm::MlDsa65,
        key,
    );
    audit_log(
        0,
        AuditAction::ConfigChange,
        audit_resource,
        if result.is_ok() {
            AuditResult::Success
        } else {
            AuditResult::Denied
        },
        crypto::crc32(&buf),
    );
}

// ---------------------------------------------------------------------------
// Manifest loaders
// ---------------------------------------------------------------------------

fn load_net_policy_manifest() {
    let mut buf = alloc::vec![0u8; MAX_MANIFEST_BYTES];
    let Ok(n) = read_into_buffer(NET_POLICY_MANIFEST_PATH, &mut buf) else {
        return;
    };
    let blob = &buf[..n];
    match crate::kernel::net_policy::manifest::install(blob) {
        Ok(version) => {
            // The install replaced the allow-list; keep the build-provisioned
            // cert check-in host on it (Plan D Task 2 review M3).
            #[cfg(feature = "cert-bundle")]
            crate::kernel::cert_bundle_svc::reassert_sync_destination();
            audit_log(
                0,
                AuditAction::ConfigChange,
                "ops_bundle_net_policy",
                AuditResult::Success,
                version,
            );
        }
        Err(_) => {
            audit_log(
                0,
                AuditAction::ConfigChange,
                "ops_bundle_net_policy",
                AuditResult::Denied,
                crypto::crc32(blob),
            );
        }
    }
}

fn load_sandbox_manifest_if_present(path: &'static str) {
    let mut buf = alloc::vec![0u8; MAX_MANIFEST_BYTES];
    let Ok(n) = read_into_buffer(path, &mut buf) else {
        return;
    };
    let blob = &buf[..n];
    match crate::kernel::sandbox::manifest::install(blob) {
        Ok((script_id, _)) => {
            audit_log(
                0,
                AuditAction::ConfigChange,
                "ops_bundle_sandbox",
                AuditResult::Success,
                script_id,
            );
        }
        Err(_) => {
            audit_log(
                0,
                AuditAction::ConfigChange,
                "ops_bundle_sandbox",
                AuditResult::Denied,
                crypto::crc32(blob),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// FAT read helpers — thin wrappers around fs::read_file_path that translate
// the fs error variants into a single OpaqueError so call-sites stay tidy.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum LoadError {
    NotFound,
    BufferTooSmall,
    Io,
}

/// Reads `path` into `buf` (which must be exactly large enough — the
/// 32-byte trust anchor case).  Returns the number of bytes read.
fn read_fixed_size_file(path: &'static str, buf: &mut [u8]) -> Result<usize, LoadError> {
    match crate::kernel::fs::read_file_path(path, buf) {
        Ok(n) => Ok(n),
        Err(crate::kernel::fs::FsError::NotFound) => Err(LoadError::NotFound),
        Err(crate::kernel::fs::FsError::BufferTooSmall) => Err(LoadError::BufferTooSmall),
        Err(_) => Err(LoadError::Io),
    }
}

fn read_into_buffer(path: &'static str, buf: &mut [u8]) -> Result<usize, LoadError> {
    read_fixed_size_file(path, buf)
}

fn audit_load_failure(resource: &'static str, e: LoadError) {
    let code = match e {
        LoadError::NotFound => 1u32,
        LoadError::BufferTooSmall => 2u32,
        LoadError::Io => 3u32,
    };
    // NotFound is the common case for an operator who did not ship that
    // particular file and is not a security event — we still emit the
    // entry so off-device analysers can see "operator chose not to ship X".
    audit_log(
        0,
        AuditAction::ConfigChange,
        resource,
        if matches!(e, LoadError::NotFound) {
            AuditResult::Failure
        } else {
            AuditResult::Denied
        },
        code,
    );
}
