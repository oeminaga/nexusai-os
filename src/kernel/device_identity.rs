//! Device TLS server identity — the only holder of `KeyRole::TlsServerIdentity`.
//!
//! KEYS-5 (2026-09-29 gap review [security-crypto-trust-v01/-02/-03], appendix
//! security-crypto-trust-v04): the TLS server used to present a synthetic
//! "DER-like" certificate containing trusted-key slot 0xD604 and to sign
//! `CertificateVerify` with the SAME 32 bytes interpreted as an Ed25519 seed —
//! every handshake disclosed the signing key (or, when the slot held the OTA
//! public key, anyone could forge `CertificateVerify`).  The identity now comes
//! only from the build-embedded branding `tls_key_pem` + `tls_cert_pem`
//! (per-device, from `tools/provision_device.py` or `NEXUSAI_TLS`_*_PATH), is
//! checked for cert/key agreement at boot, and is never exposed outside this
//! module: callers get a signature, not the key.  With no identity every TLS
//! listener refuses the handshake before `ServerHello` (fail closed).
//!
//! Renewed certificate (Plan D Task 3, 2026-11-26, feature `cert-bundle`):
//! the KEY stays build-embedded and write-once, but the CERTIFICATE served
//! for it can be renewed from a verified trust bundle
//! (`cert_bundle_svc::identity_for(<board serial>)`).  A renewal is adopted
//! only when its SPKI is the provisioned key and its notAfter is strictly
//! later than the certificate served now (and, with the clock set, not
//! already past); it is persisted to `RENEWED_CERT_PATH` (certificate only,
//! kernel-written) and restored at boot before any TLS listener starts.  A
//! corrupt or foreign persisted certificate is ignored with one audit row and
//! the build-embedded certificate stays in force.
//!
//! Controls: HIPAA §164.312(e)(1), IEC 81001-5-1 §5.4.5, IEC 62443-4-2 CR 1.2,
//! SOC 2 CC6.7, CC6.1 (credential lifecycle).  Sealing the key in hardware is
//! the ROT workstream.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::kernel::identity_material::{self, IdentityKey};
#[cfg(feature = "cert-bundle")]
use spin::Mutex;

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TlsIdentityStatus {
    Uninitialized = 0,
    Ready = 1,
    /// branding `tls_key_pem` / `tls_cert_pem` not embedded.
    NotProvisioned = 2,
    KeyInvalid = 3,
    CertInvalid = 4,
    /// The certificate's SPKI is not the private key's public key.
    CertKeyMismatch = 5,
}

impl TlsIdentityStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Ready => "ready",
            Self::NotProvisioned => "not-provisioned",
            Self::KeyInvalid => "key-invalid",
            Self::CertInvalid => "cert-invalid",
            Self::CertKeyMismatch => "cert-key-mismatch",
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Ready,
            2 => Self::NotProvisioned,
            3 => Self::KeyInvalid,
            4 => Self::CertInvalid,
            5 => Self::CertKeyMismatch,
            _ => Self::Uninitialized,
        }
    }
}

struct Identity {
    key: IdentityKey,
    cert_der: Vec<u8>,
}

struct IdentityCell(UnsafeCell<Option<Identity>>);

// SAFETY: written at most once — `load()` claims `WRITTEN` with a
// compare-exchange before its single write, and `Ready` is published in
// `STATUS` (Release) only after that write; `identity()` hands out a
// reference only after observing `Ready` (Acquire), so no reader can see the
// write in progress and nothing writes afterwards.  `init()` runs on the boot
// core before any TLS listener is initialised (main.rs orders it before
// https/grpc/medical listener init).  The renewed certificate (Plan D Task 3)
// deliberately does NOT live here: it is the lock-protected `RENEWED`
// overlay, so this cell really is immutable after init.
unsafe impl Sync for IdentityCell {}

