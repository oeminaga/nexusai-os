use crate::drivers::uart;
use crate::kernel::cli;
use crate::kernel::logging;
use crate::kernel::net;
use crate::kernel::security;
use crate::kernel::session_deadline::{self, SessionTimeouts, SessionVerdict};
use crate::kernel::sftp;
use crate::kernel::ssh;
use crate::kernel::svc_policy::SshdMode;
use alloc::format;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use sunset::{ChanData, Event, KeyType, PubKey, Runner, ServEvent, Server, SignKey};

const SSHD_DEFAULT_PORT: u16 = 22;
const MAX_SESSIONS: usize = 4;
// ML-DSA-65 publickey auth carries a 1952-byte key and a 3309-byte signature
// in one bounded packet; 4 KiB buffers rejected every valid PQ credential.
const INPUT_CAP: usize = 8192;
const OUT_CAP: usize = 8192;
use crate::kernel::sshd_throttle::{AuthThrottle, AUTH_THROTTLE_SLOTS};

// Hard caps on per-session heap buffers.  Without these caps a slow attacker
// can grow these `Vec`s unbounded by streaming bytes that never form a
// complete SSH/SFTP packet, exhausting kernel heap.
const SSHD_TCP_RX_MAX: usize = 64 * 1024;
const SSHD_SFTP_PKT_MAX: usize = 64 * 1024;
const SSHD_RESPONSE_MAX: usize = 256 * 1024;

/// While a foreground script/GUI/inference owns core 0 the pump runs sshd in
/// `TransportOnly` mode (no CLI dispatch).  Stop pulling bytes off the TCP
/// ring once this much undelivered input is buffered, so the TCP window
/// closes (flow control) instead of `SSHD_TCP_RX_MAX` dropping the session
/// (2026-09-29, SVC).
const SSHD_TRANSPORT_ONLY_RX_HIGH_WATER: usize = 16 * 1024;
/// Longest SFTP request accepted: a 32 KiB WRITE plus its header.
const SFTP_REQUEST_MAX: usize = 34000;
const SSHD_BUSY_NOTICE: &[u8] = b"\r\n[nexusai: device busy - a foreground script, GUI or local inference is running; input is held until it finishes]\r\n";

/// `sshd::poll` dispatches CLI commands, which can start Python or the LLM,
/// whose VM hook / per-layer callback pump the listeners again.  This guard
/// makes that nested call skip sshd instead of aliasing `&mut SshdState`.
static SSHD_POLL_ACTIVE: AtomicBool = AtomicBool::new(false);
static SSHD_REENTRY_SKIPS: AtomicU32 = AtomicU32::new(0);
static SSHD_DEFERRED_EXECS: AtomicU32 = AtomicU32::new(0);
/// Set by a poll in which an SFTP session moved bytes (TCP in, or SSH out).
/// `svc::service_pump` reads it to decide on a transfer burst - see
/// `take_sftp_activity`.
static SFTP_ACTIVITY: AtomicBool = AtomicBool::new(false);

/// True when the last poll moved SFTP bytes; clears the mark.  One poll
/// takes at most 1 KiB in and puts at most 1 KiB out per session, and the
/// main loop pumps at 20 Hz, so without the burst in `svc` a transfer ran
/// at about 10 KiB/s (QEMU 2026-12-08: 1 MiB up and down took 2 minutes).
pub fn take_sftp_activity() -> bool {
    SFTP_ACTIVITY.swap(false, Ordering::Relaxed)
}

static SSH_PREAUTH_SECS: AtomicU64 = AtomicU64::new(session_deadline::PREAUTH_TIMEOUT_SECS);
static SSH_IDLE_SECS: AtomicU64 = AtomicU64::new(session_deadline::IDLE_TIMEOUT_SECS);
static SSH_ABSOLUTE_SECS: AtomicU64 = AtomicU64::new(session_deadline::ABSOLUTE_TIMEOUT_SECS);
static SSH_PREAUTH_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static SSH_IDLE_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static SSH_ABSOLUTE_TIMEOUTS: AtomicU32 = AtomicU32::new(0);

pub fn timeouts() -> SessionTimeouts {
    SessionTimeouts {
        preauth_secs: SSH_PREAUTH_SECS.load(Ordering::Relaxed),
        idle_secs: SSH_IDLE_SECS.load(Ordering::Relaxed),
        absolute_secs: SSH_ABSOLUTE_SECS.load(Ordering::Relaxed),
    }
}

/// Runtime override (not persisted).  Clamped to the AC-005 ceilings and
/// audited as a configuration change (HIPAA §164.312(b)).
pub fn set_timeouts(preauth: u64, idle: u64, absolute: u64) -> SessionTimeouts {
    let t = SessionTimeouts::clamped(preauth, idle, absolute);
    SSH_PREAUTH_SECS.store(t.preauth_secs, Ordering::Relaxed);
    SSH_IDLE_SECS.store(t.idle_secs, Ordering::Relaxed);
    SSH_ABSOLUTE_SECS.store(t.absolute_secs, Ordering::Relaxed);
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "sshd_timeouts",
        crate::kernel::audit::AuditResult::Success,
        t.idle_secs as u32,
    );
    t
}

pub fn timeout_stats() -> (u32, u32, u32) {
    (
        SSH_PREAUTH_TIMEOUTS.load(Ordering::Relaxed),
        SSH_IDLE_TIMEOUTS.load(Ordering::Relaxed),
        SSH_ABSOLUTE_TIMEOUTS.load(Ordering::Relaxed),
    )
}

// The session input/output buffers are large fixed-size arrays that sunset
// borrows for the lifetime of each Runner.  Wrapping them in an `UnsafeCell`
// behind a `Sync` newtype matches the access discipline already used by the
// `GlobalSsh` lock in ssh.rs: each slot is uniquely owned by one Session at
// a time, and the cooperative kernel guarantees no concurrent mutator.
#[repr(transparent)]
struct SessionByteBuffers<const N: usize, const M: usize>(UnsafeCell<[[u8; N]; M]>);

unsafe impl<const N: usize, const M: usize> Sync for SessionByteBuffers<N, M> {}

impl<const N: usize, const M: usize> SessionByteBuffers<N, M> {
    const fn new() -> Self {
        Self(UnsafeCell::new([[0; N]; M]))
    }

    /// Borrow slot `i` mutably.  Caller MUST guarantee uniqueness — only one
    /// active borrower per `i` at a time.  We use this from `init_sessions`
    /// (one-time, single-threaded) and the poll loop's session reuse path
    /// (slot indexed by unique session index `si`).
    ///
    /// # Safety
    /// `i` must be in-bounds (`< M`) and no other reference to slot `i` may
    /// exist for the duration of the returned reference.
    #[allow(clippy::mut_from_ref)]
    unsafe fn slot_mut(&self, i: usize) -> &mut [u8; N] {
        debug_assert!(i < M);
        let ptr = self.0.get();
        // SAFETY: caller guarantees exclusive access to slot `i`.
        unsafe { &mut (*ptr)[i] }
    }
}

static INBUFS: SessionByteBuffers<INPUT_CAP, MAX_SESSIONS> = SessionByteBuffers::new();
static OUTBUFS: SessionByteBuffers<OUT_CAP, MAX_SESSIONS> = SessionByteBuffers::new();

pub struct SshdStatus {
    pub running: bool,
    pub listening: bool,
    pub port: u16,
    pub active_count: usize,
    pub net_up: bool,
    pub password_enabled: bool,
    pub key_required: bool,
    pub throttled_ips: usize,
}

pub use crate::kernel::sshd_throttle::AuthThrottleSnapshot;

pub const AUTH_THROTTLE_SNAPSHOT_CAP: usize = AUTH_THROTTLE_SLOTS;

struct Session {
    active: bool,
    /// `net::TcpConn::accepted` of the connection this session is for.
    tcp_serial: u32,
    conn_idx: usize,
    runner: Runner<'static, Server>,
    hostkey: Option<SignKey>,
    shell: cli::RemoteSession,
    authenticated: bool,
    close_after_flush: bool,
    tcp_rx_buf: alloc::vec::Vec<u8>,
    line_buf: alloc::vec::Vec<u8>,
    chan: Option<sunset::ChanHandle>,
    esc_state: u8,
    sftp_session: Option<sftp::SftpSession>,
    sftp_mode: bool,
    sftp_packet_buf: alloc::vec::Vec<u8>,
    /// Length-prefixed SFTP responses awaiting channel window/output space.
    /// `write_channel` may consume less than a complete response; retaining the
    /// remainder is required to keep the SFTP byte stream framed correctly.
    sftp_tx_buf: alloc::vec::Vec<u8>,
    /// Auth-level peer binding derived from the verified Ed25519 pubkey
    /// hash.  `Some` only after `pubkey-auth-success`; `None` for password
    /// auth (no asymmetric peer identity available) and pre-auth states.
    /// Privileged ops MUST call
    /// `auth::session::verify_peer(&token, &peer_binding)` paired with
    /// `session_token` before any RBAC-gated dispatch.
    peer_binding: Option<[u8; 32]>,
    /// Auth-level session token minted at pubkey-auth-success when the
    /// peer's Ed25519 pubkey hash is registered in
    /// `auth::peer_pin::PEER_PIN_REGISTRY`.  `Some` for known peers; `None`
    /// for password auth or unregistered pubkeys.  Revoked in
    /// `SESSION_TABLE` on session teardown so a stolen token cannot
    /// outlive the SSH connection.
    session_token: Option<crate::kernel::auth::session::SessionToken>,
    /// User id resolved at pubkey auth.  `None` matches `session_token == None`.
    auth_user_id: Option<u32>,
    /// `exec` request that arrived while the pump ran sshd `TransportOnly`;
    /// dispatched on the next Full-mode poll (2026-09-29, SVC).
    pending_exec: Option<(alloc::string::String, sunset::ChanNum)>,
    /// One busy notice per `TransportOnly` stretch for interactive shells.
    busy_notice_sent: bool,
    /// Session deadline bookkeeping (monotonic seconds; 2026-09-29, SVC —
    /// reliability-resilience-13, networking-24).
    opened_at_s: u64,
    last_rx_s: u64,
    auth_at_s: Option<u64>,
}

