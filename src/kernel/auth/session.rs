//! User session management with idle and absolute timeouts (UCF: AC-005).
//!
//! Frameworks: SOC2 CC6.1, ISO 27001 A.5.17 + A.8.5,
//!             HIPAA §164.312(a)(2)(iii) (automatic logoff) + §164.312(d) (auth),
//!             IEC 81001-5-1 §5.4.1.
//!
//! Design:
//! - 16-byte opaque session token sourced from `FEAT_RNG` (`crate::kernel::rng::getrandom`).
//! - Idle timeout (default 15 minutes) refreshes on `touch(now_s)`.
//! - Absolute timeout (default 12 hours) caps the lifetime regardless of activity.
//! - Fixed-size session table sized for `MAX_SESSIONS = 32` — no allocation on the
//!   bare-metal target.
//! - All mutable state is stored behind a single `AtomicBool` spinlock (matching
//!   `rbac::USER_REGISTRY_LOCK`) plus per-entry atomics for the timestamps so
//!   read-only callers can observe consistent values.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use zeroize::Zeroize;

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::crypto::{self, bytes_equal_ct};

/// Maximum concurrent sessions in the table (`no_std`, fixed size).
pub const MAX_SESSIONS: usize = 32;

/// Default idle timeout — 15 minutes.
pub const IDLE_TIMEOUT_S: u64 = 15 * 60;

/// Default absolute lifetime — 12 hours.
pub const ABSOLUTE_TIMEOUT_S: u64 = 12 * 60 * 60;

/// 16-byte opaque session identifier.
pub type SessionToken = [u8; 16];

/// Outcome of a register operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterError {
    /// All `MAX_SESSIONS` slots are in use.
    TableFull,
    /// Caller-supplied token collided with an existing valid session
    /// (astronomically unlikely with `FEAT_RNG`, but the table refuses to
    /// accept it rather than overwrite).
    DuplicateToken,
    /// All-zero token — refused because it doubles as the empty-slot sentinel
    /// and would match any caller that fails to randomise its buffer.
    WeakToken,
}

/// Outcome of a token-rotation / peer-binding operation.
///
/// Emitted by `rotate_token`, `bind_peer` and `verify_peer` to distinguish
/// "old token never existed / already revoked" from "fresh-token generation
/// collided with another live slot" without leaking the underlying state to
/// the caller via timing differences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionError {
    /// No live session matches the supplied token.
    NotFound,
    /// All `MAX_SESSIONS` slots are in use; cannot allocate a fresh slot.
    TableFull,
    /// Freshly generated token collided with an existing live slot — caller
    /// SHOULD retry (with `FEAT_RNG` this is astronomically unlikely).
    DuplicateToken,
    /// Generated token was all-zero (entropy source mis-seeded) — refused
    /// for the same reason `register` rejects the all-zero token.
    WeakToken,
}

/// Result of `touch()` / validity checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    /// Session is alive and the timestamps may have been refreshed.
    Valid,
    /// Idle timeout elapsed — session is now invalid.
    IdleExpired,
    /// Absolute timeout elapsed — session is now invalid.
    AbsoluteExpired,
    /// Session was already in an expired state.
    AlreadyExpired,
}

/// Sentinel value indicating no peer binding has been recorded.  Stored as a
/// constant so a fresh `Session` is unambiguously "unbound" until a caller
/// invokes `bind_peer`.
pub const PEER_BINDING_UNSET: [u8; 32] = [0u8; 32];

/// Per-session record.
///
/// `created_s` and `last_activity_s` are stored as atomics so that read-only
/// callers (e.g. the interrupt-driven heartbeat) can observe a consistent value
/// without taking the table lock.
pub struct Session {
    /// 16-byte opaque token.  All-zero indicates a vacant slot.
    pub token: SessionToken,
    /// User identifier (1-127, matches the audit-log convention).
    pub user_id: u32,
    /// Wall-clock seconds at session creation.
    created_s: AtomicU64,
    /// Wall-clock seconds at last `touch()`.
    last_activity_s: AtomicU64,
    /// `false` once the session has been expired or revoked.
    valid: AtomicBool,
    /// Peer-binding identity — typically HMAC-SHA256(mTLS leaf cert digest ||
    /// source addr) but the table is opaque to the construction.  Defaults to
    /// `PEER_BINDING_UNSET` (all-zero) until a caller invokes `bind_peer`,
    /// which marks the session as bound and enables `verify_peer` enforcement.
    /// A separate `peer_bound` flag distinguishes "never bound" from "bound to
    /// a value that happens to be all-zero" (the latter is refused by
    /// `bind_peer`).
    peer_binding: [u8; 32],
    /// `true` once `bind_peer` has been called successfully.  Read with
    /// Acquire; written with Release so concurrent observers see a consistent
    /// `peer_binding` payload.
    peer_bound: AtomicBool,
}

impl Session {
    /// Construct a fresh session populated with a random token from the
    /// kernel's `FEAT_RNG` path.
    ///
    /// `crate::kernel::rng::getrandom` is non-fallible and lazy-initialises on
    /// first call, so the returned token is always randomised.  `register()`
    /// additionally refuses an all-zero token as defence-in-depth — callers
    /// that mint tokens by other means must not pass `[0u8; 16]`.
    #[cfg(not(test))]
    pub fn new(user_id: u32, now_s: u64) -> Self {
        let mut token: SessionToken = [0u8; 16];
        crate::kernel::rng::getrandom(&mut token);
        Self::with_token(token, user_id, now_s)
    }

