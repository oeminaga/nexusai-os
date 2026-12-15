//! Role-Based Access Control (RBAC) — permission matrix supporting the HIPAA
//! access-control safeguard (§164.312(a)(1)); not a compliance claim.
//!
//! Five roles with specific permissions:
//! - Admin: full system access, audit log, configuration
//! - Clinician: read/write patient data, request reports, ML inference
//! - Patient: read own data, export medical records
//! - Auditor: read-only audit logs and compliance reports (no data access)
//! - Researcher: scoped ML training/inference on de-identified data

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Admin = 0,
    Clinician = 1,
    Patient = 2,
    Auditor = 3,
    Researcher = 4,
    None = 255,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "Admin",
            Self::Clinician => "Clinician",
            Self::Patient => "Patient",
            Self::Auditor => "Auditor",
            Self::Researcher => "Researcher",
            Self::None => "None",
        }
    }

    pub fn from_u32(val: u32) -> Self {
        match val {
            0 => Self::Admin,
            1 => Self::Clinician,
            2 => Self::Patient,
            3 => Self::Auditor,
            4 => Self::Researcher,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    // Data access
    ReadPatientData,
    WritePatientData,
    DeletePatientData,
    ExportPatientData,

    // Configuration
    ViewConfig,
    ModifyConfig,
    ManageUsers,
    ManageWebhooks,

    // Audit & Compliance
    ViewAuditLog,
    ViewComplianceReports,
    ExportCompliance,

    // System
    RebootSystem,
    ViewSystemLogs,
    ManageEncryption,

    // OS Agent — create/remove user-facing tools via the cloud LLM bridge.
    ManageAgents,

    // Machine learning / image processing — gated for sklearn/skimage usage.
    MlInfer,
    MlTrain,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadPatientData => "read_patient_data",
            Self::WritePatientData => "write_patient_data",
            Self::DeletePatientData => "delete_patient_data",
            Self::ExportPatientData => "export_patient_data",
            Self::ViewConfig => "view_config",
            Self::ModifyConfig => "modify_config",
            Self::ManageUsers => "manage_users",
            Self::ManageWebhooks => "manage_webhooks",
            Self::ViewAuditLog => "view_audit_log",
            Self::ViewComplianceReports => "view_compliance_reports",
            Self::ExportCompliance => "export_compliance",
            Self::RebootSystem => "reboot_system",
            Self::ViewSystemLogs => "view_system_logs",
            Self::ManageEncryption => "manage_encryption",
            Self::ManageAgents => "manage_agents",
            Self::MlInfer => "ml_infer",
            Self::MlTrain => "ml_train",
        }
    }

    /// Map a `Permission` to the integer code consumed by
    /// [`crate::kernel::auth::step_up::requires_mfa`].
    ///
    /// The step-up module deliberately speaks a small policy-defined code
    /// space (0x01..=0x06 today, see `step_up::requires_mfa`) so it does not
    /// couple to the entire `Permission` surface.  We map only the
    /// step-up-relevant `Permission`s here; everything else returns
    /// `0xFF`, which `requires_mfa` rejects (no step-up demanded).
    ///
    /// Mapping rationale (must stay in sync with `step_up::requires_mfa`):
    /// - `ManageUsers` → 0x01 (`ManageRbac`) — RBAC mutation.
    /// - `ManageEncryption` → 0x02 (`ExportKey`) — key material handling.
    /// - `RebootSystem` → 0x05 (`DeviceShutdown`) — control-plane action.
    /// - `ManageWebhooks` → 0x06 — exfil sink configuration.
    /// - `ModifyConfig` → 0x04 (`OtaInstall`) — system-config mutation.
    /// - `DeletePatientData` → 0x03 (`AuditPurge`) — non-recoverable deletion
    ///   of audit-relevant medical state.
    ///
    /// All other permissions return `0xFF` and `requires_mfa(0xFF)` is `false`.
    #[inline]
    pub fn step_up_code(self) -> u32 {
        match self {
            Self::ManageUsers => 0x01,
            Self::ManageEncryption => 0x02,
            Self::DeletePatientData => 0x03,
            Self::ModifyConfig => 0x04,
            Self::RebootSystem => 0x05,
            Self::ManageWebhooks => 0x06,
            _ => 0xFF,
        }
    }

    /// Convenience: does this permission require fresh step-up MFA?
    /// Defers to `step_up::requires_mfa` so the policy lives in one place.
    #[inline]
    pub fn requires_step_up(self) -> bool {
        crate::kernel::auth::step_up::requires_mfa(self.step_up_code())
    }
}