struct SshdState {
    server: net::TcpServer,
    configured_port: u16,
    sessions: Option<alloc::boxed::Box<[Session; MAX_SESSIONS]>>,
    running: bool,
    password: Option<crate::kernel::ssh_auth_format::PasswordVerifier>,
    auth_throttle: AuthThrottle,
}

/// Pointer to the heap-allocated `SshdState`, populated by `init()`.  Wrapped
/// in `UnsafeCell` behind a `Sync` newtype to keep access through a single
/// well-defined surface (`sshd()` / `sshd_opt()`).  This matches the access
/// discipline used elsewhere in the kernel for cooperative-scheduler globals.
struct SshdStatePtr(UnsafeCell<*mut SshdState>);
unsafe impl Sync for SshdStatePtr {}
impl SshdStatePtr {
    const fn new() -> Self {
        Self(UnsafeCell::new(core::ptr::null_mut()))
    }

    /// # Safety
    /// Cooperative single-threaded kernel; callers must not retain the
    /// returned pointer across yield points where another caller could also
    /// observe it as mutable.
    unsafe fn get(&self) -> *mut SshdState {
        // SAFETY: see invariants above.
        unsafe { *self.0.get() }
    }

    /// # Safety
    /// Must be called exactly once at init time before any reader is active.
    unsafe fn store(&self, ptr: *mut SshdState) {
        // SAFETY: see invariants above.
        unsafe { *self.0.get() = ptr };
    }
}

static SSHD_STATE: SshdStatePtr = SshdStatePtr::new();

fn sshd_opt() -> Option<&'static mut SshdState> {
    // Safety: cooperative kernel access; callers handle the uninitialized case.
    // The pointer is set once by init() and never freed; subsequent readers
    // are single-threaded under the cooperative scheduler.
    unsafe {
        let p = SSHD_STATE.get();
        if p.is_null() {
            None
        } else {
            Some(&mut *p)
        }
    }
}

/// Auth-level peer-binding gate for SSH privileged dispatch (shell, exec,
/// SFTP subsystem).  Returns `true` when the session has no auth-level
/// token to verify (no peer-pin entry → no token was minted; the session
/// is treated as "authenticated by SSH layer only" and the caller's own
/// `sess.authenticated` check stands), OR the binding still matches.
///
/// Returns `false` only when a token *was* minted at pubkey-auth time but
/// the binding fails — which means the session token has somehow been
/// associated with a different peer identity (cross-origin replay).  The
/// caller MUST then deny the dispatch and audit-log.
fn ssh_peer_binding_ok(sess: &Session) -> bool {
    match (&sess.session_token, &sess.peer_binding) {
        (Some(token), Some(binding)) => crate::kernel::auth::session::verify_peer(token, binding),
        _ => true,
    }
}

fn monotonic_seconds() -> u64 {
    let hz = crate::arch::aarch64::counter_frequency_hz();
    if hz == 0 {
        return 0;
    }
    crate::arch::aarch64::counter_value() / hz
}

// Throttle policy lives in sshd_throttle.rs (pure, host-tested; CI gap plan
// Task 12, 2026-09-29); these wrappers keep the call sites unchanged.
fn is_ip_auth_blocked(state: &mut SshdState, ip: [u8; 4], now_sec: u64) -> bool {
    state.auth_throttle.is_blocked(ip, now_sec)
}

fn record_auth_success(state: &mut SshdState, ip: [u8; 4], now_sec: u64) {
    state.auth_throttle.record_success(ip, now_sec);
}

fn record_auth_failure(state: &mut SshdState, ip: [u8; 4], now_sec: u64) {
    state.auth_throttle.record_failure(ip, now_sec);
}

fn throttle_blocked_count(state: &SshdState, now_sec: u64) -> usize {
    state.auth_throttle.blocked_count(now_sec)
}

fn password_auth_enabled(state: &SshdState) -> bool {
    crate::kernel::sshd_throttle::password_auth_enabled(
        usize::from(state.password.is_some()),
        ssh::policy_snapshot().require_key,
    )
}

/// Outcome of evaluating a presented pubkey against the configured SSH policy.
///
/// We split "matches" from "we should even accept queries on this code path"
/// so the call site can distinguish a hard refusal (e.g. authorized list is
/// empty in non-strict mode) from a normal mismatch.  Both are policy denials,
/// but the audit trail and the throttle accounting differ.
#[derive(Copy, Clone, PartialEq, Eq)]
enum PubkeyPolicyDecision {
    /// Policy allows this pubkey: it is the configured trusted key (strict
    /// mode) or appears in the authorized list (non-strict mode).
    Allow,
    /// Policy denies — the pubkey does not match any configured authorization.
    Deny,
    /// Policy refuses to evaluate pubkey auth on this code path: e.g.
    /// `require_key == false` AND the authorized list is empty.  Returning
    /// `Allow` here would let any client probe with any pubkey and have it
    /// counted as a successful "query" — see security note below.
    RefuseEvaluation,
}

/// Evaluate a presented pubkey against the configured policy.
///
/// Security note (CRITICAL 1, 2026-05-08): when `require_key == false` and
/// password auth is enabled, the previous implementation fell through to
/// `is_authorized_ed25519` against an empty table and reported `Deny` for the
/// auth result but let pubkey *queries* (no signature) get logged as Success
/// when sunset's `ev.allow()` accepted them.  An empty authorized list MUST
/// refuse pubkey auth entirely so we don't pollute the audit trail and
/// throttle accounting with attacker-controlled "queries".
fn pubkey_matches_policy(policy: ssh::PolicySnapshot, pubkey: &PubKey<'_>) -> PubkeyPolicyDecision {
    match pubkey {
        #[cfg(feature = "ssh-pqc")]
        PubKey::MlDsa65(key) if policy.require_key => {
            let key_id = if policy.required_key_id == security::SLOT_SSH_ADMIN_PUBKEY {
                security::SLOT_SSH_ADMIN_PUBKEY_MLDSA65
            } else {
                policy.required_key_id
            };
            match security::with_pq_anchor(
                security::KeyRole::SshAdminPubkey,
                key_id,
                security::KeyAlgorithm::MlDsa65,
                |trusted| key.key.0 == *trusted,
            ) {
                Some(true) => PubkeyPolicyDecision::Allow,
                Some(false) => PubkeyPolicyDecision::Deny,
                None => PubkeyPolicyDecision::RefuseEvaluation,
            }
        }
        PubKey::Ed25519(key) if crate::kernel::crypto_policy::ALLOW_CLASSICAL => {
            if policy.require_key {
                match security::find_key_for_role(
                    security::KeyRole::SshAdminPubkey,
                    policy.required_key_id,
                    security::KeyAlgorithm::Ed25519,
                ) {
                    Some(trusted) if key.key.0 == trusted.material => PubkeyPolicyDecision::Allow,
                    Some(_) => PubkeyPolicyDecision::Deny,
                    None => PubkeyPolicyDecision::RefuseEvaluation,
                }
            } else if ssh::authorized_key_count() == 0 {
                // No authorized keys configured AND not enforcing the device
                // root key — refuse pubkey auth entirely rather than letting
                // every client probe enumerate the surface.
                PubkeyPolicyDecision::RefuseEvaluation
            } else if ssh::is_authorized_ed25519(&key.key.0) {
                PubkeyPolicyDecision::Allow
            } else {
                PubkeyPolicyDecision::Deny
            }
        }
        _ => PubkeyPolicyDecision::Deny,
    }
}

/// Shared hostkey shared by all sessions to avoid expensive Ed25519
/// regeneration on every connection.  Generated **eagerly** at `init()` time
/// (CRITICAL 3, 2026-05-08): the prior implementation lazily generated the
/// key inside the `poll()` hot path with `.expect(...)`, so an RNG failure
/// or OOM would crash the kernel.  Now `init()` fails the SSH listener and
/// boot continues without it instead.
struct SharedHostkey(UnsafeCell<Option<alloc::boxed::Box<SignKey>>>);
unsafe impl Sync for SharedHostkey {}
impl SharedHostkey {
    const fn new() -> Self {
        Self(UnsafeCell::new(None))
    }

    /// # Safety
    /// Must be called once during `init()` before any reader is active.
    unsafe fn install(&self, key: SignKey) {
        // SAFETY: see invariants above.
        unsafe { *self.0.get() = Some(alloc::boxed::Box::new(key)) };
    }

    fn get(&self) -> Option<&'static SignKey> {
        // SAFETY: `install()` is the only writer and must have completed
        // before any reader fires; cooperative scheduler ensures readers
        // never observe a torn write.
        unsafe { (*self.0.get()).as_deref().map(|b| &*core::ptr::from_ref(b)) }
    }
}

static SHARED_HOSTKEY: SharedHostkey = SharedHostkey::new();

fn init_sessions() -> Result<alloc::boxed::Box<[Session; MAX_SESSIONS]>, &'static str> {
    let mut sessions = alloc::vec::Vec::with_capacity(MAX_SESSIONS);

    for i in 0..MAX_SESSIONS {
        // Safety: INBUFS / OUTBUFS slot `i` is uniquely owned by this
        // Session for the duration of its life — `init_sessions()` runs once
        // at boot before any session is active, and the poll loop never
        // touches a slot that another session is using.
        let runner = unsafe {
            let inbuf = INBUFS.slot_mut(i);
            let outbuf = OUTBUFS.slot_mut(i);
            Runner::new_server(inbuf, outbuf)
        };
        sessions.push(Session {
            active: false,
            conn_idx: 0,
            tcp_serial: 0,
            runner,
            hostkey: None,
            shell: cli::RemoteSession::new(),
            authenticated: false,
            close_after_flush: false,
            tcp_rx_buf: alloc::vec::Vec::new(),
            line_buf: alloc::vec::Vec::new(),
            chan: None,
            esc_state: 0,
            sftp_session: None,
            sftp_mode: false,
            sftp_packet_buf: alloc::vec::Vec::new(),
            sftp_tx_buf: alloc::vec::Vec::new(),
            peer_binding: None,
            session_token: None,
            auth_user_id: None,
            pending_exec: None,
            busy_notice_sent: false,
            opened_at_s: 0,
            last_rx_s: 0,
            auth_at_s: None,
        });
    }
    // Keep the session array heap-backed through the final conversion so we
    // never materialize [Session; MAX_SESSIONS] on the primary boot stack.
    sessions
        .into_boxed_slice()
        .try_into()
        .map_err(|_| "session array conversion failed")
}

