//! Outbound TLS server-certificate pin registry.
//!
//! Closes the production-readiness blocker "outbound TLS client does not
//! verify server certificate chains".  Bare-metal embedded systems rarely
//! ship a CA bundle (and the bundle would be the security choke point if
//! they did), so the standard mitigation is **certificate pinning**:
//! at provisioning time the operator records the SHA-256 of the expected
//! server leaf certificate, and every subsequent handshake checks the
//! presented leaf-cert hash against that pin.
//!
//! Strict mode (controlled by `security_config::tls_strict_server_pin`,
//! default `true` in HIPAA mode) refuses any handshake whose hostname
//! has no pin entry — the catch-all "unpinned host" path that an attacker
//! could exploit by re-routing DNS to a server holding a different valid
//! cert.  Permissive mode (development) logs unpinned handshakes but lets
//! them complete.
//!
//! Chain validation (2026-12-06).  A leaf pin has to be replaced at every
//! certificate renewal, so a host can instead be given a CA **trust
//! anchor** ([`ServerPinKind::CaCertSha256`]): the SHA-256 of an issuing-CA
//! certificate the server presents.  Such a host is authenticated by full
//! path validation in `x509_chain.rs` — every signature up to the anchored
//! certificate, the host name against `subjectAltName`, validity dates, CA
//! constraints.  The anchor is per host, never global: the device still
//! carries no CA bundle, and a CA trusted for one endpoint vouches for no
//! other.  A chain that fails validation is refused in permissive mode too.
//!
//! Pin scope is `(host, kind)`:
//!   * [`ServerPinKind::LeafCertSha256`] — SHA-256 of the leaf certificate
//!     DER.  Strongest, least flexible: a cert rotation requires a pin
//!     update.  Recommended for high-assurance endpoints.
//!   * [`ServerPinKind::SpkiSha256`] — SHA-256 of the leaf cert's SPKI
//!     (Subject Public Key Info).  Survives certificate-rotation-without-
//!     key-rotation, which is the typical Let's Encrypt cadence.
//!
//! Frameworks: NIST SP 800-52 Rev 2 §4.1.4 (server identity verification),
//! HIPAA §164.312(e)(1) (transmission security), IEC 62443-4-2 CR 4.1.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::kernel::fs;
use crate::kernel::server_pin_saved as saved;

/// Maximum number of registered server pins.  Sized for a typical fleet
/// of remote endpoints (Azure `OpenAI` + a couple of webhook receivers +
/// an audit-log sink + headroom).
pub const MAX_SERVER_PINS: usize = 64;

/// Length of every pin hash.  Both kinds use SHA-256 (32 bytes).
pub const SERVER_PIN_HASH_LEN: usize = 32;

/// Maximum hostname length.  Matches RFC 1035 §2.3.4 (255 octets) but
/// rounded down to leave room for the trailing NUL we use in C-string
/// fast paths elsewhere in the kernel.  Hostnames longer than this are
/// refused at install time.
pub const MAX_HOST_LEN: usize = 253;

/// Certificate entries the TLS client hands to [`verify_handshake_chain`]:
/// one more than chain validation accepts, so an over-long list reaches the
/// validator and is refused there instead of being truncated on the way.
pub const MAX_CHAIN_ENTRIES: usize = crate::kernel::x509_chain::MAX_CHAIN_CERTS + 1;

/// What the pin hash is computed over.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum ServerPinKind {
    /// SHA-256(leaf certificate DER).  Most conservative — refuses any
    /// rotation that produces a different certificate body.
    LeafCertSha256 = 1,
    /// SHA-256(SubjectPublicKeyInfo).  Survives cert rotation that
    /// preserves the public key — recommended for endpoints that
    /// auto-rotate certs (Let's Encrypt, ACME).
    SpkiSha256 = 2,
    /// SHA-256(DER of an issuing CA certificate the server presents) — a
    /// per-host TRUST ANCHOR, not a leaf pin (2026-12-06).  A host with an
    /// anchor and no leaf pin is authenticated by full chain validation
    /// (`x509_chain.rs`): signatures up to the anchored certificate, host
    /// name against `subjectAltName`, validity dates, CA constraints.  Leaf
    /// renewals under the same CA need no pin update.
    CaCertSha256 = 3,
    /// SHA-256(DER of a certificate the operator has REVOKED) — a deny
    /// entry, not a pin (2026-12-12).  It is not tied to a host (the host
    /// field is [`REVOKED_HOST`]): any outbound handshake whose Certificate
    /// message carries a certificate with this fingerprint, leaf or
    /// intermediate, is refused before the pin and the trust anchor are
    /// consulted, in strict and permissive mode alike.  This is an operator
    /// deny list, NOT CRL or OCSP: the device fetches nothing and learns of
    /// a revocation only from the pin file, the baked list or the console.
    RevokedCertSha256 = 4,
}

/// Revocations the registry holds at most (2026-12-12, commit review): they
/// share the [`MAX_SERVER_PINS`] slots, and without a bound a session that
/// may only revoke could fill the registry and leave no room for a pin or
/// an anchor.
pub const MAX_REVOKED_CERTS: usize = 24;

/// Host field of every [`ServerPinKind::RevokedCertSha256`] entry.
pub const REVOKED_HOST: &str = "*";

