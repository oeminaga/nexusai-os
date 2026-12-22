//! Device user store (2026-11-15, USB MTP recording-export spec §0).
//!
//! Persists the device's users to `/etc/agentic/users.db` (format + rules:
//! the pure `user_store_codec` leaf), loads them into `rbac::USER_REGISTRY`
//! and the `auth::step_up` TOTP table at boot, and is the ONE sign-in check
//! (`verify_credentials`) that USB export and privileged console verbs use —
//! unique user identification + person authentication, HIPAA §164.312(a)(2)(i)
//! and (d), SOC 2 CC6.1, ISO 27001 A.5.16/A.5.17.
//!
//! Discipline, same as `fs_acl`:
//! * the file is kernel-written only: `fs_write_policy::kernel_only_path`
//!   hard-denies it to every operator read/write path whatever the ACL says,
//!   and its trailer is an HMAC under a key-hierarchy key, so it cannot be
//!   edited around the audited verbs here (review 2026-11-16 #7);
//! * every mutation builds the new table, persists it, and only then applies
//!   it to the live registry — an FS failure leaves this boot's state as it
//!   was and audits a Failure row (SOC 2 CC8.1);
//! * audit rows carry `crc32("<verb> <name>")` — never a password, code or
//!   secret (§164.312(b) controls must not become a secret store);
//! * ids are never reused (the file carries a high-water mark), so an audit
//!   row's `user_id` names one person for the life of the device (#6);
//! * only ACTIVE users are in `rbac::USER_REGISTRY`: a pending user (never
//!   confirmed, or mid `reset-mfa`) cannot authenticate by password through
//!   any path, including `nexusai_authenticate` (#8).  Pending users keep a
//!   `step_up` enrolment so `confirm` can check their first code.
//!
//! TOTP secrets are stored only as `keystore::wrap` blobs whose purpose binds
//! the user's id and name, so a blob cannot be moved onto another record.
//! The software keystore KEK and the file MAC key are stable across reboots
//! only under the provisioned FS key strategy, which is also what makes EFS2
//! itself persist — hence `add` refuses on an ephemeral-key build.

use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use zeroize::Zeroize;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::auth::step_up::{self, StepUpError};
use crate::kernel::crypto;
use crate::kernel::fs;
use crate::kernel::keystore;
use crate::kernel::rbac::{self, AuthResult, Role};
use crate::kernel::user_store_codec::{self as codec, Caller, StoreState, UserFile, UserRecord};

pub const USERS_PATH: &str = "/etc/agentic/users.db";

/// keystore wrap purpose for a user's TOTP secret, bound to id + name.
fn totp_purpose(id: u32, name: &str) -> u32 {
    crypto::crc32(alloc::format!("user-totp:{id}:{name}").as_bytes())
}

/// HMAC key for the store file trailer.
fn file_key() -> [u8; 32] {
    crate::kernel::key_hierarchy::derive_key_32(b"user-store-mac-v1")
}

/// Large enough for `MAX_USERS` records with keystore-wrapped secrets.
const USERS_MAX_BYTES: usize = 16 * 1024;

/// Live table (mirrors the file).  None = never loaded.
static STORE: Mutex<Option<UserFile>> = Mutex::new(None);

/// What boot found; gates bootstrap and every write (security review
/// 2026-11-16: a failed load must not read as a fresh device).
static STATE: Mutex<StoreState> = Mutex::new(StoreState::NotLoaded);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserError {
    NeedsProvisionedKey,
    ClockUnset,
    BadName,
    BadRole,
    Exists,
    NotFound,
    Full,
    WeakPassword,
    BadCredentials,
    Locked,
    NotAdmin,
    NotAllowed,
    LastAdmin,
    AlreadyActive,
    NotForAgents,
    Storage,
    Corrupt,
}