fn desired_listen_port(state: &SshdState) -> u16 {
    if state.running && ssh::transport_policy_ready() {
        state.configured_port
    } else {
        0
    }
}

fn close_active_sessions(state: &mut SshdState) {
    if let Some(sessions) = state.sessions.as_mut() {
        for sess in sessions.iter_mut() {
            if sess.active {
                sess.active = false;
                net::tcp_close(&mut state.server, sess.conn_idx);
            }
        }
    }
}

fn set_listen_port(state: &mut SshdState, port: u16) {
    if state.server.listen_port == port {
        return;
    }
    rebuild_listener(state, port);
}

/// The listener rebuild, out of line (2026-11-26, cert-sync review I-B).
/// `TcpServer::new` is a ~1.5 MiB value (four `TcpConn`s with their RX/TX
/// rings) built on the stack and then moved; when this body lived inside
/// `set_listen_port`, that function's PROLOGUE probed 0x183150 bytes of stack
/// (llvm-objdump, dev profile: `sub x9, sp, #0x183, lsl #12` + the page-probe
/// loop) on EVERY call — including the common early return above, which
/// `poll_inner` -> `refresh_listen_state` reaches on every sshd poll from
/// `svc::service_pump`.  So any nested pump (HTTPS client waits, the
/// cert-sync check-in at the GUI idle point, a VM hook) touched 1.5 MiB below
/// its own frame; that was 1552 of the 1571 KiB "check-in peak" measured in
/// QEMU.  Now only a real port change (`sshd start|stop`, a mode change)
/// pays it, from the shallow frames those run in.
///
/// Final wave (2026-11-26, fix3 review m-3): the rebuild itself still had the
/// ~1.5 MiB frame, above the cert check-in's 1536 KiB GUI-site floor, and a
/// port change (`ssh::transport_policy_ready()` flipping) is reachable from
/// `poll_inner` inside a nested pump.  The listener is now reset IN PLACE
/// (`TcpServer::reset_in_place`), so no path builds the value on a stack.
#[inline(never)]
#[cold]
fn rebuild_listener(state: &mut SshdState, port: u16) {
    close_active_sessions(state);
    state.server.reset_in_place(port);
}

fn refresh_listen_state(state: &mut SshdState) {
    set_listen_port(state, desired_listen_port(state));
}

/// Where the SSH host key came from (KEYS-7, 2026-09-29 gap review
/// [security-crypto-trust-04]).  Before this change the key was generated
/// on every boot, so the fingerprint changed at each reboot and operators
/// were trained to accept host-key-changed warnings (a MITM enabler).
#[derive(Copy, Clone, PartialEq, Eq)]
enum HostKeySource {
    /// branding `ssh_host_key` / `NEXUSAI_SSH_HOST_KEY_PATH` (OpenSSH format).
    Provisioned,
    /// HKDF of the provisioned FS root seed — stable per device.
    SeedDerived,
    /// No provisioned material at all: fresh key, fingerprint changes.
    Ephemeral,
}

impl HostKeySource {
    const fn label(self) -> &'static str {
        match self {
            Self::Provisioned => "provisioned",
            Self::SeedDerived => "seed-derived",
            Self::Ephemeral => "ephemeral",
        }
    }
}

enum HostPublicKey {
    #[cfg(feature = "ssh-pqc")]
    MlDsa65([u8; 1952]),
    Ed25519([u8; 32]),
}

impl HostPublicKey {
    fn algorithm(&self) -> &'static str {
        match self {
            #[cfg(feature = "ssh-pqc")]
            Self::MlDsa65(_) => "mldsa65",
            Self::Ed25519(_) => "ed25519",
        }
    }

    fn fingerprint(&self) -> alloc::string::String {
        match self {
            #[cfg(feature = "ssh-pqc")]
            Self::MlDsa65(pk) => crate::kernel::identity_material::ssh_mldsa65_fingerprint(pk),
            Self::Ed25519(pk) => crate::kernel::identity_material::ssh_ed25519_fingerprint(pk),
        }
    }
}

#[cfg(feature = "ssh-pqc")]
const HOSTKEY_KDF_LABEL: &[u8] = b"nexusai-ssh-hostkey-mldsa65-v1";
#[cfg(not(feature = "ssh-pqc"))]
const HOSTKEY_KDF_LABEL: &[u8] = b"nexusai-ssh-hostkey-ed25519-v1";

/// Provisioned > seed-derived > ephemeral.  A provisioned key that does not
/// parse is an error (sshd stays down) — never a silent fallback.
fn load_host_key() -> Result<(SignKey, HostKeySource, HostPublicKey), &'static str> {
    use zeroize::Zeroize;
    if let Some(pem) = crate::kernel::branding::SSH_HOST_KEY {
        // Existing OpenSSH Ed25519 identities remain valid only in an explicit
        // migration build. Default builds never take this parser branch.
        if crate::kernel::crypto_policy::ALLOW_CLASSICAL {
            if let Ok(seed) = crate::kernel::identity_material::parse_openssh_ed25519(pem) {
                let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
                let public = signing.verifying_key().to_bytes();
                return Ok((
                    SignKey::Ed25519(signing),
                    HostKeySource::Provisioned,
                    HostPublicKey::Ed25519(public),
                ));
            }
        }
        let identity = crate::kernel::identity_material::parse_tls_key_pem(pem)
            .map_err(super::identity_material::IdentityError::as_str)?;
        match identity {
            #[cfg(feature = "ssh-pqc")]
            crate::kernel::identity_material::IdentityKey::MlDsa65 { mut seed } => {
                let public = crate::kernel::pqc_sig::public_mldsa65(&seed);
                let key = SignKey::mldsa65_from_seed(seed);
                seed.zeroize();
                return Ok((
                    key,
                    HostKeySource::Provisioned,
                    HostPublicKey::MlDsa65(public),
                ));
            }
            crate::kernel::identity_material::IdentityKey::Ed25519 { seed }
                if crate::kernel::crypto_policy::ALLOW_CLASSICAL =>
            {
                let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
                let public = signing.verifying_key().to_bytes();
                return Ok((
                    SignKey::Ed25519(signing),
                    HostKeySource::Provisioned,
                    HostPublicKey::Ed25519(public),
                ));
            }
            _ => return Err("host-key-algorithm-refused-by-pq-policy"),
        }
    }
    if crate::kernel::key_hierarchy::require_provisioned_seed().is_ok() {
        let mut seed = crate::kernel::key_hierarchy::derive_key_32(HOSTKEY_KDF_LABEL);
        #[cfg(feature = "ssh-pqc")]
        {
            let public = crate::kernel::pqc_sig::public_mldsa65(&seed);
            let key = SignKey::mldsa65_from_seed(seed);
            seed.zeroize();
            return Ok((
                key,
                HostKeySource::SeedDerived,
                HostPublicKey::MlDsa65(public),
            ));
        }
        #[cfg(not(feature = "ssh-pqc"))]
        {
            let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
            let public = signing.verifying_key().to_bytes();
            seed.zeroize();
            return Ok((
                SignKey::Ed25519(signing),
                HostKeySource::SeedDerived,
                HostPublicKey::Ed25519(public),
            ));
        }
    }
    #[cfg(feature = "ssh-pqc")]
    let key = SignKey::generate(KeyType::MlDsa65, None).map_err(|_| "rng-or-alloc-failed")?;
    #[cfg(not(feature = "ssh-pqc"))]
    let key = SignKey::generate(KeyType::Ed25519, None).map_err(|_| "rng-or-alloc-failed")?;
    let public = match key.pubkey() {
        #[cfg(feature = "ssh-pqc")]
        PubKey::MlDsa65(pk) => HostPublicKey::MlDsa65(pk.key.0),
        PubKey::Ed25519(pk) => HostPublicKey::Ed25519(pk.key.0),
        _ => return Err("unexpected-host-key-type"),
    };
    Ok((key, HostKeySource::Ephemeral, public))
}