/// Permission matrix: role → permissions.
pub struct PermissionMatrix;

impl PermissionMatrix {
    /// Check if a role has a specific permission.
    pub fn has_permission(role: Role, perm: Permission) -> bool {
        match role {
            Role::Admin => true, // Admin has all permissions

            Role::Clinician => matches!(
                perm,
                Permission::ReadPatientData
                    | Permission::WritePatientData
                    | Permission::ExportPatientData
                    | Permission::ViewConfig
                    | Permission::ViewAuditLog
                    | Permission::MlInfer
            ),

            Role::Researcher => matches!(
                perm,
                Permission::ReadPatientData
                    | Permission::ViewConfig
                    | Permission::MlInfer
                    | Permission::MlTrain
            ),

            Role::Patient => matches!(
                perm,
                Permission::ReadPatientData | Permission::ExportPatientData
            ),

            Role::Auditor => matches!(
                perm,
                Permission::ViewAuditLog | Permission::ViewComplianceReports
            ),

            Role::None => false, // No permissions
        }
    }

    /// List all permissions for a role.
    pub fn permissions_for(role: Role) -> &'static [Permission] {
        match role {
            Role::Admin => &[
                Permission::ReadPatientData,
                Permission::WritePatientData,
                Permission::DeletePatientData,
                Permission::ExportPatientData,
                Permission::ViewConfig,
                Permission::ModifyConfig,
                Permission::ManageUsers,
                Permission::ManageWebhooks,
                Permission::ViewAuditLog,
                Permission::ViewComplianceReports,
                Permission::ExportCompliance,
                Permission::RebootSystem,
                Permission::ViewSystemLogs,
                Permission::ManageEncryption,
                Permission::ManageAgents,
                Permission::MlInfer,
                Permission::MlTrain,
            ],

            Role::Clinician => &[
                Permission::ReadPatientData,
                Permission::WritePatientData,
                Permission::ExportPatientData,
                Permission::ViewConfig,
                Permission::ViewAuditLog,
                Permission::MlInfer,
            ],

            Role::Researcher => &[
                Permission::ReadPatientData,
                Permission::ViewConfig,
                Permission::MlInfer,
                Permission::MlTrain,
            ],

            Role::Patient => &[Permission::ReadPatientData, Permission::ExportPatientData],

            Role::Auditor => &[Permission::ViewAuditLog, Permission::ViewComplianceReports],

            Role::None => &[],
        }
    }
}

/// User identity wrapper — stores role and optional `user_id` (for audit logging).
#[derive(Clone, Copy, Debug)]
pub struct User {
    pub id: u32, // 0 = system service, 1-127 = actual users
    pub role: Role,
    pub session_id: u32, // For tracking sessions across requests
}

impl User {
    pub fn new(id: u32, role: Role) -> Self {
        Self {
            id,
            role,
            session_id: 0,
        }
    }

    pub fn system() -> Self {
        Self {
            id: 0,
            role: Role::Admin,
            session_id: 0,
        }
    }

    pub fn can(&self, perm: Permission) -> bool {
        PermissionMatrix::has_permission(self.role, perm)
    }

