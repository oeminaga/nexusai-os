//! Kernel glue for the trust-bundle mTLS client policy (2026-12-01).
//!
//! certsvc's signed NXCB v2 bundle carries the zero-trust client policy
//! (grants with scope, revoked fingerprints, revoked serials, expiry).  The
//! DECISION lives in the pure leaf `zt_policy`; this module only holds the
//! installed layer + the operator's local narrowing layer, persists the
//! latter, and answers the TLS handshake / live-session / scope checks.
//!
//! Layering: when an installed policy is ACTIVE (>= 1 client or >= 1 revoked
//! fingerprint) it replaces the legacy signed pin manifest for the handshake
//! verdict; otherwise `check` returns `None` and the legacy tables decide
//! exactly as before (a v1 bundle, or no bundle, changes nothing) — UNTIL
//! the first active policy: from then on (the persisted ever-active latch)
//! an empty policy refuses every client and a missing bundle is deny-all.
//!
//! Concurrency: single cooperative core-0 kernel, but the layers sit behind
//! spin mutexes like `cert_bundle_svc::ACTIVE` / tls `lock_cert_table`, and
//! no lock is ever held across FS I/O (restrictions are rendered and written
//! first, then swapped in).  UCF AC-006 / CR-008; SOC 2 CC6.1/CC6.3.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use nxcert_bundle::Parsed;
use sha2::{Digest, Sha256};
use spin::Mutex;

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::fs::{self, FsError};
use crate::kernel::zt_policy::{
    decide, grace, policy_from, BundlePolicy, ClientGrant, Decision, DenyReason, Grace, Presented,
    Restrictions,
};
use crate::kernel::{crypto, wallclock, x509_cert_info};

/// Operator narrowing layer (revoke / drop scope).  Kernel-written only;
/// Task 5's console verbs go through `restrictions_mut`.
pub const RESTRICT_PATH: &str = "/etc/agentic/zt_restrict.conf";
/// Bound on the restrictions file read (one line per fp, ~90 B each).
const MAX_RESTRICT_BYTES: usize = 64 * 1024;

static POLICY: Mutex<Option<BundlePolicy>> = Mutex::new(None);
/// `None` = empty restrictions (no const `Restrictions::default`).
static RESTRICT: Mutex<Option<Restrictions>> = Mutex::new(None);
/// Fix round 1 (2026-12-01): the restrictions file exists but could not be
/// read or parsed.  Treating that as "no restrictions" would silently lift
/// every operator revoke, so while poisoned (and a bundle policy is active)
/// every identity is denied, edits are refused (they would overwrite the
/// recoverable file from an empty base) and only `reset_restrictions` clears it.
static POISONED: AtomicBool = AtomicBool::new(false);

/// Fix round 1 (B): deny-all layer — a v2 bundle was accepted once but none
/// is valid now (refused / missing at boot).  Active, no grants; cleared by
/// the next `install`.
static DENY_ALL: AtomicBool = AtomicBool::new(false);

/// Final review I1 (2026-12-01): RAM copy of the persisted "ever active"
/// latch (`cert_bundle_svc::FLAG_EVER_ACTIVE`).  While set, an installed
/// policy with no clients and no revoked fp is still in force as an empty
/// allowlist (every client NotGranted) — never a hand-back to legacy pins.
static EVER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Set by `cert_bundle_svc` from the state file / a first active install.
pub fn set_ever_active(on: bool) {
    EVER_ACTIVE.store(on, Ordering::Release);
}

/// True once a bundle client policy has ever been enforced on this board.
pub fn ever_active() -> bool {
    EVER_ACTIVE.load(Ordering::Acquire)
}

/// Task 5 (2026-12-01): seq of the bundle whose policy is installed (or, in
/// deny-all, the last accepted seq from the persisted state), for the `zt`
/// refusal / status lines.  `u64::MAX` = unknown.
static SEQ: AtomicU64 = AtomicU64::new(u64::MAX);
/// Last wallclock second the grace warning was printed; `u64::MAX` = never.
static LAST_GRACE_WARN: AtomicU64 = AtomicU64::new(u64::MAX);
/// The grace warning repeats at most this often.
pub const GRACE_WARN_INTERVAL_S: u64 = 3_600;

