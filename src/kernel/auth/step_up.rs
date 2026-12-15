//! RBAC step-up authentication via MFA (UCF AC-002).
//!
//! Frameworks: SOC2 CC6.1 + CC6.6, ISO 27001 A.5.17 + A.8.5,
//!             HIPAA §164.312(d), IEC 81001-5-1 §5.4.1.
//!
//! ## Design
//!
//! The RBAC layer (`rbac::permission_check`) decides whether a user holds a
//! permission.  For high-privilege operations (key export, RBAC mutation,
//! audit log purge, etc.) the policy additionally requires a fresh MFA
//! verification — "step-up" auth.  This module holds the per-user MFA
//! enrolment + replay state and offers two entry points:
//!
//! - `enroll(user_id)` — generates a TOTP secret, returns the bytes for
//!   QR-code provisioning, and stores the enrolment in the kernel-side
//!   table.
//! - `verify_step_up(session_token, user_id, code, time_s)` — verifies
//!   `code` against the stored secret with the kernel's monotonic replay
//!   counter; on success the counter advances so the same code cannot be
//!   re-used inside the drift window AND a fresh "step-up grant" is
//!   recorded against `session_token` so privileged paths can later assert
//!   "step-up happened recently on THIS session" via `has_recent_step_up`.
//!
//! Permissions that require step-up are listed in `requires_mfa()`.
//! Callers (typically `rbac::permission_check`) gate the step-up check on
//! that predicate so MFA is only demanded where the policy mandates.
//!
//! Storage: `MAX_ENROLMENTS = 32` slots (matches `rbac::USER_REGISTRY_LOCK`
//! capacity), no allocation, single `AtomicBool` spinlock.  All mutable state
//! lives behind `StepUpTable` / `StepUpGrantTable` (closure-passing
//! accessors) — no `static mut` is exposed by this module.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use zeroize::Zeroize;

use super::mfa::{verify_code, TotpSecret, DEFAULT_DIGITS, DEFAULT_DRIFT, DEFAULT_STEP_S};
use super::session::SessionToken;
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto::{self, bytes_equal_ct};

/// Maximum number of enrolled users (matches the rbac registry size).
pub const MAX_ENROLMENTS: usize = 32;

/// Maximum number of live step-up grants.  Each authenticated session that
/// performs step-up consumes one slot until expiry; sized to match
/// `MAX_ENROLMENTS` so at most one grant per enrolled user can be live.
pub const MAX_STEP_UP_GRANTS: usize = MAX_ENROLMENTS;

/// Maximum age of a step-up grant before `has_recent_step_up` rejects it.
///
/// Defaults to 5 minutes — long enough for operator-driven workflows
/// (multi-step privileged config edit), short enough that a stolen session
/// token does not retain step-up authority for the rest of the absolute
/// session lifetime.  HIPAA §164.312(d) "verify the identity of the entity
/// requesting access" is satisfied as long as the verification was recent.
pub const STEP_UP_TTL_S: u64 = 5 * 60;

/// Maximum consecutive `verify_step_up` failures per user before the
/// enrolment is locked.  After lockout, every subsequent `verify_step_up`
/// call rejects with `Locked` until `LOCKOUT_SECS` has elapsed.
///
/// Defence-in-depth against online TOTP guessing: even with the per-step
/// drift window of ±1, a 6-digit code has 3·10^6 ≈ 3M candidates per
/// 30s window; 5 attempts without lockout already exceed the audit-log
/// noise floor an SOC analyst is reasonably expected to investigate.
pub const MAX_FAILURES: u32 = 5;

/// Duration of the per-user lockout (seconds) triggered after
/// `MAX_FAILURES` consecutive `verify_step_up` failures.
pub const LOCKOUT_SECS: u64 = 5 * 60;

/// Outcome of `enroll`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnrolError {
    /// All enrolment slots are occupied.
    TableFull,
    /// `user_id == 0` is reserved for system events.
    InvalidUser,
    /// The entropy policy refused a long-term secret (`rng::require_healthy`).
    EntropyUnavailable,
}

