//! Zero-trust client grants carried in the v2 trust bundle (2026-12-01;
//! spec `docs/superpowers/specs/2026-12-01-zt-policy-from-trust-bundle-design.md`,
//! "Resolved after builder review"; migration 0022).  SOC 2 CC6.1 / CC6.3 /
//! CC8.1, ISO 27001 A.5.15 / A.5.18, HIPAA 164.308(a)(4), NIST SP 800-207:
//! certsvc decides which client may reach which board listener, the board
//! enforces what certsvc signed and nothing more.
//!
//! A client is a WORKSTATION certificate of one tenant and group.  The wire
//! entry is `fp = sha256(certificate DER)`, the scope mask (bits from
//! [`crate::zt_scopes::SCOPES`] only) and `client_id` = the `zt_clients` row
//! id (a u32; the table refuses larger ids).
//!
//! Grant, scope change and revoke are two-person: a hospital admin files a
//! `zt_client_requests` row and an active hospital approver who is neither
//! the requester nor related to them over invites
//! (`users::inviter_related`, gate I6) applies it — the rules, roles, TTL
//! (`issuance::PENDING_REQUEST_TTL_DAYS`) and eligibility pre-check
//! (`users::has_independent_approver`) of policy requests, not a second
//! scheme.  The requester may withdraw; disabling or removing the requester
//! cancels (`user_requests::cancel_requests_of`).
//!
//! A renewal of a granted certificate needs no approval: the scope does not
//! change, the grant moves to the successor's fingerprint
//! ([`carry_on_renewal`], called by issuance inside the renewal
//! transaction), the predecessor's fingerprint joins `zt_revoked_fps`, and a
//! `zt_client.renew_carry` row lands on the tenant chain.
//!
//! Lock order (audit.rs): the tenant `policies` row, then the request row,
//! then `certificates`, then `zt_clients`, then `bundle_groups`
//! (`scheduler::enqueue_dirty`), then the audit head.

use std::{collections::BTreeSet, fmt};

use nxcert_bundle::ClientIn;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::model::TenantScope;

/// Every bit any scope in the shared table may set.
pub fn known_scope_bits() -> u64 {
    crate::zt_scopes::SCOPES
        .iter()
        .fold(0, |mask, (_, bit, _)| mask | bit)
}

/// A requested mask: non-zero, every bit a known scope, storable as bigint.
pub fn validate_scope_mask(mask: u64) -> Result<i64, ZtError> {
    if mask == 0 {
        return Err(ZtError::InvalidInput);
    }
    let unknown = mask & !known_scope_bits();
    if unknown != 0 {
        return Err(ZtError::UnknownScope(unknown));
    }
    i64::try_from(mask).map_err(|_| ZtError::UnknownScope(mask))
}

/// Scope names (as in `zt_scopes.json`, case-insensitive) to a mask.
pub fn mask_from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<u64, ZtError> {
    let mut mask = 0;
    for name in names {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let bit = crate::zt_scopes::SCOPES
            .iter()
            .find(|(known, _, _)| known.eq_ignore_ascii_case(name))
            .map(|(_, bit, _)| *bit)
            .ok_or(ZtError::UnknownScopeName)?;
        mask |= bit;
    }
    Ok(mask)
}

/// Scope names of a mask (unknown bits are shown as hex).
pub fn names_of(mask: u64) -> Vec<String> {
    let mut names = crate::zt_scopes::SCOPES
        .iter()
        .filter(|(_, bit, _)| mask & bit != 0)
        .map(|(name, _, _)| (*name).to_owned())
        .collect::<Vec<_>>();
    let unknown = mask & !known_scope_bits();
    if unknown != 0 {
        names.push(format!("{unknown:#x}"));
    }
    names
}

/// Scope names of a stored (bigint) mask; a negative value cannot be a
/// mask and reads as no scope.
fn names_of_stored(mask: i64) -> Vec<String> {
    u64::try_from(mask).map(names_of).unwrap_or_default()
}

/// The client fingerprint: sha256 of the certificate DER.
pub fn fingerprint(certificate_der: &[u8]) -> [u8; 32] {
    Sha256::digest(certificate_der).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug)]
pub enum ZtError {
    Forbidden,
    NotIndependent,
    NotFound,
    /// Not pending any more, a request for the same target is pending, the
    /// certificate already has a grant, or the client is revoked.
    Conflict,
    NoEligibleApprover,
    Expired,
    RequesterInactive,
    InvalidInput,
    /// Bits not in `zt_scopes::SCOPES`.
    UnknownScope(u64),
    UnknownScopeName,
    /// Only an issued, unexpired workstation certificate can be a client.
    NotAClientCertificate,
    /// The fingerprint is already revoked in this group.
    FingerprintRevoked,
    /// `client_id` would not fit the wire's u32.
    ClientIdExhausted,
    Database,
}

impl From<sqlx::Error> for ZtError {
    fn from(error: sqlx::Error) -> Self {
        if let Some(database) = error.as_database_error() {
            match database.code().as_deref() {
                // unique_violation: a pending request for the same target,
                // or a second grant of one certificate / fingerprint.
                Some("23505") => return Self::Conflict,
                // check_violation on the id bound (u32) or a final state.
                Some("23514") => {
                    if database.message().contains("zt_clients_id_check") {
                        return Self::ClientIdExhausted;
                    }
                    return Self::Conflict;
                }
                _ => {}
            }
        }
        Self::Database
    }
}