impl UserError {
    /// Console text (the `user ...` verbs print it verbatim).
    pub fn message(&self) -> &'static str {
        match self {
            Self::NeedsProvisionedKey => {
                "user: needs a provisioned FS key (users would not survive reboot)"
            }
            Self::ClockUnset => "user: set the clock first",
            Self::BadName => "user: bad username (a-z 0-9 . _ -, max 32, starts with a letter)",
            Self::BadRole => "user: bad role (admin|clinician|patient|auditor|researcher)",
            Self::Exists => "user: already exists",
            Self::NotFound => "user: no such user",
            Self::Full => "user: user table full",
            Self::WeakPassword => "user: password must be 8..1024 characters",
            Self::BadCredentials => "user: bad credentials",
            Self::Locked => "user: account locked, try again in 5 minutes",
            Self::NotAdmin => "user: needs an admin",
            Self::NotAllowed => {
                "user: not allowed (a first admin can only be created at the local console)"
            }
            Self::LastAdmin => "user: would leave no active admin",
            Self::AlreadyActive => "user: already active",
            Self::NotForAgents => "user: not available to agents",
            Self::Storage => "user: could not save the user store",
            Self::Corrupt => "user: user store is corrupt",
        }
    }
}

/// A person who just proved password + TOTP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedUser {
    pub id: u32,
    pub name: String,
    pub role: Role,
}

fn audit(user_id: u32, result: AuditResult, what: &str) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::ConfigChange,
        resource: "user_store",
        result,
        data_hash: crypto::crc32(what.as_bytes()),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

fn outcome<T>(r: &Result<T, UserError>) -> AuditResult {
    if r.is_ok() {
        AuditResult::Success
    } else {
        AuditResult::Failure
    }
}

fn key_is_persistent() -> bool {
    // `device-seed` (2026-12-21) persists like provisioned-hmac when the
    // card's seed was read; an ephemeral fallback does not.
    match crate::kernel::branding::FS_KEY_PERSISTENCE_STRATEGY {
        "provisioned-hmac" => true,
        "device-seed" => {
            crate::kernel::key_hierarchy::root_key_source()
                == crate::kernel::key_hierarchy::RootKeySource::ProvisionedSeed
        }
        _ => false,
    }
}

fn snapshot() -> UserFile {
    STORE.lock().clone().unwrap_or(UserFile {
        next_id: 1,
        records: Vec::new(),
    })
}

/// Persist `next`; on success it becomes the live table.  Refused while the
/// store failed to load (or never loaded) so a damaged file is never
/// overwritten blind.
fn commit(next: UserFile) -> Result<(), UserError> {
    if !codec::mutation_allowed(*STATE.lock()) {
        return Err(UserError::Corrupt);
    }
    let mut key = file_key();
    let bytes = codec::encode(&next, &key);
    key.zeroize();
    fs::upsert_file_path(USERS_PATH, &bytes).map_err(|_| UserError::Storage)?;
    *STATE.lock() = StoreState::Loaded(next.records.len());
    *STORE.lock() = Some(next);
    Ok(())
}

fn unwrap_secret(r: &UserRecord) -> Option<[u8; 32]> {
    let mut plain = keystore::unwrap(totp_purpose(r.id, &r.name), &r.totp_wrapped).ok()?;
    let out = <[u8; 32]>::try_from(plain.as_slice()).ok();
    plain.zeroize();
    out
}

fn rbac_install(r: &UserRecord) -> bool {
    let role = Role::from_u32(u32::from(r.role));
    rbac::with_user_registry_mut(|reg| {
        reg.remove(r.id);
        reg.restore(r.id, role, r.salt, r.hash)
    })
}

fn rbac_uninstall(id: u32) {
    rbac::with_user_registry_mut(|reg| reg.remove(id));
}

/// Install one record: `step_up` always (pending users need it for their
/// first code), rbac only when active.
fn apply(r: &UserRecord) -> bool {
    let Some(mut secret) = unwrap_secret(r) else {
        return false;
    };
    let mut ok = step_up::restore(r.id, &secret).is_ok();
    secret.zeroize();
    if r.active {
        ok &= rbac_install(r);
    } else {
        rbac_uninstall(r.id);
    }
    ok
}

/// What boot found (printed by `main.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    None,
    Loaded(usize),
}

fn fail_load(e: UserError, what: &str) -> Result<LoadOutcome, UserError> {
    *STORE.lock() = None;
    *STATE.lock() = StoreState::Failed;
    audit(0, AuditResult::Failure, what);
    Err(e)
}