/// Errors returned by [`ServerPinRegistry::install`] and friends.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ServerPinError {
    /// Registry is at `MAX_SERVER_PINS`.
    RegistryFull,
    /// `(host, kind)` is already registered.  Use `revoke` first.
    DuplicatePin,
    /// Hostname is empty, contains injection bytes (CR/LF/NUL), or
    /// exceeds `MAX_HOST_LEN`.
    InvalidHost,
    /// Pin hash collides with the all-zero / all-ones sentinels.
    DegeneratePin,
}

#[derive(Clone, Debug)]
struct ServerPinEntry {
    in_use: bool,
    kind: ServerPinKind,
    pin_hash: [u8; SERVER_PIN_HASH_LEN],
    host: String,
}

impl ServerPinEntry {
    fn empty() -> Self {
        Self {
            in_use: false,
            kind: ServerPinKind::LeafCertSha256,
            pin_hash: [0u8; SERVER_PIN_HASH_LEN],
            host: String::new(),
        }
    }
}

/// Lock-protected fixed-capacity registry.
pub struct ServerPinRegistry {
    entries: UnsafeCell<[Option<ServerPinEntry>; MAX_SERVER_PINS]>,
    lock: AtomicBool,
    count: AtomicUsize,
    /// Strict-mode flag: when true, every outbound TLS handshake whose
    /// hostname is NOT registered fails closed.  Default `false` so
    /// unprovisioned dev images still work; `boot` flips it to `true` in
    /// HIPAA mode after `init_strict_from_security_config`.
    strict_mode: AtomicBool,
}

unsafe impl Sync for ServerPinRegistry {}