pub fn init() -> bool {
    let initial_listen_port = if ssh::transport_policy_ready() {
        SSHD_DEFAULT_PORT
    } else {
        0
    };

    // Eagerly generate the shared Ed25519 hostkey at boot — this used to be
    // lazy with a `.expect(...)` in the poll() hot path which would crash
    // the kernel on RNG failure or OOM (CRITICAL 3, 2026-05-08).  If
    // generation fails here we audit-log the failure and refuse to start
    // the SSH listener; boot continues without SSH.
    // KEYS-7: the key is now loaded, not generated, whenever possible.
    match load_host_key() {
        Ok((key, source, public)) => {
            // Safety: init() is called exactly once at kernel startup,
            // before any reader; install completes before sshd() is callable.
            unsafe {
                SHARED_HOSTKEY.install(key);
            }
            let fingerprint = public.fingerprint();
            // 2026-10-27 console-notices: the routine host-key line goes
            // through the status-note gate; the WARNING/unavailable lines
            // below stay on UART unconditionally (security-relevant).
            crate::kernel::console_log::status_note(&format!(
                "sshd: host key {} source={}",
                fingerprint,
                source.label()
            ));
            if source == HostKeySource::Ephemeral {
                uart::Uart::new().write_line(
                    "sshd: WARNING ephemeral host key - fingerprint changes every boot; provision ssh_host_key or a provisioned-hmac FS seed",
                );
                logging::log_security(
                    0,
                    "sshd",
                    "hostkey-load",
                    public.algorithm(),
                    logging::LogOutcome::Info,
                    "ephemeral-host-key",
                );
            }
        }
        Err(reason) => {
            uart::Uart::new().write_line(&format!("sshd: host key unavailable: {reason}"));
            logging::log_security(
                0,
                "sshd",
                "hostkey-load",
                "ssh-host-key",
                logging::LogOutcome::Failure,
                reason,
            );
            return false;
        }
    }

    // Allocate sessions on the heap; if conversion fails we propagate the
    // error rather than panicking (CRITICAL 5, 2026-05-08).
    let sessions = match init_sessions() {
        Ok(s) => s,
        Err(reason) => {
            uart::Uart::new().write_line(&format!("sshd: init_sessions failed: {reason}"));
            logging::log_security(
                0,
                "sshd",
                "session-init",
                reason,
                logging::LogOutcome::Failure,
                "session-allocation-failed",
            );
            return false;
        }
    };

    // Safety: init() is called exactly once at kernel startup before the cooperative scheduler starts; SSHD_STATE is only accessed through sshd(), and the state is written directly into heap-backed storage to avoid constructing the large TcpServer on the primary boot stack.
    unsafe {
        let mut boxed = alloc::boxed::Box::<SshdState>::new_uninit();
        let state_ptr = boxed.as_mut_ptr();
        core::ptr::addr_of_mut!((*state_ptr).server)
            .write(net::TcpServer::new(initial_listen_port));
        core::ptr::addr_of_mut!((*state_ptr).configured_port).write(SSHD_DEFAULT_PORT);
        core::ptr::addr_of_mut!((*state_ptr).sessions).write(Some(sessions));
        core::ptr::addr_of_mut!((*state_ptr).running).write(true);
        core::ptr::addr_of_mut!((*state_ptr).password).write(None);
        core::ptr::addr_of_mut!((*state_ptr).auth_throttle).write(AuthThrottle::new());
        SSHD_STATE.store(alloc::boxed::Box::into_raw(boxed.assume_init()));
    }

    net::register_server(&raw mut sshd().server);

    logging::log_network(
        0,
        "sshd",
        "daemon-init",
        if initial_listen_port == 0 {
            "tcp:gated"
        } else {
            "tcp:22"
        },
        if initial_listen_port == 0 {
            logging::LogOutcome::Info
        } else {
            logging::LogOutcome::Success
        },
        if initial_listen_port == 0 {
            "ssh-key-policy-gated"
        } else {
            "ssh-service-online"
        },
    );
    true
}

pub fn start() -> bool {
    let Some(s) = sshd_opt() else {
        return false;
    };
    if s.running {
        refresh_listen_state(s);
        uart::Uart::new().write_line("sshd: already running");
        false
    } else {
        s.running = true;
        refresh_listen_state(s);
        uart::Uart::new().write_line("sshd: started");
        logging::log_network(
            0,
            "sshd",
            "daemon-start",
            "tcp",
            logging::LogOutcome::Success,
            "service-running",
        );
        true
    }
}

pub fn stop() {
    let Some(s) = sshd_opt() else {
        return;
    };
    if s.running {
        s.running = false;
        close_active_sessions(s);
        set_listen_port(s, 0);
        uart::Uart::new().write_line("sshd: stopped");
        logging::log_network(
            0,
            "sshd",
            "daemon-stop",
            "tcp",
            logging::LogOutcome::Info,
            "operator-request",
        );
    }
}

/// Set (or with an empty slice, disable) the sshd console password.
/// KEYS-8 (2026-09-29): policy-checked, stored only as a keyed verifier.
pub fn set_password(pw: &[u8]) -> Result<(), crate::kernel::ssh_auth_format::PasswordPolicyError> {
    use crate::kernel::ssh_auth_format::{
        password_policy_check, PasswordPolicyError, PasswordVerifier,
    };
    use zeroize::Zeroize;
    let Some(s) = sshd_opt() else {
        return Err(PasswordPolicyError::ServiceUnavailable);
    };
    if pw.is_empty() {
        s.password = None;
    } else {
        password_policy_check(pw)?;
        let mut key = [0u8; 32];
        let mut salt = [0u8; 16];
        crate::kernel::rng::getrandom(&mut key);
        crate::kernel::rng::getrandom(&mut salt);
        s.password = Some(PasswordVerifier::new(key, salt, pw));
        key.zeroize();
        salt.zeroize();
    }
    logging::log_security(
        0,
        "sshd",
        "password-update",
        "auth-policy",
        logging::LogOutcome::Success,
        if pw.is_empty() {
            "credential-disabled"
        } else {
            "credential-rotated"
        },
    );
    Ok(())
}

pub fn set_port(port: u16) {
    let Some(s) = sshd_opt() else {
        return;
    };
    s.configured_port = port;
    refresh_listen_state(s);
}

/// The port sshd is set to.  Reads only: unlike `status` it never touches the
/// listener, so the agent may ask from inside a service pump.
pub fn configured_port() -> u16 {
    sshd_opt().map_or(SSHD_DEFAULT_PORT, |s| s.configured_port)
}

pub fn status() -> SshdStatus {
    let Some(s) = sshd_opt() else {
        return SshdStatus {
            running: false,
            listening: false,
            port: SSHD_DEFAULT_PORT,
            active_count: 0,
            net_up: net::is_up(),
            password_enabled: false,
            key_required: ssh::policy_snapshot().require_key,
            throttled_ips: 0,
        };
    };
    refresh_listen_state(s);
    let mut active = 0;
    let now_sec = monotonic_seconds();
    if let Some(sessions) = &s.sessions {
        for sess in sessions.iter() {
            if sess.active {
                active += 1;
            }
        }
    }
    SshdStatus {
        running: s.running,
        listening: s.running && s.server.listen_port != 0,
        port: s.configured_port,
        active_count: active,
        net_up: true,
        password_enabled: password_auth_enabled(s),
        key_required: ssh::policy_snapshot().require_key,
        throttled_ips: throttle_blocked_count(s, now_sec),
    }
}

pub fn clear_auth_throttle() {
    let Some(s) = sshd_opt() else {
        return;
    };
    s.auth_throttle.clear();
}

pub fn list_auth_throttle(out: &mut [AuthThrottleSnapshot; AUTH_THROTTLE_SNAPSHOT_CAP]) -> usize {
    let Some(s) = sshd_opt() else {
        return 0;
    };
    s.auth_throttle.snapshot(monotonic_seconds(), out)
}

fn sshd() -> &'static mut SshdState {
    // Safety: SSHD_STATE is initialised by init() before any caller of sshd() is reachable; the single-threaded cooperative kernel ensures no concurrent mutable access to this heap allocation.
    unsafe {
        let p = SSHD_STATE.get();
        debug_assert!(!p.is_null());
        &mut *p
    }
}

/// Run one SSH `exec` through the CLI shell and send output, exit-status and
/// EOF.  Extracted from `poll()` (2026-09-29, SVC) so an exec that arrives while
/// core 0 is inside a foreground script/GUI/inference is parked in
/// `Session::pending_exec` instead of re-entering the CLI from the pump.
fn dispatch_exec(sess: &mut Session, cmd: &str, ch_num: sunset::ChanNum) {
    let Some(ref chan) = sess.chan else {
        return;
    };
    if chan.num() != ch_num {
        return;
    }
    logging::log_auth(
        0,
        "ssh-session",
        "session-exec",
        // The command word alone: the rest can hold a password, or name a
        // file or a patient.
        crate::kernel::cli::command_word(cmd),
        logging::LogOutcome::Success,
        "command-dispatched",
    );
    let mut out = alloc::vec::Vec::new();
    // Operator verbs that audit a person (`ota confirm`/`ota reject`, OTA
    // final review I4, 2026-10-10) record this session's principal — the
    // same `auth_user_id.unwrap_or(0)` sshd's own session audit records
    // (e.g. `sshd_session_deadline`) use.
    sess.shell
        .set_audit_principal(sess.auth_user_id.unwrap_or(0));
    uart::intercept_begin();
    let mut my_uart = uart::Uart::new_noop();
    sess.shell.execute(cmd.as_bytes(), &mut my_uart);
    let captured = uart::intercept_end();
    if !captured.is_empty() {
        out.extend_from_slice(captured);
    }
    if out.is_empty() || !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    let _ = sess.runner.write_channel(chan, ChanData::Normal, &out);
    // RFC 4254 §6.6: exec expects an exit-status before EOF/close
    // (send_exit_status is the NexusAI patch on the vendored sunset crate).
    let _ = sess.runner.send_exit_status(chan, 0);
    sess.close_after_flush = true;
}

/// Append one complete SFTP response to the bounded transmit queue. The
/// channel's 4 KiB output buffer is drained independently below, so callers
/// never have to drop a response merely because the current window is small.
fn queue_sftp_response(tx_buf: &mut alloc::vec::Vec<u8>, response: &[u8]) -> bool {
    let total_len = 4usize.saturating_add(response.len());
    if tx_buf.len().saturating_add(total_len) > SSHD_RESPONSE_MAX
        || tx_buf.try_reserve_exact(total_len).is_err()
    {
        logging::log_network(
            0,
            "sshd",
            "sftp-response-overflow",
            "sftp",
            logging::LogOutcome::Denied,
            "response-too-large",
        );
        return false;
    }
    tx_buf.extend_from_slice(&(response.len() as u32).to_be_bytes());
    tx_buf.extend_from_slice(response);
    true
}

/// Drain complete SFTP responses according to the channel's actual accepted
/// byte count. Dropping the unaccepted suffix corrupts the next packet's
/// length prefix and made large OpenSSH downloads hang or fail framing.
fn flush_sftp_tx(sess: &mut Session) -> bool {
    while !sess.sftp_tx_buf.is_empty() {
        let Some(chan) = sess.chan.as_ref() else {
            return false;
        };
        match sess
            .runner
            .write_channel(chan, ChanData::Normal, &sess.sftp_tx_buf)
        {
            Ok(written) if written > 0 => {
                sess.sftp_tx_buf.drain(..written);
            }
            Ok(_) => break,
            Err(_) => return false,
        }
    }
    true
}