static IDENTITY: IdentityCell = IdentityCell(UnsafeCell::new(None));
static WRITTEN: AtomicBool = AtomicBool::new(false);
static STATUS: AtomicU8 = AtomicU8::new(0);
static MIOT_MISMATCH_REPORTED: AtomicBool = AtomicBool::new(false);

/// Load the identity from the build-embedded branding constants.
pub fn init() -> TlsIdentityStatus {
    let status = match (
        crate::kernel::branding::TLS_KEY_PEM,
        crate::kernel::branding::TLS_CERT_PEM,
    ) {
        (Some(key_pem), Some(cert_pem)) => load(key_pem, cert_pem),
        _ => TlsIdentityStatus::NotProvisioned,
    };
    STATUS.store(status as u8, Ordering::Release);
    status
}

fn load(key_pem: &[u8], cert_pem: &[u8]) -> TlsIdentityStatus {
    let Ok(key) = identity_material::parse_tls_key_pem(key_pem) else {
        return TlsIdentityStatus::KeyInvalid;
    };
    let Some(cert_der) =
        identity_material::pem_decode(cert_pem, identity_material::LABEL_CERTIFICATE)
    else {
        return TlsIdentityStatus::CertInvalid;
    };
    install(key, cert_der)
}

fn install(key: IdentityKey, cert_der: Vec<u8>) -> TlsIdentityStatus {
    if !identity_material::cert_matches_key(&cert_der, &key) {
        return TlsIdentityStatus::CertKeyMismatch;
    }
    if WRITTEN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        // A second load never overwrites the cell (write-once, see
        // IdentityCell); report what the first one published.
        return status();
    }
    // SAFETY: see IdentityCell — the compare-exchange above makes this the
    // only write, and STATUS is not yet Ready, so nobody reads the cell.
    unsafe {
        *IDENTITY.0.get() = Some(Identity { key, cert_der });
    }
    TlsIdentityStatus::Ready
}

/// Host-test seam: load a fixed identity (no PEM private key in the tree).
/// Write-once like `init()`; later calls report the first identity's status.
#[cfg(test)]
pub fn init_for_test(key: IdentityKey, cert_der: &[u8]) -> TlsIdentityStatus {
    let status = install(key, cert_der.to_vec());
    if status == TlsIdentityStatus::Ready {
        STATUS.store(status as u8, Ordering::Release);
    }
    status
}

pub fn status() -> TlsIdentityStatus {
    TlsIdentityStatus::from_u8(STATUS.load(Ordering::Acquire))
}

fn identity() -> Option<&'static Identity> {
    if status() != TlsIdentityStatus::Ready {
        return None;
    }
    // SAFETY: see IdentityCell — immutable after init().
    unsafe { (*IDENTITY.0.get()).as_ref() }
}

/// `SignatureScheme` the identity signs `CertificateVerify` with.
pub fn scheme() -> Option<[u8; 2]> {
    identity().map(|id| id.key.scheme())
}

/// Which certificate is served for the identity key (`cert status`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CertSource {
    /// The build-embedded (provisioned) certificate.
    Provisioned,
    /// A MIoT-rotated certificate (/etc/miot/device.crt) for the same key.
    Rotated,
    /// A renewal adopted from a verified trust bundle (Plan D Task 3).
    Renewed,
}

impl CertSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Provisioned => "provisioned",
            Self::Rotated => "rotated (miot)",
            Self::Renewed => "renewed (bundle)",
        }
    }
}

/// The MIoT-rotated certificate when its SPKI is the identity key; a
/// mismatching one is ignored (logged + audited once).
fn miot_cert(key: &IdentityKey) -> Option<Vec<u8>> {
    let pem = crate::kernel::miot::get_active_cert_pem()?;
    let der = crate::kernel::miot::pem_to_der(pem)?;
    if identity_material::cert_matches_key(&der, key) {
        crate::kernel::miot::clear_cert_reload_flag();
        return Some(der);
    }
    if !MIOT_MISMATCH_REPORTED.swap(true, Ordering::AcqRel) {
        crate::kernel::logging::log_security(
            0,
            "tls",
            "miot-cert-select",
            "/etc/miot/device.crt",
            crate::kernel::logging::LogOutcome::Denied,
            "spki-does-not-match-identity-key",
        );
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::CapabilityDeny,
            "tls_miot_cert_spki_mismatch",
            crate::kernel::audit::AuditResult::Denied,
            0,
        );
    }
    None
}