    pub fn as_str(&self) -> &'static str {
        self.role.as_str()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum AuthResult {
    Success(User),
    InvalidCredentials,
    AccountLocked, // Too many consecutive failures — see max_login_attempts
    UserNotFound,
    PasswordTooWeak,
    SessionExpired,
}

/// Per-boot random salt used for the "user not found" dummy PBKDF2 derivation.
/// Initialised lazily on first call; randomness prevents precomputation attacks
/// that exploit a fixed known salt to distinguish "user not found" from "found"
/// via cache-timing side-channels.
static DUMMY_SALT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DUMMY_SALT_HI: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn get_or_init_dummy_salt() -> [u8; 16] {
    // Lazily initialise with CSPRNG bytes.  Two 64-bit halves are stored
    // separately to avoid a 128-bit atomic (not available on all targets).
    let lo = DUMMY_SALT.load(core::sync::atomic::Ordering::Acquire);
    let hi = DUMMY_SALT_HI.load(core::sync::atomic::Ordering::Acquire);
    if lo | hi != 0 {
        let mut salt = [0u8; 16];
        salt[..8].copy_from_slice(&lo.to_ne_bytes());
        salt[8..].copy_from_slice(&hi.to_ne_bytes());
        return salt;
    }
    // Generate and store.  A CAS race is benign — we'll just use whatever
    // value was stored first; all are equally random.
    let mut new_salt = [0u8; 16];
    crate::kernel::rng::getrandom(&mut new_salt);
    let new_lo = u64::from_ne_bytes(new_salt[..8].try_into().unwrap_or([0u8; 8]));
    let new_hi = u64::from_ne_bytes(new_salt[8..].try_into().unwrap_or([0u8; 8]));
    // Ensure non-zero (degenerate CSPRNG output) by ORing a fixed sentinel bit.
    let new_lo = new_lo | 1;
    let _ = DUMMY_SALT.compare_exchange(
        0,
        new_lo,
        core::sync::atomic::Ordering::AcqRel,
        core::sync::atomic::Ordering::Acquire,
    );
    let _ = DUMMY_SALT_HI.compare_exchange(
        0,
        new_hi | 1,
        core::sync::atomic::Ordering::AcqRel,
        core::sync::atomic::Ordering::Acquire,
    );
    let lo = DUMMY_SALT.load(core::sync::atomic::Ordering::Acquire);
    let hi = DUMMY_SALT_HI.load(core::sync::atomic::Ordering::Acquire);
    let mut salt = [0u8; 16];
    salt[..8].copy_from_slice(&lo.to_ne_bytes());
    salt[8..].copy_from_slice(&hi.to_ne_bytes());
    salt
}

/// PBKDF2-HMAC-SHA256 iteration count for password hashing.
/// NIST SP 800-132 recommends >= 600 000 for interactive logins.
pub const PBKDF2_ITERATIONS: u32 = 600_000;

/// Lockout sliding-window duration (seconds).  Once `max_login_attempts`
/// failures are observed within this window the account is locked; after
/// the window elapses with no further failures the counter resets.  Five
/// minutes is the default per HIPAA §164.308(a)(5)(ii)(D) interpretive
/// guidance and matches NIST SP 800-63B "throttling" recommendations.
pub const LOCKOUT_WINDOW_SECS: u64 = 300;

/// Monotonic-seconds helper.  Falls back to 0 when the architecture
/// counter is unavailable (e.g. host-target tests) — the time-based
/// lockout reset will then never trigger spontaneously, which is the
/// safe default (existing fail-closed behaviour preserved).
fn monotonic_seconds() -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        let hz = crate::arch::aarch64::counter_frequency_hz();
        if hz == 0 {
            return 0;
        }
        crate::arch::aarch64::counter_value() / hz
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        0
    }
}

/// User password record — stores the PBKDF2 parameters, not the plaintext.
///
/// Deliberately NOT `Copy`: copying the credential out of the registry
/// would create a stack alias of the salt and password hash that escapes
/// the lock window and cannot be zeroized.  `Drop` scrubs both fields
/// when the entry leaves the registry (e.g. user deregistration / shutdown).
pub struct UserCredential {
    pub user_id: u32,
    pub role: Role,
    /// Random 128-bit salt generated at registration time.
    pub salt: [u8; 16],
    /// PBKDF2-HMAC-SHA256(password, salt, `PBKDF2_ITERATIONS`) — 256-bit output.
    pub password_hash: [u8; 32],
    /// Consecutive failed authentication attempts (reset on success or after
    /// `LOCKOUT_WINDOW_SECS` of inactivity).
    pub failed_attempts: u32,
    /// Monotonic seconds at which the most recent failed authentication
    /// attempt occurred.  Used to expire the lockout window so a forgotten
    /// password does not lock the user out forever.
    pub last_failure_time: u64,
}

impl Drop for UserCredential {
    fn drop(&mut self) {
        // Wipe sensitive fields when the credential leaves the registry —
        // critical for shutdown paths and `clear_user` operations.
        use zeroize::Zeroize;
        self.salt.zeroize();
        self.password_hash.zeroize();
    }
}

/// In-memory user registry (up to 128 users).
pub struct UserRegistry {
    users: [Option<UserCredential>; 128],
    count: usize,
}

impl UserRegistry {
    pub const fn new() -> Self {
        const NONE: Option<UserCredential> = None;
        Self {
            users: [NONE; 128],
            count: 0,
        }
    }