/// Parse one queued request per outbound response. Called again after the
/// response drains because a client may have no more input bytes to send while
/// its earlier pipelined requests are still waiting in `sftp_packet_buf`.
fn process_sftp_packets(sess: &mut Session) -> bool {
    loop {
        if !sess.sftp_tx_buf.is_empty() || sess.sftp_packet_buf.len() < 4 {
            break;
        }
        let packet_len = u32::from_be_bytes([
            sess.sftp_packet_buf[0],
            sess.sftp_packet_buf[1],
            sess.sftp_packet_buf[2],
            sess.sftp_packet_buf[3],
        ]) as usize;
        if packet_len > SFTP_REQUEST_MAX {
            // A length this server never accepts.  Dropping the buffer and
            // carrying on (the behaviour until 2026-12-08) restarted parsing
            // in the middle of that packet's payload: the client waited for
            // an answer that never came.  End the session instead.
            logging::log_network(
                0,
                "sshd",
                "sftp-packet-too-large",
                "sftp",
                logging::LogOutcome::Denied,
                "session-dropped",
            );
            sess.sftp_packet_buf.clear();
            return false;
        }
        if sess.sftp_packet_buf.len() < 4 + packet_len {
            break;
        }
        let packet = &sess.sftp_packet_buf[4..4 + packet_len];
        if let Some(ref mut sftp_sess) = sess.sftp_session {
            match sftp_sess.process_packet(packet) {
                Ok(response) => {
                    if !queue_sftp_response(&mut sess.sftp_tx_buf, &response) {
                        return false;
                    }
                }
                Err(e) => {
                    uart::Uart::new().write_line(&format!("sshd: SFTP error: {e}"));
                }
            }
        }
        sess.sftp_packet_buf.drain(..4 + packet_len);
    }
    true
}

pub fn poll() {
    poll_with_mode(SshdMode::Full);
}

pub fn reentry_stats() -> (u32, u32) {
    (
        SSHD_REENTRY_SKIPS.load(Ordering::Relaxed),
        SSHD_DEFERRED_EXECS.load(Ordering::Relaxed),
    )
}

/// Service-pump entry (contract C-SVC).  The old gate — return while Python
/// ran, a foreground GUI session was active or a WM window was focused
/// ("sunset-side churn/crashes", sshd.rs pre-2026-09-29) — made SSH, the only
/// remote recovery path, dead for the whole session.  Now a busy foreground
/// downgrades to `TransportOnly`: key exchange, auth, deadlines and output
/// flush keep running; CLI dispatch waits for the foreground to finish.
pub fn poll_with_mode(requested: SshdMode) {
    if requested == SshdMode::Off {
        return;
    }
    if SSHD_POLL_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        SSHD_REENTRY_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let busy = crate::kernel::python::interpreter_busy()
        || crate::kernel::python::foreground_gui_session_active()
        || crate::kernel::wm::gui_active_window() != usize::MAX;
    let mode = if requested == SshdMode::Full && busy {
        SshdMode::TransportOnly
    } else {
        requested
    };
    poll_inner(mode);
    SSHD_POLL_ACTIVE.store(false, Ordering::Release);
}