/// THE certificate selection, shared by every consumer (server listeners,
/// the outbound client's opt-in client auth, `cert status`):
/// base = the MIoT-rotated certificate if it matches the key, else the
/// provisioned one (unchanged behaviour); a bundle-renewed certificate
/// replaces the base only while its notAfter is strictly later
/// (`prefer_renewed`).  Every candidate carries the SAME key, so whichever is
/// chosen, `CertificateVerify` from `sign_cert_verify` stays valid.
fn select<R>(f: impl FnOnce(CertSource, &[u8]) -> R) -> Option<R> {
    let id = identity()?;
    let miot = miot_cert(&id.key);
    let (source, base): (CertSource, &[u8]) = match miot.as_deref() {
        Some(der) => (CertSource::Rotated, der),
        None => (CertSource::Provisioned, &id.cert_der),
    };
    #[cfg(feature = "cert-bundle")]
    if let Some(renewed) = renewed_snapshot() {
        if prefer_renewed(renewed.not_after, cert_not_after(base)) {
            return Some(f(CertSource::Renewed, &renewed.der));
        }
    }
    Some(f(source, base))
}

/// Run `f` with the certificate to present (see `select`).  `None` when no
/// identity is loaded.
///
/// Per-handshake consistency: a renewal is switched in only by
/// `adopt_renewed` / `restore_renewed`, which run on core 0 from the main
/// loop (boot, `cert load`, `cert sync`, the check-in tick), and every TLS
/// handshake flight that reads the certificate is also built on core 0 inside
/// one synchronous call (`tls.rs` `handle_client_hello` reads it for the
/// flight-size estimate and then for the Certificate message; `tls_client`
/// copies it once).  So no switch can land between those reads — and even if
/// one did, the key is the same, so the `CertificateVerify` still verifies.
pub fn with_served_cert<R>(f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    select(|_, der| f(der))
}

/// Server `CertificateVerify` signature over `transcript` (RFC 8446 §4.4.3).
pub fn sign_cert_verify(transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)> {
    identity_material::sign_cert_verify(&identity()?.key, transcript)
}

/// Client `CertificateVerify` signature over `transcript` (RFC 8446 §4.4.3,
/// client context string) for the outbound TLS client's opt-in client
/// authentication (`TlsClientSession::set_client_auth`, Plan D Task 1,
/// 2026-11-26).  Same contract as `sign_cert_verify`: callers get a
/// signature, never the key.
pub fn sign_client_cert_verify(transcript: &[u8; 32]) -> Option<([u8; 2], Vec<u8>)> {
    identity_material::sign_client_cert_verify(&identity()?.key, transcript)
}

// ── Renewed certificate overlay (Plan D Task 3, 2026-11-26) ────────────────

/// Kernel-written, certificate DER only (never key bytes).  `format fs`
/// wipes it, which falls back to the build-embedded certificate.
#[cfg(feature = "cert-bundle")]
pub const RENEWED_CERT_PATH: &str = crate::kernel::fs_write_policy::TLS_IDENTITY_CERT_PATH;

/// `x509_cert_info`'s bound; a larger file is corrupt by definition.
#[cfg(feature = "cert-bundle")]
const RENEWED_CERT_MAX: usize = 8192;

#[cfg(feature = "cert-bundle")]
struct Renewed {
    der: Vec<u8>,
    not_after: u64,
}