/// Boot: decode the file and install every user, or NONE (fail closed: a
/// partially trusted user table is worse than an empty one).
pub fn load() -> Result<LoadOutcome, UserError> {
    let mut buf = alloc::vec![0u8; USERS_MAX_BYTES];
    let n = match fs::read_file_path(USERS_PATH, &mut buf) {
        Ok(n) => n,
        Err(fs::FsError::NotFound) => {
            *STORE.lock() = None;
            *STATE.lock() = StoreState::Absent;
            return Ok(LoadOutcome::None);
        }
        Err(_) => return fail_load(UserError::Storage, "load read"),
    };
    let mut key = file_key();
    let decoded = codec::decode(&buf[..n], &key);
    key.zeroize();
    let Ok(file) = decoded else {
        return fail_load(UserError::Corrupt, "load corrupt");
    };
    // Unwrap every secret first; only then touch the live tables.
    for r in &file.records {
        match unwrap_secret(r) {
            Some(mut s) => s.zeroize(),
            None => return fail_load(UserError::Corrupt, "load unwrap"),
        }
    }
    let mut ok = true;
    for r in &file.records {
        ok &= apply(r);
    }
    if !ok {
        for r in &file.records {
            rbac_uninstall(r.id);
            step_up::revoke(r.id);
        }
        return fail_load(UserError::Corrupt, "load apply");
    }
    let count = file.records.len();
    *STORE.lock() = Some(file);
    *STATE.lock() = StoreState::Loaded(count);
    Ok(LoadOutcome::Loaded(count))
}

/// Password, then TOTP (replay-protected by `step_up`), for an ACTIVE user.
/// The password is checked first so a wrong password never consumes a code.
pub fn verify_credentials(
    name: &str,
    password: &[u8],
    code: u32,
) -> Result<VerifiedUser, UserError> {
    let Some(rec) = snapshot()
        .records
        .into_iter()
        .find(|r| r.name == name && r.active)
    else {
        // Equalise timing with a dummy PBKDF2 (rbac does it for unknown ids).
        let _ = rbac::with_user_registry_mut(|reg| reg.authenticate(u32::MAX, password));
        return Err(UserError::BadCredentials);
    };
    match rbac::with_user_registry_mut(|reg| reg.authenticate(rec.id, password)) {
        AuthResult::Success(_) => {}
        AuthResult::AccountLocked => return Err(UserError::Locked),
        _ => return Err(UserError::BadCredentials),
    }
    check_code(rec.id, code)?;
    Ok(VerifiedUser {
        id: rec.id,
        name: rec.name,
        role: Role::from_u32(u32::from(rec.role)),
    })
}

/// Lab bench build (`lab-no-mfa`, 2026-11-23): the TOTP step is skipped —
/// any 6-digit code passes; the password check before it still runs.  Each
/// skip is an audit-chain row (MfaVerify, `lab_no_mfa`) and an audit.log
/// security event, so a trail made on such a build says so.
#[cfg(feature = "lab-no-mfa")]
fn check_code(user_id: u32, _code: u32) -> Result<(), UserError> {
    crate::kernel::audit::audit_log(
        user_id,
        crate::kernel::audit::AuditAction::MfaVerify,
        "lab_no_mfa",
        AuditResult::Success,
        crypto::crc32(&user_id.to_le_bytes()),
    );
    crate::kernel::logging::log_security(
        crate::kernel::metrics::uptime_ticks(),
        "user_store",
        "lab_no_mfa",
        "totp",
        crate::kernel::logging::LogOutcome::Success,
        "code check skipped (lab build)",
    );
    Ok(())
}

/// True on a `lab-no-mfa` build (boot banner, `user` status lines).
pub const LAB_NO_MFA: bool = cfg!(feature = "lab-no-mfa");

#[cfg(not(feature = "lab-no-mfa"))]
fn check_code(user_id: u32, code: u32) -> Result<(), UserError> {
    let mut token = [0u8; 16];
    crate::kernel::rng::getrandom(&mut token);
    match step_up::verify_step_up(token, user_id, code) {
        Ok(()) => Ok(()),
        Err(StepUpError::ClockUnset) => Err(UserError::ClockUnset),
        Err(StepUpError::Locked) => Err(UserError::Locked),
        Err(_) => Err(UserError::BadCredentials),
    }
}

/// Password check against the RECORD (pending users are not in rbac).
fn password_matches(r: &UserRecord, password: &[u8]) -> bool {
    match crypto::derive_key(password, &r.salt, rbac::PBKDF2_ITERATIONS) {
        Ok(k) => crypto::bytes_equal_ct(k.as_bytes(), &r.hash),
        Err(_) => false,
    }
}