    /// Register a new user.
    ///
    /// Generates a fresh CSPRNG salt and derives the PBKDF2 password hash.
    pub fn register(&mut self, user_id: u32, role: Role, password: &[u8]) -> AuthResult {
        // Reject excessively long passwords to prevent PBKDF2 CPU exhaustion.
        const MAX_PASSWORD_LEN: usize = 1024;

        if self.count >= 128 {
            return AuthResult::InvalidCredentials; // Registry full
        }

        if password.len() < 8 {
            return AuthResult::PasswordTooWeak; // Min 8 chars per HIPAA baseline
        }
        if password.len() > MAX_PASSWORD_LEN {
            return AuthResult::PasswordTooWeak;
        }

        // Reject duplicate user_id — silent shadowing would let an attacker overwrite
        // a high-privileged credential with a low-privilege one.
        for existing in self.users.iter().flatten() {
            if existing.user_id == user_id {
                return AuthResult::InvalidCredentials;
            }
        }

        // Generate a random 128-bit salt.
        let mut salt = [0u8; 16];
        crate::kernel::rng::getrandom(&mut salt);

        // Derive the password hash — PBKDF2-HMAC-SHA256.
        let Ok(key) = crate::kernel::crypto::derive_key(password, &salt, PBKDF2_ITERATIONS) else {
            return AuthResult::InvalidCredentials;
        };

        self.users[self.count] = Some(UserCredential {
            user_id,
            role,
            salt,
            password_hash: *key.as_bytes(),
            failed_attempts: 0,
            last_failure_time: 0,
        });
        self.count += 1;

        AuthResult::Success(User::new(user_id, role))
    }

    /// Authenticate a user against their stored PBKDF2 hash.
    ///
    /// Increments `failed_attempts` on each failure; returns `AccountLocked`
    /// once `max_login_attempts` is reached within `LOCKOUT_WINDOW_SECS`.
    /// After the window expires (no failed attempts for 5 min), the
    /// counter resets so a forgotten password does not lock the user out
    /// permanently — defends against denial-of-service on legitimate
    /// users without weakening rate-limit enforcement during an active
    /// attack.
    pub fn authenticate(&mut self, user_id: u32, password: &[u8]) -> AuthResult {
        let max_attempts = u32::from(
            crate::kernel::security_config::CONFIG_MANAGER
                .config()
                .max_login_attempts,
        );

        let now = monotonic_seconds();

        for user in self.users.iter_mut().flatten() {
            if user.user_id == user_id {
                // Time-based lockout reset: if the most recent failure is
                // older than the lockout window, clear the counter so the
                // user can retry.  This defends against permanent DoS while
                // still rate-limiting active attacks.
                if user.failed_attempts > 0
                    && now.saturating_sub(user.last_failure_time) > LOCKOUT_WINDOW_SECS
                {
                    user.failed_attempts = 0;
                }

                // Check lockout before doing the expensive PBKDF2 derivation.
                if user.failed_attempts >= max_attempts {
                    return AuthResult::AccountLocked;
                }

                // Derive candidate hash with the user's stored salt.
                let Ok(candidate) =
                    crate::kernel::crypto::derive_key(password, &user.salt, PBKDF2_ITERATIONS)
                else {
                    return AuthResult::InvalidCredentials;
                };

                // Constant-time comparison — prevent timing attacks.
                if crate::kernel::crypto::bytes_equal_ct(candidate.as_bytes(), &user.password_hash)
                {
                    user.failed_attempts = 0; // Reset on success.
                    user.last_failure_time = 0;
                    return AuthResult::Success(User::new(user_id, user.role));
                }
                user.failed_attempts = user.failed_attempts.saturating_add(1);
                user.last_failure_time = now;
                return AuthResult::InvalidCredentials;
            }
        }

        // User not found — run a dummy PBKDF2 to equalise timing and prevent
        // user-enumeration via response-latency measurement.  black_box prevents
        // the optimizer from eliding the call when the result is unused.
        // Use a per-boot random salt so an attacker cannot precompute a
        // rainbow table for a fixed known salt and distinguish "not found"
        // from "found" via cache-timing side-channels.
        let dummy_salt = get_or_init_dummy_salt();
        let dummy_result =
            crate::kernel::crypto::derive_key(password, &dummy_salt, PBKDF2_ITERATIONS);
        let _ = core::hint::black_box(dummy_result);
        AuthResult::UserNotFound
    }