/// Record the seq of the bundle about to be installed.
pub fn set_seq(seq: u64) {
    SEQ.store(seq, Ordering::Release);
}

/// Record a seq that may be unknown (deny-all from an unreadable state).
pub fn set_seq_known(seq: Option<u64>) {
    SEQ.store(seq.unwrap_or(u64::MAX), Ordering::Release);
}

/// Seq of the installed / last accepted bundle; `None` = unknown.
pub fn seq() -> Option<u64> {
    let s = SEQ.load(Ordering::Acquire);
    (s != u64::MAX).then_some(s)
}

/// Console text for the seq: `seq <n>` or `seq none` (never `seq 0`).
pub fn seq_label() -> alloc::string::String {
    match seq() {
        Some(n) => alloc::format!("seq {n}"),
        None => alloc::string::String::from("seq none"),
    }
}

/// Copy of the installed bundle policy (for `zt list|rev-list`).
pub fn policy() -> Option<BundlePolicy> {
    POLICY.lock().clone()
}

/// Snapshot for `zt status`: (clients, revoked_fp, grace).  `None` when no
/// bundle policy is installed.
pub fn status(now: Option<u64>) -> Option<(usize, usize, Grace)> {
    POLICY.lock().as_ref().map(|p| {
        (
            p.clients().len(),
            p.revoked_fp().len(),
            grace(p.not_after(), now),
        )
    })
}

/// Pure: is the hourly grace warning due?  `last == u64::MAX` = never shown.
/// A clock that went backwards (NTP step) re-arms the warning.
pub fn grace_warn_due(last: u64, now: u64) -> bool {
    last == u64::MAX || now < last || now - last >= GRACE_WARN_INTERVAL_S
}

/// Whole hours left, rounded up (a 30-minute remainder reads as 1h, never 0h).
pub fn grace_hours(remaining_s: u64) -> u64 {
    remaining_s.div_ceil(3_600)
}

/// Main-loop hook: while the active bundle is past `not_after` but inside the
/// grace, return the console warning at most once per
/// [`GRACE_WARN_INTERVAL_S`].  The caller prints it.
pub fn tick(now: Option<u64>) -> Option<alloc::string::String> {
    let now = now?;
    let Some((_, _, Grace::InGrace { remaining_s })) = status(Some(now)) else {
        return None;
    };
    if !active() || !grace_warn_due(LAST_GRACE_WARN.load(Ordering::Acquire), now) {
        return None;
    }
    LAST_GRACE_WARN.store(now, Ordering::Release);
    Some(alloc::format!(
        "zt: trust bundle expired, grace ends in {}h",
        grace_hours(remaining_s)
    ))
}

/// Install the deny-all layer (see [`DENY_ALL`]).  Audited.
pub fn install_deny_all() {
    *POLICY.lock() = None;
    DENY_ALL.store(true, Ordering::Release);
    audit(AuditResult::Denied, "deny-all no-valid-bundle");
}

/// True while the deny-all layer is in force.
pub fn deny_all() -> bool {
    DENY_ALL.load(Ordering::Acquire)
}

/// True while the restrictions file is unreadable (see [`POISONED`]).
pub fn restrictions_poisoned() -> bool {
    POISONED.load(Ordering::Acquire)
}

fn audit(result: AuditResult, label: &str) {
    audit_log(
        u32::MAX,
        AuditAction::ConfigChange,
        "zt_bundle",
        result,
        crypto::crc32(label.as_bytes()),
    );
}

/// sha256 of a CA certificate's SUBJECT DER: the key a leaf's issuer DER
/// hash is compared against.  `None` when the subject cannot be read.
pub fn subject_hash(ca_der: &[u8]) -> Option<[u8; 32]> {
    x509_cert_info::subject_der(ca_der).map(sha256)
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&Sha256::digest(bytes));
    out
}