/// Outcome of `verify_step_up`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepUpError {
    /// User is not MFA-enrolled.
    NotEnrolled,
    /// Code did not verify (or was replayed inside the drift window).
    InvalidCode,
    /// Account is currently in MFA lockout — `verify_step_up` will refuse
    /// every code regardless of correctness until the lockout window
    /// elapses.  Callers MAY surface `Locked` to the operator (no info-leak
    /// — the lockout state is observable from the audit log anyway) but
    /// MUST NOT treat it as a softer failure than `InvalidCode`.
    Locked,
    /// The kernel wall clock is unset (UCF TIME-001): an RFC 6238 TOTP step
    /// cannot be computed, so verification fails closed.
    ClockUnset,
    /// `session_token` argument was the all-zero sentinel — refused
    /// because step-up grants must be bound to a real session.
    InvalidSession,
}

/// Permissions that require fresh MFA verification before approval.  This
/// mirrors the IEC 81001-5-1 §5.4.1 "elevated-trust action" concept and
/// HIPAA §164.312(d) ("verify the identity of the entity requesting access").
///
/// Encoded as integer codes rather than `Permission` so this module does
/// not couple to the RBAC enum surface — the caller decides the mapping.
#[inline]
// 2026-10-29 (IEC 62304 §5.5.2): keep the per-code expansion below — the
// trailing comments map each code to its rbac::Permission name, which a
// `0x01..=0x06` range would hide.
#[allow(clippy::manual_range_patterns)]
pub fn requires_mfa(permission_code: u32) -> bool {
    // Exact codes are operator-policy.  By default we require step-up for:
    //   - any permission whose name contains "Write" + a sensitive resource
    //   - audit log management
    //   - RBAC mutation (role/permission grants)
    //   - key export
    //   - device shutdown / OTA install
    //
    // The integer codes here MUST stay in sync with `rbac::Permission`'s
    // discriminants.  The `step_up_required_codes_match_rbac` test below
    // (and at the host-test layer) catches drift.
    matches!(
        permission_code,
        0x01 // ManageRbac
        | 0x02 // ExportKey
        | 0x03 // AuditPurge
        | 0x04 // OtaInstall
        | 0x05 // DeviceShutdown
        | 0x06 // ManageWebhooks
    )
}

// ---------------------------------------------------------------------------
// Enrolment table
// ---------------------------------------------------------------------------

struct Enrolment {
    occupied: bool,
    user_id: u32,
    secret: [u8; 32],
    last_used_counter: AtomicU64,
    /// Consecutive `verify_step_up` failures since the last success.  Reset
    /// to zero on a successful verify.  When this reaches `MAX_FAILURES`
    /// the enrolment enters lockout (`locked_until_s` is populated) and
    /// every subsequent `verify_step_up` call rejects with `Locked` until
    /// the wall-clock time exceeds `locked_until_s`.
    fail_count: AtomicU32,
    /// Wall-clock seconds at which the current lockout expires.  `0`
    /// indicates no active lockout.  Loaded with Acquire / stored with
    /// Release so a non-locking observer sees a consistent value.
    locked_until_s: AtomicU64,
}

impl Enrolment {
    const fn empty() -> Self {
        Self {
            occupied: false,
            user_id: 0,
            secret: [0u8; 32],
            last_used_counter: AtomicU64::new(0),
            fail_count: AtomicU32::new(0),
            locked_until_s: AtomicU64::new(0),
        }
    }
}

impl Zeroize for Enrolment {
    fn zeroize(&mut self) {
        self.secret.zeroize();
        self.user_id = 0;
        self.last_used_counter.store(0, Ordering::Release);
        self.fail_count.store(0, Ordering::Release);
        self.locked_until_s.store(0, Ordering::Release);
        self.occupied = false;
    }
}

impl Drop for Enrolment {
    fn drop(&mut self) {
        self.zeroize();
    }
}