fn require_admin(by: &VerifiedUser) -> Result<(), UserError> {
    if by.role == Role::Admin {
        Ok(())
    } else {
        Err(UserError::NotAdmin)
    }
}

fn new_wrapped_secret(id: u32, name: &str) -> Result<([u8; 32], Vec<u8>), UserError> {
    let secret = crate::kernel::auth::mfa::generate_secret(id).map_err(|_| UserError::Storage)?;
    let wrapped = keystore::wrap(totp_purpose(id, name), secret.as_bytes())
        .map_err(|_| UserError::Storage)?;
    let mut raw = [0u8; 32];
    raw.copy_from_slice(secret.as_bytes());
    Ok((raw, wrapped))
}

fn hash_password(password: &[u8]) -> Result<([u8; 16], [u8; 32]), UserError> {
    if password.len() < 8 || password.len() > 1024 {
        return Err(UserError::WeakPassword);
    }
    let mut salt = [0u8; 16];
    crate::kernel::rng::getrandom(&mut salt);
    let key = crypto::derive_key(password, &salt, rbac::PBKDF2_ITERATIONS)
        .map_err(|_| UserError::Storage)?;
    Ok((salt, *key.as_bytes()))
}

/// Create a pending user and return its otpauth URI.  `by` must be an
/// Admin, unless this is a local-console bootstrap (no active admin).
pub fn add(
    name: &str,
    role_label: &str,
    password: &[u8],
    by: Option<&VerifiedUser>,
    caller: Caller,
) -> Result<String, UserError> {
    let result = add_inner(name, role_label, password, by, caller);
    let what = if by.is_none() && result.is_ok() {
        alloc::format!("bootstrap {name}")
    } else {
        alloc::format!("add {name}")
    };
    audit(by.map_or(0, |b| b.id), outcome(&result), &what);
    result
}

fn add_inner(
    name: &str,
    role_label: &str,
    password: &[u8],
    by: Option<&VerifiedUser>,
    caller: Caller,
) -> Result<String, UserError> {
    if !codec::verbs_allowed(caller) {
        return Err(UserError::NotForAgents);
    }
    if !key_is_persistent() {
        return Err(UserError::NeedsProvisionedKey);
    }
    codec::validate_username(name).map_err(|_| UserError::BadName)?;
    let role = codec::role_code(role_label).ok_or(UserError::BadRole)?;
    let mut next = snapshot();
    match by {
        Some(b) => require_admin(b)?,
        // degraded-review I-4 (2026-11-27): the store reads Absent on the
        // RAM store of a degraded boot (or right after the operator's
        // format, before the reboot), but this is NOT a virgin device: the
        // first-user/admin bootstrap stays closed.
        None if crate::kernel::persistence_policy::refused(
            crate::kernel::persistence_policy::PersistOp::FirstUserBootstrap,
            crate::kernel::fs::persist_state(),
        ) =>
        {
            return Err(UserError::NotAllowed)
        }
        None if codec::bootstrap_allowed(*STATE.lock(), &next.records, caller, role) => {}
        None => return Err(UserError::NotAllowed),
    }
    if next.records.iter().any(|r| r.name == name) {
        return Err(UserError::Exists);
    }
    if next.records.len() >= codec::MAX_USERS {
        return Err(UserError::Full);
    }
    let id = next.allocate_id().ok_or(UserError::Full)?;
    let (salt, hash) = hash_password(password)?;
    let (mut secret, totp_wrapped) = new_wrapped_secret(id, name)?;
    let rec = UserRecord {
        name: name.into(),
        id,
        role,
        salt,
        hash,
        totp_wrapped,
        active: false,
    };
    next.records.push(rec.clone());
    let committed = commit(next);
    if committed.is_ok() {
        apply(&rec);
    }
    let uri = committed.map(|()| codec::otpauth_uri(name, &secret));
    secret.zeroize();
    uri
}

