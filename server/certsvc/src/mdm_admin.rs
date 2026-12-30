//! The hospital's side of device management (`nxmdm 2`, 2026-12-26): signing
//! keys, device ids, upload, approval and withdrawal of profiles, and what
//! the pages show.  SOC 2 CC6.1 / CC8.1, ISO 27001 A.8.9 / A.8.32, HIPAA
//! 164.312(b).
//!
//! A profile always needs a second, independent person: there is no tenant
//! setting for it, because a profile can lock or restart a bedside device.
//! The service holds public keys only.  What it checks at upload spares
//! people a refusal by the device; the device decides for itself.
//!
//! Lock order (audit.rs): the tenant `policies` row, then `mdm_boards`, then
//! `mdm_profiles`, then the audit head.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use nxcert_bundle::SigVerify as _;
use nxmdm::bluetooth::{Change as Radio, InReport, Level};
use nxmdm::{profile, sync, Action, Lock, Profile, Startup};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgRow, PgConnection, PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    audit::{self, SYSTEM_SCOPE},
    issuance::PENDING_REQUEST_TTL_DAYS,
    model::TenantScope,
    signer::HybridVerifier,
};

const PARCEL_BEGIN: &str = "-----BEGIN NXMDM PROFILE-----";
const PARCEL_END: &str = "-----END NXMDM PROFILE-----";
/// Largest text form of an upload: base64 plus line ends and the two marks.
pub const MAX_UPLOAD_TEXT: usize = 2 * sync::MAX_PARCEL;
/// Profiles and history lines one page shows.
const LIST_LIMIT: i64 = 50;

#[derive(Debug, PartialEq, Eq)]
pub enum MdmError {
    Forbidden,
    NotIndependent,
    NotFound,
    /// What was sent breaks a rule; the text says which.
    Refused(String),
    /// The present state does not allow it; the text says why.
    Conflict(&'static str),
    Database,
}

impl From<sqlx::Error> for MdmError {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error().and_then(|e| e.code()).as_deref() {
            Some("23505" | "23514") => Self::Conflict("Somebody else changed this just now"),
            _ => Self::Database,
        }
    }
}

impl From<audit::AuditError> for MdmError {
    fn from(_: audit::AuditError) -> Self {
        Self::Database
    }
}

impl std::fmt::Display for MdmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Forbidden => "not allowed",
            Self::NotIndependent => "the two people are not independent",
            Self::NotFound => "not found",
            Self::Refused(text) => text,
            Self::Conflict(text) => text,
            Self::Database => "database operation failed",
        })
    }
}

impl std::error::Error for MdmError {}