    /// Test-only constructor — host targets do not have FEAT_RNG.  Returns a
    /// session whose token is zero; tests that need a registered session must
    /// use `with_token` with a non-zero token because `register` refuses zero.
    #[cfg(test)]
    pub fn new(user_id: u32, now_s: u64) -> Self {
        Self::with_token([0u8; 16], user_id, now_s)
    }

    /// Build a session record around an already-generated token.
    pub fn with_token(token: SessionToken, user_id: u32, now_s: u64) -> Self {
        Self {
            token,
            user_id,
            created_s: AtomicU64::new(now_s),
            last_activity_s: AtomicU64::new(now_s),
            valid: AtomicBool::new(true),
            peer_binding: PEER_BINDING_UNSET,
            peer_bound: AtomicBool::new(false),
        }
    }

    /// Whether `bind_peer` has been recorded against this session.
    pub fn is_peer_bound(&self) -> bool {
        self.peer_bound.load(Ordering::Acquire)
    }

    /// Borrow the recorded peer-binding bytes.  Returns `PEER_BINDING_UNSET`
    /// when the session is not yet bound.
    pub fn peer_binding(&self) -> &[u8; 32] {
        &self.peer_binding
    }

    pub fn token(&self) -> &SessionToken {
        &self.token
    }

    pub fn user_id(&self) -> u32 {
        self.user_id
    }

    pub fn created_s(&self) -> u64 {
        self.created_s.load(Ordering::Acquire)
    }

    pub fn last_activity_s(&self) -> u64 {
        self.last_activity_s.load(Ordering::Acquire)
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Ordering::Acquire)
    }

    /// Decide whether a session is still valid at `now_s`.
    ///
    /// Returns whether the session is still alive (`true`) or just expired
    /// (`false`).  A side effect on the first transition to expired is to clear
    /// the `valid` flag so subsequent callers short-circuit.
    pub fn expire(&self, now_s: u64, idle_s: u64, absolute_s: u64) -> bool {
        if !self.is_valid() {
            return false;
        }
        let created = self.created_s();
        let last = self.last_activity_s();

        // Absolute window: now - created > absolute_s → expired.
        let abs_age = now_s.saturating_sub(created);
        if abs_age > absolute_s {
            self.valid.store(false, Ordering::Release);
            return false;
        }
        // Idle window: now - last > idle_s → expired.
        let idle_age = now_s.saturating_sub(last);
        if idle_age > idle_s {
            self.valid.store(false, Ordering::Release);
            return false;
        }
        true
    }

    /// Refresh the idle window subject to the absolute cap.
    ///
    /// Returns `Valid` and updates `last_activity_s` when the session is alive
    /// and within both windows.  Returns the matching expiry variant when not.
    pub fn touch(&self, now_s: u64, idle_s: u64, absolute_s: u64) -> SessionStatus {
        if !self.is_valid() {
            return SessionStatus::AlreadyExpired;
        }
        let created = self.created_s();
        let last = self.last_activity_s();

        if now_s.saturating_sub(created) > absolute_s {
            self.valid.store(false, Ordering::Release);
            return SessionStatus::AbsoluteExpired;
        }
        if now_s.saturating_sub(last) > idle_s {
            self.valid.store(false, Ordering::Release);
            return SessionStatus::IdleExpired;
        }
        // Monotonic update: never roll the timestamp backwards.
        if now_s > last {
            self.last_activity_s.store(now_s, Ordering::Release);
        }
        SessionStatus::Valid
    }

    /// Mark the session as invalid (logout / forced revocation).
    pub fn revoke(&self) {
        self.valid.store(false, Ordering::Release);
    }
}

impl Zeroize for Session {
    fn zeroize(&mut self) {
        self.token.zeroize();
        self.user_id = 0;
        self.created_s.store(0, Ordering::Release);
        self.last_activity_s.store(0, Ordering::Release);
        self.valid.store(false, Ordering::Release);
        self.peer_binding.zeroize();
        self.peer_bound.store(false, Ordering::Release);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Defence-in-depth: scrub the token bytes before the slot is reused
        // or the heap memory recycled.  Without this, a freshly evicted
        // token can be lifted via stack/heap reuse forensics.
        self.zeroize();
    }
}

/// Slot in the static session table.
struct Slot {
    occupied: bool,
    session: Option<Session>,
}

impl Slot {
    const fn empty() -> Self {
        Self {
            occupied: false,
            session: None,
        }
    }
}

/// Static session table.  An `AtomicBool` spinlock serialises register / lookup /
/// expire-sweep operations against the table; per-session atomic fields can be
/// touched without holding the table lock.
pub struct SessionTable {
    slots: UnsafeCell<[Slot; MAX_SESSIONS]>,
    lock: AtomicBool,
    idle_timeout_s: AtomicU64,
    absolute_timeout_s: AtomicU64,
}

unsafe impl Sync for SessionTable {}