/// Map a VERIFIED bundle to the plain-data policy (pure; host-tested as
/// `policy_from_verified_bundle`).  `issuer_hash` is injectable so tests need
/// no real CA certificate; the kernel passes [`subject_hash`].  A CA whose
/// subject cannot be read contributes no issuer hash: its revoked serials
/// are then not honoured (fingerprint revocation still is).
pub fn policy_from_parsed(
    parsed: &Parsed<'_>,
    issuer_hash: impl Fn(&[u8]) -> Option<[u8; 32]>,
) -> BundlePolicy {
    let body = &parsed.body;
    policy_from(
        body.clients().map(|c| ClientGrant {
            fp: c.fp,
            scope_mask: c.scope_mask,
            client_id: c.client_id,
        }),
        body.revoked_fp().copied(),
        body.revoked().map(<[u8]>::to_vec),
        body.ca().filter_map(issuer_hash),
        body.not_after,
    )
}

fn is_active(p: &BundlePolicy) -> bool {
    !p.clients().is_empty() || !p.revoked_fp().is_empty() || ever_active()
}

/// Does this policy on its own carry clients or revoked fps?  (The latch
/// trigger; ignores the latch.)
pub fn policy_is_active(p: &BundlePolicy) -> bool {
    !p.clients().is_empty() || !p.revoked_fp().is_empty()
}

/// Swap in the layer of a just-verified bundle (accept + boot restore).
pub fn install(policy: BundlePolicy) {
    let label = alloc::format!(
        "installed clients={} revoked_fp={} revoked_serials={} cas={}",
        policy.clients().len(),
        policy.revoked_fp().len(),
        policy.revoked_serials().len(),
        policy.ca_issuer_hashes().len(),
    );
    *POLICY.lock() = Some(policy);
    DENY_ALL.store(false, Ordering::Release);
    audit(AuditResult::Success, &label);
}

/// Drop the bundle layer (the active bundle was cleared).  Audited only when
/// a layer was actually installed, so the every-boot "no bundle" path is quiet.
pub fn clear() {
    // The RAM latch is re-derived from the state file by the caller
    // (`cert_bundle_svc::clear_active`); dropping it here keeps tests and a
    // non-provisioned board honest.
    EVER_ACTIVE.store(false, Ordering::Release);
    let had = POLICY.lock().take().is_some() | DENY_ALL.swap(false, Ordering::AcqRel);
    if had {
        audit(AuditResult::Success, "cleared");
    }
}

/// True iff an installed policy carries >= 1 client or >= 1 revoked fp, or
/// the ever-active latch is set (see [`EVER_ACTIVE`]).
pub fn active() -> bool {
    deny_all() || POLICY.lock().as_ref().is_some_and(is_active)
}

/// The bundle verdict, or `None` when no active policy (legacy path decides).
pub fn check(c: &Presented) -> Option<Decision> {
    if deny_all() {
        return Some(Decision::Deny(DenyReason::NoValidBundle));
    }
    let policy = POLICY.lock();
    let p = policy.as_ref().filter(|p| is_active(p))?;
    if restrictions_poisoned() {
        return Some(Decision::Deny(DenyReason::RestrictionsUnreadable));
    }
    let restrict = RESTRICT.lock();
    let empty = Restrictions::default();
    let r = restrict.as_ref().unwrap_or(&empty);
    Some(decide(p, r, c, wallclock::now_unix_secs()))
}

/// Scope check by fingerprint only (`session::identity_has_required_scope`
/// gets just the fp).  Serial revocation is not re-evaluated here: it was
/// enforced at the handshake and on every live-session sweep
/// (`tls::session_is_revoked`).  `None` = no active policy;
/// `Some(None)` = denied; `Some(Some(scope))` = allowed with that scope.
pub fn scope_for_fp(fp: &[u8; 32]) -> Option<Option<u64>> {
    let c = Presented {
        fp,
        serial: &[],
        issuer_hash: &[0u8; 32],
        validity: None,
    };
    check(&c).map(|d| match d {
        Decision::Allow { scope, .. } => Some(scope),
        Decision::Deny(_) => None,
    })
}