impl From<crate::audit::AuditError> for ZtError {
    fn from(_: crate::audit::AuditError) -> Self {
        Self::Database
    }
}

impl fmt::Display for ZtError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden => {
                formatter.write_str("actor is not authorized for this client change")
            }
            Self::NotIndependent => {
                formatter.write_str("the approver and the requester are not independent")
            }
            Self::NotFound => formatter.write_str("client, certificate or request not found"),
            Self::Conflict => formatter.write_str("conflicting client state or pending request"),
            Self::NoEligibleApprover => {
                formatter.write_str("the change needs a second person and none is eligible")
            }
            Self::Expired => formatter.write_str("the client request expired"),
            Self::RequesterInactive => {
                formatter.write_str("the requester's account is deactivated")
            }
            Self::InvalidInput => formatter.write_str("client request fields are invalid"),
            Self::UnknownScope(bits) => write!(formatter, "unknown scope bits {bits:#x}"),
            Self::UnknownScopeName => formatter.write_str("unknown scope name"),
            Self::NotAClientCertificate => formatter
                .write_str("only an issued, unexpired workstation certificate can be a client"),
            Self::FingerprintRevoked => {
                formatter.write_str("this certificate's fingerprint is revoked in its group")
            }
            Self::ClientIdExhausted => formatter.write_str("client ids are exhausted (u32)"),
            Self::Database => formatter.write_str("database operation failed"),
        }
    }
}

impl std::error::Error for ZtError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZtRequestKind {
    Grant,
    Scope,
    Revoke,
}

impl ZtRequestKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grant => "grant",
            Self::Scope => "scope",
            Self::Revoke => "revoke",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "grant" => Some(Self::Grant),
            "scope" => Some(Self::Scope),
            "revoke" => Some(Self::Revoke),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZtDecision {
    Approve,
    Refuse,
    Withdraw,
}

impl ZtDecision {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "approve" => Some(Self::Approve),
            "refuse" => Some(Self::Refuse),
            "withdraw" => Some(Self::Withdraw),
            _ => None,
        }
    }
}

async fn require_user(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> Result<(), ZtError> {
    let ok = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM users \
                WHERE tenant_id = $1 AND id = $2 AND role = $3 AND is_active)",
    )
    .bind(tenant_id)
    .bind(user_id)
    .bind(role)
    .fetch_one(&mut *connection)
    .await?;
    if ok {
        Ok(())
    } else {
        Err(ZtError::Forbidden)
    }
}

/// Lock order step 1: the tenant's policy row (serialises with every other
/// request decision of the tenant).
async fn lock_tenant(connection: &mut PgConnection, tenant_id: Uuid) -> Result<(), ZtError> {
    sqlx::query("SELECT 1 FROM policies WHERE tenant_id = $1 FOR UPDATE")
        .bind(tenant_id)
        .fetch_optional(&mut *connection)
        .await?
        .ok_or(ZtError::NotFound)?;
    Ok(())
}

async fn audit(
    connection: &mut PgConnection,
    scope: TenantScope,
    actor: &str,
    action: &str,
    outcome: &str,
    details: &serde_json::Value,
) -> Result<(), ZtError> {
    crate::audit::record_with_details(connection, scope, actor, action, None, outcome, details)
        .await?;
    Ok(())
}

/// Marks the tenant's pending client requests past the TTL `expired`, with
/// one `zt_client.request_expired` row each.
async fn expire_stale(connection: &mut PgConnection, scope: TenantScope) -> Result<(), ZtError> {
    let expired = sqlx::query_as::<_, (Uuid, String)>(&format!(
        "UPDATE zt_client_requests r SET status = 'expired', decided_at = now() \
         WHERE r.tenant_id = $1 AND r.status = 'pending' AND NOT {} \
         RETURNING r.id, r.request_kind",
        crate::issuance::pending_live_sql("r")
    ))
    .bind(scope.tenant_id())
    .fetch_all(&mut *connection)
    .await?;
    for (request_id, kind) in expired {
        audit(
            connection,
            scope,
            "system:request-expiry",
            "zt_client.request_expired",
            "expired",
            &serde_json::json!({
                "zt_request_id": request_id,
                "request_kind": kind,
                "ttl_days": crate::issuance::PENDING_REQUEST_TTL_DAYS,
            }),
        )
        .await?;
    }
    Ok(())
}

/// What a request names.
#[derive(Debug, Clone, Copy)]
enum Target {
    Certificate(Uuid),
    Client(u32),
}