fn refused(text: impl Into<String>) -> MdmError {
    MdmError::Refused(text.into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// UTC minutes since 1970, as in a profile.
fn now_minutes() -> u64 {
    u64::try_from(OffsetDateTime::now_utc().unix_timestamp()).unwrap_or(0) / 60
}

// ---------------------------------------------------------------------------
// Signing keys (server console only)

pub struct SiteKey {
    pub ed25519: [u8; 32],
    pub mldsa65: [u8; 1952],
}

impl SiteKey {
    /// SHA-256 over both halves, to compare with the hospital.
    pub fn fingerprint(&self) -> String {
        hex(&Sha256::new()
            .chain_update(self.ed25519)
            .chain_update(self.mldsa65)
            .finalize())
    }
}

/// Register the public halves of a hospital's management key.  A key before
/// it is replaced: profiles waiting for approval under it can no longer be
/// approved.  Returns whether there was one.
pub async fn register_key(
    pool: &PgPool,
    scope: TenantScope,
    key: &SiteKey,
    actor: &str,
) -> Result<bool, MdmError> {
    if ed25519_dalek::VerifyingKey::from_bytes(&key.ed25519).map_or(true, |k| k.is_weak()) {
        return Err(refused("this is not a usable Ed25519 public key"));
    }
    let tenant = scope.tenant_id();
    let mut tx = pool.begin().await?;
    lock_tenant(&mut tx, tenant).await?;
    let replaced = sqlx::query(
        "UPDATE mdm_keys SET replaced_at = now() WHERE tenant_id = $1 AND replaced_at IS NULL",
    )
    .bind(tenant)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    sqlx::query("INSERT INTO mdm_keys (tenant_id, ed25519, mldsa65) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(&key.ed25519[..])
        .bind(&key.mldsa65[..])
        .execute(&mut *tx)
        .await
        .map_err(|error| match MdmError::from(error) {
            MdmError::Conflict(_) => {
                MdmError::Conflict("this key was registered before; a site needs a key of its own")
            }
            other => other,
        })?;
    let mut details = json!({
        "ed25519": hex(&key.ed25519),
        "mldsa65_sha256": hex(&Sha256::digest(key.mldsa65)),
        "replaced": replaced,
    });
    let action = "mdm_key_registered";
    audit::record_with_details(&mut *tx, scope, actor, action, None, "success", &details).await?;
    // An operator's act: on the system chain too, tenant chain first.
    details["tenant_id"] = json!(tenant);
    audit::record_with_details(
        &mut *tx,
        SYSTEM_SCOPE,
        actor,
        action,
        None,
        "success",
        &details,
    )
    .await?;
    tx.commit().await?;
    Ok(replaced)
}

/// The device's own rule for a signed file (`src/kernel/signed_conf_format.rs`,
/// written by `tools/sign_config.py`): both signatures, bound to the profile's
/// path on the device and to the management key's role.
fn signature_ok(body: &[u8], record: &[u8], seq: u64, key: &SiteKey) -> Result<(), &'static str> {
    const PREFIX: usize = 88;
    let (Some(prefix), Some(ed), Some(ml)) = (
        record.get(..PREFIX),
        record.get(PREFIX..PREFIX + 64),
        record.get(PREFIX + 64..),
    ) else {
        return Err("the signature file is cut short");
    };
    let (Ok(ed), Ok(ml)) = (<&[u8; 64]>::try_from(ed), <&[u8; 3309]>::try_from(ml)) else {
        return Err("the signature is not one with both algorithms (Ed25519 and ML-DSA-65)");
    };
    if prefix != signed_prefix(body, seq) {
        return Err("the signature is not for this profile; sign it with tools/nxmdm.py");
    }
    if HybridVerifier.ed25519(&key.ed25519, prefix, ed)
        && HybridVerifier.mldsa65(&key.mldsa65, prefix, ml)
    {
        Ok(())
    } else {
        Err("the signature is not by the key registered for this hospital")
    }
}

/// What both signatures cover.  The counter is the profile's `seq`, as
/// `nxmdm.py sign` sets it: the device refuses a falling counter, too.
#[doc(hidden)]
pub fn signed_prefix(body: &[u8], seq: u64) -> [u8; 88] {
    let mut out = [0; 88];
    out[..4].copy_from_slice(b"NXSC");
    out[4] = 2; // both algorithms
    out[5] = 11; // KeyRole::ManagementVerify
    out[8..16].copy_from_slice(&seq.to_le_bytes());
    out[16..48].copy_from_slice(&Sha256::digest("/var/nxmdm/incoming/profile.conf"));
    out[48..80].copy_from_slice(&Sha256::digest(body));
    // A profile is at most 4096 bytes.
    out[80..84].copy_from_slice(&(body.len() as u32).to_le_bytes());
    out
}

async fn active_key(connection: &mut PgConnection, tenant: Uuid) -> Result<SiteKey, MdmError> {
    let row = sqlx::query(
        "SELECT ed25519, mldsa65 FROM mdm_keys WHERE tenant_id = $1 AND replaced_at IS NULL",
    )
    .bind(tenant)
    .fetch_optional(connection)
    .await?
    .ok_or(MdmError::Conflict(
        "No management key is registered for this hospital; the operator registers it on the server",
    ))?;
    let part = |name| row.get::<Vec<u8>, _>(name);
    Ok(SiteKey {
        ed25519: part("ed25519").try_into().map_err(|_| MdmError::Database)?,
        mldsa65: part("mldsa65").try_into().map_err(|_| MdmError::Database)?,
    })
}

// ---------------------------------------------------------------------------
// Shared steps

async fn lock_tenant(connection: &mut PgConnection, tenant: Uuid) -> Result<(), MdmError> {
    sqlx::query("SELECT 1 FROM policies WHERE tenant_id = $1 FOR UPDATE")
        .bind(tenant)
        .fetch_optional(connection)
        .await?
        .ok_or(MdmError::NotFound)?;
    Ok(())
}

async fn require_user(
    connection: &mut PgConnection,
    tenant: Uuid,
    user: Uuid,
    role: &str,
) -> Result<(), MdmError> {
    let ok = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM users \
         WHERE tenant_id = $1 AND id = $2 AND role = $3 AND is_active)",
    )
    .bind(tenant)
    .bind(user)
    .bind(role)
    .fetch_one(connection)
    .await?;
    ok.then_some(()).ok_or(MdmError::Forbidden)
}

/// SQL: profile `p` waited too long for a decision.
fn stale_sql() -> String {
    format!(
        "(p.status = 'pending' AND \
          p.uploaded_at <= now() - make_interval(days => {PENDING_REQUEST_TTL_DAYS}))"
    )
}