/// The overlay.  Readers (`select`, per handshake) `try_lock` and CLONE the
/// bytes out, so no callback ever runs under the lock and a contended read
/// simply serves the base certificate (same key, still valid); the writers
/// (`adopt_renewed`, `restore_renewed`, core 0 only) hold it just for the
/// swap.  The lock therefore cannot deadlock a listener.
#[cfg(feature = "cert-bundle")]
static RENEWED: Mutex<Option<Renewed>> = Mutex::new(None);

/// SHA-256 of the last refused candidate: a refusal is audited once per
/// distinct certificate, not on every boot / sync re-offering the same one.
#[cfg(feature = "cert-bundle")]
static LAST_REFUSED: Mutex<Option<[u8; 32]>> = Mutex::new(None);

#[cfg(feature = "cert-bundle")]
fn renewed_snapshot() -> Option<Renewed> {
    let guard = RENEWED.try_lock()?;
    let renewed = guard.as_ref()?;
    Some(Renewed {
        der: renewed.der.clone(),
        not_after: renewed.not_after,
    })
}

#[cfg(feature = "cert-bundle")]
fn cert_not_after(der: &[u8]) -> Option<u64> {
    crate::kernel::x509_cert_info::validity(der).map(|(_, not_after)| not_after)
}

#[cfg(feature = "cert-bundle")]
fn cert_validity(der: &[u8]) -> Option<(u64, u64)> {
    crate::kernel::x509_cert_info::validity(der)
}

/// `MIoT` vs bundle precedence: the renewal wins only with a strictly later
/// notAfter than the base (MIoT-rotated or provisioned) certificate; an
/// unparsable base loses to a parsable renewal.  Ties keep the base, so an
/// operator's `MIoT` rotation is not overridden by an equal-lifetime renewal.
pub fn prefer_renewed(renewed_not_after: u64, base_not_after: Option<u64>) -> bool {
    base_not_after.is_none_or(|base| renewed_not_after > base)
}

/// Adoption rule for a key-matching candidate.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RenewalDecision {
    Adopt,
    /// notAfter equal to or earlier than the served certificate's: the
    /// normal case for every bundle after adoption — silent.
    NotNewer,
    /// Already past notAfter by the (set) board clock.
    Expired,
    /// notBefore still in the future by the (set) board clock (Task 3 review
    /// m2): peers — and certsvc's own check-in — would refuse it, so it is
    /// not served yet.  The bundle keeps offering it: `cert_bundle_svc`
    /// re-offers the active bundle's entry after every successful check-in,
    /// so it is adopted once valid.
    NotYetValid,
    /// The board clock is unset, so the validity window cannot be judged
    /// (fix round 2, 2026-11-26, review N-4).  Not adopted and not refused:
    /// switching then could replace a valid overlay with one whose notBefore
    /// is still in the future, and nothing re-judged it once the clock was
    /// set.  `cert_bundle_svc` re-offers the entry at the start of every
    /// check-in attempt and after every 204, so it is adopted on the first
    /// one after the clock is set.  Cost: a board that never gets a clock
    /// keeps presenting its current certificate.
    ClockUnset,
}