async fn file_request(
    pool: &PgPool,
    scope: TenantScope,
    requester: Uuid,
    kind: ZtRequestKind,
    target: Target,
    scope_mask: Option<u64>,
) -> Result<Uuid, ZtError> {
    // Unknown bits are refused before anything is stored.
    let stored_mask = scope_mask.map(validate_scope_mask).transpose()?;
    let tenant_id = scope.tenant_id();
    let mut transaction = pool.begin().await?;
    lock_tenant(&mut transaction, tenant_id).await?;
    require_user(&mut transaction, tenant_id, requester, "hospital_admin").await?;
    expire_stale(&mut transaction, scope).await?;
    let (certificate_id, client_id) = match target {
        Target::Certificate(certificate_id) => {
            let row = sqlx::query(
                "SELECT kind, status, not_after > now() AS live FROM certificates \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(certificate_id)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(ZtError::NotFound)?;
            if row.get::<String, _>("kind") != "workstation"
                || row.get::<String, _>("status") != "issued"
                || !row.get::<bool, _>("live")
            {
                return Err(ZtError::NotAClientCertificate);
            }
            let granted = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM zt_clients \
                 WHERE tenant_id = $1 AND certificate_id = $2 AND state = 'active')",
            )
            .bind(tenant_id)
            .bind(certificate_id)
            .fetch_one(&mut *transaction)
            .await?;
            if granted {
                return Err(ZtError::Conflict);
            }
            (Some(certificate_id), None)
        }
        Target::Client(client_id) => {
            let state = sqlx::query_scalar::<_, String>(
                "SELECT state FROM zt_clients WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(i64::from(client_id))
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or(ZtError::NotFound)?;
            if state != "active" {
                return Err(ZtError::Conflict);
            }
            (None, Some(i64::from(client_id)))
        }
    };
    if !crate::users::has_independent_approver(&mut transaction, tenant_id, requester).await? {
        // Keep any expiry rows even though the request is refused.
        transaction.commit().await?;
        return Err(ZtError::NoEligibleApprover);
    }
    let request_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO zt_client_requests \
         (id, tenant_id, request_kind, requested_by, certificate_id, client_id, scope_mask) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(request_id)
    .bind(tenant_id)
    .bind(kind.as_str())
    .bind(requester)
    .bind(certificate_id)
    .bind(client_id)
    .bind(stored_mask)
    .execute(&mut *transaction)
    .await?;
    audit(
        &mut transaction,
        scope,
        &format!("user:{requester}"),
        &format!("zt_client.{}_requested", kind.as_str()),
        "pending",
        &serde_json::json!({
            "zt_request_id": request_id,
            "certificate_id": certificate_id,
            "client_id": client_id,
            "scopes": scope_mask.map(names_of),
        }),
    )
    .await?;
    transaction.commit().await?;
    Ok(request_id)
}

/// An admin asks to grant `certificate_id` (an issued workstation
/// certificate) the scopes in `scope_mask`.  Applied only by a second,
/// independent approver ([`decide`]).
pub async fn request_grant(
    pool: &PgPool,
    scope: TenantScope,
    requester: Uuid,
    certificate_id: Uuid,
    scope_mask: u64,
) -> Result<Uuid, ZtError> {
    file_request(
        pool,
        scope,
        requester,
        ZtRequestKind::Grant,
        Target::Certificate(certificate_id),
        Some(scope_mask),
    )
    .await
}

/// An admin asks to replace an active client's scope mask.
pub async fn request_scope_change(
    pool: &PgPool,
    scope: TenantScope,
    requester: Uuid,
    client_id: u32,
    scope_mask: u64,
) -> Result<Uuid, ZtError> {
    file_request(
        pool,
        scope,
        requester,
        ZtRequestKind::Scope,
        Target::Client(client_id),
        Some(scope_mask),
    )
    .await
}