impl ServerPinRegistry {
    pub const fn new() -> Self {
        const NONE: Option<ServerPinEntry> = None;
        Self {
            entries: UnsafeCell::new([NONE; MAX_SERVER_PINS]),
            lock: AtomicBool::new(false),
            count: AtomicUsize::new(0),
            strict_mode: AtomicBool::new(false),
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

    fn with_entries<R>(
        &self,
        f: impl FnOnce(&mut [Option<ServerPinEntry>; MAX_SERVER_PINS]) -> R,
    ) -> R {
        self.acquire();
        let result = f(unsafe { &mut *self.entries.get() });
        self.release();
        result
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    /// Whether any pin (of any kind) is installed for `host`.  Used by the
    /// HIPAA web-search gate (RFC 0003 D1): in HIPAA mode a search is
    /// refused unless the endpoint is pinned — checked BEFORE any network
    /// activity so the denial is early, explicit, and auditable.
    pub fn has_pin_for_host(&self, host: &str) -> bool {
        self.with_entries(|entries| {
            entries
                .iter()
                .flatten()
                .any(|e| e.in_use && e.host.eq_ignore_ascii_case(host))
        })
    }

    /// Installed entries of one kind (`server-pin status`).
    pub fn count_kind(&self, kind: ServerPinKind) -> usize {
        self.with_entries(|entries| {
            entries
                .iter()
                .flatten()
                .filter(|e| e.in_use && e.kind == kind)
                .count()
        })
    }

    /// Whether a pin of exactly `kind` is installed for `host`.
    pub fn has_kind_for_host(&self, host: &str, kind: ServerPinKind) -> bool {
        self.with_entries(|entries| {
            entries
                .iter()
                .flatten()
                .any(|e| e.in_use && e.kind == kind && e.host.eq_ignore_ascii_case(host))
        })
    }

    pub fn strict_mode(&self) -> bool {
        self.strict_mode.load(Ordering::Acquire)
    }

    pub fn set_strict_mode(&self, on: bool) {
        self.strict_mode.store(on, Ordering::Release);
    }

    /// Policy-checked strict-mode switch for every runtime caller (console
    /// verb, Python FFI, pin file).  Turning strict mode OFF selects the
    /// zero-validation permissive TLS client, so it is refused while HIPAA
    /// mode is on — the same rule KEYS-10 already applied to the pin file,
    /// which the `server-pin strict off` verb and
    /// `nexusai_server_pin_set_strict(0)` bypassed (gap review 2026-10-10,
    /// N5).  Returns `Err(())` when refused; the registry is unchanged.
    pub fn try_set_strict_mode(&self, on: bool) -> Result<(), ()> {
        if !on && crate::kernel::security_config::config().hipaa_mode {
            return Err(());
        }
        self.set_strict_mode(on);
        Ok(())
    }

    /// Boot default: strict in EVERY compliance mode (2026-12-06).  Until
    /// then a non-HIPAA boot started permissive, so an image with HIPAA mode
    /// off talked to any server nobody had configured with no
    /// authentication at all.  Permissive mode is now only ever the result
    /// of an explicit operator act this boot — `server-pin strict off`, the
    /// Python FFI or a `strict off` pin-file line — each still refused
    /// under HIPAA mode by [`try_set_strict_mode`].  Called from boot after
    /// `security_config` is loaded (the name is historical).
    pub fn init_strict_from_security_config(&self) {
        self.set_strict_mode(true);
    }

    /// Validate a hostname for installation: non-empty, length-bounded,
    /// and free of header-injection bytes (CR/LF/NUL).  These rules
    /// mirror `https_client::validate_host` so a pin entry can never
    /// outlive what TLS itself accepts.
    fn validate_host(host: &str) -> bool {
        if host.is_empty() || host.len() > MAX_HOST_LEN {
            return false;
        }
        for &b in host.as_bytes() {
            if b == 0 || b == b'\r' || b == b'\n' || !b.is_ascii() {
                return false;
            }
        }
        true
    }

    /// Install a `(host, kind, pin_hash)` triple.
    pub fn install(
        &self,
        host: &str,
        kind: ServerPinKind,
        pin_hash: [u8; SERVER_PIN_HASH_LEN],
    ) -> Result<(), ServerPinError> {
        if !Self::validate_host(host) {
            return Err(ServerPinError::InvalidHost);
        }
        // A revocation is global and a pin never is: `*` is the host of
        // revocations only, so a pin line can never become a wildcard.
        if (kind == ServerPinKind::RevokedCertSha256) != (host == REVOKED_HOST) {
            return Err(ServerPinError::InvalidHost);
        }
        if pin_hash == [0u8; 32] || pin_hash == [0xFFu8; 32] {
            return Err(ServerPinError::DegeneratePin);
        }
        if kind == ServerPinKind::RevokedCertSha256
            && !self.is_revoked(&pin_hash)
            && self.count_kind(kind) >= MAX_REVOKED_CERTS
        {
            return Err(ServerPinError::RegistryFull);
        }
        self.with_entries(|entries| {
            for entry in entries.iter().flatten() {
                if entry.in_use
                    && entry.kind == kind
                    && entry.host.eq_ignore_ascii_case(host)
                    && constant_eq(&entry.pin_hash, &pin_hash)
                {
                    return Err(ServerPinError::DuplicatePin);
                }
            }
            for slot in entries.iter_mut() {
                if slot.is_none() || matches!(slot, Some(e) if !e.in_use) {
                    *slot = Some(ServerPinEntry {
                        in_use: true,
                        kind,
                        pin_hash,
                        host: host.to_string(),
                    });
                    self.count.fetch_add(1, Ordering::Release);
                    return Ok(());
                }
            }
            Err(ServerPinError::RegistryFull)
        })
    }

    /// Revoke every pin for `(host, kind)`.  Returns the number of
    /// entries removed (typically 0 or 1; >1 only if duplicates ever
    /// snuck in past `install`'s rejection path).
    pub fn revoke(&self, host: &str, kind: ServerPinKind) -> usize {
        self.with_entries(|entries| {
            let mut removed = 0usize;
            for slot in entries.iter_mut() {
                let should_remove = matches!(
                    slot,
                    Some(e) if e.in_use
                        && e.kind == kind
                        && e.host.eq_ignore_ascii_case(host)
                );
                if should_remove {
                    *slot = None;
                    removed += 1;
                }
            }
            if removed > 0 {
                self.count.fetch_sub(removed, Ordering::Release);
            }
            removed
        })
    }

    /// True when `fingerprint` (SHA-256 of a certificate's DER) is on the
    /// operator's revocation list.  Walks every entry without an early
    /// exit, like [`Self::verify`].
    pub fn is_revoked(&self, fingerprint: &[u8; SERVER_PIN_HASH_LEN]) -> bool {
        self.with_entries(|entries| {
            let mut hit: u8 = 0;
            for entry in entries.iter().flatten() {
                if entry.in_use && entry.kind == ServerPinKind::RevokedCertSha256 {
                    hit |= u8::from(constant_eq(&entry.pin_hash, fingerprint));
                }
            }
            hit != 0
        })
    }

    /// True when `fingerprint` is an installed leaf pin or CA anchor of any
    /// host.  Revoking such a certificate cuts a configured endpoint off, so
    /// the console treats it like removing that pin.
    pub fn is_pin_or_anchor(&self, fingerprint: &[u8; SERVER_PIN_HASH_LEN]) -> bool {
        self.with_entries(|entries| {
            let mut hit: u8 = 0;
            for entry in entries.iter().flatten() {
                if entry.in_use && entry.kind != ServerPinKind::RevokedCertSha256 {
                    hit |= u8::from(constant_eq(&entry.pin_hash, fingerprint));
                }
            }
            hit != 0
        })
    }

    /// Take one fingerprint off the revocation list.  Returns the number
    /// of entries removed.  Lifting a revocation widens what the device
    /// trusts; the console allows it at the local console only.
    pub fn unrevoke_cert(&self, fingerprint: &[u8; SERVER_PIN_HASH_LEN]) -> usize {
        self.with_entries(|entries| {
            let mut removed = 0usize;
            for slot in entries.iter_mut() {
                let hit = matches!(
                    slot,
                    Some(e) if e.in_use
                        && e.kind == ServerPinKind::RevokedCertSha256
                        && constant_eq(&e.pin_hash, fingerprint)
                );
                if hit {
                    *slot = None;
                    removed += 1;
                }
            }
            if removed > 0 {
                self.count.fetch_sub(removed, Ordering::Release);
            }
            removed
        })
    }

    /// Verify a presented `(host, kind, hash)` against the registry.
    /// Returns:
    ///   * `Some(true)` — host is pinned and `hash` matches.
    ///   * `Some(false)` — host is pinned and `hash` MISMATCHES.  The
    ///     handshake MUST fail closed.
    ///   * `None` — host has no pin entry.  Caller decides based on
    ///     [`strict_mode`]: strict → fail; permissive → log + continue.
    ///
    /// All three are constant-time over the registry — an attacker with
    /// network-controlled `hash` cannot learn whether any prefix matched
    /// a registered pin.
    pub fn verify(
        &self,
        host: &str,
        kind: ServerPinKind,
        hash: &[u8; SERVER_PIN_HASH_LEN],
    ) -> Option<bool> {
        self.with_entries(|entries| {
            let mut host_seen: u8 = 0;
            let mut matched: u8 = 0;
            for entry in entries.iter().flatten() {
                if !entry.in_use || entry.kind != kind {
                    continue;
                }
                let host_eq = u8::from(entry.host.eq_ignore_ascii_case(host));
                let hash_eq = u8::from(constant_eq(&entry.pin_hash, hash));
                host_seen |= host_eq;
                matched |= host_eq & hash_eq;
            }
            if host_seen == 0 {
                None
            } else {
                Some(matched != 0)
            }
        })
    }
}

/// Constant-time 32-byte equality.  Matches the helper in
/// `auth::peer_pin` (kept local to avoid coupling).
#[inline]
fn constant_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Global server-pin registry.  Populated at boot via the admin FFI /
/// CLI; consulted by `tls_client::process_server_certificate` on every
/// outbound handshake.
pub static SERVER_PIN_REGISTRY: ServerPinRegistry = ServerPinRegistry::new();

/// Outcome enum for `verify_handshake_pin` — what the TLS client should
/// do with the certificate it just parsed.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PinDecision {
    /// Pin matched; proceed with the handshake.
    Allow,
    /// Pin mismatch; fail with `bad_certificate`.
    DenyMismatch,
    /// No pin entry for this host AND strict mode is enabled.  Fail
    /// closed with `bad_certificate`.
    DenyUnpinnedStrict,
    /// No pin entry for this host AND strict mode is disabled.  Continue
    /// (caller logs the event for forensic visibility).
    AllowUnpinnedPermissive,
    /// No leaf pin, but the host has a CA trust anchor and the presented
    /// chain validated up to it (signatures, host name, validity, CA
    /// constraints).  Proceed.
    AllowChain,
    /// The host has a CA trust anchor and the presented chain did NOT
    /// validate.  Fail closed in every mode — permissive mode never
    /// overrides an operator's anchor.  The reason is a stable
    /// `x509_chain::ChainError::as_str` code, or `no-trusted-time`.
    DenyChain(&'static str),
    /// A certificate of the presented chain (leaf or intermediate) is on
    /// the operator's revocation list (2026-12-12).  Fail closed in every
    /// mode; a matching leaf pin or a valid chain does not override it.
    DenyRevoked,
}

/// One-shot handshake helper invoked by the TLS client with every
/// certificate of the server's Certificate message (leaf first); returns a
/// [`PinDecision`] the client maps onto "continue" or a `bad_certificate`
/// alert.  Reads the wall clock for the chain's validity dates.
pub fn verify_handshake_chain(host: &str, chain: &[&[u8]]) -> PinDecision {
    verify_handshake(host, chain, crate::kernel::wallclock::now_unix_secs())
}

/// The outbound client's whole server-authentication decision for one
/// Certificate message (2026-12-06).  `chain[0]` is the leaf.  The
/// precedence (leaf pin, then CA trust anchor + chain validation, then
/// strict / permissive for an unknown host) is
/// `x509_chain::decide_server_auth`; this function only supplies the
/// registry's facts.
pub fn verify_handshake(host: &str, chain: &[&[u8]], now_unix: Option<u64>) -> PinDecision {
    use crate::kernel::x509_chain::{self, ServerAuth};
    use sha2::{Digest, Sha256};

    let Some(leaf_cert_der) = chain.first().copied() else {
        return PinDecision::DenyMismatch;
    };
    if REVOCATIONS_UNKNOWN.load(Ordering::Acquire) {
        return PinDecision::DenyChain("saved-revocations-unreadable");
    }
    // Revocation first (2026-12-12): a revoked certificate anywhere in the
    // Certificate message refuses the handshake whatever the pin or the
    // anchor would say.  Skipped without a walk when the list is empty.
    if SERVER_PIN_REGISTRY.count_kind(ServerPinKind::RevokedCertSha256) > 0
        && x509_chain::revoked_position(chain, |fingerprint| {
            SERVER_PIN_REGISTRY.is_revoked(fingerprint)
        })
        .is_some()
    {
        return PinDecision::DenyRevoked;
    }
    let leaf_hash: [u8; 32] = Sha256::digest(leaf_cert_der).into();
    let is_anchor = |fingerprint: &[u8; 32]| {
        SERVER_PIN_REGISTRY.verify(host, ServerPinKind::CaCertSha256, fingerprint) == Some(true)
    };
    match x509_chain::decide_server_auth(
        SERVER_PIN_REGISTRY.verify(host, ServerPinKind::LeafCertSha256, &leaf_hash),
        SERVER_PIN_REGISTRY.has_kind_for_host(host, ServerPinKind::CaCertSha256),
        SERVER_PIN_REGISTRY.strict_mode(),
        now_unix,
        |now| {
            x509_chain::validate_server_chain(
                chain,
                host,
                now,
                crate::kernel::crypto_policy::ALLOW_CLASSICAL,
                &is_anchor,
            )
        },
    ) {
        ServerAuth::PinMatch => PinDecision::Allow,
        ServerAuth::PinMismatch => PinDecision::DenyMismatch,
        ServerAuth::ChainValid => PinDecision::AllowChain,
        ServerAuth::ChainInvalid(reason) => PinDecision::DenyChain(reason),
        ServerAuth::UnknownStrict => PinDecision::DenyUnpinnedStrict,
        ServerAuth::UnknownPermissive => PinDecision::AllowUnpinnedPermissive,
    }
}

/// The one certificate a remote medical server is recognised by
/// (2026-12-23): its own, or the CA that must have issued it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerTrust {
    Leaf([u8; 32]),
    Ca([u8; 32]),
}

/// Server authentication for one connection against ONE trust entry instead
/// of the registry.  Always strict, whatever `server-pin strict` says: it
/// never returns `AllowUnpinnedPermissive`.  The operator's revocation list
/// still comes first.  Classical chain signatures are accepted here (see
/// `tls_client::PeerPolicy`).
pub fn verify_peer(
    host: &str,
    chain: &[&[u8]],
    trust: PeerTrust,
    now_unix: Option<u64>,
) -> PinDecision {
    use crate::kernel::x509_chain;
    use sha2::{Digest, Sha256};
    let Some(leaf) = chain.first().copied() else {
        return PinDecision::DenyMismatch;
    };
    if REVOCATIONS_UNKNOWN.load(Ordering::Acquire) {
        return PinDecision::DenyChain("saved-revocations-unreadable");
    }
    if x509_chain::revoked_position(chain, |f| SERVER_PIN_REGISTRY.is_revoked(f)).is_some() {
        return PinDecision::DenyRevoked;
    }
    match trust {
        PeerTrust::Leaf(pin) => {
            let hash: [u8; 32] = Sha256::digest(leaf).into();
            if hash == pin {
                PinDecision::Allow
            } else {
                PinDecision::DenyMismatch
            }
        }
        PeerTrust::Ca(anchor) => {
            let Some(now) = now_unix else {
                return PinDecision::DenyChain("no-trusted-time");
            };
            match x509_chain::validate_server_chain(chain, host, now, true, &|f| *f == anchor) {
                Ok(_) => PinDecision::AllowChain,
                Err(e) => PinDecision::DenyChain(e.as_str()),
            }
        }
    }
}

/// Format a 32-byte hash as lowercase hex for audit-log output.  Kept
/// here so the TLS client doesn't have to thread a hex-formatter into
/// every alert path.
pub fn format_hash_hex(h: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut out = String::with_capacity(64);
    for &b in h {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Per-call-site list of supported pin "kinds" — used by the admin FFI
/// to validate the `kind` byte before reaching the registry.
pub fn decode_kind(kind: u32) -> Option<ServerPinKind> {
    match kind {
        1 => Some(ServerPinKind::LeafCertSha256),
        2 => Some(ServerPinKind::SpkiSha256),
        3 => Some(ServerPinKind::CaCertSha256),
        _ => None,
    }
}

// ─── Boot-time pin-file loader ───────────────────────────────────────────────
//
// Format of `/etc/agentic/server-pins.conf` (line-oriented, ASCII):
//
//     # Comments start with '#'.  Empty lines OK.
//     # Each entry: <host> <kind> <hex-sha256>
//     #   kind: 1 = leaf-cert SHA-256
//     #         2 = SPKI SHA-256 (reserved; not yet enforced server-side)
//     #         3 = CA-certificate SHA-256: a trust anchor for this host;
//     #             the server's chain is validated up to it (x509_chain.rs)
//     #         4 = REVOKED certificate SHA-256 (2026-12-12): the host
//     #             field must be `*`; a handshake presenting this
//     #             certificate anywhere in its chain is refused
//     #
//     # Strict mode (refuse unpinned hosts) toggle:
//     #   strict on
//     #   strict off
//     # When absent, strict mode follows `security_config.hipaa_mode`.
//
//     azure-openai.example.com 1 a1b2c3...64hexchars...
//     api.openai.com           1 deadbeef...64hexchars...
//
// Refused conditions (each line emits a security log entry; the rest of
// the file still loads):
//   * Malformed line (wrong field count, wrong kind, wrong hash length).
//   * Non-hex hash characters.
//   * Hostname that fails `validate_host`.
//   * Pin already present (DuplicatePin) — operator should `revoke` first.

/// Standard path the boot loader reads.  Constant so the production-
/// readiness gate, the operator docs, and the staging tool all agree
/// on one location.
pub const PIN_FILE_PATH: &str = "/etc/agentic/server-pins.conf";

/// Per-line outcome.  Returned to the caller so boot logging can
/// attribute failures to specific lines.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PinFileLineOutcome {
    Installed,
    StrictOn,
    StrictOff,
    Skipped, // comment / blank
    Malformed,
    BadHex,
    InvalidHost,
    DuplicatePin,
    DegeneratePin,
    RegistryFull,
    UnknownKind,
    StrictOffRefused,
}

/// Aggregate counts over the whole file, kept tiny so `boot_info`
/// can emit a one-line summary without dragging `format!` into the
/// boot path.
#[derive(Copy, Clone, Default, Debug)]
pub struct PinFileLoadReport {
    pub installed: u32,
    pub skipped: u32,
    pub strict_lines: u32,
    pub failed: u32,
    pub strict_refused: u32,
}

/// Parse one line of the pin file.  Pure function — no global state —
/// so unit tests can drive it directly.
pub fn parse_and_apply_line(line: &str) -> PinFileLineOutcome {
    // Strip comments + trim.
    let no_comment = match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    };
    let trimmed = no_comment.trim();
    if trimmed.is_empty() {
        return PinFileLineOutcome::Skipped;
    }

    let mut tokens = trimmed.split_ascii_whitespace();
    let Some(first) = tokens.next() else {
        return PinFileLineOutcome::Skipped;
    };

    // `strict on|off` — non-pin directive.
    if first.eq_ignore_ascii_case("strict") {
        let arg = tokens.next().unwrap_or("");
        let extra = tokens.next();
        if extra.is_some() {
            return PinFileLineOutcome::Malformed;
        }
        match arg {
            "on" | "true" | "1" | "yes" => {
                SERVER_PIN_REGISTRY.set_strict_mode(true);
                PinFileLineOutcome::StrictOn
            }
            "off" | "false" | "0" | "no" => {
                // KEYS-10 (2026-09-29 gap review [security-crypto-trust-v04]):
                // no file — signed or not — may switch outbound TLS to the
                // zero-validation permissive mode while HIPAA mode is on.
                if SERVER_PIN_REGISTRY.try_set_strict_mode(false).is_err() {
                    return PinFileLineOutcome::StrictOffRefused;
                }
                PinFileLineOutcome::StrictOff
            }
            _ => PinFileLineOutcome::Malformed,
        }
    } else {
        // `<host> <kind> <hex-sha256>`
        let Some(kind_tok) = tokens.next() else {
            return PinFileLineOutcome::Malformed;
        };
        let Some(hex_tok) = tokens.next() else {
            return PinFileLineOutcome::Malformed;
        };
        if tokens.next().is_some() {
            return PinFileLineOutcome::Malformed;
        }
        // Kind 4 (revocation) is file / baked / console only: `decode_kind`
        // is the Python FFI's validator and must not learn it, or a script
        // could lift every revocation with one host-wide `revoke("*", 4)`.
        let kind = if kind_tok == "4" {
            ServerPinKind::RevokedCertSha256
        } else {
            let Some(kind) = kind_tok.parse::<u32>().ok().and_then(decode_kind) else {
                return PinFileLineOutcome::UnknownKind;
            };
            kind
        };
        let Some(hash) = parse_hex_32(hex_tok) else {
            return PinFileLineOutcome::BadHex;
        };
        match SERVER_PIN_REGISTRY.install(first, kind, hash) {
            Ok(()) => PinFileLineOutcome::Installed,
            Err(ServerPinError::DuplicatePin) => PinFileLineOutcome::DuplicatePin,
            Err(ServerPinError::DegeneratePin) => PinFileLineOutcome::DegeneratePin,
            Err(ServerPinError::InvalidHost) => PinFileLineOutcome::InvalidHost,
            Err(ServerPinError::RegistryFull) => PinFileLineOutcome::RegistryFull,
        }
    }
}

/// Pins and CA anchors baked into the image (`NEXUSAI_SERVER_PINS_FILE`,
/// `make flash SERVER_PINS="…" SERVER_ANCHORS="…"`, 2026-12-06): `;`-joined
/// `<host> <kind> <hex>` entries, validated by build.rs.  Board images run
/// with a per-boot filesystem key, so a console pin does not survive a
/// reboot; these do, and they are as trustworthy as the kernel image that
/// carries them.
const BAKED_PINS: Option<&str> = option_env!("NEXUSAI_SERVER_PINS_BAKED");

/// Install the baked entries.  Returns `(installed, failed)`.  A `strict`
/// directive is never honoured from here (counted as failed): a build input
/// may add trust for a host, never switch authentication off.  A duplicate
/// of an entry already present is not a failure.
pub fn apply_baked() -> (u32, u32) {
    apply_baked_list(BAKED_PINS.unwrap_or(""))
}

fn apply_baked_list(list: &str) -> (u32, u32) {
    let (mut installed, mut failed) = (0u32, 0u32);
    for entry in list.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let directive = entry
            .split_ascii_whitespace()
            .next()
            .is_some_and(|first| first.eq_ignore_ascii_case("strict"));
        match (directive, parse_and_apply_line(entry)) {
            (false, PinFileLineOutcome::Installed) => installed += 1,
            (false, PinFileLineOutcome::DuplicatePin | PinFileLineOutcome::Skipped) => {}
            _ => failed += 1,
        }
    }
    (installed, failed)
}

/// 64-char hex → 32-byte array.  Returns `None` on length mismatch or
/// non-hex characters.
fn parse_hex_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Apply every line of `text` to the registry.  Returns a summary of
/// how many lines installed / failed, so the caller can emit a single
/// aggregated boot-log entry.  Per-line failures are individually
/// audit-logged (`security_log`) so an operator can locate the bad line.
pub fn apply_pin_file(text: &str) -> PinFileLoadReport {
    let mut report = PinFileLoadReport::default();
    for (line_no, line) in text.lines().enumerate() {
        let line_no = line_no + 1; // 1-indexed for human messages
        match parse_and_apply_line(line) {
            PinFileLineOutcome::Installed => report.installed += 1,
            PinFileLineOutcome::StrictOn | PinFileLineOutcome::StrictOff => {
                report.strict_lines += 1;
            }
            PinFileLineOutcome::Skipped => report.skipped += 1,
            PinFileLineOutcome::StrictOffRefused => {
                report.strict_refused += 1;
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "server_pin_strict_off_refused",
                    crate::kernel::audit::AuditResult::Denied,
                    line_no as u32,
                );
            }
            outcome => {
                report.failed += 1;
                // Audit each failing line so SOC review can attribute
                // the boot-time pin-file rejection to a specific entry.
                let resource: &'static str = match outcome {
                    PinFileLineOutcome::Malformed => "server_pin_line_malformed",
                    PinFileLineOutcome::BadHex => "server_pin_line_bad_hex",
                    PinFileLineOutcome::InvalidHost => "server_pin_line_bad_host",
                    PinFileLineOutcome::UnknownKind => "server_pin_line_unknown_kind",
                    PinFileLineOutcome::DuplicatePin => "server_pin_line_duplicate",
                    PinFileLineOutcome::DegeneratePin => "server_pin_line_degenerate",
                    PinFileLineOutcome::RegistryFull => "server_pin_line_full",
                    _ => "server_pin_line_failed",
                };
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    resource,
                    crate::kernel::audit::AuditResult::Denied,
                    line_no as u32,
                );
            }
        }
    }
    report
}