fn poll_inner(mode: SshdMode) {
    let Some(s) = sshd_opt() else {
        return;
    };
    refresh_listen_state(s);
    if !s.running {
        return;
    }
    if s.server.listen_port == 0 {
        return;
    }

    // Accept connections
    for ci in 0..net::MAX_TCP_CONNS {
        let conn = &s.server.conns[ci];
        if conn.state != net::TcpState::Established {
            continue;
        }

        let now_sec = monotonic_seconds();
        if is_ip_auth_blocked(s, conn.remote_ip, now_sec) {
            net::tcp_close(&mut s.server, ci);
            logging::log_auth(
                0,
                "ssh-auth",
                "connection-preauth",
                "sshd",
                logging::LogOutcome::Denied,
                "ip-auth-throttled",
            );
            continue;
        }

        if !ssh::transport_policy_ready() {
            net::tcp_close(&mut s.server, ci);
            logging::log_network(
                0,
                "sshd",
                "connection-rejected",
                "transport-policy",
                logging::LogOutcome::Denied,
                "ssh-policy-not-ready",
            );
            continue;
        }

        let sessions = s.sessions.as_mut().unwrap();
        if sessions.iter().any(|ss| ss.active && ss.conn_idx == ci) {
            continue;
        }

        let Some(si) = sessions.iter().position(|ss| !ss.active) else {
            net::tcp_close(&mut s.server, ci);
            logging::log_network(
                0,
                "sshd",
                "connection-rejected",
                "session-capacity",
                logging::LogOutcome::Denied,
                "max-sessions-reached",
            );
            continue;
        };

        logging::log_network(
            0,
            "sshd",
            "connection-accepted",
            "tcp-session",
            logging::LogOutcome::Success,
            "session-allocated",
        );
        let sess = &mut sessions[si];

        // Safety: si is a unique session index in 0..MAX_SESSIONS; within
        // the cooperative poll loop only one execution path holds a mutable
        // reference to sessions[si] at a time, so INBUFS / OUTBUFS slot `si`
        // are exclusively owned by this session for the duration of this
        // re-initialisation.
        sess.runner = unsafe {
            let inbuf = INBUFS.slot_mut(si);
            let outbuf = OUTBUFS.slot_mut(si);
            Runner::new_server(inbuf, outbuf)
        };
        sess.authenticated = false;
        sess.close_after_flush = false;
        sess.active = true;
        sess.conn_idx = ci;
        sess.tcp_serial = s.server.conns[ci].accepted;
        sess.shell = cli::RemoteSession::new();
        sess.tcp_rx_buf.clear();
        sess.line_buf.clear();
        sess.chan = None;
        sess.esc_state = 0;
        sess.sftp_session = None;
        sess.sftp_mode = false;
        sess.sftp_packet_buf.clear();
        sess.sftp_tx_buf.clear();
        // Defence in depth: a re-used session slot must not inherit an
        // earlier connection's auth-level binding.  Revoke any stale
        // SessionToken in SESSION_TABLE so it cannot be replayed.
        if let Some(tok) = sess.session_token.take() {
            crate::kernel::auth::session::SESSION_TABLE.revoke(&tok);
        }
        sess.peer_binding = None;
        sess.auth_user_id = None;
        sess.pending_exec = None;
        sess.busy_notice_sent = false;
        sess.opened_at_s = now_sec;
        sess.last_rx_s = now_sec;
        sess.auth_at_s = None;
    }

    // Process
    let mut preauth_expired_ips: alloc::vec::Vec<[u8; 4]> = alloc::vec::Vec::new();
    let mut to_close = alloc::vec::Vec::new();
    for si in 0..MAX_SESSIONS {
        // Every failure counts: a client that sends several guesses at once
        // has them all answered in one pass (2026-12-26).
        let mut wrong_logins = 0u32;
        let mut logged_in = false;
        let policy = ssh::policy_snapshot();
        let allow_password = s.password.is_some() && !policy.require_key;
        let allow_pubkey = ssh::transport_policy_ready();
        // KEYS-8: a clone of the keyed verifier (zeroized on drop) — the
        // plaintext password no longer exists anywhere to copy.
        let password_verifier = s.password.clone();

        let sessions = s.sessions.as_mut().unwrap();
        let sess = &mut sessions[si];
        if !sess.active {
            continue;
        }

        let ci = sess.conn_idx;
        if s.server.conns[ci].accepted != sess.tcp_serial {
            // The slot is the next client's: end the session, not them.
            if let Some(tok) = sess.session_token.take() {
                crate::kernel::auth::session::SESSION_TABLE.revoke(&tok);
            }
            sess.active = false;
            continue;
        }
        let now_s = monotonic_seconds();
        let verdict = session_deadline::session_verdict(
            now_s,
            sess.opened_at_s,
            sess.last_rx_s,
            sess.auth_at_s,
            &timeouts(),
        );
        if verdict != SessionVerdict::Keep {
            let peer = s.server.conns[ci].remote_ip;
            match verdict {
                SessionVerdict::PreauthExpired => {
                    SSH_PREAUTH_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    // Slot squatting before auth is hostile: count it toward
                    // the per-IP auth throttle and the agent's auth pressure.
                    preauth_expired_ips.push(peer);
                    logging::log_auth(
                        0,
                        "ssh-session",
                        verdict.label(),
                        "sshd",
                        logging::LogOutcome::Denied,
                        "no-authentication-before-deadline",
                    );
                }
                SessionVerdict::IdleExpired => {
                    SSH_IDLE_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    logging::log_auth(
                        0,
                        "ssh-session",
                        verdict.label(),
                        "sshd",
                        logging::LogOutcome::Info,
                        "idle-deadline",
                    );
                }
                SessionVerdict::AbsoluteExpired => {
                    SSH_ABSOLUTE_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    logging::log_auth(
                        0,
                        "ssh-session",
                        verdict.label(),
                        "sshd",
                        logging::LogOutcome::Info,
                        "absolute-deadline",
                    );
                }
                SessionVerdict::Keep => {}
            }
            crate::kernel::audit::audit_log(
                sess.auth_user_id.unwrap_or(0),
                crate::kernel::audit::AuditAction::SessionExpired,
                "sshd_session_deadline",
                crate::kernel::audit::AuditResult::Denied,
                verdict as u32,
            );
            if let Some(tok) = sess.session_token.take() {
                crate::kernel::auth::session::SESSION_TABLE.revoke(&tok);
            }
            sess.active = false;
            to_close.push(ci);
            continue;
        }
        let remote_ip;

        let n;
        let mut tmp_in = [0u8; 1024];
        {
            let conn = &mut s.server.conns[ci];
            if conn.state != net::TcpState::Established {
                sess.active = false;
                to_close.push(ci);
                continue;
            }
            remote_ip = conn.remote_ip;
            // In every mode since 2026-12-08, not only TransportOnly: an
            // upload arrives faster than the filesystem takes it, and the
            // bytes the SSH layer cannot accept yet must stay in the TCP
            // ring (the window closes) instead of growing `tcp_rx_buf` to
            // `SSHD_TCP_RX_MAX`, which drops the session - a 5 MiB `put`
            // ended "Connection closed by remote host".
            n = if sess.tcp_rx_buf.len() >= SSHD_TRANSPORT_ONLY_RX_HIGH_WATER {
                0
            } else {
                conn.rx_pop(&mut tmp_in)
            };
        }

        if n > 0 {
            // CRITICAL 4 (2026-05-08): cap unbounded heap growth.  A slow
            // attacker that streams bytes that never form a complete SSH
            // packet would otherwise grow this buffer without limit.
            if sess.tcp_rx_buf.len().saturating_add(n) > SSHD_TCP_RX_MAX {
                logging::log_network(
                    0,
                    "sshd",
                    "rx-buffer-overflow",
                    "tcp",
                    logging::LogOutcome::Denied,
                    "session-dropped",
                );
                sess.active = false;
                to_close.push(ci);
                continue;
            }
            if sess.tcp_rx_buf.try_reserve(n).is_err() {
                sess.active = false;
                to_close.push(ci);
                continue;
            }
            sess.tcp_rx_buf.extend_from_slice(&tmp_in[..n]);
            if sess.sftp_mode {
                SFTP_ACTIVITY.store(true, Ordering::Relaxed);
            }
            // NOT an idle-deadline refresh: keepalives and rekeys are TCP
            // bytes too (SVC final review I4) — only channel data counts.
        }

        if !sess.tcp_rx_buf.is_empty() {
            let input_res = sess.runner.input(&sess.tcp_rx_buf);
            match input_res {
                Ok(c) => {
                    if c > 0 {
                        sess.tcp_rx_buf.drain(..c);
                    }
                }
                Err(e) => {
                    uart::Uart::new().write_line(&format!("sshd: runner input error: {e:?}"));
                    sess.active = false;
                    to_close.push(ci);
                    continue;
                }
            }
        }

        if sess.active && mode == SshdMode::Full {
            if let Some((cmd, ch_num)) = sess.pending_exec.take() {
                dispatch_exec(sess, &cmd, ch_num);
            }
            sess.busy_notice_sent = false;
        }

        if sess.active {
            loop {
                let mut progress_err = false;
                let mut notify_shell = false;
                let mut exec_cmd: Option<alloc::string::String> = None;
                let mut exec_chan_num: Option<sunset::ChanNum> = None;
                // Precompute the peer-binding gate snapshot BEFORE the
                // `runner.progress()` call, which mutably borrows `sess`
                // (re-borrowing inside the match arm fails E0502).  The
                // peer_binding / session_token fields are populated at
                // pubkey-auth-success in an earlier iteration of this
                // outer loop, so by the time a shell/exec/SFTP event
                // arrives this snapshot is the correct value.
                let peer_binding_ok = ssh_peer_binding_ok(sess);
                let auth_uid_for_audit = sess.auth_user_id.unwrap_or(0);
                let mut drain_progress = false;
                match sess.runner.progress() {
                    Ok(Event::None) => {
                        break;
                    }
                    Ok(Event::Progressed) => {
                        drain_progress = true;
                    }
                    Ok(Event::Serv(ServEvent::PollAgain) | Event::Cli(_)) => break,
                    Ok(Event::Serv(ServEvent::Defunct)) => {
                        // Session has no open channels — flush pending SSH
                        // output (e.g. CHANNEL_CLOSE response) before closing
                        // the TCP connection so the client exits cleanly.
                        sess.close_after_flush = true;
                        break;
                    }
                    Ok(Event::Serv(ServEvent::Hostkeys(ev))) => {
                        // Hostkey is generated eagerly in init(); if it's
                        // None we either failed to generate at boot or init
                        // didn't run.  Either way refuse without panicking.
                        if sess.hostkey.is_none() {
                            if let Some(shared) = SHARED_HOSTKEY.get() {
                                sess.hostkey = Some(shared.clone());
                            } else {
                                logging::log_network(
                                    0,
                                    "sshd",
                                    "hostkey-missing",
                                    "ssh-host-key",
                                    logging::LogOutcome::Failure,
                                    "init-did-not-provision-hostkey",
                                );
                                progress_err = true;
                            }
                        }
                        if let Some(k) = sess.hostkey.as_ref() {
                            let _ = ev.hostkeys(&[k]);
                        }
                    }
                    Ok(Event::Serv(ServEvent::FirstAuth(ev))) => {
                        let mut ev = ev;
                        let _ = ev.set_auth_methods(allow_password, allow_pubkey);
                        let _ = ev.reject();
                    }
                    Ok(Event::Serv(ServEvent::PasswordAuth(ev))) => {
                        let username = ev.username().ok().map(alloc::string::String::from);
                        if !allow_password {
                            let _ = ev.reject();
                            wrong_logins += 1;
                            logging::log_auth(
                                0,
                                "ssh-pw",
                                "password-auth",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "password-auth-disabled",
                            );
                            continue;
                        }

                        let pw_attempt = ev.password().unwrap_or("");
                        if password_verifier
                            .as_ref()
                            .is_some_and(|v| v.verify(pw_attempt.as_bytes()))
                        {
                            let _ = ev.allow();
                            sess.authenticated = true;
                            sess.auth_at_s = Some(monotonic_seconds());
                            if let Some(username) = username.as_deref() {
                                sess.shell.set_prompt_user(username);
                            }
                            logged_in = true;
                            logging::log_auth(
                                0,
                                "ssh-pw",
                                "password-auth",
                                "sshd",
                                logging::LogOutcome::Success,
                                "credential-accepted",
                            );
                        } else {
                            let _ = ev.reject();
                            wrong_logins += 1;
                            logging::log_auth(
                                0,
                                "ssh-pw",
                                "password-auth",
                                "sshd",
                                logging::LogOutcome::Failure,
                                "invalid-credential",
                            );
                        }
                    }
                    Ok(Event::Serv(ServEvent::PubkeyAuth(ev))) => {
                        let username = ev.username().ok().map(alloc::string::String::from);
                        let is_real = ev.real();
                        let Ok(pubkey) = ev.pubkey() else {
                            let _ = ev.reject();
                            // Throttle on every failure including queries
                            // (CRITICAL 1, 2026-05-08).
                            wrong_logins += 1;
                            logging::log_auth(
                                0,
                                "ssh-pubkey",
                                if is_real {
                                    "pubkey-auth-failure"
                                } else {
                                    "pubkey-query-rejected"
                                },
                                "sshd",
                                logging::LogOutcome::Failure,
                                "pubkey-parse-failed",
                            );
                            continue;
                        };

                        // Bind the authenticated session to the COMPLETE verified
                        // public key. Hashing here avoids storing the 1952-byte
                        // ML-DSA key in the session while preserving its identity.
                        let pubkey_hash: Option<[u8; 32]> = match &pubkey {
                            #[cfg(feature = "ssh-pqc")]
                            PubKey::MlDsa65(k) => Some(crate::kernel::crypto::sha256(&k.key.0)),
                            PubKey::Ed25519(k) => Some(crate::kernel::crypto::sha256(&k.key.0)),
                            _ => None,
                        };
                        let legacy_peer_pin = matches!(pubkey, PubKey::Ed25519(_))
                            && crate::kernel::crypto_policy::ALLOW_CLASSICAL;

                        let decision = pubkey_matches_policy(policy, &pubkey);
                        match decision {
                            PubkeyPolicyDecision::RefuseEvaluation => {
                                let _ = ev.reject();
                                wrong_logins += 1;
                                logging::log_auth(
                                    0,
                                    "ssh-pubkey",
                                    if is_real {
                                        "pubkey-auth-failure"
                                    } else {
                                        "pubkey-query-rejected"
                                    },
                                    "sshd",
                                    logging::LogOutcome::Denied,
                                    "no-authorized-keys-configured",
                                );
                                continue;
                            }
                            PubkeyPolicyDecision::Deny => {
                                let _ = ev.reject();
                                wrong_logins += 1;
                                logging::log_auth(
                                    0,
                                    "ssh-pubkey",
                                    if is_real {
                                        "pubkey-auth-failure"
                                    } else {
                                        "pubkey-query-rejected"
                                    },
                                    "sshd",
                                    logging::LogOutcome::Denied,
                                    "pubkey-not-authorized",
                                );
                                continue;
                            }
                            PubkeyPolicyDecision::Allow => {}
                        }

                        if ev.allow().is_ok() {
                            if is_real {
                                sess.authenticated = true;
                                sess.auth_at_s = Some(monotonic_seconds());
                                if let Some(username) = username.as_deref() {
                                    sess.shell.set_prompt_user(username);
                                }
                                // Derive auth-level peer binding from the
                                // verified public key AND mint a session token
                                // when its digest is registered. The legacy
                                // SshEd25519 pin kind remains migration-only;
                                // ML-DSA uses the role-scoped anchor directly.
                                if let Some(pubkey_hash) = pubkey_hash {
                                    sess.peer_binding =
                                        crate::kernel::auth::session::current_peer_binding_from_pubkey(
                                            &pubkey_hash,
                                        );
                                    let token = if legacy_peer_pin {
                                        crate::kernel::auth::peer_pin::mint_session_for_peer(
                                            crate::kernel::auth::peer_pin::PeerPinKind::SshEd25519,
                                            &pubkey_hash,
                                        )
                                    } else {
                                        None
                                    };
                                    if let Some(token) = token {
                                        sess.auth_user_id =
                                            crate::kernel::auth::peer_pin::PEER_PIN_REGISTRY
                                                .lookup(
                                                    crate::kernel::auth::peer_pin::PeerPinKind::SshEd25519,
                                                    &pubkey_hash,
                                                );
                                        sess.session_token = Some(token);
                                    }
                                }
                                logged_in = true;
                                logging::log_auth(
                                    0,
                                    "ssh-pubkey",
                                    "pubkey-auth-success",
                                    "sshd",
                                    logging::LogOutcome::Success,
                                    "signature-verified",
                                );
                            } else {
                                // Pubkey query accepted: client may now
                                // attempt a real signed authentication.
                                // Don't credit auth throttle for queries.
                                logging::log_auth(
                                    0,
                                    "ssh-pubkey",
                                    "pubkey-query-accepted",
                                    "sshd",
                                    logging::LogOutcome::Info,
                                    "query-only",
                                );
                            }
                        } else {
                            wrong_logins += 1;
                            logging::log_auth(
                                0,
                                "ssh-pubkey",
                                if is_real {
                                    "pubkey-auth-failure"
                                } else {
                                    "pubkey-query-rejected"
                                },
                                "sshd",
                                logging::LogOutcome::Failure,
                                "signature-rejected",
                            );
                        }
                    }
                    Ok(Event::Serv(ServEvent::OpenSession(ev))) => {
                        if sess.authenticated {
                            if let Ok(ch) = ev.accept() {
                                sess.chan = Some(ch);
                                logging::log_auth(
                                    0,
                                    "ssh-session",
                                    "session-open",
                                    "sshd",
                                    logging::LogOutcome::Success,
                                    "channel-open",
                                );
                            }
                        } else {
                            let _ =
                                ev.reject(sunset::ChanFail::SSH_OPEN_ADMINISTRATIVELY_PROHIBITED);
                            logging::log_auth(
                                0,
                                "ssh-session",
                                "session-open",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "unauthenticated",
                            );
                        }
                    }
                    Ok(Event::Serv(ServEvent::SessionPty(ev))) => {
                        if sess.authenticated {
                            let _ = ev.succeed();
                        } else {
                            let _ = ev.fail();
                            logging::log_auth(
                                0,
                                "ssh-session",
                                "pty-request",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "unauthenticated",
                            );
                        }
                    }
                    Ok(Event::Serv(ServEvent::SessionShell(ev))) => {
                        if !sess.authenticated {
                            let _ = ev.fail();
                            logging::log_auth(
                                0,
                                "ssh-session",
                                "shell-request",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "unauthenticated",
                            );
                        } else if !peer_binding_ok {
                            let _ = ev.fail();
                            crate::kernel::audit::audit_log(
                                auth_uid_for_audit,
                                crate::kernel::audit::AuditAction::CapabilityDeny,
                                "ssh_peer_binding_mismatch_shell",
                                crate::kernel::audit::AuditResult::Denied,
                                0,
                            );
                            logging::log_auth(
                                0,
                                "ssh-session",
                                "shell-request",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "peer-binding-mismatch",
                            );
                        } else {
                            let _ = ev.succeed();
                            notify_shell = true;
                        }
                    }
                    Ok(Event::Serv(ServEvent::SessionExec(ev))) => {
                        if !sess.authenticated {
                            let _ = ev.fail();
                            logging::log_auth(
                                0,
                                "ssh-session",
                                "session-exec",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "unauthenticated",
                            );
                        } else if !peer_binding_ok {
                            let _ = ev.fail();
                            crate::kernel::audit::audit_log(
                                auth_uid_for_audit,
                                crate::kernel::audit::AuditAction::CapabilityDeny,
                                "ssh_peer_binding_mismatch_exec",
                                crate::kernel::audit::AuditResult::Denied,
                                0,
                            );
                            logging::log_auth(
                                0,
                                "ssh-session",
                                "session-exec",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "peer-binding-mismatch",
                            );
                        } else {
                            let cmd =
                                alloc::string::String::from(ev.command().unwrap_or("").trim());
                            let chan_num = ev.channel();
                            let _ = ev.succeed();
                            exec_cmd = Some(cmd);
                            exec_chan_num = Some(chan_num);
                        }
                    }
                    Ok(Event::Serv(ServEvent::SessionSubsystem(ev))) => {
                        if !sess.authenticated {
                            let _ = ev.fail();
                            logging::log_auth(
                                0,
                                "ssh-subsystem",
                                "subsystem-request",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "unauthenticated",
                            );
                        } else if !peer_binding_ok {
                            let _ = ev.fail();
                            crate::kernel::audit::audit_log(
                                auth_uid_for_audit,
                                crate::kernel::audit::AuditAction::CapabilityDeny,
                                "ssh_peer_binding_mismatch_subsystem",
                                crate::kernel::audit::AuditResult::Denied,
                                0,
                            );
                            logging::log_auth(
                                0,
                                "ssh-subsystem",
                                "subsystem-request",
                                "sshd",
                                logging::LogOutcome::Denied,
                                "peer-binding-mismatch",
                            );
                        } else {
                            let subsystem = alloc::string::String::from(ev.command().unwrap_or(""));
                            if subsystem == "sftp" {
                                let _ = ev.succeed();
                                sess.sftp_mode = true;
                                sess.sftp_session = Some(sftp::SftpSession::new());
                                logging::log_auth(
                                    0,
                                    "ssh-subsystem",
                                    "sftp-start",
                                    "sshd",
                                    logging::LogOutcome::Success,
                                    "sftp-enabled",
                                );
                            } else {
                                let _ = ev.fail();
                                logging::log_auth(
                                    0,
                                    "ssh-subsystem",
                                    "subsystem-request",
                                    // Not the name: the client chose it.
                                    "other",
                                    logging::LogOutcome::Denied,
                                    "unsupported-subsystem",
                                );
                            }
                        }
                    }
                    Ok(Event::Serv(ServEvent::SessionEnv(ev))) => {
                        let _ = ev.succeed(); // ignore env safely
                    }
                    Err(sunset::Error::NoRoom { .. }) => {
                        drain_progress = true;
                    }
                    Err(e) => {
                        uart::Uart::new()
                            .write_line(&format!("sshd: runner progress error: {e:?}"));
                        progress_err = true;
                    }
                }

                if drain_progress {
                    // A burst of SFTP/window-update packets must not fill the
                    // runner before the outer poll's single TX drain. Drain
                    // each progress round; if TCP is full, resume after
                    // net::poll instead of failing NoRoom.
                    let mut pending = alloc::vec::Vec::new();
                    {
                        let out = sess.runner.output_buf();
                        let count = out.len();
                        pending.extend_from_slice(&out[..count]);
                    }
                    if !pending.is_empty() {
                        let written = s.server.conns[ci].tx_push(&pending);
                        if written > 0 {
                            sess.runner.consume_output(written);
                        }
                        if written < pending.len() {
                            break;
                        }
                    }
                    continue;
                }

                if notify_shell {
                    if let Some(ref chan) = sess.chan {
                        let mut banner = alloc::vec::Vec::new();
                        banner.extend_from_slice(b"\r\n");
                        banner.extend_from_slice(super::branding::SSH_BANNER.as_bytes());
                        banner.extend_from_slice(b"\r\n");
                        // Heap use, once per login (2026-12-14; the
                        // allocator no longer prints at 80 %).
                        let mut heap = alloc::string::String::new();
                        super::allocator::login_line(
                            super::allocator::heap_pressure_percent(),
                            super::allocator::pressure_warn_pct(),
                            &mut heap,
                        );
                        banner.extend_from_slice(heap.as_bytes());
                        banner.extend_from_slice(b"\r\n");
                        banner.extend_from_slice(&sess.shell.prompt());
                        let _ = sess.runner.write_channel(chan, ChanData::Normal, &banner);
                    }
                }

                if let (Some(cmd), Some(ch_num)) = (exec_cmd.take(), exec_chan_num) {
                    if mode == SshdMode::Full {
                        dispatch_exec(sess, &cmd, ch_num);
                    } else {
                        SSHD_DEFERRED_EXECS.fetch_add(1, Ordering::Relaxed);
                        sess.pending_exec = Some((cmd, ch_num));
                    }
                }

                if progress_err {
                    sess.active = false;
                    to_close.push(ci);
                    break;
                }
            }
        }

        if sess.active && mode == SshdMode::Full {
            let mut read_buf = [0u8; 256];
            while let Some((_chan_num, data_type, _len)) = sess.runner.read_channel_ready() {
                // SFTP backpressure (2026-12-08): while a whole request is
                // already waiting for the previous answer to drain, leave
                // further channel data in the SSH layer.  Reading on filled
                // `sftp_packet_buf` past `SSHD_SFTP_PKT_MAX` during an
                // upload and the overflow guard dropped the session.
                if sess.sftp_mode && sess.sftp_packet_buf.len() > SFTP_REQUEST_MAX + 4 {
                    break;
                }
                // To fetch channel data we need to construct a new ChanHandle from the chan_num
                // BUT ChanHandle is private!
                // Let's use sess.chan which we stored! Wait, what if chan_num is different?
                // we assume it's the same because we only open one session.
                if let Some(ref chan) = sess.chan {
                    match sess.runner.read_channel(chan, data_type, &mut read_buf) {
                        Ok(n) if n > 0 => {
                            // User/channel input is the idle-deadline activity
                            // (HIPAA §164.312(a)(2)(iii) automatic logoff);
                            // SSH keepalive/rekey packets are not (SVC I4).
                            sess.last_rx_s = monotonic_seconds();
                            // SFTP mode - binary protocol
                            if sess.sftp_mode {
                                // CRITICAL 4 (2026-05-08): cap unbounded
                                // packet buffer growth.
                                if sess.sftp_packet_buf.len().saturating_add(n) > SSHD_SFTP_PKT_MAX
                                {
                                    logging::log_network(
                                        0,
                                        "sshd",
                                        "sftp-buffer-overflow",
                                        "sftp",
                                        logging::LogOutcome::Denied,
                                        "session-dropped",
                                    );
                                    sess.sftp_packet_buf.clear();
                                    sess.active = false;
                                    to_close.push(ci);
                                    break;
                                }
                                if sess.sftp_packet_buf.try_reserve(n).is_err() {
                                    sess.active = false;
                                    to_close.push(ci);
                                    break;
                                }
                                sess.sftp_packet_buf.extend_from_slice(&read_buf[..n]);

                                if !process_sftp_packets(sess) {
                                    sess.active = false;
                                    to_close.push(ci);
                                    break;
                                }
                            } else {
                                // Shell mode - character processing
                                for &b in &read_buf[..n] {
                                    if sess.esc_state == 1 {
                                        // 2026-10-27 (W3 SSH UTF-8 input):
                                        // a byte that does not continue the
                                        // escape sequence must NOT be
                                        // swallowed — reset the state and
                                        // fall through so the normal path
                                        // below re-processes it (parity with
                                        // the UART console's EscState
                                        // handling).  Previously ESC
                                        // followed by e.g. a UTF-8 lead byte
                                        // ate that byte outright.
                                        sess.esc_state = 0;
                                        if b == b'[' {
                                            sess.esc_state = 2;
                                            continue;
                                        }
                                    } else if sess.esc_state == 2 {
                                        sess.esc_state = 0;
                                        if b == b'A' {
                                            let (new_line, output) =
                                                sess.shell.history_up(&sess.line_buf);
                                            if !output.is_empty() {
                                                let _ = sess.runner.write_channel(
                                                    chan,
                                                    ChanData::Normal,
                                                    &output,
                                                );
                                            }
                                            sess.line_buf = new_line;
                                            continue;
                                        } else if b == b'B' {
                                            let (new_line, output) =
                                                sess.shell.history_down(&sess.line_buf);
                                            if !output.is_empty() {
                                                let _ = sess.runner.write_channel(
                                                    chan,
                                                    ChanData::Normal,
                                                    &output,
                                                );
                                            }
                                            sess.line_buf = new_line;
                                            continue;
                                        }
                                        // 2026-10-27: unrecognised CSI final
                                        // byte — fall through to the normal
                                        // path instead of dropping it.
                                    }

                                    if b == 0x1b {
                                        // Escape
                                        sess.esc_state = 1;
                                    } else if b == b'\r' || b == b'\n' {
                                        let _ = sess.runner.write_channel(
                                            chan,
                                            ChanData::Normal,
                                            b"\r\n",
                                        );

                                        let local_buf = core::mem::take(&mut sess.line_buf);

                                        // Audit principal for operator
                                        // verbs (OTA final review I4) —
                                        // see the exec path above.
                                        sess.shell
                                            .set_audit_principal(sess.auth_user_id.unwrap_or(0));
                                        uart::intercept_begin();
                                        let mut my_uart = uart::Uart::new_noop();
                                        sess.shell.execute(&local_buf, &mut my_uart);
                                        let output = uart::intercept_end();

                                        let mut out_str = alloc::vec::Vec::new();
                                        out_str.extend_from_slice(output);

                                        let cmd_str =
                                            alloc::string::String::from_utf8_lossy(&local_buf);
                                        let cmd_str = cmd_str.trim();

                                        if !cmd_str.is_empty() {
                                            logging::log_auth(
                                                0,
                                                "ssh-shell",
                                                "shell-command",
                                                // The word alone, as for an exec.
                                                crate::kernel::cli::command_word(cmd_str),
                                                logging::LogOutcome::Info,
                                                "interactive",
                                            );
                                        }

                                        if cmd_str == "exit" || cmd_str == "logout" {
                                            sess.active = false;
                                            to_close.push(ci);
                                            break;
                                        }

                                        out_str.extend_from_slice(b"\r\n");
                                        let prompt = sess.shell.prompt();
                                        out_str.extend_from_slice(&prompt);
                                        let _ = sess.runner.write_channel(
                                            chan,
                                            ChanData::Normal,
                                            &out_str,
                                        );
                                    } else if b == b'\t' {
                                        let (new_line, output) =
                                            sess.shell.tab_complete(&sess.line_buf);
                                        if !output.is_empty() {
                                            let _ = sess.runner.write_channel(
                                                chan,
                                                ChanData::Normal,
                                                &output,
                                            );
                                        }
                                        sess.line_buf = new_line;
                                    } else if b == 0x7f || b == 0x08 {
                                        // 2026-10-27 (W3 SSH UTF-8 input):
                                        // backspace removes a whole UTF-8
                                        // codepoint, mirroring the UART
                                        // console's readline_backspace
                                        // (cli.rs): pop the 10xxxxxx
                                        // continuation bytes, then the lead
                                        // byte.  The old single pop left a
                                        // multi-byte character's trailing
                                        // continuation bytes in line_buf and
                                        // desynced the terminal (one erase
                                        // per byte).  The erase echo is per
                                        // DISPLAY COLUMN — 2 for CJK-wide
                                        // codepoints via the shared
                                        // kernel::unicode_width::char_width
                                        // table (deduped 2026-10-27 — the
                                        // UART and SSH editors now share one
                                        // table; the temporary local copy is
                                        // gone) — not per byte popped.
                                        if !sess.line_buf.is_empty() {
                                            let mut keep = sess.line_buf.len();
                                            while keep > 0
                                                && (sess.line_buf[keep - 1] & 0xC0) == 0x80
                                            {
                                                keep -= 1;
                                            }
                                            // The lead byte (or the single
                                            // ASCII byte when no continuation
                                            // bytes preceded it).
                                            keep = keep.saturating_sub(1);
                                            let removed = sess.line_buf.split_off(keep);
                                            let columns = core::str::from_utf8(&removed)
                                                .ok()
                                                .and_then(|s| s.chars().next())
                                                .map_or(
                                                    1,
                                                    crate::kernel::unicode_width::char_width,
                                                );
                                            let mut erase =
                                                alloc::vec::Vec::with_capacity(3 * columns);
                                            for _ in 0..columns {
                                                erase.extend_from_slice(b"\x08 \x08");
                                            }
                                            let _ = sess.runner.write_channel(
                                                chan,
                                                ChanData::Normal,
                                                &erase,
                                            );
                                        }
                                    } else if (32..=126).contains(&b) || b >= 0x80 {
                                        // 2026-10-27 (W3 SSH UTF-8 input):
                                        // accept bytes >= 0x80 into line_buf
                                        // and echo them, same predicate as
                                        // the UART console — the old
                                        // `b <= 126` bound silently dropped
                                        // every byte of a UTF-8 sequence, so
                                        // non-ASCII input typed in an SSH
                                        // client arrived gutted.  line_buf
                                        // is a byte Vec and
                                        // RemoteSession::execute takes &[u8],
                                        // so no downstream plumbing change
                                        // is needed.
                                        sess.shell.reset_history_cursor();
                                        sess.line_buf.push(b);
                                        let _ =
                                            sess.runner.write_channel(chan, ChanData::Normal, &[b]);
                                    }
                                } // end for loop &b
                            } // end shell mode
                        }
                        _ => break,
                    }
                } else {
                    break;
                }
            }
        } else if sess.active
            && !sess.busy_notice_sent
            // Never into an SFTP channel: the notice is text for a person at
            // a shell, and the same bytes inside the binary SFTP stream are
            // read by the client as a packet length ("Received message too
            // long 218782574" = "\r\n[n"), which ends the transfer.  An SFTP
            // request that arrives while a foreground script or GUI holds
            // core 0 is simply held until it finishes (QEMU 2026-12-08:
            // `nxdev tool push` right after a GUI app run).
            && !sess.sftp_mode
            && sess.runner.read_channel_ready().is_some()
        {
            if let Some(ref chan) = sess.chan {
                let _ = sess
                    .runner
                    .write_channel(chan, ChanData::Normal, SSHD_BUSY_NOTICE);
                sess.busy_notice_sent = true;
            }
        }
        // Input held while a foreground script owns core 0 (TransportOnly)
        // is user activity too: an operator waiting on a long script must
        // not be logged out as idle (SVC final review I4).
        if sess.active && mode != SshdMode::Full && sess.runner.read_channel_ready().is_some() {
            sess.last_rx_s = monotonic_seconds();
        }
        if sess.active {
            // Detect channel EOF from client (e.g. SFTP exit/bye).
            // read_channel_ready() does not flag EOF, so we check explicitly.
            // Not while an exec is parked: a client with no input (`ssh host
            // cmd </dev/null`, a background job) sends its EOF right behind
            // the exec request.  Closing on that EOF dropped the channel
            // before the parked command ran, and the client got no output
            // and no exit status (CI `test-svc-liveness` step e, 2026-12-15).
            // dispatch_exec sets close_after_flush itself once it has run.
            if !sess.close_after_flush && sess.pending_exec.is_none() {
                if let Some(ref chan) = sess.chan {
                    if sess.runner.is_channel_eof(chan) {
                        sess.close_after_flush = true;
                    }
                }
            }
        }

        if sess.active && sess.sftp_mode {
            if !flush_sftp_tx(sess) || !process_sftp_packets(sess) || !flush_sftp_tx(sess) {
                sess.active = false;
                to_close.push(ci);
                continue;
            }
        }

        if sess.active {
            let mut tmp_out = alloc::vec::Vec::new();
            {
                let out_buf = sess.runner.output_buf();
                let pending = out_buf.len();
                if pending > 0 {
                    let to_write = pending.min(1024);
                    tmp_out.extend_from_slice(&out_buf[..to_write]);
                }
            }
            if !tmp_out.is_empty() {
                let conn = &mut s.server.conns[ci];
                let written = conn.tx_push(&tmp_out);
                if written > 0 {
                    let () = sess.runner.consume_output(written);
                    if sess.sftp_mode {
                        SFTP_ACTIVITY.store(true, Ordering::Relaxed);
                    }
                }
            }
            if sess.close_after_flush && sess.sftp_tx_buf.is_empty() {
                // Signal channel done once so sunset queues EOF+close packets.
                if let Some(chan) = sess.chan.take() {
                    let _ = sess.runner.channel_done(chan);
                }
                // Check if all SSH-level output has been flushed to TCP.
                let out_empty = sess.runner.output_buf().is_empty();
                let conn = &s.server.conns[ci];
                let tx_empty = conn.tx_pending() == 0;
                if out_empty && tx_empty {
                    sess.close_after_flush = false;
                    sess.active = false;
                    to_close.push(ci);
                }
            }
        }

        let now_sec = monotonic_seconds();
        for _ in 0..wrong_logins {
            record_auth_failure(s, remote_ip, now_sec);
            crate::kernel::agent_control::note_ssh_login(remote_ip, false, now_sec);
        }
        if logged_in {
            record_auth_success(s, remote_ip, now_sec);
            crate::kernel::agent_control::note_ssh_login(remote_ip, true, now_sec);
        }
    }
    for ip in preauth_expired_ips {
        record_auth_failure(s, ip, monotonic_seconds());
    }
    for ci in to_close {
        net::tcp_close(&mut s.server, ci);
    }
}