/// An admin asks to revoke an active client.
pub async fn request_revoke(
    pool: &PgPool,
    scope: TenantScope,
    requester: Uuid,
    client_id: u32,
) -> Result<Uuid, ZtError> {
    file_request(
        pool,
        scope,
        requester,
        ZtRequestKind::Revoke,
        Target::Client(client_id),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn history(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    client_id: i64,
    event: &str,
    group_id: Uuid,
    certificate_id: Uuid,
    fingerprint: &[u8],
    scope_mask: i64,
    request_id: Option<Uuid>,
    actor: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO zt_client_history \
         (tenant_id, client_id, event, group_id, certificate_id, fingerprint, scope_mask, \
          request_id, actor) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(tenant_id)
    .bind(client_id)
    .bind(event)
    .bind(group_id)
    .bind(certificate_id)
    .bind(fingerprint)
    .bind(scope_mask)
    .bind(request_id)
    .bind(actor)
    .execute(connection)
    .await
    .map(|_| ())
}

/// Approves, refuses or withdraws pending client request `request_id`.
/// Approve and refuse: an active hospital approver other than the
/// requester; approval also requires independence from the requester and
/// an active requester, and re-validates the target and the scope bits.
/// Withdraw: the requesting admin.  Every outcome is audited.
pub async fn decide(
    pool: &PgPool,
    scope: TenantScope,
    actor_id: Uuid,
    request_id: Uuid,
    decision: ZtDecision,
    reason: Option<&str>,
) -> Result<&'static str, ZtError> {
    let tenant_id = scope.tenant_id();
    let actor = format!("user:{actor_id}");
    let reason = match decision {
        ZtDecision::Refuse => {
            let reason = reason.unwrap_or_default().trim();
            if reason.is_empty() || reason.len() > 256 || reason.chars().any(char::is_control) {
                return Err(ZtError::InvalidInput);
            }
            Some(reason.to_owned())
        }
        _ => None,
    };
    let role = match decision {
        ZtDecision::Withdraw => "hospital_admin",
        _ => "hospital_approver",
    };
    let mut transaction = pool.begin().await?;
    lock_tenant(&mut transaction, tenant_id).await?;
    require_user(&mut transaction, tenant_id, actor_id, role).await?;
    let row = sqlx::query(&format!(
        "SELECT r.request_kind, r.requested_by, r.status, r.certificate_id, r.client_id, \
                r.scope_mask, {} AS live \
         FROM zt_client_requests r WHERE r.tenant_id = $1 AND r.id = $2 FOR UPDATE",
        crate::issuance::pending_live_sql("r")
    ))
    .bind(tenant_id)
    .bind(request_id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(ZtError::NotFound)?;
    if row.get::<String, _>("status") != "pending" {
        return Err(ZtError::Conflict);
    }
    let kind =
        ZtRequestKind::parse(&row.get::<String, _>("request_kind")).ok_or(ZtError::InvalidInput)?;
    let requested_by = row.get::<Uuid, _>("requested_by");
    let own = requested_by == actor_id;
    if own != (decision == ZtDecision::Withdraw) {
        return Err(ZtError::Forbidden);
    }
    // Expiry first (fix round 1): an expired request reports Expired to
    // anyone, related or not.
    if !row.get::<bool, _>("live") {
        expire_stale(&mut transaction, scope).await?;
        transaction.commit().await?;
        return Err(ZtError::Expired);
    }
    if decision == ZtDecision::Approve
        && crate::users::inviter_related(&mut transaction, actor_id, requested_by).await?
    {
        return Err(ZtError::NotIndependent);
    }
    let certificate_id = row.get::<Option<Uuid>, _>("certificate_id");
    let mut client_id = row.get::<Option<i64>, _>("client_id");
    let stored_mask = row.get::<Option<i64>, _>("scope_mask");
    let mut details = serde_json::json!({
        "zt_request_id": request_id,
        "request_kind": kind.as_str(),
        "requested_by": requested_by,
        "certificate_id": certificate_id,
        "client_id": client_id,
        "scopes": stored_mask.map(names_of_stored),
    });
    let mut applied_group = None;
    if decision == ZtDecision::Approve {
        let requester_active = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM users WHERE tenant_id = $1 AND id = $2 AND is_active)",
        )
        .bind(tenant_id)
        .bind(requested_by)
        .fetch_one(&mut *transaction)
        .await?;
        if !requester_active {
            return Err(ZtError::RequesterInactive);
        }
        if let Some(mask) = stored_mask {
            // Re-checked at execution: the stored bits are still known.
            validate_scope_mask(u64::try_from(mask).map_err(|_| ZtError::InvalidInput)?)?;
        }
        let (group_id, id, fp) = match kind {
            ZtRequestKind::Grant => {
                let mask = stored_mask.ok_or(ZtError::InvalidInput)?;
                let certificate_id = certificate_id.ok_or(ZtError::InvalidInput)?;
                apply_grant(
                    &mut transaction,
                    tenant_id,
                    certificate_id,
                    mask,
                    request_id,
                    &actor,
                )
                .await?
            }
            ZtRequestKind::Scope => {
                let mask = stored_mask.ok_or(ZtError::InvalidInput)?;
                let id = client_id.ok_or(ZtError::InvalidInput)?;
                apply_scope(&mut transaction, tenant_id, id, mask, request_id, &actor).await?
            }
            ZtRequestKind::Revoke => {
                let id = client_id.ok_or(ZtError::InvalidInput)?;
                apply_revoke(&mut transaction, tenant_id, id, request_id, &actor).await?
            }
        };
        client_id = Some(id);
        details["client_id"] = serde_json::Value::from(id);
        details["group_id"] = serde_json::Value::from(group_id.to_string());
        details["fingerprint"] = serde_json::Value::from(hex(&fp));
        applied_group = Some(group_id);
    }
    if let Some(reason) = &reason {
        details["reason"] = serde_json::Value::from(reason.clone());
    }
    let (status, action) = match decision {
        ZtDecision::Approve => ("applied", format!("zt_client.{}", kind.as_str())),
        ZtDecision::Refuse => ("refused", "zt_client.request_refused".to_owned()),
        ZtDecision::Withdraw => ("withdrawn", "zt_client.request_withdrawn".to_owned()),
    };
    let changed = sqlx::query(
        "UPDATE zt_client_requests SET status = $3, decided_by = $4, refusal_reason = $5, \
                client_id = $6, decided_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'pending'",
    )
    .bind(tenant_id)
    .bind(request_id)
    .bind(status)
    .bind(actor_id)
    .bind(reason.as_deref())
    .bind(client_id)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(ZtError::Conflict);
    }
    if let Some(group_id) = applied_group {
        crate::scheduler::enqueue_dirty(&mut transaction, tenant_id, group_id).await?;
    }
    audit(&mut transaction, scope, &actor, &action, status, &details).await?;
    transaction.commit().await?;
    Ok(status)
}