/// Read the restrictions (a clone; for status / Task 5 listing).
pub fn restrictions() -> Restrictions {
    RESTRICT.lock().clone().unwrap_or_default()
}

/// Apply `f` to a copy of the restrictions, persist it, then swap it in.
/// On a persist error the RAM copy is unchanged (the narrowing the operator
/// asked for is NOT in force, and the caller is told so).
pub fn restrictions_mut<R>(f: impl FnOnce(&mut Restrictions) -> R) -> Result<R, &'static str> {
    if restrictions_poisoned() {
        return Err("zt restrictions: file unreadable; reset it first");
    }
    let mut next = restrictions();
    let out = f(&mut next);
    let text = next.render();
    // Fix round 1 (A): never persist what load would refuse as oversized.
    if text.len() > MAX_RESTRICT_BYTES {
        return Err("zt restrictions: too many entries");
    }
    // No lock held across the FS write.
    fs::upsert_file_path(RESTRICT_PATH, text.as_bytes())
        .map_err(|_| "zt restrictions: persist failed")?;
    *RESTRICT.lock() = Some(next);
    Ok(out)
}

/// Boot: load `/etc/agentic/zt_restrict.conf`.  Missing file = empty.  A
/// read error, an oversized file or a parse refusal POISONS (see
/// [`POISONED`]), writes an audit row and returns the error for the console.
pub fn load_restrictions() -> Result<usize, &'static str> {
    // One spare byte: a read that fills it means the file is over the cap,
    // which is refused, never parsed truncated (fix round 1, A).  The FS also
    // answers BufferTooSmall for a larger file: same poison path.
    let mut buf: Vec<u8> = alloc::vec![0u8; MAX_RESTRICT_BYTES + 1];
    let len = match fs::read_file_path(RESTRICT_PATH, &mut buf) {
        Ok(n) if n <= MAX_RESTRICT_BYTES => n,
        Ok(_) | Err(FsError::BufferTooSmall) => {
            return poison(
                "restrict-oversize",
                "zt restrictions: file refused (over size cap)",
            );
        }
        Err(FsError::NotFound) => {
            *RESTRICT.lock() = Some(Restrictions::default());
            POISONED.store(false, Ordering::Release);
            return Ok(0);
        }
        Err(_) => return poison("restrict-read", "zt restrictions: read failed"),
    };
    let parsed = core::str::from_utf8(&buf[..len])
        .ok()
        .and_then(|t| Restrictions::parse(t).ok());
    let Some(r) = parsed else {
        return poison("restrict-parse", "zt restrictions: file refused (parse)");
    };
    let n = r.revoked().len() + r.dropped().len();
    *RESTRICT.lock() = Some(r);
    POISONED.store(false, Ordering::Release);
    Ok(n)
}

fn poison(label: &str, error: &'static str) -> Result<usize, &'static str> {
    POISONED.store(true, Ordering::Release);
    audit(AuditResult::Failure, label);
    Err(error)
}

/// Max rendered size of the restrictions file (for tests / Task 5 messages).
pub const fn max_restrict_bytes() -> usize {
    MAX_RESTRICT_BYTES
}

/// Replace the restrictions with an empty (end-terminated) file and clear
/// the poison.  Audited; Task 5 wires a signed-in console verb to it.
pub fn reset_restrictions() -> Result<(), &'static str> {
    let empty = Restrictions::default();
    if fs::upsert_file_path(RESTRICT_PATH, empty.render().as_bytes()).is_err() {
        audit(AuditResult::Failure, "restrict-reset");
        return Err("zt restrictions: reset write failed");
    }
    *RESTRICT.lock() = Some(empty);
    POISONED.store(false, Ordering::Release);
    audit(AuditResult::Success, "restrict-reset");
    Ok(())
}

/// Test seam: forget the RAM restrictions (a simulated reboot).
#[cfg(test)]
pub fn reset_restrictions_for_test() {
    *RESTRICT.lock() = None;
    POISONED.store(false, Ordering::Release);
}