impl SessionTable {
    pub const fn new() -> Self {
        const EMPTY: Slot = Slot::empty();
        Self {
            slots: UnsafeCell::new([EMPTY; MAX_SESSIONS]),
            lock: AtomicBool::new(false),
            idle_timeout_s: AtomicU64::new(IDLE_TIMEOUT_S),
            absolute_timeout_s: AtomicU64::new(ABSOLUTE_TIMEOUT_S),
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

    /// Borrow the slot array under the spinlock for the duration of `f`.
    fn with_slots<R>(&self, f: impl FnOnce(&mut [Slot; MAX_SESSIONS]) -> R) -> R {
        self.acquire();
        // Safety: we hold the spinlock — no other accessor can observe `slots`
        // concurrently.
        let result = f(unsafe { &mut *self.slots.get() });
        self.release();
        result
    }

    pub fn idle_timeout_s(&self) -> u64 {
        self.idle_timeout_s.load(Ordering::Acquire)
    }

    pub fn absolute_timeout_s(&self) -> u64 {
        self.absolute_timeout_s.load(Ordering::Acquire)
    }

    /// Override the idle timeout (e.g. from `security_config`).  Zero is rejected.
    pub fn set_idle_timeout_s(&self, secs: u64) -> bool {
        if secs == 0 {
            return false;
        }
        self.idle_timeout_s.store(secs, Ordering::Release);
        true
    }

    /// Override the absolute timeout.  Zero is rejected.
    pub fn set_absolute_timeout_s(&self, secs: u64) -> bool {
        if secs == 0 {
            return false;
        }
        self.absolute_timeout_s.store(secs, Ordering::Release);
        true
    }

    /// Insert a freshly built `Session` into the table.
    ///
    /// Refuses the all-zero token (it doubles as the empty-slot sentinel and
    /// indicates the caller did not actually randomise the buffer).
    pub fn register(&self, session: Session) -> Result<SessionToken, RegisterError> {
        let token = session.token;
        let user_id = session.user_id;
        if token == [0u8; 16] {
            audit_log(
                user_id,
                AuditAction::SessionCreated,
                "session",
                AuditResult::Denied,
                0,
            );
            return Err(RegisterError::WeakToken);
        }
        let outcome: Result<SessionToken, RegisterError> = self.with_slots(|slots| {
            // Reject duplicates (collision detection).  Constant-time compare
            // so the existence of any prefix-matching token is not leaked.
            for slot in slots.iter() {
                if slot.occupied {
                    if let Some(existing) = slot.session.as_ref() {
                        if existing.is_valid() && bytes_equal_ct(&existing.token, &token) {
                            return Err(RegisterError::DuplicateToken);
                        }
                    }
                }
            }
            // Take first vacant slot (or recycle a slot whose session is invalid).
            for slot in slots.iter_mut() {
                if !slot.occupied || slot.session.as_ref().is_none_or(|s| !s.is_valid()) {
                    slot.occupied = true;
                    slot.session = Some(session);
                    return Ok(token);
                }
            }
            Err(RegisterError::TableFull)
        });
        match &outcome {
            Ok(_) => audit_log(
                user_id,
                AuditAction::SessionCreated,
                "session",
                AuditResult::Success,
                crypto::crc32(&token),
            ),
            Err(_) => audit_log(
                user_id,
                AuditAction::SessionCreated,
                "session",
                AuditResult::Failure,
                crypto::crc32(&token),
            ),
        }
        outcome
    }

    /// Refresh the idle window for the session matching `token`.
    ///
    /// Token comparison is constant-time across the whole table — every
    /// occupied slot is examined and the per-slot equality is folded into the
    /// match decision without short-circuiting, so timing does not reveal the
    /// slot index of a valid session or any prefix overlap with one.
    pub fn refresh(&self, token: &SessionToken, now_s: u64) -> SessionStatus {
        let idle = self.idle_timeout_s();
        let abs = self.absolute_timeout_s();
        let (status, user_id) = self.with_slots(|slots| {
            let mut found_idx: usize = usize::MAX;
            for (i, slot) in slots.iter().enumerate() {
                if slot.occupied {
                    if let Some(s) = slot.session.as_ref() {
                        // Branch only on the public `occupied` flag; the
                        // secret-dependent compare is constant-time.
                        if bytes_equal_ct(&s.token, token) && found_idx == usize::MAX {
                            found_idx = i;
                        }
                    }
                }
            }
            if found_idx == usize::MAX {
                return (SessionStatus::AlreadyExpired, 0u32);
            }
            // Safe to index: we just walked the array under the lock.
            let Some(s) = slots[found_idx].session.as_ref() else {
                return (SessionStatus::AlreadyExpired, 0u32);
            };
            (s.touch(now_s, idle, abs), s.user_id)
        });
        let result = match status {
            SessionStatus::Valid => AuditResult::Success,
            _ => AuditResult::Failure,
        };
        audit_log(
            user_id,
            AuditAction::SessionRefreshed,
            "session",
            result,
            crypto::crc32(token),
        );
        status
    }

    /// Sweep the table and mark every expired session invalid.  Returns the
    /// number of sessions evicted by this call.
    pub fn expire_sweep(&self, now_s: u64) -> usize {
        let idle = self.idle_timeout_s();
        let abs = self.absolute_timeout_s();
        // Collect (user_id, token_hash) pairs for evicted sessions so we can
        // emit audit entries AFTER releasing the table lock.  Keeping the
        // emission outside the lock keeps the lock held for a bounded time
        // and avoids re-entering AUDIT_LOG.log() from inside the table-walk.
        // Bounded array — at most MAX_SESSIONS evictions per sweep.
        let mut evictions: [(u32, u32); MAX_SESSIONS] = [(0u32, 0u32); MAX_SESSIONS];
        let mut evicted = 0usize;
        self.with_slots(|slots| {
            for slot in slots.iter_mut() {
                if slot.occupied {
                    let mut drop_slot = false;
                    let mut evicted_meta: Option<(u32, u32)> = None;
                    if let Some(s) = slot.session.as_ref() {
                        let was_valid = s.is_valid();
                        let still_valid = s.expire(now_s, idle, abs);
                        if was_valid && !still_valid {
                            evicted_meta = Some((s.user_id, crypto::crc32(&s.token)));
                        }
                        if !still_valid {
                            drop_slot = true;
                        }
                    }
                    if drop_slot {
                        if let Some(meta) = evicted_meta {
                            evictions[evicted] = meta;
                            evicted += 1;
                        }
                        // Drop runs Zeroize on the session, scrubbing the
                        // token bytes before the slot is recycled.
                        slot.occupied = false;
                        slot.session = None;
                    }
                }
            }
        });
        for &(uid, h) in evictions.iter().take(evicted) {
            audit_log(
                uid,
                AuditAction::SessionExpired,
                "session",
                AuditResult::Success,
                h,
            );
        }
        evicted
    }

    /// Look up a session by token.  Returns `Some((user_id, status))` when the
    /// token matches a slot.  The status reflects the current validity at
    /// `now_s` without mutating the idle window.
    ///
    /// Walks every occupied slot and uses constant-time token comparison so
    /// the slot index of a valid session is not revealed by timing.
    pub fn lookup(&self, token: &SessionToken, now_s: u64) -> Option<(u32, SessionStatus)> {
        let idle = self.idle_timeout_s();
        let abs = self.absolute_timeout_s();
        self.with_slots(|slots| {
            let mut found_idx: usize = usize::MAX;
            for (i, slot) in slots.iter().enumerate() {
                if slot.occupied {
                    if let Some(s) = slot.session.as_ref() {
                        if bytes_equal_ct(&s.token, token) && found_idx == usize::MAX {
                            found_idx = i;
                        }
                    }
                }
            }
            if found_idx == usize::MAX {
                return None;
            }
            let s = slots[found_idx].session.as_ref()?;
            let user_id = s.user_id();
            if !s.is_valid() {
                return Some((user_id, SessionStatus::AlreadyExpired));
            }
            let abs_age = now_s.saturating_sub(s.created_s());
            if abs_age > abs {
                return Some((user_id, SessionStatus::AbsoluteExpired));
            }
            let idle_age = now_s.saturating_sub(s.last_activity_s());
            if idle_age > idle {
                return Some((user_id, SessionStatus::IdleExpired));
            }
            Some((user_id, SessionStatus::Valid))
        })
    }

    /// Force-revoke (e.g. logout).
    ///
    /// Walks every occupied slot with a constant-time token comparison so
    /// the slot index of a revoked session is not revealed by timing.
    pub fn revoke(&self, token: &SessionToken) -> bool {
        let (revoked, user_id) = self.with_slots(|slots| {
            let mut found_idx: usize = usize::MAX;
            for (i, slot) in slots.iter().enumerate() {
                if slot.occupied {
                    let matches = slot
                        .session
                        .as_ref()
                        .is_some_and(|s| bytes_equal_ct(&s.token, token));
                    if matches && found_idx == usize::MAX {
                        found_idx = i;
                    }
                }
            }
            if found_idx == usize::MAX {
                return (false, 0u32);
            }
            let user_id = slots[found_idx].session.as_ref().map_or(0, |s| s.user_id);
            if let Some(s) = slots[found_idx].session.as_ref() {
                s.revoke();
            }
            // Drop runs Zeroize on the Session before the slot is reused.
            slots[found_idx].occupied = false;
            slots[found_idx].session = None;
            (true, user_id)
        });
        let result = if revoked {
            AuditResult::Success
        } else {
            AuditResult::Failure
        };
        audit_log(
            user_id,
            AuditAction::SessionRevoked,
            "session",
            result,
            crypto::crc32(token),
        );
        revoked
    }

    /// Mint a fresh token for an existing session, copy the `user_id` /
    /// timestamps / peer-binding into a new slot, and revoke + zeroize the
    /// old slot.  Defends against session-fixation: an attacker who handed
    /// the victim a pre-auth token can no longer ride that token after the
    /// victim authenticates, because `rotate_token` issues an unrelated
    /// 16-byte identifier from `FEAT_RNG`.
    ///
    /// Caller MUST invoke this after credential + MFA success.  Returns the
    /// fresh token on success; the old token is revoked + scrubbed.
    ///
    /// On `WeakToken` / `DuplicateToken` the original session is left
    /// untouched so the caller can retry; on `NotFound` there was nothing to
    /// rotate (typical: the supplied token already expired between auth and
    /// rotate).  `TableFull` cannot occur in practice — rotation reuses the
    /// slot in-place — but is preserved for future allocator changes.
    ///
    /// `now_s` is recorded as the new slot's `last_activity_s` (rotation
    /// counts as activity); `created_s` is preserved so the absolute timeout
    /// continues to count from the original session's birth.
    pub fn rotate_token(
        &self,
        old_token: &SessionToken,
        now_s: u64,
    ) -> Result<SessionToken, SessionError> {
        // Generate the candidate fresh token outside the lock; if it ends up
        // being all-zero (entropy mis-seed) or colliding we want to release
        // the lock cheaply before returning the error.  We then re-check
        // under the lock.
        let new_token: SessionToken = {
            #[cfg(not(test))]
            {
                let mut buf = [0u8; 16];
                crate::kernel::rng::getrandom(&mut buf);
                buf
            }
            #[cfg(test)]
            {
                // Host-side tests do not have FEAT_RNG; derive a
                // deterministic candidate from the old token + now_s so the
                // production path is exercised without relying on an
                // unavailable entropy source.
                let mut tmp = [0u8; 16];
                for (i, b) in tmp.iter_mut().enumerate() {
                    *b = old_token[i] ^ ((now_s as u8).wrapping_add(i as u8 + 1));
                }
                tmp
            }
        };
        if new_token == [0u8; 16] {
            return Err(SessionError::WeakToken);
        }
        let outcome: Result<(SessionToken, u32), SessionError> = self.with_slots(|slots| {
            // Locate the slot for `old_token` (constant-time compare across
            // every occupied slot; first match wins).
            let mut found_idx: usize = usize::MAX;
            for (i, slot) in slots.iter().enumerate() {
                if slot.occupied {
                    if let Some(s) = slot.session.as_ref() {
                        if s.is_valid()
                            && bytes_equal_ct(&s.token, old_token)
                            && found_idx == usize::MAX
                        {
                            found_idx = i;
                        }
                    }
                }
            }
            if found_idx == usize::MAX {
                return Err(SessionError::NotFound);
            }
            // Defence-in-depth: refuse the rotation if the freshly generated
            // token happens to collide with another live slot's token (this
            // also guards against a programmer error that fed a non-random
            // value into `new_token`).
            for (i, slot) in slots.iter().enumerate() {
                if i == found_idx || !slot.occupied {
                    continue;
                }
                if let Some(s) = slot.session.as_ref() {
                    if s.is_valid() && bytes_equal_ct(&s.token, &new_token) {
                        return Err(SessionError::DuplicateToken);
                    }
                }
            }
            // Salvage the metadata we want to carry forward into the fresh
            // slot, then evict the old session (Drop runs Zeroize, scrubbing
            // the old token bytes before the slot is reused).
            let (user_id, created_s, last_activity_s, peer_binding, peer_bound) =
                if let Some(s) = slots[found_idx].session.as_ref() {
                    (
                        s.user_id,
                        s.created_s(),
                        // Treat rotation as fresh activity but never roll the
                        // timestamp backwards.
                        s.last_activity_s().max(now_s),
                        *s.peer_binding(),
                        s.is_peer_bound(),
                    )
                } else {
                    return Err(SessionError::NotFound);
                };
            // Revoke + drop the old slot; Drop runs Zeroize on the embedded
            // Session, scrubbing the old token bytes before the slot is
            // recycled.
            if let Some(s) = slots[found_idx].session.as_ref() {
                s.revoke();
            }
            slots[found_idx].session = None;
            slots[found_idx].occupied = false;

            // Install a fresh Session under the same slot.
            let new_session = Session {
                token: new_token,
                user_id,
                created_s: AtomicU64::new(created_s),
                last_activity_s: AtomicU64::new(last_activity_s),
                valid: AtomicBool::new(true),
                peer_binding,
                peer_bound: AtomicBool::new(peer_bound),
            };
            slots[found_idx].occupied = true;
            slots[found_idx].session = Some(new_session);
            Ok((new_token, user_id))
        });
        match outcome {
            Ok((token, user_id)) => {
                audit_log(
                    user_id,
                    AuditAction::SessionRotated,
                    "session_rotated",
                    AuditResult::Success,
                    crypto::crc32(&token),
                );
                Ok(token)
            }
            Err(e) => {
                // Audit failure with old-token hash so investigators can
                // correlate; never expose the candidate new token in
                // failure paths.
                audit_log(
                    0,
                    AuditAction::SessionRotated,
                    "session_rotated",
                    AuditResult::Failure,
                    crypto::crc32(old_token),
                );
                Err(e)
            }
        }
    }

    /// Record a peer-binding (e.g. HMAC of mTLS leaf cert digest + source
    /// addr) against the live session matching `token`.  Refuses the
    /// all-zero binding (it doubles as the "unbound" sentinel and would let
    /// an unbound caller spoof a verified binding).
    ///
    /// Defence-in-depth: a session may only be bound once; subsequent calls
    /// to `bind_peer` on a session that is already bound are rejected with
    /// `NotFound` so an attacker who steals an opaque session token cannot
    /// retroactively re-bind it to their own peer identity.
    pub fn bind_peer(&self, token: &SessionToken, binding: [u8; 32]) -> Result<(), SessionError> {
        if binding == PEER_BINDING_UNSET {
            return Err(SessionError::WeakToken);
        }
        self.with_slots(|slots| {
            let mut found_idx: usize = usize::MAX;
            for (i, slot) in slots.iter().enumerate() {
                if slot.occupied {
                    if let Some(s) = slot.session.as_ref() {
                        if s.is_valid()
                            && bytes_equal_ct(&s.token, token)
                            && found_idx == usize::MAX
                        {
                            found_idx = i;
                        }
                    }
                }
            }
            if found_idx == usize::MAX {
                return Err(SessionError::NotFound);
            }
            // Cannot rebind an already-bound session.  Wipe any existing
            // (sentinel-only) binding then install the new one + flip the
            // flag.
            let s = slots[found_idx]
                .session
                .as_mut()
                .ok_or(SessionError::NotFound)?;
            if s.peer_bound.load(Ordering::Acquire) {
                return Err(SessionError::NotFound);
            }
            s.peer_binding.copy_from_slice(&binding);
            s.peer_bound.store(true, Ordering::Release);
            Ok(())
        })
    }

    /// Constant-time check that the supplied `binding` matches the recorded
    /// peer binding for the session.  Returns `false` if the session is not
    /// yet bound, has been revoked, or the binding does not match.
    ///
    /// Callers gating sensitive operations should treat `false` as a
    /// terminal denial — this function never updates timestamps, never
    /// auto-revokes, and never logs (keeping it cheap to call from a hot
    /// gateway path).  Persistent denial actions (e.g. `revoke` + audit)
    /// remain the caller's responsibility.
    pub fn verify_peer(&self, token: &SessionToken, binding: &[u8; 32]) -> bool {
        if *binding == PEER_BINDING_UNSET {
            return false;
        }
        self.with_slots(|slots| {
            let mut found_idx: usize = usize::MAX;
            for (i, slot) in slots.iter().enumerate() {
                if slot.occupied {
                    if let Some(s) = slot.session.as_ref() {
                        if s.is_valid()
                            && bytes_equal_ct(&s.token, token)
                            && found_idx == usize::MAX
                        {
                            found_idx = i;
                        }
                    }
                }
            }
            if found_idx == usize::MAX {
                return false;
            }
            let Some(s) = slots[found_idx].session.as_ref() else {
                return false;
            };
            if !s.is_peer_bound() {
                return false;
            }
            bytes_equal_ct(&s.peer_binding, binding)
        })
    }

    /// Number of currently-occupied slots (does not call `expire`).
    pub fn active_count(&self) -> usize {
        self.with_slots(|slots| slots.iter().filter(|s| s.occupied).count())
    }

    /// Test-only helper: drop every session unconditionally.
    #[cfg(test)]
    pub fn clear(&self) {
        self.with_slots(|slots| {
            for slot in slots.iter_mut() {
                slot.occupied = false;
                slot.session = None;
            }
        });
    }
}

/// Global session table.
pub static SESSION_TABLE: SessionTable = SessionTable::new();

// ---------------------------------------------------------------------------
// Free-function wrappers — convenience for callers that don't want to thread
// the global `SESSION_TABLE` through every site.  Each delegates to the
// matching `SessionTable` method on the global instance.
// ---------------------------------------------------------------------------

/// Mint a fresh token for an existing session.  Caller MUST invoke after
/// credential + MFA success — defends against session-fixation.  See
/// [`SessionTable::rotate_token`] for full semantics.
///
/// Records `now_s` = `kernel::wallclock::monotonic_secs()` as the new
/// slot's last activity (UCF TIME-001; previously the audit event counter).  `created_s` is preserved.  On success the old token is revoked
/// + scrubbed.
pub fn rotate_token(old_token: &SessionToken) -> Result<SessionToken, SessionError> {
    let now_s = crate::kernel::wallclock::monotonic_secs();
    SESSION_TABLE.rotate_token(old_token, now_s)
}

/// Record a peer-binding against a session.  Refuses the all-zero binding.
/// See [`SessionTable::bind_peer`] for full semantics.
///
/// Future integration: once mTLS leaf-cert digest + source addr are surfaced
/// at the session-register call site, callers should populate this
/// immediately after `register` so subsequent operations can demand
/// `verify_peer`.  Currently exposed as a hook for forward compatibility —
/// no caller in-tree invokes it yet.
pub fn bind_peer(token: &SessionToken, binding: [u8; 32]) -> Result<(), SessionError> {
    SESSION_TABLE.bind_peer(token, binding)
}

/// Constant-time peer-binding check.  See [`SessionTable::verify_peer`] for
/// full semantics.  Callers gating sensitive operations MAY invoke this at
/// every privileged boundary; mismatch is the caller's signal to revoke +
/// audit.
pub fn verify_peer(token: &SessionToken, binding: &[u8; 32]) -> bool {
    SESSION_TABLE.verify_peer(token, binding)
}

/// Sentinel binding for sessions originated by a kernel-local syscall (no
/// network peer identity available).  Stored as a constant so every local-
/// syscall caller produces the same binding and `verify_peer` works
/// uniformly at the privileged boundary.  Defence-in-depth — if a session
/// somehow leaves the kernel and tries to re-enter from the network, the
/// re-entry path will compute a non-`LOCAL` binding and `verify_peer` will
/// reject the mismatch.
pub const PEER_BINDING_LOCAL_SYSCALL: [u8; 32] = [0xAA; 32];

/// Sentinel binding for USB recording-export sessions (2026-11-16, spec
/// docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md §5):
/// signed in on the device, consumed over the local USB cable.  A distinct
/// domain so a USB export token can never pass as a local-syscall or network
/// session; the network derivations refuse to produce it.
pub const PEER_BINDING_LOCAL_USB: [u8; 32] = [0xAB; 32];

/// Derive a peer-binding from a verified mTLS leaf-certificate digest.
/// `cert_hash` is the SHA-256 of the client cert leaf DER as recorded by the
/// TLS layer (`tls::TlsSession::client_identity[..32]`).  This is a thin
/// wrapper that copies the 32 bytes into the session-binding shape; the
/// constant-time match in `verify_peer` ignores the construction.
///
/// Returns `None` when `cert_hash` does not have the expected 32-byte length
/// (e.g. SPKI-pinning paths that produce shorter fingerprints) or is
/// degenerate (all zero / all `0xAA` collide with the local-syscall
/// sentinel and would let an attacker spoof a kernel-local origin).
pub fn current_peer_binding_from_cert(cert_hash: &[u8]) -> Option<[u8; 32]> {
    if cert_hash.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(cert_hash);
    if out == PEER_BINDING_UNSET
        || out == PEER_BINDING_LOCAL_SYSCALL
        || out == PEER_BINDING_LOCAL_USB
    {
        return None;
    }
    Some(out)
}

/// Snapshot the peer binding for the *current* caller.  When the caller
/// arrived via a network handler with mTLS context they should pass the
/// verified leaf-cert digest into `current_peer_binding_from_cert` instead;
/// this entry point returns `PEER_BINDING_LOCAL_SYSCALL` for
/// kernel-internal call sites that have no peer identity to compute from.
///
/// Currently consumed by the Python FFI authenticate path, which has no
/// network-peer context at the point of session minting.  Future
/// integration: replace this call inside the network path (HTTPS/gRPC mTLS
/// handler) with `current_peer_binding_from_cert(&tls_session.client_identity[..32])`
/// so a stolen session token from the network cannot be replayed from a
/// different mTLS identity.
pub fn current_peer_binding() -> [u8; 32] {
    PEER_BINDING_LOCAL_SYSCALL
}

/// Derive a peer binding from an SSH Ed25519 public-key hash.
///
/// `pubkey_hash` is the SHA-256 of the verified peer's Ed25519 public-key
/// material (`PubKey::Ed25519(k).key.0` for sunset/sshd; 32 raw bytes).
/// The output is domain-separated from `current_peer_binding_from_cert` by
/// re-hashing under the label `"ssh-pubkey-binding-v1"` so a stolen mTLS
/// leaf-cert digest cannot be replayed against a session that was bound via
/// the SSH path (and vice versa).
///
/// Returns `None` when the derived 32-byte output collides with the
/// "unbound" sentinel or the local-syscall sentinel — both are reserved
/// values whose acceptance would let a network peer spoof a kernel-local
/// origin.  In production the SHA-256 image of any non-trivial label||hash
/// pair will not collide with either sentinel; the check is defence in
/// depth.
pub fn current_peer_binding_from_pubkey(pubkey_hash: &[u8]) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"ssh-pubkey-binding-v1");
    h.update(pubkey_hash);
    let out: [u8; 32] = h.finalize().into();
    if out == PEER_BINDING_UNSET
        || out == PEER_BINDING_LOCAL_SYSCALL
        || out == PEER_BINDING_LOCAL_USB
    {
        return None;
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Executed on the host by tests/real_modules.rs (CI gap plan Tasks 8-9, 2026-09-29).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_table() -> SessionTable {
        SessionTable::new()
    }

    #[test]
    fn session_valid_until_idle_expiry() {
        let table = fresh_table();
        let session = Session::with_token([1u8; 16], 1, 0);
        let token = table.register(session).unwrap();
        assert_eq!(table.lookup(&token, 0).unwrap().1, SessionStatus::Valid);
        assert_eq!(
            table.lookup(&token, IDLE_TIMEOUT_S).unwrap().1,
            SessionStatus::Valid
        );
        assert_eq!(
            table.lookup(&token, IDLE_TIMEOUT_S + 1).unwrap().1,
            SessionStatus::IdleExpired
        );
    }

    #[test]
    fn touch_refreshes_idle_window() {
        let table = fresh_table();
        let session = Session::with_token([2u8; 16], 1, 0);
        let token = table.register(session).unwrap();
        assert_eq!(
            table.refresh(&token, IDLE_TIMEOUT_S - 1),
            SessionStatus::Valid
        );
        // Without the touch, this lookup would have expired.
        assert_eq!(
            table.lookup(&token, 2 * IDLE_TIMEOUT_S - 2).unwrap().1,
            SessionStatus::Valid
        );
    }

    #[test]
    fn absolute_timeout_caps_touches() {
        let table = fresh_table();
        let session = Session::with_token([3u8; 16], 1, 0);
        let token = table.register(session).unwrap();
        // Within the absolute window, repeated touches keep the session alive.
        let mut t = 0u64;
        while t + IDLE_TIMEOUT_S - 1 < ABSOLUTE_TIMEOUT_S {
            t += IDLE_TIMEOUT_S - 1;
            assert_eq!(table.refresh(&token, t), SessionStatus::Valid);
        }
        // Crossing the absolute boundary expires regardless of touches.
        let beyond = ABSOLUTE_TIMEOUT_S + 1;
        assert_eq!(
            table.refresh(&token, beyond),
            SessionStatus::AbsoluteExpired
        );
    }

    #[test]
    fn expired_session_rejects_further_touch() {
        let table = fresh_table();
        let session = Session::with_token([4u8; 16], 1, 0);
        let token = table.register(session).unwrap();
        assert_eq!(
            table.refresh(&token, IDLE_TIMEOUT_S + 1),
            SessionStatus::IdleExpired
        );
        // Subsequent touch returns AlreadyExpired.
        assert_eq!(
            table.refresh(&token, IDLE_TIMEOUT_S + 2),
            SessionStatus::AlreadyExpired
        );
    }

    #[test]
    fn lookup_returns_some_or_none() {
        let table = fresh_table();
        let token: SessionToken = [5u8; 16];
        let session = Session::with_token(token, 7, 0);
        let _ = table.register(session).unwrap();
        let (uid, status) = table.lookup(&token, 1).unwrap();
        assert_eq!(uid, 7);
        assert_eq!(status, SessionStatus::Valid);
        let missing: SessionToken = [9u8; 16];
        assert!(table.lookup(&missing, 1).is_none());
    }

    #[test]
    fn register_caps_at_max_sessions() {
        let table = fresh_table();
        for i in 0..MAX_SESSIONS {
            let mut tok: SessionToken = [0u8; 16];
            tok[0] = (i + 1) as u8;
            tok[1] = ((i + 1) >> 8) as u8;
            let s = Session::with_token(tok, 1, 0);
            assert!(table.register(s).is_ok());
        }
        let mut tok: SessionToken = [0u8; 16];
        tok[0] = 0xFF;
        let extra = Session::with_token(tok, 1, 0);
        assert_eq!(table.register(extra), Err(RegisterError::TableFull));
    }

    #[test]
    fn zero_token_rejected_at_register() {
        // The all-zero token would silently authenticate any caller that
        // forgot to randomise its buffer; `register` refuses it explicitly.
        let table = fresh_table();
        let zero: SessionToken = [0u8; 16];
        let s = Session::with_token(zero, 1, 0);
        assert_eq!(table.register(s), Err(RegisterError::WeakToken));
    }

    #[test]
    fn rotate_token_revokes_old_and_mints_new() {
        let table = fresh_table();
        let old: SessionToken = [0xAB; 16];
        let session = Session::with_token(old, 7, 100);
        let token = table.register(session).unwrap();
        // Sanity: old token resolves before rotation.
        assert_eq!(table.lookup(&token, 100).unwrap().0, 7);

        let new_token = table.rotate_token(&token, 250).expect("rotation succeeds");
        // Fresh token is unrelated to the old one.
        assert_ne!(new_token, token);
        // Old token no longer resolves to a live session.
        assert!(table.lookup(&token, 250).is_none());
        // New token resolves to the same user_id.
        let (uid, status) = table.lookup(&new_token, 250).unwrap();
        assert_eq!(uid, 7);
        assert_eq!(status, SessionStatus::Valid);
    }

    #[test]
    fn rotate_token_unknown_returns_not_found() {
        let table = fresh_table();
        let bogus: SessionToken = [0x55; 16];
        assert_eq!(table.rotate_token(&bogus, 0), Err(SessionError::NotFound));
    }

    #[test]
    fn rotate_token_preserves_created_s() {
        // Rotation must NOT extend the absolute timeout — the new slot
        // inherits `created_s` from the old session so the original
        // absolute lifetime continues to count.
        let table = fresh_table();
        let session = Session::with_token([0xCD; 16], 3, 100);
        let token = table.register(session).unwrap();
        let new_token = table.rotate_token(&token, 200).unwrap();
        // Lookup at created+ABSOLUTE_TIMEOUT_S+1 must show absolute expiry,
        // proving created_s was not reset to 200.
        let (_, status) = table
            .lookup(&new_token, 100 + ABSOLUTE_TIMEOUT_S + 1)
            .unwrap();
        assert_eq!(status, SessionStatus::AbsoluteExpired);
    }

    #[test]
    fn bind_peer_then_verify_peer_round_trip() {
        let table = fresh_table();
        let session = Session::with_token([0x10; 16], 9, 0);
        let token = table.register(session).unwrap();
        let binding = [0x42u8; 32];
        assert_eq!(table.bind_peer(&token, binding), Ok(()));
        assert!(table.verify_peer(&token, &binding));
        // Mismatch rejected.
        let mut bad = binding;
        bad[0] ^= 0x01;
        assert!(!table.verify_peer(&token, &bad));
    }

    #[test]
    fn bind_peer_rejects_all_zero_binding() {
        let table = fresh_table();
        let session = Session::with_token([0x11; 16], 9, 0);
        let token = table.register(session).unwrap();
        assert_eq!(
            table.bind_peer(&token, [0u8; 32]),
            Err(SessionError::WeakToken)
        );
    }

    #[test]
    fn bind_peer_rejects_double_bind() {
        let table = fresh_table();
        let session = Session::with_token([0x12; 16], 9, 0);
        let token = table.register(session).unwrap();
        let first = [0x33u8; 32];
        let second = [0x44u8; 32];
        assert_eq!(table.bind_peer(&token, first), Ok(()));
        // Second bind fails — the binding is set-once.
        assert_eq!(table.bind_peer(&token, second), Err(SessionError::NotFound));
        // The original binding is still in force.
        assert!(table.verify_peer(&token, &first));
        assert!(!table.verify_peer(&token, &second));
    }

    #[test]
    fn verify_peer_false_when_unbound() {
        let table = fresh_table();
        let session = Session::with_token([0x13; 16], 9, 0);
        let token = table.register(session).unwrap();
        // No bind_peer call → verify_peer always false (even with sentinel).
        let zero = [0u8; 32];
        assert!(!table.verify_peer(&token, &zero));
        let arbitrary = [0x99u8; 32];
        assert!(!table.verify_peer(&token, &arbitrary));
    }

    #[test]
    fn rotate_token_preserves_peer_binding() {
        let table = fresh_table();
        let session = Session::with_token([0x21; 16], 11, 0);
        let token = table.register(session).unwrap();
        let binding = [0xDEu8; 32];
        table.bind_peer(&token, binding).unwrap();

        let new_token = table.rotate_token(&token, 50).unwrap();
        // The new token inherits the peer binding.
        assert!(table.verify_peer(&new_token, &binding));
    }
}