async fn apply_grant(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    certificate_id: Uuid,
    mask: i64,
    request_id: Uuid,
    actor: &str,
) -> Result<(Uuid, i64, [u8; 32]), ZtError> {
    let row = sqlx::query(
        "SELECT group_id, kind, status, not_after > now() AS live, certificate_der \
         FROM certificates WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(certificate_id)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(ZtError::NotFound)?;
    if row.get::<String, _>("kind") != "workstation"
        || row.get::<String, _>("status") != "issued"
        || !row.get::<bool, _>("live")
    {
        return Err(ZtError::NotAClientCertificate);
    }
    let group_id = row.get::<Uuid, _>("group_id");
    let fp = fingerprint(&row.get::<Vec<u8>, _>("certificate_der"));
    let revoked = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM zt_revoked_fps \
         WHERE tenant_id = $1 AND group_id = $2 AND fingerprint = $3)",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(fp.as_slice())
    .fetch_one(&mut *connection)
    .await?;
    if revoked {
        return Err(ZtError::FingerprintRevoked);
    }
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO zt_clients (tenant_id, group_id, certificate_id, fingerprint, scope_mask) \
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(certificate_id)
    .bind(fp.as_slice())
    .bind(mask)
    .fetch_one(&mut *connection)
    .await?;
    u32::try_from(id).map_err(|_| ZtError::ClientIdExhausted)?;
    history(
        connection,
        tenant_id,
        id,
        "grant",
        group_id,
        certificate_id,
        &fp,
        mask,
        Some(request_id),
        actor,
    )
    .await?;
    Ok((group_id, id, fp))
}