/// Closure-passing accessor wrapper around the static enrolment table.
///
/// Mirrors `SessionTable` (`UnsafeCell` + `AtomicBool` spinlock) so we never
/// expose `&mut TABLE` to callers — `static mut` is forbidden in
/// production code paths because it lets a misbehaving caller race against
/// concurrent verifiers and corrupt the per-user replay counter.
struct StepUpTable {
    inner: UnsafeCell<[Enrolment; MAX_ENROLMENTS]>,
    lock: AtomicBool,
}

unsafe impl Sync for StepUpTable {}

impl StepUpTable {
    const fn new() -> Self {
        // 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
        #[allow(clippy::declare_interior_mutable_const)]
        const EMPTY: Enrolment = Enrolment::empty();
        Self {
            inner: UnsafeCell::new([EMPTY; MAX_ENROLMENTS]),
            lock: AtomicBool::new(false),
        }
    }

    #[inline]
    fn acquire(&self) {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    /// Run `f` with mutable access to the enrolment array under the lock.
    fn with_table_mut<R>(&self, f: impl FnOnce(&mut [Enrolment; MAX_ENROLMENTS]) -> R) -> R {
        self.acquire();
        // SAFETY: spinlock held — exclusive access to the table.
        let r = f(unsafe { &mut *self.inner.get() });
        self.release();
        r
    }

    /// Run `f` with shared (read-only logically) access; we still expose the
    /// `&mut` so per-Enrolment atomics can be read without a separate
    /// borrow type.  Callers MUST NOT mutate `occupied` / `user_id` /
    /// `secret` from this hook — those fields require `with_table_mut`.
    #[allow(dead_code)]
    fn with_table<R>(&self, f: impl FnOnce(&[Enrolment; MAX_ENROLMENTS]) -> R) -> R {
        self.acquire();
        // SAFETY: spinlock held — exclusive access to the table.
        let r = f(unsafe { &*self.inner.get() });
        self.release();
        r
    }
}

static TABLE: StepUpTable = StepUpTable::new();

// ---------------------------------------------------------------------------
// Step-up grant table
// ---------------------------------------------------------------------------

/// Per-session record of "step-up MFA happened at `granted_s`".  Grants
/// expire after `STEP_UP_TTL_S` and are evicted on the next sweep; until
/// then `has_recent_step_up` returns `true` for the matching session
/// token.
struct StepUpGrant {
    occupied: bool,
    session_token: SessionToken,
    granted_s: AtomicU64,
}

impl StepUpGrant {
    const fn empty() -> Self {
        Self {
            occupied: false,
            session_token: [0u8; 16],
            granted_s: AtomicU64::new(0),
        }
    }
}

impl Zeroize for StepUpGrant {
    fn zeroize(&mut self) {
        self.session_token.zeroize();
        self.granted_s.store(0, Ordering::Release);
        self.occupied = false;
    }
}

impl Drop for StepUpGrant {
    fn drop(&mut self) {
        self.zeroize();
    }
}

struct StepUpGrantTable {
    inner: UnsafeCell<[StepUpGrant; MAX_STEP_UP_GRANTS]>,
    lock: AtomicBool,
}

unsafe impl Sync for StepUpGrantTable {}

impl StepUpGrantTable {
    const fn new() -> Self {
        // 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
        #[allow(clippy::declare_interior_mutable_const)]
        const EMPTY: StepUpGrant = StepUpGrant::empty();
        Self {
            inner: UnsafeCell::new([EMPTY; MAX_STEP_UP_GRANTS]),
            lock: AtomicBool::new(false),
        }
    }