    /// Re-insert a persisted credential without re-deriving (2026-11-15
    /// device users: boot-time `user_store::load`).  Same duplicate-id
    /// refusal as `register`.  Returns false on duplicate or full.
    pub fn restore(
        &mut self,
        user_id: u32,
        role: Role,
        salt: [u8; 16],
        password_hash: [u8; 32],
    ) -> bool {
        if self.count >= self.users.len()
            || user_id == 0
            || self.users.iter().flatten().any(|u| u.user_id == user_id)
        {
            return false;
        }
        self.users[self.count] = Some(UserCredential {
            user_id,
            role,
            salt,
            password_hash,
            failed_attempts: 0,
            last_failure_time: 0,
        });
        self.count += 1;
        true
    }

    /// Drop `user_id` (its `Drop` zeroizes salt + hash) and keep the slots
    /// contiguous — `register`/`restore` append at `count`.
    pub fn remove(&mut self, user_id: u32) -> bool {
        let Some(idx) = self.users[..self.count]
            .iter()
            .position(|u| u.as_ref().is_some_and(|u| u.user_id == user_id))
        else {
            return false;
        };
        self.users[idx] = None;
        self.users[idx..self.count].rotate_left(1);
        self.count -= 1;
        true
    }

    /// (role, salt, hash) of `user_id`, for persisting.
    pub fn credential(&self, user_id: u32) -> Option<(Role, [u8; 16], [u8; 32])> {
        self.users
            .iter()
            .flatten()
            .find(|u| u.user_id == user_id)
            .map(|u| (u.role, u.salt, u.password_hash))
    }

    /// Replace `user_id`'s password: `register`'s length rules, fresh salt,
    /// lockout counter cleared.
    pub fn set_password(&mut self, user_id: u32, password: &[u8]) -> AuthResult {
        const MAX_PASSWORD_LEN: usize = 1024;
        if password.len() < 8 || password.len() > MAX_PASSWORD_LEN {
            return AuthResult::PasswordTooWeak;
        }
        let Some(user) = self
            .users
            .iter_mut()
            .flatten()
            .find(|u| u.user_id == user_id)
        else {
            return AuthResult::UserNotFound;
        };
        let mut salt = [0u8; 16];
        crate::kernel::rng::getrandom(&mut salt);
        let Ok(key) = crate::kernel::crypto::derive_key(password, &salt, PBKDF2_ITERATIONS) else {
            return AuthResult::InvalidCredentials;
        };
        user.salt = salt;
        user.password_hash = *key.as_bytes();
        user.failed_attempts = 0;
        user.last_failure_time = 0;
        AuthResult::Success(User::new(user_id, user.role))
    }

    /// Check whether the user with the given `user_id` holds `perm`.
    ///
    /// `user_id == 0` is reserved for kernel-internal use and is NOT granted
    /// special privileges here — callers arriving from untrusted contexts
    /// (e.g. Python FFI) must supply a real authenticated `user_id`.
    /// Returns `false` for any unknown `user_id`.
    ///
    /// **Step-up note**: This entry point does NOT enforce step-up MFA.
    /// Callers that arrive from untrusted contexts AND can produce a session
    /// token MUST use [`UserRegistry::has_permission_with_step_up`] instead;
    /// kernel-internal callers that hold no session (e.g. boot-time setup)
    /// MUST NOT use this for permissions where `Permission::requires_step_up`
    /// is `true` — gate those operations on a `KernelCapability` instead.
    pub fn has_permission(&self, user_id: u32, perm: Permission) -> bool {
        for user in self.users.iter().flatten() {
            if user.user_id == user_id {
                return PermissionMatrix::has_permission(user.role, perm);
            }
        }
        false // Unknown user (including user_id=0) — deny by default.
    }