/// Activate a PENDING user: their own password, then one valid code.
pub fn confirm(name: &str, password: &[u8], code: u32) -> Result<(), UserError> {
    let mut next = snapshot();
    let Some(idx) = next.records.iter().position(|r| r.name == name) else {
        return Err(UserError::NotFound);
    };
    let id = next.records[idx].id;
    let result = (|| {
        if !codec::confirm_allowed(&next.records[idx]) {
            return Err(UserError::AlreadyActive);
        }
        if !password_matches(&next.records[idx], password) {
            return Err(UserError::BadCredentials);
        }
        check_code(id, code)?;
        next.records[idx].active = true;
        let rec = next.records[idx].clone();
        commit(next)?;
        rbac_install(&rec);
        Ok(())
    })();
    audit(id, outcome(&result), &alloc::format!("confirm {name}"));
    result
}

pub fn remove(name: &str, by: &VerifiedUser) -> Result<(), UserError> {
    let result = (|| {
        require_admin(by)?;
        let mut next = snapshot();
        let id = next
            .records
            .iter()
            .find(|r| r.name == name)
            .ok_or(UserError::NotFound)?
            .id;
        if !codec::removal_allowed(&next.records, name) {
            return Err(UserError::LastAdmin);
        }
        next.records.retain(|r| r.id != id);
        commit(next)?;
        rbac_uninstall(id);
        step_up::revoke(id);
        // A removed user's USB export session ends now (plan 2, deferred
        // from plan 1's review).
        #[cfg(feature = "usb-mtp")]
        crate::kernel::usb_export::revoke_user(
            id,
            crate::kernel::usb_export_rules::EndReason::UserRemoved,
        );
        Ok(())
    })();
    audit(by.id, outcome(&result), &alloc::format!("remove {name}"));
    result
}

pub fn reset_password(name: &str, new_password: &[u8], by: &VerifiedUser) -> Result<(), UserError> {
    let result = (|| {
        require_admin(by)?;
        let mut next = snapshot();
        let idx = next
            .records
            .iter()
            .position(|r| r.name == name)
            .ok_or(UserError::NotFound)?;
        let (salt, hash) = hash_password(new_password)?;
        next.records[idx].salt = salt;
        next.records[idx].hash = hash;
        let rec = next.records[idx].clone();
        commit(next)?;
        if rec.active {
            rbac_install(&rec);
        }
        #[cfg(feature = "usb-mtp")]
        crate::kernel::usb_export::revoke_user(
            rec.id,
            crate::kernel::usb_export_rules::EndReason::CredentialsReset,
        );
        Ok(())
    })();
    audit(
        by.id,
        outcome(&result),
        &alloc::format!("reset-password {name}"),
    );
    result
}

/// New TOTP secret; the user is pending until `confirm`.  Refused for the
/// last active admin (it would leave nobody able to use `--by`; review
/// 2026-11-16 #5) — the admin resets their own authenticator after a second
/// admin exists, or recovers via a local bootstrap.
pub fn reset_mfa(name: &str, by: &VerifiedUser) -> Result<String, UserError> {
    let result = (|| {
        require_admin(by)?;
        let mut next = snapshot();
        let idx = next
            .records
            .iter()
            .position(|r| r.name == name)
            .ok_or(UserError::NotFound)?;
        if !codec::removal_allowed(&next.records, name) {
            return Err(UserError::LastAdmin);
        }
        let id = next.records[idx].id;
        let (mut secret, wrapped) = new_wrapped_secret(id, name)?;
        next.records[idx].totp_wrapped = wrapped;
        next.records[idx].active = false;
        let rec = next.records[idx].clone();
        let committed = commit(next);
        if committed.is_ok() {
            apply(&rec);
            #[cfg(feature = "usb-mtp")]
            crate::kernel::usb_export::revoke_user(
                rec.id,
                crate::kernel::usb_export_rules::EndReason::CredentialsReset,
            );
        }
        let uri = committed.map(|()| codec::otpauth_uri(name, &secret));
        secret.zeroize();
        uri
    })();
    audit(by.id, outcome(&result), &alloc::format!("reset-mfa {name}"));
    result
}

/// (name, role label, active, id), in id order.
pub fn list() -> Vec<(String, &'static str, bool, u32)> {
    let mut v = snapshot().records;
    v.sort_by_key(|r| r.id);
    v.into_iter()
        .map(|r| {
            (
                r.name,
                codec::role_label(r.role).unwrap_or("?"),
                r.active,
                r.id,
            )
        })
        .collect()
}
