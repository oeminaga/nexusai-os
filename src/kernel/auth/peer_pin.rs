//! Peer-pin → `user_id` registry binding network mTLS / SSH peers to kernel
//! user accounts.
//!
//! Closes the cert→user mapping gap that previously prevented network
//! transports (HTTPS, gRPC, SSH) from minting an `auth::session::SessionToken`
//! at handshake time.  Two pin kinds are supported:
//!
//!   * [`PeerPinKind::TlsCert`] — SHA-256 of the client mTLS leaf certificate
//!     DER (32 bytes), produced by `tls::TlsSession::client_identity[..32]`.
//!   * [`PeerPinKind::SshEd25519`] — SHA-256 of the SSH peer's Ed25519 raw
//!     public-key bytes (32 bytes), produced by sshd post-pubkey-verify.
//!
//! The two kinds occupy a single registry but are domain-separated by the
//! `kind` discriminant: a TLS cert hash that happens to collide bit-for-bit
//! with an authorised SSH pubkey hash will NOT cross-authenticate.  This
//! mirrors the domain separation already enforced at session-binding time
//! by `current_peer_binding_from_pubkey` (label `"ssh-pubkey-binding-v1"`).
//!
//! Operationally: an admin populates the registry at boot (or via a future
//! signed pin-registry file analogous to the TLS pin file).  Each entry is
//! a `(kind, pin_hash, user_id)` triple.  A handshake without a matching
//! pin entry yields `None` from `lookup` and the transport refuses to mint
//! a session; the connection itself may still complete (for transports that
//! support anonymous read-only flows) but every privileged op will be denied
//! at the RBAC layer because the connection holds no session token.
//!
//! Frameworks: SOC2 CC6.1, NIST SP 800-53 IA-5, HIPAA §164.312(d).

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::kernel::auth::session::{
    bind_peer, current_peer_binding_from_cert, current_peer_binding_from_pubkey, Session,
    SessionToken, PEER_BINDING_LOCAL_SYSCALL, PEER_BINDING_UNSET, SESSION_TABLE,
};

/// Maximum number of registered peer-pins.  Sized to match the user-registry
/// capacity in `rbac.rs` (128) — every user could in principle register one
/// pin per transport kind.  In practice each user has a single mTLS cert AND
/// a single SSH key, so the steady-state population is well under capacity.
pub const MAX_PEER_PINS: usize = 256;

/// Length of every peer-pin hash.  Both kinds use SHA-256 (32 bytes).
pub const PEER_PIN_HASH_LEN: usize = 32;

/// Discriminator between the two supported pin kinds.  See module docs for
/// the construction of each hash.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum PeerPinKind {
    /// SHA-256 of the mTLS leaf certificate DER.
    TlsCert = 1,
    /// SHA-256 of the SSH Ed25519 raw public-key bytes.
    SshEd25519 = 2,
}

/// Errors returned by [`PeerPinRegistry::install`] and friends.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PinError {
    /// Registry is at `MAX_PEER_PINS` — operator must revoke an older entry
    /// before a new one can be added.
    RegistryFull,
    /// `(kind, pin_hash)` is already registered.  Refused so an attacker who
    /// reaches the install API cannot silently overwrite a high-privilege
    /// mapping with a low-privilege one (mirrors the duplicate-user-id
    /// rejection in `rbac::UserRegistry::register`).
    DuplicatePin,
    /// `pin_hash` collides with one of the reserved session-binding sentinels
    /// (`PEER_BINDING_UNSET` / `PEER_BINDING_LOCAL_SYSCALL`).  These would
    /// confuse `verify_peer` so they are refused at install time.  In
    /// practice SHA-256 of a real cert/pubkey will not collide with either
    /// constant; the check is defence in depth.
    DegeneratePin,
    /// `user_id == 0` is reserved (matches `PID_KERNEL` semantics in the
    /// process layer).  Refused because `audit_log` and the session table
    /// treat `user_id` 0 as "no real user".
    InvalidUserId,
}

#[derive(Copy, Clone, Debug)]
struct PeerPinEntry {
    in_use: bool,
    kind: PeerPinKind,
    pin_hash: [u8; PEER_PIN_HASH_LEN],
    user_id: u32,
}