/// Why the pin file was not applied (KEYS-10).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PinFileRejection {
    Signature(crate::kernel::signed_conf_format::SignedConfError),
    NotUtf8,
}

impl PinFileRejection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signature(e) => e.as_str(),
            Self::NotUtf8 => "not-utf8",
        }
    }
}

/// Read `/etc/agentic/server-pins.conf` and apply it — only when
/// `server-pins.conf.sig` verifies against the `PinManifestVerify` key
/// (C-SIGNEDCONF, KEYS-10, 2026-09-29 [security-crypto-trust-v04]).  Missing
/// file ⇒ empty report (strict mode keeps following `hipaa_mode`).  Any
/// signature failure ⇒ the whole file is ignored and audited.
/// `dev-config-overrides` builds additionally accept an unsigned file.
pub fn load_pin_file_from_fs() -> Result<PinFileLoadReport, PinFileRejection> {
    use crate::kernel::signed_conf_format::SignedConfError;
    let body = match crate::kernel::signed_conf::load_verified(
        PIN_FILE_PATH,
        crate::kernel::security::KeyRole::PinManifestVerify,
    ) {
        Ok(body) => body,
        Err(SignedConfError::Missing) => return Ok(PinFileLoadReport::default()),
        #[cfg(feature = "dev-config-overrides")]
        Err(SignedConfError::SigMissing) => {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::ConfigChange,
                "server_pin_file_unsigned_dev_override",
                crate::kernel::audit::AuditResult::Success,
                0,
            );
            crate::kernel::signed_conf::load_unverified_dev(PIN_FILE_PATH)
                .map_err(PinFileRejection::Signature)?
        }
        Err(e) => {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "server_pin_file_rejected",
                crate::kernel::audit::AuditResult::Denied,
                e as u32,
            );
            return Err(PinFileRejection::Signature(e));
        }
    };
    let text = core::str::from_utf8(&body).map_err(|_| PinFileRejection::NotUtf8)?;
    Ok(apply_pin_file(text))
}