async fn lock_active_client(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    client_id: i64,
) -> Result<(Uuid, Uuid, Vec<u8>, i64), ZtError> {
    let row = sqlx::query(
        "SELECT group_id, certificate_id, fingerprint, scope_mask, state FROM zt_clients \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(client_id)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(ZtError::NotFound)?;
    if row.get::<String, _>("state") != "active" {
        return Err(ZtError::Conflict);
    }
    Ok((
        row.get("group_id"),
        row.get("certificate_id"),
        row.get("fingerprint"),
        row.get("scope_mask"),
    ))
}

fn fp_array(bytes: &[u8]) -> Result<[u8; 32], ZtError> {
    bytes.try_into().map_err(|_| ZtError::InvalidInput)
}

async fn apply_scope(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    client_id: i64,
    mask: i64,
    request_id: Uuid,
    actor: &str,
) -> Result<(Uuid, i64, [u8; 32]), ZtError> {
    let (group_id, certificate_id, fp, _) =
        lock_active_client(connection, tenant_id, client_id).await?;
    sqlx::query(
        "UPDATE zt_clients SET scope_mask = $3, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(client_id)
    .bind(mask)
    .execute(&mut *connection)
    .await?;
    history(
        connection,
        tenant_id,
        client_id,
        "scope",
        group_id,
        certificate_id,
        &fp,
        mask,
        Some(request_id),
        actor,
    )
    .await?;
    Ok((group_id, client_id, fp_array(&fp)?))
}

async fn apply_revoke(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    client_id: i64,
    request_id: Uuid,
    actor: &str,
) -> Result<(Uuid, i64, [u8; 32]), ZtError> {
    let (group_id, certificate_id, fp, mask) =
        lock_active_client(connection, tenant_id, client_id).await?;
    sqlx::query(
        "UPDATE zt_clients SET state = 'revoked', revoked_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(client_id)
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        "INSERT INTO zt_revoked_fps \
         (tenant_id, group_id, fingerprint, client_id, certificate_id, reason) \
         VALUES ($1, $2, $3, $4, $5, 'revoke') ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(&fp)
    .bind(client_id)
    .bind(certificate_id)
    .execute(&mut *connection)
    .await?;
    history(
        connection,
        tenant_id,
        client_id,
        "revoke",
        group_id,
        certificate_id,
        &fp,
        mask,
        Some(request_id),
        actor,
    )
    .await?;
    Ok((group_id, client_id, fp_array(&fp)?))
}

/// One grant moved by a renewal; the caller audits it after its group
/// locks ([`audit_carries`]).
#[derive(Debug, Clone)]
pub struct Carry {
    pub client_id: i64,
    pub old_group_id: Uuid,
    pub new_group_id: Uuid,
    pub old_fingerprint: [u8; 32],
    pub new_fingerprint: [u8; 32],
    pub scope_mask: i64,
}

/// Renewal hook (issuance, inside the renewal transaction, after the
/// successor certificate row exists): every ACTIVE grant of `predecessor`
/// moves to `successor` with its scope unchanged; the predecessor's
/// fingerprint goes to `zt_revoked_fps`.  No approval: the scope does not
/// change, and the predecessor was already approved.  The caller enqueues
/// the groups and then writes [`audit_carries`].
pub(crate) async fn carry_on_renewal(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    predecessor: Uuid,
    successor: Uuid,
    successor_group: Uuid,
    successor_der: &[u8],
) -> Result<Vec<Carry>, sqlx::Error> {
    let new_fp = fingerprint(successor_der);
    let rows = sqlx::query(
        "SELECT id, group_id, fingerprint, scope_mask FROM zt_clients \
         WHERE tenant_id = $1 AND certificate_id = $2 AND state = 'active' \
         ORDER BY id FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(predecessor)
    .fetch_all(&mut *connection)
    .await?;
    let mut carries = Vec::with_capacity(rows.len());
    for row in rows {
        let client_id = row.get::<i64, _>("id");
        let old_group_id = row.get::<Uuid, _>("group_id");
        let old_fp = row.get::<Vec<u8>, _>("fingerprint");
        let scope_mask = row.get::<i64, _>("scope_mask");
        let Ok(old_fingerprint) = <[u8; 32]>::try_from(old_fp.as_slice()) else {
            return Err(sqlx::Error::Protocol(
                "stored client fingerprint is not 32 bytes".to_owned(),
            ));
        };
        sqlx::query(
            "UPDATE zt_clients SET certificate_id = $3, group_id = $4, fingerprint = $5, \
                    updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(client_id)
        .bind(successor)
        .bind(successor_group)
        .bind(new_fp.as_slice())
        .execute(&mut *connection)
        .await?;
        sqlx::query(
            "INSERT INTO zt_revoked_fps \
             (tenant_id, group_id, fingerprint, client_id, certificate_id, reason) \
             VALUES ($1, $2, $3, $4, $5, 'renew_carry') ON CONFLICT DO NOTHING",
        )
        .bind(tenant_id)
        .bind(old_group_id)
        .bind(old_fingerprint.as_slice())
        .bind(client_id)
        .bind(predecessor)
        .execute(&mut *connection)
        .await?;
        history(
            connection,
            tenant_id,
            client_id,
            "renew_carry",
            successor_group,
            successor,
            &new_fp,
            scope_mask,
            None,
            "system:renewal",
        )
        .await?;
        carries.push(Carry {
            client_id,
            old_group_id,
            new_group_id: successor_group,
            old_fingerprint,
            new_fingerprint: new_fp,
            scope_mask,
        });
    }
    Ok(carries)
}

/// The `zt_client.renew_carry` rows for [`carry_on_renewal`]'s result.
pub(crate) async fn audit_carries(
    connection: &mut PgConnection,
    scope: TenantScope,
    actor: &str,
    predecessor: Uuid,
    successor: Uuid,
    carries: &[Carry],
) -> Result<(), crate::audit::AuditError> {
    for carry in carries {
        crate::audit::record_with_details(
            &mut *connection,
            scope,
            actor,
            "zt_client.renew_carry",
            None,
            "ok",
            &serde_json::json!({
                "client_id": carry.client_id,
                "from_certificate_id": predecessor,
                "to_certificate_id": successor,
                "old_group_id": carry.old_group_id,
                "group_id": carry.new_group_id,
                "old_fingerprint": hex(&carry.old_fingerprint),
                "fingerprint": hex(&carry.new_fingerprint),
                "scopes": names_of_stored(carry.scope_mask),
            }),
        )
        .await?;
    }
    Ok(())
}

/// Days a revoked fingerprint is carried past the bundle lifetime after its
/// certificate expired (migration 0022 comment, README).
pub const REVOKED_FP_GRACE_DAYS: i32 = 7;

/// The client section of one group's next bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundlePolicy {
    pub clients: Vec<ClientIn>,
    pub revoked_fp: Vec<[u8; 32]>,
}

/// Reads the group's client section at `now`: active grants whose
/// certificate is issued and unexpired (an expired client simply drops
/// out), in client-id order; and every revoked fingerprint of the group —
/// `zt_revoked_fps` plus the fingerprint of any granted certificate that was
/// revoked as a certificate — sorted and de-duplicated.  A fingerprint that
/// is both revoked and listed stays revoked (revocation wins).  The caps are
/// the bundle builder's to enforce.
pub async fn bundle_policy(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    group_id: Uuid,
    now: OffsetDateTime,
    bundle_lifetime_days: i32,
) -> Result<BundlePolicy, sqlx::Error> {
    // Carry rule (migration 0022, fix round 1): a revoked fingerprint is
    // listed while its certificate's not_after > now - (bundle lifetime +
    // REVOKED_FP_GRACE_DAYS); after that every board with a set clock
    // refuses the leaf as cert-expired anyway.
    let revoked_rows = sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT r.fingerprint FROM zt_revoked_fps r JOIN certificates c \
           ON c.tenant_id = r.tenant_id AND c.id = r.certificate_id \
         WHERE r.tenant_id = $1 AND r.group_id = $2 \
           AND c.not_after > $3 - make_interval(days => $4) \
         UNION \
         SELECT z.fingerprint FROM zt_clients z JOIN certificates c \
           ON c.tenant_id = z.tenant_id AND c.id = z.certificate_id \
         WHERE z.tenant_id = $1 AND z.group_id = $2 AND c.status = 'revoked' \
           AND c.not_after > $3 - make_interval(days => $4)",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(now)
    .bind(bundle_lifetime_days.saturating_add(REVOKED_FP_GRACE_DAYS))
    .fetch_all(&mut *connection)
    .await?;
    let mut revoked = BTreeSet::new();
    for fp in revoked_rows {
        revoked
            .insert(<[u8; 32]>::try_from(fp.as_slice()).map_err(|_| {
                sqlx::Error::Protocol("revoked fingerprint is not 32 bytes".into())
            })?);
    }
    let client_rows = sqlx::query(
        "SELECT z.id, z.fingerprint, z.scope_mask FROM zt_clients z JOIN certificates c \
           ON c.tenant_id = z.tenant_id AND c.id = z.certificate_id \
         WHERE z.tenant_id = $1 AND z.group_id = $2 AND z.state = 'active' \
           AND c.status = 'issued' AND c.not_before <= $3 AND c.not_after > $3 \
         ORDER BY z.id",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(now)
    .fetch_all(&mut *connection)
    .await?;
    let mut clients = Vec::with_capacity(client_rows.len());
    for row in client_rows {
        let fp = <[u8; 32]>::try_from(row.get::<Vec<u8>, _>("fingerprint").as_slice())
            .map_err(|_| sqlx::Error::Protocol("client fingerprint is not 32 bytes".into()))?;
        if revoked.contains(&fp) {
            continue;
        }
        let client_id = u32::try_from(row.get::<i64, _>("id"))
            .map_err(|_| sqlx::Error::Protocol("client id exceeds u32".into()))?;
        let scope_mask = u64::try_from(row.get::<i64, _>("scope_mask"))
            .map_err(|_| sqlx::Error::Protocol("negative scope mask".into()))?;
        clients.push(ClientIn {
            fp,
            scope_mask,
            client_id,
        });
    }
    Ok(BundlePolicy {
        clients,
        revoked_fp: revoked.into_iter().collect(),
    })
}

/// A grant ended by revoking its CERTIFICATE (issuance revocation path,
/// fix round 1): the record is revoked like a zero-trust revoke.
#[derive(Debug, Clone)]
pub struct CertificateRevokedGrant {
    pub client_id: i64,
    pub group_id: Uuid,
    pub certificate_id: Uuid,
    pub fingerprint: Vec<u8>,
}

/// Issuance hook, inside the revocation transaction after the certificate
/// rows are updated and before the group locks: every ACTIVE grant of
/// `certificate_id` becomes revoked, its fingerprint joins zt_revoked_fps
/// (reason `certificate_revoked`) and a history row is written.  The
/// caller audits ([`audit_certificate_revocations`]) after the group locks.
pub(crate) async fn revoke_for_certificate(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    certificate_id: Uuid,
    request_id: Uuid,
    actor: &str,
) -> Result<Vec<CertificateRevokedGrant>, sqlx::Error> {
    let rows = sqlx::query(
        "UPDATE zt_clients SET state = 'revoked', revoked_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND certificate_id = $2 AND state = 'active' \
         RETURNING id, group_id, fingerprint, scope_mask",
    )
    .bind(tenant_id)
    .bind(certificate_id)
    .fetch_all(&mut *connection)
    .await?;
    let mut revoked = Vec::with_capacity(rows.len());
    for row in rows {
        let client_id = row.get::<i64, _>("id");
        let group_id = row.get::<Uuid, _>("group_id");
        let fingerprint = row.get::<Vec<u8>, _>("fingerprint");
        sqlx::query(
            "INSERT INTO zt_revoked_fps \
             (tenant_id, group_id, fingerprint, client_id, certificate_id, reason) \
             VALUES ($1, $2, $3, $4, $5, 'certificate_revoked') ON CONFLICT DO NOTHING",
        )
        .bind(tenant_id)
        .bind(group_id)
        .bind(&fingerprint)
        .bind(client_id)
        .bind(certificate_id)
        .execute(&mut *connection)
        .await?;
        history(
            connection,
            tenant_id,
            client_id,
            "certificate_revoked",
            group_id,
            certificate_id,
            &fingerprint,
            row.get::<i64, _>("scope_mask"),
            Some(request_id),
            actor,
        )
        .await?;
        revoked.push(CertificateRevokedGrant {
            client_id,
            group_id,
            certificate_id,
            fingerprint,
        });
    }
    Ok(revoked)
}

/// One `zt_client.revoke` row per grant [`revoke_for_certificate`] ended.
pub(crate) async fn audit_certificate_revocations(
    connection: &mut PgConnection,
    scope: TenantScope,
    actor: &str,
    request_id: Uuid,
    revoked: &[CertificateRevokedGrant],
) -> Result<(), crate::audit::AuditError> {
    for grant in revoked {
        crate::audit::record_with_details(
            &mut *connection,
            scope,
            actor,
            "zt_client.revoke",
            None,
            "revoked",
            &serde_json::json!({
                "client_id": grant.client_id,
                "group_id": grant.group_id,
                "certificate_id": grant.certificate_id,
                "fingerprint": hex(&grant.fingerprint),
                "cause": "certificate_revoked",
                "request_id": request_id,
            }),
        )
        .await?;
    }
    Ok(())
}

/// Scheduler sweep (fix round 1): marks dirty every group whose LATEST
/// bundle still lists an active client whose certificate has expired by
/// `now` (the bundle was issued before that certificate's not_after).  The
/// next tick rebuilds it without the client, so certsvc stops vouching for
/// an expired client within one scheduler interval; the board also refuses
/// the expired leaf itself (cert-expired) when its clock is set.
pub async fn enqueue_expired_clients(
    pool: &PgPool,
    now: OffsetDateTime,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE bundle_groups bg SET dirty = true, last_error = NULL, failure_count = 0, \
                next_attempt_at = '-infinity', updated_at = now() \
         FROM ( \
             SELECT DISTINCT z.tenant_id, z.group_id \
             FROM zt_clients z \
             JOIN tenants_visible t ON t.id = z.tenant_id \
             JOIN certificates c ON c.tenant_id = z.tenant_id AND c.id = z.certificate_id \
             JOIN LATERAL ( \
                 SELECT b.issued_at FROM bundles b \
                 WHERE b.tenant_id = z.tenant_id AND b.group_id = z.group_id \
                 ORDER BY b.seq DESC LIMIT 1 \
             ) latest ON TRUE \
             WHERE z.state = 'active' AND c.not_after <= $1 \
               AND latest.issued_at < c.not_after \
         ) due \
         WHERE bg.tenant_id = due.tenant_id AND bg.group_id = due.group_id AND NOT bg.dirty",
    )
    .bind(now)
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
}

/// A client record as the portal shows it.
#[derive(Debug, Clone, Serialize)]
pub struct ZtClientView {
    pub id: i64,
    pub group_id: Uuid,
    pub certificate_id: Uuid,
    pub certificate_serial: String,
    pub fingerprint: String,
    pub scope_mask: i64,
    pub scopes: Vec<String>,
    pub state: String,
    pub certificate_status: String,
    pub created_at: String,
}

impl ZtClientView {
    pub fn is_active(&self) -> bool {
        self.state == "active"
    }
}

/// The tenant's clients, newest first (at most 500).
pub async fn list_clients(
    pool: &PgPool,
    scope: TenantScope,
) -> Result<Vec<ZtClientView>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT z.id, z.group_id, z.certificate_id, c.serial, z.fingerprint, z.scope_mask, \
                z.state, c.status AS certificate_status, z.created_at::text AS created_at \
         FROM zt_clients z JOIN certificates c \
           ON c.tenant_id = z.tenant_id AND c.id = z.certificate_id \
         WHERE z.tenant_id = $1 ORDER BY z.id DESC LIMIT 500",
    )
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let mask = row.get::<i64, _>("scope_mask");
            ZtClientView {
                id: row.get("id"),
                group_id: row.get("group_id"),
                certificate_id: row.get("certificate_id"),
                certificate_serial: row.get("serial"),
                fingerprint: hex(&row.get::<Vec<u8>, _>("fingerprint")),
                scope_mask: mask,
                scopes: names_of_stored(mask),
                state: row.get("state"),
                certificate_status: row.get("certificate_status"),
                created_at: row.get("created_at"),
            }
        })
        .collect())
}