impl PeerPinEntry {
    const fn empty() -> Self {
        Self {
            in_use: false,
            kind: PeerPinKind::TlsCert,
            pin_hash: [0u8; PEER_PIN_HASH_LEN],
            user_id: 0,
        }
    }
}

/// Lock-protected fixed-capacity registry.
///
/// The lock is an `AtomicBool` spinlock — same pattern as
/// `auth::session::SESSION_TABLE`.  Lookups are short and bounded (at most
/// `MAX_PEER_PINS` constant-time comparisons) so spinning is acceptable.
pub struct PeerPinRegistry {
    entries: UnsafeCell<[PeerPinEntry; MAX_PEER_PINS]>,
    lock: AtomicBool,
    count: AtomicUsize,
}

unsafe impl Sync for PeerPinRegistry {}

impl PeerPinRegistry {
    pub const fn new() -> Self {
        const EMPTY: PeerPinEntry = PeerPinEntry::empty();
        Self {
            entries: UnsafeCell::new([EMPTY; MAX_PEER_PINS]),
            lock: AtomicBool::new(false),
            count: AtomicUsize::new(0),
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

    fn with_entries<R>(&self, f: impl FnOnce(&mut [PeerPinEntry; MAX_PEER_PINS]) -> R) -> R {
        self.acquire();
        // Safety: spinlock is held — no other accessor can observe entries.
        let result = f(unsafe { &mut *self.entries.get() });
        self.release();
        result
    }

    /// Number of installed entries.  Used by tests and operator dashboards.
    pub fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    /// Install a `(kind, pin_hash, user_id)` triple.
    ///
    /// Refuses degenerate hashes that collide with the session-binding
    /// sentinels and refuses `user_id == 0`.  Duplicate `(kind, pin_hash)` is
    /// refused; the operator must explicitly revoke before re-installing
    /// with a different `user_id`.
    pub fn install(
        &self,
        kind: PeerPinKind,
        pin_hash: [u8; PEER_PIN_HASH_LEN],
        user_id: u32,
    ) -> Result<(), PinError> {
        if user_id == 0 {
            return Err(PinError::InvalidUserId);
        }
        if pin_hash == PEER_BINDING_UNSET || pin_hash == PEER_BINDING_LOCAL_SYSCALL {
            return Err(PinError::DegeneratePin);
        }
        self.with_entries(|entries| {
            // Duplicate guard runs before the empty-slot scan so we never
            // half-install and then bail out.
            for entry in entries.iter() {
                if entry.in_use && entry.kind == kind && constant_eq(&entry.pin_hash, &pin_hash) {
                    return Err(PinError::DuplicatePin);
                }
            }
            for entry in entries.iter_mut() {
                if !entry.in_use {
                    entry.in_use = true;
                    entry.kind = kind;
                    entry.pin_hash = pin_hash;
                    entry.user_id = user_id;
                    self.count.fetch_add(1, Ordering::Release);
                    return Ok(());
                }
            }
            Err(PinError::RegistryFull)
        })
    }

    /// Revoke a `(kind, pin_hash)` entry.  Returns `true` iff an entry was
    /// removed.  Subsequent handshakes from the same peer will fail to mint
    /// a session.
    ///
    /// Defence in depth: the existing live `SessionToken` for the revoked
    /// peer is NOT auto-revoked here — that is a separate `SESSION_TABLE.revoke`
    /// call.  Returning `bool` lets the caller drive both steps.
    pub fn revoke(&self, kind: PeerPinKind, pin_hash: &[u8; PEER_PIN_HASH_LEN]) -> bool {
        self.with_entries(|entries| {
            for entry in entries.iter_mut() {
                if entry.in_use && entry.kind == kind && constant_eq(&entry.pin_hash, pin_hash) {
                    *entry = PeerPinEntry::empty();
                    self.count.fetch_sub(1, Ordering::Release);
                    return true;
                }
            }
            false
        })
    }

    /// Look up the `user_id` bound to `(kind, pin_hash)`.
    ///
    /// Constant-time over the registered entries to deny a timing oracle
    /// (an attacker with control of the cert hash should not learn whether
    /// any prefix of their cert matches a registered pin).
    pub fn lookup(&self, kind: PeerPinKind, pin_hash: &[u8; PEER_PIN_HASH_LEN]) -> Option<u32> {
        self.with_entries(|entries| {
            let mut found: u32 = 0;
            let mut hit: u32 = 0;
            for entry in entries.iter() {
                let same_kind = u8::from(entry.in_use) & u8::from(entry.kind == kind);
                let same_hash = u8::from(constant_eq(&entry.pin_hash, pin_hash));
                // Promote the boolean predicate to u32 *before* the negate
                // so the resulting mask covers the full word (0 or 0xFFFF_FFFF).
                // Doing the negate at u8 width — as in the original — only
                // populated the low 8 bits of the mask, so `found` retained
                // the high 24 bits of any prior partial match: a real bug
                // shaken out by the host-mirrored test
                // `peer_pin_tests::revoke_frees_slot_for_reinstall`.
                let mask = u32::from(same_kind & same_hash).wrapping_neg();
                // Conditional move: keep `found` when matched, else preserve
                // the prior value.  No early return — we always traverse the
                // full registry to deny a timing oracle.
                found = (found & !mask) | (entry.user_id & mask);
                hit |= mask;
            }
            if hit != 0 {
                Some(found)
            } else {
                None
            }
        })
    }
}

/// Constant-time 32-byte equality.  Pulled into this module so the
/// peer-pin lookup doesn't depend on the `subtle` crate at compile time.
#[inline]
fn constant_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Global peer-pin registry.
pub static PEER_PIN_REGISTRY: PeerPinRegistry = PeerPinRegistry::new();

/// One-shot helper invoked by transport handshake code to mint a session
/// token bound to the verified peer identity.
///
/// On success: returns the freshly minted [`SessionToken`].  The session is
/// already `bind_peer`ed to the transport-appropriate binding (cert digest
/// for mTLS, label-domain-separated pubkey hash for SSH) so subsequent
/// privileged ops only need to call `verify_peer`.
///
/// On failure (`None`): no pin entry matched, the user no longer exists,
/// the session table was full, or the binding is degenerate.  Transports
/// that receive `None` MUST treat the connection as unauthenticated for
/// session-required operations.
pub fn mint_session_for_peer(
    kind: PeerPinKind,
    pin_hash: &[u8; PEER_PIN_HASH_LEN],
) -> Option<SessionToken> {
    let user_id = PEER_PIN_REGISTRY.lookup(kind, pin_hash)?;

    // Verify the user still exists in the RBAC registry — defends against a
    // peer-pin lingering after the user account was removed.  Without this
    // check a stale pin would mint sessions for a non-existent user_id and
    // every subsequent RBAC check would deny silently; better to fail
    // closed at mint time so the transport can audit-log the event.
    let user_known = crate::kernel::rbac::with_user_registry(|reg| {
        reg.has_permission(user_id, crate::kernel::rbac::Permission::ReadPatientData)
            || reg.has_permission(user_id, crate::kernel::rbac::Permission::ViewSystemLogs)
            || reg.has_permission(user_id, crate::kernel::rbac::Permission::ViewAuditLog)
    });
    // The check above probes any of three permissions that every populated
    // role grants at least one of (ReadPatientData → Clinician/Patient,
    // ViewSystemLogs → Admin, ViewAuditLog → Auditor).  An unknown user_id
    // misses on all three.  This is a stand-in for an explicit
    // `user_exists(user_id)` accessor; if/when that lands the call collapses.
    if !user_known {
        return None;
    }

    // Compute the appropriate binding for the kind.  Both helpers refuse the
    // sentinel collisions; install() also refused them, so the only failure
    // path here is "label||hash hashed unfavourably" for the SSH variant —
    // astronomically unlikely.
    let binding = match kind {
        PeerPinKind::TlsCert => current_peer_binding_from_cert(pin_hash)?,
        PeerPinKind::SshEd25519 => current_peer_binding_from_pubkey(pin_hash)?,
    };

    let now_s = crate::kernel::wallclock::monotonic_secs();
    let session = Session::new(user_id, now_s);
    let token = SESSION_TABLE.register(session).ok()?;
    bind_peer(&token, binding).ok()?;
    Some(token)
}