    /// Step-up-aware permission check (UCF AC-002, HIPAA §164.312(d),
    /// IEC 81001-5-1 §5.4.1).
    ///
    /// Returns `true` only when both:
    /// 1. The role-permission matrix permits `perm` for the user's role
    ///    (same as `has_permission`), AND
    /// 2. If `Permission::requires_step_up` is true for `perm`, the supplied
    ///    `session_token` carries a fresh step-up grant within
    ///    `step_up::STEP_UP_TTL_S` of `now_s`; `now_s` is
    ///    `kernel::wallclock::monotonic_secs()` (UCF TIME-001).
    ///
    /// Permissions that do NOT require step-up are unaffected — the call
    /// reduces to a plain `has_permission` lookup.  Permissions that DO
    /// require step-up are denied (and audit-logged) when no session token is
    /// supplied or the token has no recent grant.
    ///
    /// Audit semantics: every step-up DENIAL emits an
    /// `AuditAction::PermissionDenied`-style entry tagged
    /// `"rbac_step_up_required"` so SOC review can distinguish "policy
    /// forbids" from "policy requires fresh MFA but caller did not perform
    /// step-up".
    pub fn has_permission_with_step_up(
        &self,
        user_id: u32,
        perm: Permission,
        session_token: Option<&crate::kernel::auth::session::SessionToken>,
        now_s: u64,
    ) -> bool {
        // Stage 1: regular RBAC matrix check.
        if !self.has_permission(user_id, perm) {
            return false;
        }
        // Stage 2: step-up gate if the policy demands it.
        if perm.requires_step_up() {
            let granted = match session_token {
                Some(tok) => crate::kernel::auth::step_up::has_recent_step_up(tok, now_s),
                None => false,
            };
            if !granted {
                // Audit so the SOC sees every blocked elevation attempt.
                // `CapabilityDeny` is the closest existing semantic (a
                // capability the policy demands was not presented).  The
                // resource string disambiguates from sandbox-capability
                // denials.
                crate::kernel::audit::audit_log(
                    user_id,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "rbac_step_up_required",
                    crate::kernel::audit::AuditResult::Denied,
                    perm.step_up_code(),
                );
                return false;
            }
        }
        true
    }

    /// Kernel-only permission check that grants full access — gated by an
    /// unforgeable `KernelCapability` token whose constructor is
    /// `pub(crate)`.  FFI cannot manufacture one.
    ///
    /// Replaces the prior unconditional `kernel_has_permission(_perm)` →
    /// `true` escape hatch (security review CRITICAL #4): the old form was
    /// `pub` on a public type and therefore reachable from any caller that
    /// could construct a `Permission` value, including FFI shims.
    pub fn kernel_has_permission(_perm: Permission, _cap: KernelCapability) -> bool {
        true
    }

    pub fn count(&self) -> usize {
        self.count
    }
}

/// Unforgeable token whose only constructor is `pub(crate)`.  Pass this
/// to `UserRegistry::kernel_has_permission` to assert the caller is a
/// trusted kernel-internal path.  FFI / sandbox callers cannot
/// instantiate this type — that is the point: the type system enforces
/// that `kernel_has_permission` is unreachable from untrusted code.
pub struct KernelCapability(());

impl KernelCapability {
    /// Construct a kernel capability — only callable from inside the
    /// crate.  Document the bypass at every call site.
    pub(crate) fn boot_only() -> Self {
        Self(())
    }
}

/// Global user registry.
pub static mut USER_REGISTRY: UserRegistry = UserRegistry::new();

/// Spinlock protecting `USER_REGISTRY`.
static USER_REGISTRY_LOCK: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline]
fn lock_registry() {
    while USER_REGISTRY_LOCK
        .compare_exchange(
            false,
            true,
            core::sync::atomic::Ordering::Acquire,
            core::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        core::hint::spin_loop();
    }
}

#[inline]
fn unlock_registry() {
    USER_REGISTRY_LOCK.store(false, core::sync::atomic::Ordering::Release);
}

/// Execute a closure with mutable access to the user registry.
///
/// Acquires `USER_REGISTRY_LOCK` for the duration of the call.
pub fn with_user_registry_mut<R>(f: impl FnOnce(&mut UserRegistry) -> R) -> R {
    lock_registry();
    // Safety: serialised by USER_REGISTRY_LOCK.
    let result = unsafe { f(&mut USER_REGISTRY) };
    unlock_registry();
    result
}

/// Execute a closure with immutable access to the user registry.
///
/// Acquires `USER_REGISTRY_LOCK` for the duration of the call.
pub fn with_user_registry<R>(f: impl FnOnce(&UserRegistry) -> R) -> R {
    lock_registry();
    // Safety: serialised by USER_REGISTRY_LOCK.
    let result = unsafe { f(&USER_REGISTRY) };
    unlock_registry();
    result
}

// Note: the `pub unsafe fn user_registry_mut()` and
// `pub unsafe fn user_registry()` accessors were removed in security
// review CRITICAL #5.  They returned `&'static mut UserRegistry` /
// `&'static UserRegistry` without acquiring `USER_REGISTRY_LOCK` —
// callers that forgot to lock could race against another core,
// defeating the spinlock and corrupting the failed-attempts counter.
//
// All callers must use the closure-passing accessors below
// (`with_user_registry` / `with_user_registry_mut`), which acquire
// the lock for the closure body.