// ─── Pins typed at the console, kept for the next boots (2026-12-28) ─────────

/// The saved list is there but could not be put in force whole, so a
/// revocation in it may be missing.  Baked and signed pins would still
/// accept that certificate: every outbound handshake is refused until
/// `server-pin reset-saved`.
static REVOCATIONS_UNKNOWN: AtomicBool = AtomicBool::new(false);

/// Entries the image and the signed file brought at this boot.
static BOOT_ENTRIES: spin::Mutex<Vec<saved::Entry>> = spin::Mutex::new(Vec::new());

/// One change to the saved list, made after the registry took it.
pub enum SavedChange<'a> {
    Add(&'a str, ServerPinKind, [u8; SERVER_PIN_HASH_LEN]),
    /// Every entry of the kind for the host.
    Remove(&'a str, ServerPinKind),
    Unrevoke([u8; SERVER_PIN_HASH_LEN]),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SavedResult {
    /// The file says what the operator typed.
    Kept,
    /// Taken away now, but the image or the signed pin file holds it too, so
    /// the next boot puts it back.
    BackAtRestart,
    /// This image's file system does not outlive a restart.
    NotKept,
    /// The saved list cannot be read and is never written over.
    Unreadable,
    /// The file could not be read or written; it is as it was.
    Failed,
}

/// The volume that may hold a saved list did not mount: the files are the RAM
/// stand-in's, so "no such file" says nothing about the list.  An image whose
/// key changes at every boot never saved one.
pub fn saved_list_out_of_reach() -> bool {
    fs::kept_files_out_of_reach()
}

/// The saved list; `Err` = there, but damaged or not readable now.
fn read_saved() -> Result<Vec<saved::Entry>, ()> {
    let mut buf = alloc::vec![0u8; saved::FILE_MAX];
    match fs::read_file_path(saved::PATH, &mut buf) {
        Ok(n) => buf.get(..n).and_then(saved::decode).ok_or(()),
        Err(fs::FsError::NotFound) => Ok(Vec::new()),
        Err(_) => Err(()),
    }
}

/// Write one change into the saved list.  The caller decided that a person
/// made it.  Writes a file: console commands only, never a pump.
pub fn save_change(change: &SavedChange) -> SavedResult {
    let back = {
        let boot = BOOT_ENTRIES.lock();
        match *change {
            SavedChange::Add(..) => false,
            SavedChange::Remove(host, kind) => boot
                .iter()
                .any(|e| e.kind == kind as u8 && e.host.eq_ignore_ascii_case(host)),
            SavedChange::Unrevoke(hash) => boot
                .iter()
                .any(|e| e.kind == ServerPinKind::RevokedCertSha256 as u8 && e.hash == hash),
        }
    };
    match write_change(change) {
        SavedResult::Kept if back => SavedResult::BackAtRestart,
        r => r,
    }
}

fn write_change(change: &SavedChange) -> SavedResult {
    if !fs::files_survive_restart() {
        return SavedResult::NotKept;
    }
    let Ok(mut list) = read_saved() else {
        return SavedResult::Unreadable;
    };
    let changed = match *change {
        SavedChange::Add(host, kind, hash) => {
            let entry = saved::Entry {
                host: host.to_string(),
                kind: kind as u8,
                hash,
            };
            match saved::add(&mut list, entry) {
                Some(c) => c,
                None => return SavedResult::Failed,
            }
        }
        SavedChange::Remove(host, kind) => saved::remove(&mut list, host, kind as u8, None),
        SavedChange::Unrevoke(hash) => saved::remove(
            &mut list,
            REVOKED_HOST,
            ServerPinKind::RevokedCertSha256 as u8,
            Some(&hash),
        ),
    };
    if !changed {
        return SavedResult::Kept;
    }
    let ok = fs::upsert_file_path(saved::PATH, saved::encode(&list).as_bytes()).is_ok();
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "server_pin_saved",
        if ok {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Failure
        },
        u32::try_from(list.len()).unwrap_or(u32::MAX),
    );
    if ok {
        SavedResult::Kept
    } else {
        SavedResult::Failed
    }
}

/// Boot, after the baked and the signed entries: put the typed ones back,
/// revocations first so that pins cannot take their places.  Returns
/// `(installed, failed)`; an entry already present is neither.  `Err(())` =
/// a revocation may be missing: no saved pin is installed and outbound TLS
/// stays refused.
pub fn restore_saved() -> Result<(u32, u32), ()> {
    *BOOT_ENTRIES.lock() = SERVER_PIN_REGISTRY.with_entries(|entries| {
        entries
            .iter()
            .flatten()
            .filter(|e| e.in_use)
            .map(|e| saved::Entry {
                host: e.host.clone(),
                kind: e.kind as u8,
                hash: e.pin_hash,
            })
            .collect()
    });
    let r = restore_entries();
    if r.is_err() {
        REVOCATIONS_UNKNOWN.store(true, Ordering::Release);
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::ConfigChange,
            "server_pin_saved_unreadable",
            crate::kernel::audit::AuditResult::Failure,
            0,
        );
    }
    r
}