/// `served_not_after = None` skips the "strictly later" rule (the signed
/// bundle replacing a differing overlay, see `adopt`).
pub fn renewal_decision(
    candidate_not_before: u64,
    candidate_not_after: u64,
    served_not_after: Option<u64>,
    now: Option<u64>,
) -> RenewalDecision {
    if served_not_after.is_some_and(|served| candidate_not_after <= served) {
        RenewalDecision::NotNewer
    } else if let Some(now) = now {
        if candidate_not_after <= now {
            RenewalDecision::Expired
        } else if candidate_not_before > now {
            RenewalDecision::NotYetValid
        } else {
            RenewalDecision::Adopt
        }
    } else {
        RenewalDecision::ClockUnset
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AdoptOutcome {
    Adopted {
        not_after: u64,
    },
    /// Switched in RAM, but the overlay file could not be written; the next
    /// boot re-adopts it from the stored bundle (`cert_bundle_svc`).
    AdoptedNotPersisted {
        not_after: u64,
    },
    NotNewer,
    /// `other-key`, `malformed`, `expired` or `not-yet-valid` (audited once
    /// per certificate).
    Refused(&'static str),
    /// The overlay lock was contended (never blocked on: the tick path takes
    /// no blocking lock, Task 3 review m5).  Nothing switched; the next
    /// successful check-in, bundle or boot offers it again.
    Deferred,
    /// No identity loaded: nothing to renew.
    NotReady,
    /// The board clock is unset: nothing switched, nothing audited; offered
    /// again at the next attempt (`RenewalDecision::ClockUnset`).
    ClockUnset,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RestoreOutcome {
    Absent,
    Restored {
        not_after: u64,
    },
    /// `corrupt`, `other-key` or `read`: ignored, provisioned served.
    Ignored(&'static str),
    NotReady,
}

#[cfg(feature = "cert-bundle")]
fn audit_identity(result: crate::kernel::audit::AuditResult, label: &str) {
    use crate::kernel::audit::AuditResult;
    use crate::kernel::logging::LogOutcome;
    crate::kernel::audit::audit_log(
        u32::MAX,
        crate::kernel::audit::AuditAction::ConfigChange,
        "tls_identity",
        result,
        crate::kernel::crypto::crc32(label.as_bytes()),
    );
    let outcome = match result {
        AuditResult::Success => LogOutcome::Success,
        AuditResult::Failure => LogOutcome::Failure,
        AuditResult::Denied => LogOutcome::Denied,
    };
    crate::kernel::logging::log_security(
        u64::from(crate::kernel::audit::current_tick()),
        "tls",
        "identity-renewal",
        "tls_identity",
        outcome,
        label,
    );
}

#[cfg(feature = "cert-bundle")]
fn refuse(cert_der: &[u8], reason: &'static str) -> AdoptOutcome {
    let fingerprint = crate::kernel::crypto::sha256(cert_der);
    // try_lock (review m5): a contended memo audits anyway — at worst one
    // repeated row, never a blocked tick.
    let first = LAST_REFUSED.try_lock().is_none_or(|mut last| {
        let first = *last != Some(fingerprint);
        *last = Some(fingerprint);
        first
    });
    if first {
        audit_identity(
            crate::kernel::audit::AuditResult::Denied,
            &alloc::format!("identity-renewal-refused:{reason}"),
        );
    }
    AdoptOutcome::Refused(reason)
}

/// Adopt `cert_der` (a renewed certificate for THIS board's serial, taken
/// from a VERIFIED bundle) as the served certificate for NEW handshakes:
/// key check (`identity_material::cert_matches_key` against the provisioned
/// key, which never leaves this module), within its validity window by a set
/// clock; with no overlay adopted yet, strictly later notAfter than the
/// certificate served now; with one, the signed bundle's differing entry
/// replaces it (the same rule as boot, Task 3 review m2b).  Never with the
/// clock unset (fix round 2, review N-4).  Then persist, then switch.
/// Core 0.
#[cfg(feature = "cert-bundle")]
pub fn adopt_renewed(cert_der: &[u8]) -> AdoptOutcome {
    adopt(cert_der)
}

/// Boot variant (Plan D Task 3 follow-up): the active bundle was just
/// VERIFIED, the persisted overlay file was not (it is only key-bound).  When
/// the bundle carries an entry for this board that differs from the restored
/// overlay, the bundle's entry REPLACES the overlay — even when it is older —
/// so a raw write to the file cannot outlive the next boot.  Same key /
/// malformed / expired refusals as `adopt_renewed`; with no overlay restored
/// it is exactly `adopt_renewed`.
///
/// Since the Task 3 review (m2b) the runtime path applies the same rule, so
/// boot and runtime agree: both are `adopt`.
#[cfg(feature = "cert-bundle")]
pub fn adopt_renewed_from_boot_bundle(cert_der: &[u8]) -> AdoptOutcome {
    adopt(cert_der)
}

#[cfg(feature = "cert-bundle")]
fn adopt(cert_der: &[u8]) -> AdoptOutcome {
    let Some(id) = identity() else {
        return AdoptOutcome::NotReady;
    };
    let (not_before, not_after) = match cert_validity(cert_der) {
        Some(validity) if cert_der.len() <= RENEWED_CERT_MAX => validity,
        _ => return refuse(cert_der, "malformed"),
    };
    if !identity_material::cert_matches_key(cert_der, &id.key) {
        return refuse(cert_der, "other-key");
    }
    let now = crate::kernel::wallclock::now_unix_secs();
    // An overlay is adopted (or restored from the file): the signed
    // bundle's entry is the authority, so a DIFFERING entry replaces it even
    // when it is older — e.g. a CA-rotation re-issue with a shorter lifetime
    // — and a far-future notAfter can never ratchet the board shut (m2b).
    let current = match RENEWED.try_lock() {
        Some(guard) => guard.as_ref().map(|r| (r.der == cert_der, r.not_after)),
        None => return AdoptOutcome::Deferred,
    };
    let (served, label) = match current {
        Some((true, _)) => return AdoptOutcome::NotNewer,
        Some((false, current_not_after)) => (
            None,
            if not_after > current_not_after {
                "identity-renewed"
            } else {
                "identity-overlay-replaced-by-bundle"
            },
        ),
        None => (
            select(|_, der| cert_not_after(der)).flatten(),
            "identity-renewed",
        ),
    };
    match renewal_decision(not_before, not_after, served, now) {
        RenewalDecision::NotNewer => AdoptOutcome::NotNewer,
        RenewalDecision::Expired => refuse(cert_der, "expired"),
        RenewalDecision::NotYetValid => refuse(cert_der, "not-yet-valid"),
        RenewalDecision::ClockUnset => AdoptOutcome::ClockUnset,
        RenewalDecision::Adopt => switch_to(cert_der, not_after, label),
    }
}

#[cfg(feature = "cert-bundle")]
fn switch_to(cert_der: &[u8], not_after: u64, label: &'static str) -> AdoptOutcome {
    // Persist first, then switch.  A failed write still switches for this
    // boot: refusing would leave the board on a certificate that is about to
    // expire because of a full or failing FS, and the stored bundle carries
    // the renewal, so `cert_bundle_svc::boot_restore` re-adopts it anyway.
    // No blocking lock on the tick path (review m5): the lock is free here
    // in practice (every holder is core-0 code that does not pump), but a
    // contended lock defers the switch before anything is written.
    if RENEWED.try_lock().is_none() {
        return AdoptOutcome::Deferred;
    }
    let persisted = crate::kernel::fs::upsert_file_path(RENEWED_CERT_PATH, cert_der).is_ok();
    let Some(mut overlay) = RENEWED.try_lock() else {
        // Contended between the two checks (unreachable on core 0): the file
        // already carries it, so the next boot serves it; RAM keeps the old
        // one until then.
        return AdoptOutcome::Deferred;
    };
    *overlay = Some(Renewed {
        der: cert_der.to_vec(),
        not_after,
    });
    drop(overlay);
    if persisted {
        audit_identity(crate::kernel::audit::AuditResult::Success, label);
        AdoptOutcome::Adopted { not_after }
    } else {
        audit_identity(
            crate::kernel::audit::AuditResult::Failure,
            "identity-renewed-not-persisted",
        );
        AdoptOutcome::AdoptedNotPersisted { not_after }
    }
}

#[cfg(feature = "cert-bundle")]
fn ignore_overlay(label: &'static str) -> RestoreOutcome {
    audit_identity(
        crate::kernel::audit::AuditResult::Denied,
        &alloc::format!("identity-overlay-ignored:{label}"),
    );
    RestoreOutcome::Ignored(label)
}

/// Boot: load the persisted renewal (before any TLS listener starts —
/// `cert_bundle_svc::boot_restore` runs between `init()` and the listener
/// inits in main.rs).  Corrupt, foreign or expired → one audit row,
/// provisioned certificate served.  The file is kernel-written from a
/// verified bundle (and kernel-only in `fs_write_policy`), re-bound to the
/// key here, and overridden by the verified bundle's entry right after
/// (`adopt_renewed_from_boot_bundle`).  What a raw writer of the file can
/// still achieve, when the active bundle has no entry for this board: serve
/// a non-expired certificate for the SAME key — e.g. an older but still
/// valid one — or one no peer trusts (a denial of service).  Never another
/// key, so never impersonation (offline card writes are out of scope,
/// SECURITY.md).
///
/// `board_serial` is the image's `NEXUSAI_CERT_BOARD_SERIAL`.  Final review
/// m-8 (2026-11-26): "no serial provisioned means never adopt" is wholly
/// true only if a serial-less image also never SERVES an overlay left on the
/// card (by an earlier image that had a serial, or a raw write): such an
/// image cannot re-validate it against a bundle entry, so the file is
/// ignored (one `identity-overlay-ignored:no-board-serial` row per boot)
/// and the provisioned certificate is served.
#[cfg(feature = "cert-bundle")]
pub fn restore_renewed(board_serial: Option<&str>) -> RestoreOutcome {
    use crate::kernel::fs::{self, FsError};
    let Some(id) = identity() else {
        return RestoreOutcome::NotReady;
    };
    let size = match fs::stat_path(RENEWED_CERT_PATH) {
        Ok((_, size)) => size,
        Err(FsError::NotFound) => return RestoreOutcome::Absent,
        Err(_) => return ignore_overlay("read"),
    };
    if board_serial.is_none() {
        return ignore_overlay("no-board-serial");
    }
    let Some(size) = usize::try_from(size)
        .ok()
        .filter(|size| *size <= RENEWED_CERT_MAX)
    else {
        return ignore_overlay("corrupt");
    };
    let mut der = alloc::vec![0u8; size];
    match fs::read_file_path(RENEWED_CERT_PATH, &mut der) {
        Ok(read) => der.truncate(read),
        Err(FsError::BufferTooSmall) => return ignore_overlay("corrupt"),
        Err(_) => return ignore_overlay("read"),
    }
    let Some((not_before, not_after)) = cert_validity(&der) else {
        return ignore_overlay("corrupt");
    };
    if !identity_material::cert_matches_key(&der, &id.key) {
        return ignore_overlay("other-key");
    }
    // Same clock rule as adoption: a certificate already past notAfter
    // (clock set) is never served from the file.
    match renewal_decision(
        not_before,
        not_after,
        None,
        crate::kernel::wallclock::now_unix_secs(),
    ) {
        RenewalDecision::Expired => return ignore_overlay("expired"),
        RenewalDecision::NotYetValid => return ignore_overlay("not-yet-valid"),
        // Clock unset: the file was written only after a validity check
        // under a SET clock (adoption needs one since fix round 2), so it
        // is still served; the bundle's entry is re-judged once the clock
        // is set (`ClockUnset` above).
        RenewalDecision::Adopt | RenewalDecision::NotNewer | RenewalDecision::ClockUnset => {}
    }
    // Boot, before any listener: never contended; try_lock all the same
    // (review m5), a contended lock ignores the file for this boot.
    let Some(mut overlay) = RENEWED.try_lock() else {
        return ignore_overlay("busy");
    };
    *overlay = Some(Renewed { der, not_after });
    RestoreOutcome::Restored { not_after }
}

/// `cert status`: which certificate is served and its notAfter.
#[cfg(feature = "cert-bundle")]
pub fn served_identity() -> Option<(CertSource, Option<u64>)> {
    select(|source, der| (source, cert_not_after(der)))
}

/// Host-test seam: forget the RAM overlay and the refusal memo (a reboot).
#[cfg(all(test, feature = "cert-bundle"))]
pub fn reset_renewal_for_test() {
    *RENEWED.lock() = None;
    *LAST_REFUSED.lock() = None;
}