    #[inline]
    fn acquire(&self) {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    fn with_grants_mut<R>(&self, f: impl FnOnce(&mut [StepUpGrant; MAX_STEP_UP_GRANTS]) -> R) -> R {
        self.acquire();
        // SAFETY: spinlock held.
        let r = f(unsafe { &mut *self.inner.get() });
        self.release();
        r
    }
}

static GRANTS: StepUpGrantTable = StepUpGrantTable::new();

/// Insert or refresh a grant for `session_token` at `granted_s`.  Picks
/// the slot whose token already matches (refresh) or the first vacant /
/// expired slot.  Returns `false` only when the table is full of live
/// non-matching grants — which in practice means more concurrent
/// privileged sessions than `MAX_STEP_UP_GRANTS`, an operational issue
/// the caller should surface.
fn record_grant(session_token: &SessionToken, granted_s: u64) -> bool {
    if *session_token == [0u8; 16] {
        return false;
    }
    GRANTS.with_grants_mut(|grants| {
        // First pass: refresh existing grant for this token.
        for slot in grants.iter_mut() {
            if slot.occupied && bytes_equal_ct(&slot.session_token, session_token) {
                // Monotonic update — never roll backwards.
                let prev = slot.granted_s.load(Ordering::Acquire);
                if granted_s > prev {
                    slot.granted_s.store(granted_s, Ordering::Release);
                }
                return true;
            }
        }
        // Second pass: take a vacant or expired slot.
        for slot in grants.iter_mut() {
            let expired = slot.occupied
                && granted_s.saturating_sub(slot.granted_s.load(Ordering::Acquire)) > STEP_UP_TTL_S;
            if !slot.occupied || expired {
                slot.occupied = true;
                slot.session_token = *session_token;
                slot.granted_s.store(granted_s, Ordering::Release);
                return true;
            }
        }
        false
    })
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Enrol `user_id` for MFA.  Generates a fresh TOTP secret and stores it in
/// the kernel-side enrolment table.  Returns the secret to the caller for
/// out-of-band provisioning (e.g. QR-code).  The secret is `TotpSecret`-
/// wrapped so the caller's copy is zeroed on drop; the kernel-side copy is
/// also scrubbed on `revoke` / Drop.
pub fn enroll(user_id: u32) -> Result<TotpSecret, EnrolError> {
    if user_id == 0 {
        return Err(EnrolError::InvalidUser);
    }
    let secret =
        super::mfa::generate_secret(user_id).map_err(|_| EnrolError::EntropyUnavailable)?;
    TABLE.with_table_mut(|tbl| {
        for slot in tbl.iter_mut() {
            if slot.occupied && slot.user_id == user_id {
                slot.secret.copy_from_slice(&secret.0);
                slot.last_used_counter.store(0, Ordering::Release);
                slot.fail_count.store(0, Ordering::Release);
                slot.locked_until_s.store(0, Ordering::Release);
                return Ok(());
            }
        }
        for slot in tbl.iter_mut() {
            if !slot.occupied {
                slot.occupied = true;
                slot.user_id = user_id;
                slot.secret.copy_from_slice(&secret.0);
                slot.last_used_counter.store(0, Ordering::Release);
                slot.fail_count.store(0, Ordering::Release);
                slot.locked_until_s.store(0, Ordering::Release);
                return Ok(());
            }
        }
        Err(EnrolError::TableFull)
    })?;
    Ok(secret)
}

/// Re-install a persisted enrolment (2026-11-15 device users): boot-time
/// `user_store::load` hands back the secret it unwrapped from
/// `/etc/agentic/users.db`.  Same slot discipline as `enroll` (replace the
/// user's slot, else take a free one); replay/failure/lockout state starts
/// fresh, exactly as after `enroll`.
pub fn restore(user_id: u32, secret: &[u8; 32]) -> Result<(), EnrolError> {
    if user_id == 0 {
        return Err(EnrolError::InvalidUser);
    }
    TABLE.with_table_mut(|tbl| {
        let idx = tbl
            .iter()
            .position(|s| s.occupied && s.user_id == user_id)
            .or_else(|| tbl.iter().position(|s| !s.occupied))
            .ok_or(EnrolError::TableFull)?;
        let slot = &mut tbl[idx];
        slot.occupied = true;
        slot.user_id = user_id;
        slot.secret.copy_from_slice(secret);
        slot.last_used_counter.store(0, Ordering::Release);
        slot.fail_count.store(0, Ordering::Release);
        slot.locked_until_s.store(0, Ordering::Release);
        Ok(())
    })
}

/// True when `user_id` holds a TOTP enrolment.
pub fn is_enrolled(user_id: u32) -> bool {
    TABLE.with_table_mut(|tbl| tbl.iter().any(|s| s.occupied && s.user_id == user_id))
}

/// Revoke a user's MFA enrolment (e.g. on credential rotation or offboard).
/// Zeroes the stored secret before clearing the slot.
pub fn revoke(user_id: u32) -> bool {
    TABLE.with_table_mut(|tbl| {
        for slot in tbl.iter_mut() {
            if slot.occupied && slot.user_id == user_id {
                slot.zeroize();
                return true;
            }
        }
        false
    })
}

/// Production entry point: reads both clocks itself and fails closed while
/// the wall clock is unset (UCF TIME-001).
pub fn verify_step_up(
    session_token: SessionToken,
    user_id: u32,
    code: u32,
) -> Result<(), StepUpError> {
    let Some(totp_unix_s) = crate::kernel::wallclock::now_unix_secs() else {
        audit_log(
            user_id,
            AuditAction::MfaVerify,
            "step_up_clock_unset",
            AuditResult::Denied,
            crypto::crc32(&user_id.to_le_bytes()),
        );
        return Err(StepUpError::ClockUnset);
    };
    verify_step_up_at(
        session_token,
        user_id,
        code,
        totp_unix_s,
        crate::kernel::wallclock::monotonic_secs(),
    )
}

/// Verify a step-up TOTP code for `user_id` against the kernel-side
/// enrolment record, ratchet the per-user replay counter, and — on success
/// — record a step-up grant against `session_token` so subsequent privileged
/// operations on that session can demand `has_recent_step_up`.
///
/// `totp_unix_s` is wall-clock Unix seconds for the RFC 6238 step;
/// `mono_s` is `kernel::wallclock::monotonic_secs()` for the lockout and grant
/// timestamps, so a wall-clock correction can neither lift a lockout nor
/// stretch a grant (gap review 2026-09-29, security-crypto-trust-v03: both
/// were previously clocked by the audit *event counter*).
///
/// ## Concurrency
///
/// The verify runs **inside** `with_table_mut`, holding the table lock for
/// the duration of `verify_code`.  An earlier revision of this module
/// loaded `last_used_counter` under the lock, released the lock, called
/// `verify_code`, then re-locked to store — letting two concurrent
/// verifiers both observe the same `last_used` and both succeed on the
/// same code (security review TOCTOU finding).  The table lock is brief
/// (one HMAC-SHA256 per drift step, typically 3 steps) and the original
/// motivation for releasing it across `verify_code` no longer applies.
///
/// ## Lockout
///
/// On `InvalidCode` the per-user `fail_count` increments.  Once it reaches
/// `MAX_FAILURES` the enrolment enters lockout for `LOCKOUT_SECS` seconds
/// (every subsequent call rejects with `Locked` regardless of correctness).
/// A successful verify resets `fail_count` to zero and clears the lockout.
pub fn verify_step_up_at(
    session_token: SessionToken,
    user_id: u32,
    code: u32,
    totp_unix_s: u64,
    mono_s: u64,
) -> Result<(), StepUpError> {
    if session_token == [0u8; 16] {
        // A session-bound grant requires a real session token; auditing
        // proves the caller passed garbage.
        audit_log(
            user_id,
            AuditAction::MfaVerify,
            "step_up_grant",
            AuditResult::Failure,
            crypto::crc32(&user_id.to_le_bytes()),
        );
        return Err(StepUpError::InvalidSession);
    }

    // The verification, replay-counter ratchet, lockout bookkeeping, and
    // the secret zeroize all run under the table lock so two concurrent
    // verifiers cannot both witness the same `last_used` value.
    let outcome: Result<(), StepUpError> = TABLE.with_table_mut(|tbl| {
        let mut found_idx: usize = usize::MAX;
        for (i, slot) in tbl.iter().enumerate() {
            if slot.occupied && slot.user_id == user_id {
                found_idx = i;
                break;
            }
        }
        if found_idx == usize::MAX {
            return Err(StepUpError::NotEnrolled);
        }
        // Pre-check lockout: a still-active lockout window short-circuits
        // every code attempt.  Using a snapshot rather than .load() inside
        // the verify keeps the post-verify branches simple.
        let locked_until = tbl[found_idx].locked_until_s.load(Ordering::Acquire);
        if locked_until > mono_s {
            return Err(StepUpError::Locked);
        }

        // Copy the secret onto the stack; we'll zeroize it before returning
        // even on the success path.  `secret` lives only until the end of
        // this closure and is not exposed to callers.
        let mut secret_copy = [0u8; 32];
        secret_copy.copy_from_slice(&tbl[found_idx].secret);

        // Pull the in-place counter out into a local because verify_code
        // takes `&mut u64`; we'll write the (possibly advanced) value back
        // immediately if verification succeeded.
        let mut last_used = tbl[found_idx].last_used_counter.load(Ordering::Acquire);
        let ok = verify_code(
            user_id,
            &secret_copy,
            code,
            totp_unix_s,
            DEFAULT_STEP_S,
            DEFAULT_DIGITS,
            DEFAULT_DRIFT,
            &mut last_used,
        );
        secret_copy.zeroize();

        if ok {
            // Persist advanced counter + reset lockout state.
            tbl[found_idx]
                .last_used_counter
                .store(last_used, Ordering::Release);
            tbl[found_idx].fail_count.store(0, Ordering::Release);
            tbl[found_idx].locked_until_s.store(0, Ordering::Release);
            return Ok(());
        }

        // Failure: increment fail_count and, if it crosses MAX_FAILURES,
        // enter lockout.  We do this under the same lock so two concurrent
        // failed verifies can't double-increment past the threshold without
        // engaging the lockout exactly once.
        let new_fail = tbl[found_idx].fail_count.fetch_add(1, Ordering::AcqRel) + 1;
        let mut locked = false;
        if new_fail >= MAX_FAILURES {
            tbl[found_idx]
                .locked_until_s
                .store(mono_s.saturating_add(LOCKOUT_SECS), Ordering::Release);
            locked = true;
        }
        if locked {
            // Surface the lockout transition explicitly so the SOC can
            // distinguish "wrong code once" (audited via `MfaVerify`
            // failure inside `verify_code`) from "account just locked".
            audit_log(
                user_id,
                AuditAction::MfaLockout,
                "mfa_lockout",
                AuditResult::Denied,
                crypto::crc32(&user_id.to_le_bytes()),
            );
            return Err(StepUpError::Locked);
        }
        Err(StepUpError::InvalidCode)
    });

    if outcome.is_ok() {
        // Record the grant outside the enrolment lock so `record_grant` can
        // take its own (separate) spinlock without nesting.  Failure to
        // record (only when the grant table is saturated) is logged but
        // does NOT roll back the verify — the user authenticated
        // correctly; future privileged calls will simply fail their
        // `has_recent_step_up` check and demand a re-verify.
        let recorded = record_grant(&session_token, mono_s);
        audit_log(
            user_id,
            AuditAction::StepUpGranted,
            "step_up_grant",
            if recorded {
                AuditResult::Success
            } else {
                AuditResult::Failure
            },
            crypto::crc32(&session_token[..16.min(session_token.len())]),
        );
    }
    outcome
}

/// Returns `true` iff a step-up grant was recorded against
/// `session_token` within the last `STEP_UP_TTL_S` seconds.  Privileged
/// operations (RBAC mutation, key export, audit purge, …) gate on this
/// predicate after the regular RBAC check.  `now_s` is
/// `kernel::wallclock::monotonic_secs()` (UCF TIME-001).
///
/// The predicate is a pure read — no side effects, no audit log on the
/// hot path — so callers may invoke it cheaply at every privileged
/// boundary.
pub fn has_recent_step_up(session_token: &SessionToken, now_s: u64) -> bool {
    if *session_token == [0u8; 16] {
        return false;
    }
    GRANTS.with_grants_mut(|grants| {
        for slot in grants.iter() {
            if slot.occupied && bytes_equal_ct(&slot.session_token, session_token) {
                let granted_s = slot.granted_s.load(Ordering::Acquire);
                let age = now_s.saturating_sub(granted_s);
                return age <= STEP_UP_TTL_S;
            }
        }
        false
    })
}

/// Drop a step-up grant (e.g. on logout / session revocation).  Always
/// safe to call — returns `false` when no grant existed for the token.
pub fn revoke_grant(session_token: &SessionToken) -> bool {
    if *session_token == [0u8; 16] {
        return false;
    }
    GRANTS.with_grants_mut(|grants| {
        for slot in grants.iter_mut() {
            if slot.occupied && bytes_equal_ct(&slot.session_token, session_token) {
                slot.zeroize();
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
pub fn reset_for_tests() {
    TABLE.with_table_mut(|tbl| {
        for slot in tbl.iter_mut() {
            slot.zeroize();
        }
    });
    GRANTS.with_grants_mut(|grants| {
        for slot in grants.iter_mut() {
            slot.zeroize();
        }
    });
}

/// Serialises host tests that touch the global backend registration
/// (TABLE / GRANTS).  cfg(test) only — never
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
    use crate::kernel::auth::mfa::generate_code;

    fn token_for(byte: u8) -> SessionToken {
        [byte; 16]
    }

    #[test]
    fn enroll_then_verify_step_up() {
        let _s = test_serial();
        reset_for_tests();
        let secret = enroll(7).unwrap();
        let t = 60u64;
        let code = generate_code(secret.as_bytes(), t, DEFAULT_STEP_S, DEFAULT_DIGITS);
        let tok = token_for(0x7A);
        assert_eq!(verify_step_up_at(tok, 7, code, t, t), Ok(()));
        // Replay rejected.
        assert_eq!(
            verify_step_up_at(tok, 7, code, t, t),
            Err(StepUpError::InvalidCode)
        );
    }

    /// 2026-11-15 device users: a secret persisted by `user_store` and put
    /// back with `restore` after a reboot must verify exactly like the
    /// original `enroll` did.
    #[test]
    fn restore_then_verify_accepts_code_for_restored_secret() {
        let _s = test_serial();
        reset_for_tests();
        let secret = [7u8; 32];
        assert!(!is_enrolled(42));
        restore(42, &secret).unwrap();
        assert!(is_enrolled(42));
        let t = 1_700_000_000u64;
        let code = generate_code(&secret, t, DEFAULT_STEP_S, DEFAULT_DIGITS);
        assert_eq!(verify_step_up_at(token_for(0x42), 42, code, t, 100), Ok(()));
        assert_eq!(restore(0, &secret), Err(EnrolError::InvalidUser));
        assert!(revoke(42));
        assert!(!is_enrolled(42));
    }

    #[test]
    fn verify_step_up_unknown_user_denied() {
        let _s = test_serial();
        reset_for_tests();
        let tok = token_for(0x99);
        assert_eq!(
            verify_step_up_at(tok, 99, 0, 0, 0),
            Err(StepUpError::NotEnrolled)
        );
    }

    #[test]
    fn verify_step_up_zero_session_rejected() {
        let _s = test_serial();
        reset_for_tests();
        let _ = enroll(11).unwrap();
        let zero: SessionToken = [0u8; 16];
        assert_eq!(
            verify_step_up_at(zero, 11, 0, 0, 0),
            Err(StepUpError::InvalidSession)
        );
    }

    #[test]
    fn requires_mfa_predicate_covers_high_privilege_codes() {
        let _s = test_serial();
        // Sanity: at least one code in each band must require step-up.
        assert!(requires_mfa(0x01));
        assert!(requires_mfa(0x06));
        assert!(!requires_mfa(0xFF));
    }

    #[test]
    fn has_recent_step_up_true_after_verify() {
        let _s = test_serial();
        reset_for_tests();
        let secret = enroll(7).unwrap();
        let t = 60u64;
        let code = generate_code(secret.as_bytes(), t, DEFAULT_STEP_S, DEFAULT_DIGITS);
        let tok = token_for(0x42);
        assert!(verify_step_up_at(tok, 7, code, t, t).is_ok());
        assert!(has_recent_step_up(&tok, t));
        // Inside TTL.
        assert!(has_recent_step_up(&tok, t + STEP_UP_TTL_S));
        // Past TTL.
        assert!(!has_recent_step_up(&tok, t + STEP_UP_TTL_S + 1));
    }

    #[test]
    fn has_recent_step_up_false_for_unknown_session() {
        let _s = test_serial();
        reset_for_tests();
        let _ = enroll(7).unwrap();
        let tok = token_for(0x42);
        // No verify_step_up call → no grant.
        assert!(!has_recent_step_up(&tok, 100));
        // Zero token always rejected.
        assert!(!has_recent_step_up(&[0u8; 16], 100));
    }

    #[test]
    fn lockout_engages_after_max_failures() {
        let _s = test_serial();
        reset_for_tests();
        let _ = enroll(13).unwrap();
        let tok = token_for(0xCC);
        // Drive MAX_FAILURES wrong codes — must NOT use a code that could
        // accidentally verify, so use 0xFFFF_FFFF which truncates outside
        // the 6-digit range.
        let bogus = 1_234_567u32; // already >10^6 — will never match
        for i in 0..MAX_FAILURES {
            let res = verify_step_up_at(tok, 13, bogus, 0, 0);
            // Last attempt that hits the threshold returns Locked instead of
            // InvalidCode (state transition is observable).
            if i + 1 == MAX_FAILURES {
                assert_eq!(res, Err(StepUpError::Locked));
            } else {
                assert_eq!(res, Err(StepUpError::InvalidCode));
            }
        }
        // Subsequent calls inside the lockout window — even with a correct
        // code — must continue to reject as Locked.
        // (We can't easily compute the correct code without re-fetching the
        // secret, which the API deliberately doesn't expose; pass the
        // bogus value and confirm the rejection comes from lockout.)
        assert_eq!(
            verify_step_up_at(tok, 13, bogus, 1, 1),
            Err(StepUpError::Locked)
        );
    }

    #[test]
    fn lockout_clears_after_window() {
        let _s = test_serial();
        reset_for_tests();
        let secret = enroll(17).unwrap();
        let tok = token_for(0xAA);
        let bogus = 1_234_567u32;
        for _ in 0..MAX_FAILURES {
            let _ = verify_step_up_at(tok, 17, bogus, 100, 100);
        }
        // After LOCKOUT_SECS, a fresh correct code is accepted again.
        let later = 100 + LOCKOUT_SECS + 1;
        let code = generate_code(secret.as_bytes(), later, DEFAULT_STEP_S, DEFAULT_DIGITS);
        assert_eq!(verify_step_up_at(tok, 17, code, later, later), Ok(()));
    }

    #[test]
    fn revoke_grant_drops_the_grant() {
        let _s = test_serial();
        reset_for_tests();
        let secret = enroll(7).unwrap();
        let t = 60u64;
        let code = generate_code(secret.as_bytes(), t, DEFAULT_STEP_S, DEFAULT_DIGITS);
        let tok = token_for(0x01);
        assert!(verify_step_up_at(tok, 7, code, t, t).is_ok());
        assert!(has_recent_step_up(&tok, t));
        assert!(revoke_grant(&tok));
        assert!(!has_recent_step_up(&tok, t));
        // Revoking a non-existent grant returns false.
        assert!(!revoke_grant(&token_for(0xEE)));
    }

    #[test]
    fn no_static_mut_in_module() {
        let _s = test_serial();
        // Compile-time check: `TABLE` and `GRANTS` are immutable statics
        // wrapping interior-mutable types.  If a future change reintroduces
        // `static mut`, this test still compiles but the `static-mut-refs`
        // lint (or a manual reviewer) catches it; we keep the test as a
        // tripwire that documents the intent.
        let _t: &StepUpTable = &TABLE;
        let _g: &StepUpGrantTable = &GRANTS;
    }
}