fn restore_entries() -> Result<(u32, u32), ()> {
    if saved_list_out_of_reach() {
        return Err(());
    }
    let list = read_saved()?;
    let (mut installed, mut failed) = (0u32, 0u32);
    for revocations in [true, false] {
        for e in &list {
            let kind = match e.kind {
                1 => ServerPinKind::LeafCertSha256,
                3 => ServerPinKind::CaCertSha256,
                _ => ServerPinKind::RevokedCertSha256,
            };
            if (kind == ServerPinKind::RevokedCertSha256) != revocations {
                continue;
            }
            match SERVER_PIN_REGISTRY.install(&e.host, kind, e.hash) {
                Ok(()) => installed += 1,
                Err(ServerPinError::DuplicatePin) => {}
                Err(_) if revocations => return Err(()),
                Err(_) => failed += 1,
            }
        }
    }
    Ok((installed, failed))
}

/// `server-pin reset-saved`: delete the saved list and end the refusal.
/// What is in force now stays until the restart.  The caller checked that a
/// person typed it at the local console.  Nothing is deleted, and the refusal
/// stays, while the volume is not mounted.
pub fn reset_saved() -> bool {
    let ok = !saved_list_out_of_reach()
        && matches!(
            fs::delete_path(saved::PATH),
            Ok(()) | Err(fs::FsError::NotFound)
        );
    if ok {
        REVOCATIONS_UNKNOWN.store(false, Ordering::Release);
    }
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "server_pin_reset_saved",
        if ok {
            crate::kernel::audit::AuditResult::Success
        } else {
            crate::kernel::audit::AuditResult::Failure
        },
        0,
    );
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirror of `parse_hex_32` for host-side property tests of the
    /// hex parser; the kernel's `parse_hex_32` runs in no_std and
    /// `cfg(test)` here covers the `--target aarch64-apple-darwin`
    /// path.
    #[test]
    fn parse_hex_32_round_trip() {
        let canonical = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let parsed = parse_hex_32(canonical).expect("64 hex chars accepted");
        let expected: [u8; 32] = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67,
            0x89, 0xab, 0xcd, 0xef,
        ];
        assert_eq!(parsed, expected);
    }

    #[test]
    fn parse_hex_32_rejects_short_input() {
        assert!(parse_hex_32("").is_none());
        assert!(parse_hex_32("00").is_none());
        // 63 chars
        assert!(parse_hex_32(&"a".repeat(63)).is_none());
        // 65 chars
        assert!(parse_hex_32(&"a".repeat(65)).is_none());
    }

    #[test]
    fn parse_hex_32_rejects_non_hex() {
        let bad = "g123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(parse_hex_32(bad).is_none());
    }
}