/// A client request as admins and approvers see it.
#[derive(Debug, Clone, Serialize)]
pub struct ZtRequestView {
    pub id: Uuid,
    pub request_kind: String,
    pub requested_by: Uuid,
    pub requester_email: Option<String>,
    /// As `policy::PolicyRequestView::status` (`expired` shown before the
    /// sweep marks it).
    pub status: String,
    pub certificate_id: Option<Uuid>,
    pub client_id: Option<i64>,
    pub scopes: Vec<String>,
    pub requested_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<Uuid>,
    pub refusal_reason: Option<String>,
}

impl ZtRequestView {
    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }

    pub fn target(&self) -> String {
        match (self.client_id, self.certificate_id) {
            (Some(client), _) => format!("client {client}"),
            (None, Some(certificate)) => format!("certificate {certificate}"),
            (None, None) => String::new(),
        }
    }
}

/// The tenant's client requests, newest first (at most 100).
pub async fn list_requests(
    pool: &PgPool,
    scope: TenantScope,
) -> Result<Vec<ZtRequestView>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "SELECT r.id, r.request_kind, r.requested_by, u.email AS requester_email, \
                CASE WHEN r.status = 'pending' AND NOT {live} THEN 'expired' \
                     ELSE r.status END AS status, \
                r.certificate_id, r.client_id, r.scope_mask, \
                r.requested_at::text AS requested_at, r.decided_at::text AS decided_at, \
                r.decided_by, r.refusal_reason \
         FROM zt_client_requests r \
         LEFT JOIN users u ON u.tenant_id = r.tenant_id AND u.id = r.requested_by \
         WHERE r.tenant_id = $1 ORDER BY r.requested_at DESC LIMIT 100",
        live = crate::issuance::pending_live_sql("r"),
    ))
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ZtRequestView {
            id: row.get("id"),
            request_kind: row.get("request_kind"),
            requested_by: row.get("requested_by"),
            requester_email: row.get("requester_email"),
            status: row.get("status"),
            certificate_id: row.get("certificate_id"),
            client_id: row.get("client_id"),
            scopes: row
                .get::<Option<i64>, _>("scope_mask")
                .map(names_of_stored)
                .unwrap_or_default(),
            requested_at: row.get("requested_at"),
            decided_at: row.get("decided_at"),
            decided_by: row.get("decided_by"),
            refusal_reason: row.get("refusal_reason"),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_scope_bits_are_refused() {
        assert!(matches!(validate_scope_mask(0), Err(ZtError::InvalidInput)));
        assert!(matches!(
            validate_scope_mask(1 << 40),
            Err(ZtError::UnknownScope(bits)) if bits == 1 << 40
        ));
        assert!(matches!(
            validate_scope_mask(1 << 63),
            Err(ZtError::UnknownScope(_))
        ));
        assert_eq!(validate_scope_mask(0x1 | 0x10000).unwrap(), 0x10001);
    }

    #[test]
    fn names_round_trip() {
        let mask = mask_from_names(["health", "FHIR_READ", " "]).unwrap();
        assert_eq!(mask, 0x10001);
        assert_eq!(names_of(mask), vec!["HEALTH", "FHIR_READ"]);
        assert!(matches!(
            mask_from_names(["nope"]),
            Err(ZtError::UnknownScopeName)
        ));
    }

    #[test]
    fn fingerprint_is_sha256_of_der() {
        assert_eq!(
            hex(&fingerprint(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