async fn expire_stale(connection: &mut PgConnection, scope: TenantScope) -> Result<(), MdmError> {
    let expired = sqlx::query(&format!(
        "UPDATE mdm_profiles p SET status = 'expired', decided_at = now() \
         WHERE p.tenant_id = $1 AND {} RETURNING p.id, p.board_id, p.seq",
        stale_sql()
    ))
    .bind(scope.tenant_id())
    .fetch_all(&mut *connection)
    .await?;
    for row in expired {
        audit::record_with_details(
            &mut *connection,
            scope,
            "system:request-expiry",
            "mdm_profile_expired",
            None,
            "expired",
            &json!({
                "profile_id": row.get::<Uuid, _>("id"),
                "board_id": row.get::<Uuid, _>("board_id"),
                "seq": row.get::<i64, _>("seq"),
            }),
        )
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Changes

/// Set the id a board answers to (its image's `DEVICE_ID`), or take it away:
/// then the board is not managed.
pub async fn set_device_id(
    pool: &PgPool,
    scope: TenantScope,
    user: Uuid,
    board: Uuid,
    device: Option<&str>,
) -> Result<(), MdmError> {
    if let Some(id) = device {
        if !profile::name_ok(id) || id == "unset" {
            return Err(refused(
                "A device id has 1 to 24 lower-case letters, digits, '-' or '_', and is not 'unset'",
            ));
        }
    }
    let tenant = scope.tenant_id();
    let mut tx = pool.begin().await?;
    lock_tenant(&mut tx, tenant).await?;
    require_user(&mut tx, tenant, user, "hospital_admin").await?;
    let known = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM boards WHERE tenant_id = $1 AND id = $2)",
    )
    .bind(tenant)
    .bind(board)
    .fetch_one(&mut *tx)
    .await?;
    if !known {
        return Err(MdmError::NotFound);
    }
    let before = sqlx::query_scalar::<_, String>(
        "SELECT device_id FROM mdm_boards WHERE tenant_id = $1 AND board_id = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(board)
    .fetch_optional(&mut *tx)
    .await?;
    if before.as_deref() == device {
        return Ok(());
    }
    let done = match device {
        Some(id) => {
            sqlx::query(
                "INSERT INTO mdm_boards (tenant_id, board_id, device_id) VALUES ($1, $2, $3) \
                 ON CONFLICT (tenant_id, board_id) \
                 DO UPDATE SET device_id = EXCLUDED.device_id, updated_at = now()",
            )
            .bind(tenant)
            .bind(board)
            .bind(id)
            .execute(&mut *tx)
            .await
        }
        None => {
            sqlx::query("DELETE FROM mdm_boards WHERE tenant_id = $1 AND board_id = $2")
                .bind(tenant)
                .bind(board)
                .execute(&mut *tx)
                .await
        }
    };
    done.map_err(|error| match MdmError::from(error) {
        MdmError::Conflict(_) => MdmError::Conflict("Another board has this device id"),
        other => other,
    })?;
    audit::record_with_details(
        &mut *tx,
        scope,
        &format!("user:{user}"),
        "mdm_device_id_set",
        None,
        "success",
        &json!({ "board_id": board, "device": device, "before": before }),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The text `nxmdm.py sign` writes for an upload: profile and signature, in
/// base64 between two marks.  Pasted text may have other line ends.
fn read_upload(text: &str) -> Option<Vec<u8>> {
    if text.len() > MAX_UPLOAD_TEXT {
        return None;
    }
    let inner = text
        .trim()
        .strip_prefix(PARCEL_BEGIN)?
        .strip_suffix(PARCEL_END)?;
    let packed: String = inner.split_ascii_whitespace().collect();
    STANDARD.decode(packed).ok()
}

#[doc(hidden)]
pub fn write_upload(body: &[u8], signature: &[u8]) -> Option<String> {
    let packed = STANDARD.encode(sync::pack(body, signature)?);
    Some(format!("{PARCEL_BEGIN}\n{packed}\n{PARCEL_END}\n"))
}

/// The parts of a profile's check that can change between upload and
/// approval.
fn still_good(
    parsed: &Profile,
    body: &[u8],
    signature: &[u8],
    device: Option<&str>,
    key: &SiteKey,
) -> Result<(), MdmError> {
    if device != Some(parsed.device.as_str()) {
        return Err(refused(match device {
            Some(id) => format!(
                "The profile is for '{}', this board is '{id}'",
                parsed.device
            ),
            None => "Set the board's device id first".to_owned(),
        }));
    }
    signature_ok(body, signature, parsed.seq, key)
        .map_err(|why| refused(format!("Not accepted: {why}")))?;
    if parsed.expires <= now_minutes() {
        return Err(refused("The profile has run out; sign a new one"));
    }
    Ok(())
}

fn parse(body: &[u8]) -> Result<Profile, MdmError> {
    std::str::from_utf8(body)
        .map_err(|_| profile::Refusal::Format)
        .and_then(profile::parse)
        .map_err(|why| {
            refused(format!(
                "A device would refuse this profile: {} {}",
                why.code(),
                why.word()
            ))
        })
}

/// Take a signed profile for `board`; it waits for a second person.
pub async fn upload(
    pool: &PgPool,
    scope: TenantScope,
    user: Uuid,
    board: Uuid,
    text: &str,
) -> Result<Uuid, MdmError> {
    let parcel = read_upload(text);
    let Some((body, signature)) = parcel.as_deref().and_then(sync::unpack) else {
        return Err(refused(
            "This is not the upload text that tools/nxmdm.py sign writes",
        ));
    };
    let parsed = parse(body)?;
    if parsed.device == "*" {
        return Err(refused(
            "A profile for every device cannot be uploaded; make one for each device",
        ));
    }
    let seq = i64::try_from(parsed.seq).map_err(|_| refused("seq is too large"))?;
    let tenant = scope.tenant_id();
    let mut tx = pool.begin().await?;
    lock_tenant(&mut tx, tenant).await?;
    require_user(&mut tx, tenant, user, "hospital_admin").await?;
    let active = sqlx::query_scalar::<_, bool>(
        "SELECT is_active FROM boards WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(board)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(MdmError::NotFound)?;
    if !active {
        return Err(MdmError::Conflict(
            "This board is deactivated and cannot check in",
        ));
    }
    let device = device_of(&mut tx, tenant, board).await?;
    let key = active_key(&mut tx, tenant).await?;
    still_good(&parsed, body, signature, device.as_deref(), &key)?;
    let used = highest_seq(&mut tx, tenant, board).await?;
    if parsed.seq <= used {
        return Err(refused(format!(
            "seq {} is not higher than {used}, the highest one uploaded for this device or \
             reported by it",
            parsed.seq
        )));
    }
    commands_are_new(&mut tx, tenant, board, &parsed).await?;
    if !crate::users::has_independent_approver(&mut tx, tenant, user).await? {
        return Err(MdmError::Conflict(
            "A profile needs a second person: an active approver of this hospital who is \
             independent of you, and there is none",
        ));
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO mdm_profiles \
         (id, tenant_id, board_id, device_id, seq, body, signature, uploaded_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(tenant)
    .bind(board)
    .bind(&parsed.device)
    .bind(seq)
    .bind(body)
    .bind(signature)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    expire_stale(&mut tx, scope).await?;
    audit::record_with_details(
        &mut *tx,
        scope,
        &format!("user:{user}"),
        "mdm_profile_uploaded",
        None,
        "pending",
        &details(id, board, &parsed, body),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

fn details(id: Uuid, board: Uuid, parsed: &Profile, body: &[u8]) -> serde_json::Value {
    // Every field by name: a new one does not compile until it is dealt with.
    let Profile {
        device,
        seq,
        expires: _,
        startup: _,
        lock,
        bluetooth,
        required: _,
        commands,
    } = parsed;
    json!({
        "profile_id": id,
        "board_id": board,
        "device": device,
        "seq": seq,
        "sha256": hex(&Sha256::digest(body)),
        "lock": lock.map(switch),
        "bluetooth": bluetooth.as_ref().map(|change| match change {
            Radio::Set(p) => format!(
                "{} {} listed {}", switch(p.on), p.level.word(), p.sensors.len()
            ),
            Radio::Unmanaged => "unmanaged".to_owned(),
        }),
        "commands": commands.iter().map(|c| c.action.text()).collect::<Vec<_>>(),
    })
}

fn switch(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

async fn device_of(
    connection: &mut PgConnection,
    tenant: Uuid,
    board: Uuid,
) -> Result<Option<String>, MdmError> {
    Ok(sqlx::query_scalar(
        "SELECT device_id FROM mdm_boards WHERE tenant_id = $1 AND board_id = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(board)
    .fetch_optional(connection)
    .await?)
}

/// The highest `seq` used for a board: uploaded here, or applied there (a
/// profile can also be pushed to a device directly).
async fn highest_seq(
    connection: &mut PgConnection,
    tenant: Uuid,
    board: Uuid,
) -> Result<u64, MdmError> {
    let uploaded = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT max(seq) FROM mdm_profiles WHERE tenant_id = $1 AND board_id = $2",
    )
    .bind(tenant)
    .bind(board)
    .fetch_one(&mut *connection)
    .await?
    .unwrap_or(0)
    .unsigned_abs();
    let applied = last_report(connection, tenant, board)
        .await?
        .map_or(0, |report| report.seq);
    Ok(uploaded.max(applied))
}

/// The board's last report, if it came under the id the board has now.
async fn last_report(
    connection: &mut PgConnection,
    tenant: Uuid,
    board: Uuid,
) -> Result<Option<nxmdm::report::Report>, MdmError> {
    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT r.body, m.device_id FROM mdm_reports r \
         JOIN mdm_boards m ON m.tenant_id = r.tenant_id AND m.board_id = r.board_id \
         WHERE r.tenant_id = $1 AND r.board_id = $2",
    )
    .bind(tenant)
    .bind(board)
    .fetch_optional(connection)
    .await?;
    Ok(row.and_then(|(text, device)| {
        nxmdm::report::parse(&text).filter(|report| report.device == device)
    }))
}

/// A device skips a command whose id it had before, and its report then shows
/// the old command's result: such a profile must not be approved for a restart
/// that never comes.
async fn commands_are_new(
    connection: &mut PgConnection,
    tenant: Uuid,
    board: Uuid,
    parsed: &Profile,
) -> Result<(), MdmError> {
    let Some(first) = parsed.commands.iter().map(|command| command.id).min() else {
        return Ok(());
    };
    let handed_out = sqlx::query_scalar::<_, Vec<u8>>(&format!(
        "SELECT body FROM mdm_profiles WHERE tenant_id = $1 AND board_id = $2 \
         AND device_id = $3 AND (status = 'approved' OR fetched_at IS NOT NULL) \
         ORDER BY seq DESC LIMIT {LIST_LIMIT}"
    ))
    .bind(tenant)
    .bind(board)
    .bind(&parsed.device)
    .fetch_all(&mut *connection)
    .await?;
    let mut used = last_report(connection, tenant, board)
        .await?
        .map_or(0, |report| report.last_cmd);
    for body in handed_out {
        used = parse(&body)?
            .commands
            .iter()
            .map(|command| command.id)
            .fold(used, u32::max);
    }
    if first <= used {
        return Err(refused(format!(
            "Command {first} would not run: this device already had command ids up to {used}; \
             use higher ones"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Refuse,
    /// Stop handing it out, before or after the approval.
    Withdraw,
}

impl Decision {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "approve" => Some(Self::Approve),
            "refuse" => Some(Self::Refuse),
            "withdraw" => Some(Self::Withdraw),
            _ => None,
        }
    }
}

/// Decide about profile `id` of `board`.  Approve and refuse: an approver who
/// did not upload it; approving also needs independence from the uploader.
/// Withdraw: any hospital admin, alone, because it only takes something back.
pub async fn decide(
    pool: &PgPool,
    scope: TenantScope,
    user: Uuid,
    board: Uuid,
    id: Uuid,
    decision: Decision,
    reason: &str,
) -> Result<&'static str, MdmError> {
    let reason = reason.trim();
    if decision == Decision::Refuse
        && (reason.is_empty() || reason.len() > 256 || reason.chars().any(char::is_control))
    {
        return Err(refused("Give a reason of at most 256 characters"));
    }
    let tenant = scope.tenant_id();
    let mut tx = pool.begin().await?;
    lock_tenant(&mut tx, tenant).await?;
    let role = if decision == Decision::Withdraw {
        "hospital_admin"
    } else {
        "hospital_approver"
    };
    require_user(&mut tx, tenant, user, role).await?;
    // A report of the board takes this row first, too.
    let device = device_of(&mut tx, tenant, board).await?;
    let row = sqlx::query(&format!(
        "SELECT p.body, p.signature, p.seq, p.status, p.uploaded_by, {} AS stale, \
                p.fetched_at IS NOT NULL AS fetched \
         FROM mdm_profiles p WHERE p.tenant_id = $1 AND p.board_id = $2 AND p.id = $3 FOR UPDATE",
        stale_sql()
    ))
    .bind(tenant)
    .bind(board)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(MdmError::NotFound)?;
    let status: String = row.get("status");
    if row.get("stale") {
        expire_stale(&mut tx, scope).await?;
        tx.commit().await?;
        return Err(MdmError::Conflict(
            "Nobody decided in time; upload the profile again with a higher seq",
        ));
    }
    let open = status == "pending" || (status == "approved" && decision == Decision::Withdraw);
    if !open {
        return Err(MdmError::Conflict("This profile was already decided"));
    }
    let uploader: Uuid = row.get("uploaded_by");
    if decision != Decision::Withdraw && uploader == user {
        return Err(MdmError::Forbidden);
    }
    let body: Vec<u8> = row.get("body");
    let parsed = parse(&body)?;
    if decision == Decision::Approve {
        if crate::users::inviter_related(&mut tx, user, uploader).await? {
            return Err(MdmError::NotIndependent);
        }
        let active = sqlx::query_scalar::<_, bool>(
            "SELECT is_active FROM users WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(uploader)
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(MdmError::Conflict(
                "The account of the person who uploaded it is deactivated; refuse it instead",
            ));
        }
        let newer = sqlx::query_scalar::<_, bool>(&format!(
            "SELECT EXISTS (SELECT 1 FROM mdm_profiles p WHERE p.tenant_id = $1 \
             AND p.board_id = $2 AND {} AND p.seq > $3)",
            crate::mdm::EVER_APPROVED
        ))
        .bind(tenant)
        .bind(board)
        .bind(row.get::<i64, _>("seq"))
        .fetch_one(&mut *tx)
        .await?;
        if newer {
            return Err(MdmError::Conflict(
                "A profile with a higher seq was already approved for this device",
            ));
        }
        let key = active_key(&mut tx, tenant).await?;
        let signature: Vec<u8> = row.get("signature");
        still_good(&parsed, &body, &signature, device.as_deref(), &key)?;
        commands_are_new(&mut tx, tenant, board, &parsed).await?;
    }
    let (new, action, columns) = match decision {
        Decision::Approve => (
            "approved",
            "mdm_profile_approved",
            "decided_by = $4, decided_at = now()",
        ),
        Decision::Refuse => (
            "refused",
            "mdm_profile_refused",
            "decided_by = $4, decided_at = now(), refusal_reason = $5",
        ),
        Decision::Withdraw => (
            "withdrawn",
            "mdm_profile_withdrawn",
            "withdrawn_by = $4, withdrawn_at = now()",
        ),
    };
    let update =
        format!("UPDATE mdm_profiles SET status = $3, {columns} WHERE tenant_id = $1 AND id = $2");
    let mut query = sqlx::query(&update)
        .bind(tenant)
        .bind(id)
        .bind(new)
        .bind(user);
    let mut details = details(id, board, &parsed, &body);
    match decision {
        Decision::Approve => {}
        Decision::Refuse => {
            query = query.bind(reason);
            details["reason"] = json!(reason);
        }
        Decision::Withdraw => details["already_fetched"] = json!(row.get::<bool, _>("fetched")),
    }
    query.execute(&mut *tx).await?;
    audit::record_with_details(
        &mut *tx,
        scope,
        &format!("user:{user}"),
        action,
        None,
        new,
        &details,
    )
    .await?;
    tx.commit().await?;
    Ok(new)
}

// ---------------------------------------------------------------------------
// What the pages show

/// One line of a profile in words; `careful` for what can disturb a ward.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Line {
    pub careful: bool,
    pub text: String,
}

/// A profile in words, from the parsed file: never its text, which can carry
/// comments that say something else.  `now`: the Bluetooth level the device
/// reported last.
pub fn in_words(profile: &Profile, now: Option<Level>) -> Vec<Line> {
    // Every field by name: the approver must see all of them, so a new one
    // does not compile until it has its words here.
    let Profile {
        device: _,
        seq: _,
        expires: _,
        startup,
        lock,
        bluetooth,
        required,
        commands,
    } = profile;
    let mut lines = Vec::new();
    let mut say = |careful, text: String| lines.push(Line { careful, text });
    match lock {
        Some(true) => say(
            true,
            "LOCKS the device's console. If the device has no Admin account, only another \
             profile can unlock it"
                .to_owned(),
        ),
        Some(false) => say(false, "Lifts the lock of the device's console".to_owned()),
        None => {}
    }
    match bluetooth {
        None => {}
        Some(Radio::Unmanaged) => say(
            true,
            "Ends the Bluetooth policy of this device: Bluetooth goes off, and an Admin decides \
             at the device"
                .to_owned(),
        ),
        Some(Radio::Set(policy)) => {
            let level = policy.level.word();
            say(
                !policy.on,
                if policy.on {
                    format!("Switches Bluetooth on, security level {level}")
                } else {
                    format!(
                        "Switches Bluetooth off, security level {level}: sensors are disconnected"
                    )
                },
            );
            if let Some(before) = now.filter(|now| policy.level < *now) {
                say(
                    true,
                    format!(
                        "LOWERS the Bluetooth security level from {} to {level}",
                        before.word()
                    ),
                );
            }
            if policy.level == Level::Basic {
                say(
                    true,
                    "Level basic: staff may pair the listed sensors without a six-digit check"
                        .to_owned(),
                );
            }
            for sensor in &policy.sensors {
                let kind = if sensor.random {
                    " (random address)"
                } else {
                    ""
                };
                say(
                    false,
                    format!("Staff may pair the sensor {}{kind}", sensor.address_text()),
                );
            }
            if policy.sensors.is_empty() {
                say(false, "Lists no sensor".to_owned());
            }
        }
    }
    match startup {
        Startup::Unchanged => {}
        Startup::Off => say(false, "Starts no app after a restart".to_owned()),
        Startup::App(app) => say(false, format!("Starts the app {app} after a restart")),
        Startup::Keep(app) => say(
            false,
            format!("Keeps the app {app} running: it starts again whenever it ends"),
        ),
    }
    for need in required {
        let exact = need
            .sha256
            .map(|digest| format!(", with the code {}", profile::hex(&digest)))
            .unwrap_or_default();
        say(false, format!("Expects the app {}{exact}", need.name));
    }
    for command in commands {
        match &command.action {
            Action::Reboot => say(
                true,
                format!(
                    "RESTARTS the device, by itself once it is clearly idle (command {})",
                    command.id
                ),
            ),
            Action::RunApp(app) => {
                say(
                    false,
                    format!("Runs the app {app} once (command {})", command.id),
                );
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line {
            careful: false,
            text: "Changes nothing on the device".to_owned(),
        });
    }
    lines
}

/// The last report of a device.
#[derive(Debug, Clone, Serialize)]
pub struct ReportView {
    pub received_at: String,
    pub os: String,
    pub seq: u64,
    pub lock: &'static str,
    pub compliant: bool,
    pub startup: Option<String>,
    /// Everything that is not as the profile wants it, and every command.
    pub notes: Vec<String>,
}

impl ReportView {
    /// `None` also for a report under another id than the board has now.
    fn read(text: &str, received_at: String, device: Option<&str>) -> Option<Self> {
        let report =
            nxmdm::report::parse(text).filter(|report| device == Some(report.device.as_str()))?;
        let mut notes = Vec::new();
        if let Some(why) = report.refused {
            notes.push(format!(
                "The device refused the last profile: {} {}",
                why.code(),
                why.word()
            ));
        }
        notes.extend(report.bluetooth.map(|policy| {
            match policy {
                InReport::InForce { on, level, listed } => format!(
                    "Bluetooth is {}, security level {}, {listed} sensors listed",
                    switch(on),
                    level.word()
                ),
                InReport::Damaged => {
                    "The Bluetooth policy on the device cannot be read; nothing uses the radio"
                        .to_owned()
                }
            }
        }));
        notes.extend(
            report
                .missing
                .iter()
                .map(|app| format!("App {app} is missing")),
        );
        notes.extend(
            report
                .different
                .iter()
                .map(|app| format!("App {app} has other code than the profile names")),
        );
        notes.extend(report.commands.iter().map(|entry| {
            format!(
                "Command {} ({}): {}",
                entry.command.id,
                entry.command.action.text(),
                entry.status.word()
            )
        }));
        Some(Self {
            received_at,
            os: report.os,
            seq: report.seq,
            lock: match report.lock {
                Lock::Off => "off",
                Lock::On => "on",
                Lock::OffLocal => "off (lifted at the device)",
            },
            compliant: report.compliant,
            startup: report.startup.map(|(app, keep)| {
                if keep {
                    format!("{app} (kept running)")
                } else {
                    app
                }
            }),
            notes,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceView {
    pub board_id: Uuid,
    pub name: String,
    pub board_serial: String,
    pub is_active: bool,
    pub device_id: Option<String>,
    pub last_seen_at: Option<String>,
    pub report: Option<ReportView>,
    /// The approved profile the device is offered; none once it has run out.
    pub offered_seq: Option<i64>,
    pub waiting: i64,
}

impl DeviceView {
    /// Is an approved profile not on the device yet, as far as it told us?
    pub fn behind(&self) -> bool {
        let applied = self.report.as_ref().map_or(0, |report| report.seq);
        self.offered_seq
            .is_some_and(|seq| seq.unsigned_abs() > applied)
    }

    fn read(row: &PgRow) -> Self {
        let text: Option<String> = row.get("report");
        let device_id: Option<String> = row.get("device_id");
        let offered: Option<Vec<u8>> = row.get("offered");
        Self {
            board_id: row.get("id"),
            name: row.get("display_name"),
            board_serial: row.get("board_serial"),
            is_active: row.get("is_active"),
            last_seen_at: row.get("last_seen_at"),
            report: text.and_then(|text| {
                let at = row.get::<Option<String>, _>("received_at")?;
                ReportView::read(&text, at, device_id.as_deref())
            }),
            device_id,
            offered_seq: offered
                .and_then(|body| parse(&body).ok())
                .filter(|profile| profile.expires > now_minutes())
                .and_then(|profile| i64::try_from(profile.seq).ok()),
            waiting: row.get("waiting"),
        }
    }
}

fn devices_sql(only_one: bool) -> String {
    format!(
        "SELECT b.id, b.display_name, b.board_serial, b.is_active, m.device_id, \
                b.last_seen_at::text AS last_seen_at, \
                r.body AS report, r.received_at::text AS received_at, \
                (SELECT CASE WHEN p.status = 'approved' THEN p.body END \
                    FROM mdm_profiles p WHERE p.tenant_id = b.tenant_id \
                    AND p.board_id = b.id AND {} \
                    AND p.device_id = m.device_id \
                    ORDER BY p.seq DESC LIMIT 1) AS offered, \
                (SELECT count(*) FROM mdm_profiles p WHERE p.tenant_id = b.tenant_id \
                    AND p.board_id = b.id AND p.status = 'pending' AND NOT {}) AS waiting \
         FROM boards b \
         LEFT JOIN mdm_boards m ON m.tenant_id = b.tenant_id AND m.board_id = b.id \
         LEFT JOIN mdm_reports r ON r.tenant_id = b.tenant_id AND r.board_id = b.id \
         WHERE b.tenant_id = $1 {} \
         ORDER BY m.device_id NULLS LAST, b.display_name, b.id",
        crate::mdm::EVER_APPROVED,
        stale_sql(),
        if only_one { "AND b.id = $2" } else { "" }
    )
}

pub async fn devices(pool: &PgPool, scope: TenantScope) -> Result<Vec<DeviceView>, sqlx::Error> {
    let rows = sqlx::query(&devices_sql(false))
        .bind(scope.tenant_id())
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(DeviceView::read).collect())
}

pub async fn device(
    pool: &PgPool,
    scope: TenantScope,
    board: Uuid,
) -> Result<Option<DeviceView>, sqlx::Error> {
    let row = sqlx::query(&devices_sql(true))
        .bind(scope.tenant_id())
        .bind(board)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(DeviceView::read))
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileView {
    pub id: Uuid,
    pub seq: i64,
    pub status: String,
    pub expires: String,
    /// Past `expires`: a device refuses it.
    pub run_out: bool,
    pub lines: Vec<Line>,
    pub sha256: String,
    pub uploaded_by: Uuid,
    pub uploader: String,
    pub uploaded_at: String,
    pub decider: Option<String>,
    pub decided_at: Option<String>,
    pub refusal_reason: Option<String>,
    pub withdrawn_at: Option<String>,
    pub fetched_at: Option<String>,
}

impl ProfileView {
    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }

    pub fn can_withdraw(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "approved")
    }
}

/// The Bluetooth level in the board's last report, if that names one.
async fn reported_level(
    pool: &PgPool,
    scope: TenantScope,
    board: Uuid,
) -> Result<Option<Level>, sqlx::Error> {
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT b.device_id, r.body FROM mdm_boards b \
         LEFT JOIN mdm_reports r ON r.tenant_id = b.tenant_id AND r.board_id = b.board_id \
         WHERE b.tenant_id = $1 AND b.board_id = $2",
    )
    .bind(scope.tenant_id())
    .bind(board)
    .fetch_optional(pool)
    .await?;
    let Some((device, Some(text))) = row else {
        return Ok(None);
    };
    let report = nxmdm::report::parse(&text).filter(|r| device.as_deref() == Some(&*r.device));
    Ok(match report.and_then(|r| r.bluetooth) {
        Some(InReport::InForce { level, .. }) => Some(level),
        _ => None,
    })
}

/// The newest profiles of a board, highest `seq` first.
pub async fn profiles(
    pool: &PgPool,
    scope: TenantScope,
    board: Uuid,
) -> Result<Vec<ProfileView>, MdmError> {
    let rows = sqlx::query(&format!(
        "SELECT p.id, p.seq, p.body, \
                CASE WHEN {} THEN 'expired' ELSE p.status END AS status, \
                p.uploaded_by, up.email AS uploader, p.uploaded_at::text AS uploaded_at, \
                de.email AS decider, p.decided_at::text AS decided_at, p.refusal_reason, \
                p.withdrawn_at::text AS withdrawn_at, p.fetched_at::text AS fetched_at \
         FROM mdm_profiles p \
         JOIN users up ON up.id = p.uploaded_by \
         LEFT JOIN users de ON de.id = p.decided_by AND de.tenant_id = p.tenant_id \
         WHERE p.tenant_id = $1 AND p.board_id = $2 ORDER BY p.seq DESC LIMIT {LIST_LIMIT}",
        stale_sql()
    ))
    .bind(scope.tenant_id())
    .bind(board)
    .fetch_all(pool)
    .await?;
    let now = reported_level(pool, scope, board).await?;
    rows.iter()
        .map(|row| {
            let body: Vec<u8> = row.get("body");
            let parsed = parse(&body)?;
            Ok(ProfileView {
                id: row.get("id"),
                seq: row.get("seq"),
                status: row.get("status"),
                expires: nxmdm::time::format_minutes(parsed.expires),
                run_out: parsed.expires <= now_minutes(),
                lines: in_words(&parsed, now),
                sha256: hex(&Sha256::digest(&body)),
                uploaded_by: row.get("uploaded_by"),
                uploader: row.get("uploader"),
                uploaded_at: row.get("uploaded_at"),
                decider: row.get("decider"),
                decided_at: row.get("decided_at"),
                refusal_reason: row.get("refusal_reason"),
                withdrawn_at: row.get("withdrawn_at"),
                fetched_at: row.get("fetched_at"),
            })
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub at: String,
    pub outcome: String,
}

/// The times a board's report changed, newest first.
pub async fn history(
    pool: &PgPool,
    scope: TenantScope,
    board: Uuid,
) -> Result<Vec<Change>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "SELECT created_at::text AS at, outcome FROM mdm_report_history \
         WHERE tenant_id = $1 AND board_id = $2 ORDER BY id DESC LIMIT {LIST_LIMIT}"
    ))
    .bind(scope.tenant_id())
    .bind(board)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| Change {
            at: row.get("at"),
            outcome: row.get("outcome"),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = "nxmdm 2\ndevice ward3-bed2\nseq 5\nexpires 2027-01-24T12:00Z\n\
        startup keep door # harmless\nlock on\ncommand 1 run-app door\ncommand 2 reboot\nend\n";

    #[test]
    fn the_approver_sees_what_the_device_would_do() {
        let lines = in_words(&profile::parse(PROFILE).unwrap(), None);
        let careful: Vec<_> = lines.iter().filter(|l| l.careful).collect();
        assert_eq!(careful.len(), 2, "{lines:?}");
        assert!(careful[0].text.starts_with("LOCKS"));
        assert!(careful[1].text.starts_with("RESTARTS"));
        assert!(lines.iter().all(|line| !line.text.contains("harmless")));
    }

    fn bluetooth(lines: &str, now: Option<Level>) -> Vec<(bool, String)> {
        let text = PROFILE.split("startup").next().unwrap().to_owned() + lines + "end\n";
        in_words(&profile::parse(&text).unwrap(), now)
            .into_iter()
            .map(|line| (line.careful, line.text))
            .collect()
    }

    #[test]
    fn bluetooth_is_read_in_plain_words() {
        let line = |careful, text: &str| (careful, text.to_owned());
        assert_eq!(
            bluetooth(
                "bluetooth on\nbluetooth level high\nbluetooth allow aa:bb:cc:dd:ee:ff\n\
                 bluetooth allow c4:11:22:33:44:55 random\n",
                Some(Level::High)
            ),
            [
                line(false, "Switches Bluetooth on, security level high"),
                line(false, "Staff may pair the sensor aa:bb:cc:dd:ee:ff"),
                line(
                    false,
                    "Staff may pair the sensor c4:11:22:33:44:55 (random address)"
                ),
            ]
        );
        assert_eq!(
            bluetooth("bluetooth off\n", Some(Level::High)),
            [
                line(
                    true,
                    "Switches Bluetooth off, security level standard: sensors are disconnected"
                ),
                line(
                    true,
                    "LOWERS the Bluetooth security level from high to standard"
                ),
                line(false, "Lists no sensor"),
            ]
        );
        let basic = line(
            true,
            "Level basic: staff may pair the listed sensors without a six-digit check",
        );
        for now in [None, Some(Level::Basic)] {
            let lines = bluetooth("bluetooth on\nbluetooth level basic\n", now);
            assert_eq!(lines[1], basic);
            assert!(lines.iter().all(|(_, text)| !text.contains("LOWERS")));
        }
        assert_eq!(
            bluetooth("bluetooth unmanaged\n", Some(Level::High)),
            [line(
                true,
                "Ends the Bluetooth policy of this device: Bluetooth goes off, and an Admin \
                 decides at the device"
            )]
        );
    }

    #[test]
    fn a_report_shows_the_bluetooth_policy() {
        let text = |line: &str| {
            format!(
                "nxmdm-report 2\ndevice ward3-bed2\nos 1.0\nprofile-seq 5\n\
                 last-command 0\nlock off\n{line}startup none\ncompliant yes\nend\n"
            )
        };
        let view = |line: &str| {
            ReportView::read(&text(line), String::new(), Some("ward3-bed2")).expect(line)
        };
        assert!(view("").notes.is_empty());
        assert_eq!(
            view("bluetooth on high listed 2\n").notes,
            ["Bluetooth is on, security level high, 2 sensors listed"]
        );
        assert_eq!(
            view("bluetooth damaged\n").notes,
            ["The Bluetooth policy on the device cannot be read; nothing uses the radio"]
        );
        let history = |line: &str| crate::mdm::outcome(&nxmdm::report::parse(&text(line)).unwrap());
        assert_eq!(history(""), "seq 5; lock off; compliant yes");
        assert_eq!(
            history("bluetooth on high listed 2\n"),
            "seq 5; lock off; compliant yes; bluetooth on high listed 2"
        );
    }

    #[test]
    fn upload_text_survives_a_browser() {
        let text = write_upload(PROFILE.as_bytes(), b"sig").unwrap();
        let pasted = format!("  {}", text.replace('\n', "\r\n"));
        let parcel = read_upload(&pasted).unwrap();
        assert_eq!(
            sync::unpack(&parcel),
            Some((PROFILE.as_bytes(), &b"sig"[..]))
        );
        assert!(read_upload(PROFILE).is_none());
        // The same bytes as `test_the_upload_text` in tests/python/test_nxmdm.py.
        assert_eq!(
            write_upload(b"nxmdm 2\n", b"sig").unwrap(),
            "-----BEGIN NXMDM PROFILE-----\nTlhNUDAwMDEIAAAAAwAAAG54bWRtIDIKc2ln\n\
             -----END NXMDM PROFILE-----\n"
        );
    }
}
