use std::{collections::BTreeSet, fmt};

use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::model::TenantScope;

const MAX_VALIDITY_DAYS: i32 = 3650;
const MAX_BUNDLE_DAYS: i32 = 365;
const MAX_QUOTA: i32 = 100_000;
const RSA_SIZES: [i32; 3] = [2048, 3072, 4096];

#[derive(Debug, Clone, Deserialize)]
pub struct PolicyForm {
    #[serde(default)]
    pub csrf_token: String,
    pub issuing_ca: String,
    pub delivery_mode: String,
    pub board_validity_days: String,
    pub workstation_validity_days: String,
    pub recovery_validity_days: String,
    pub allowed_key_types: String,
    pub rsa_key_sizes: String,
    pub approval_mode: String,
    pub renewal_reminder_days: String,
    pub bundle_lifetime_days: String,
}

/// The hospital-owned policy fields (quotas and plan are operator-owned and
/// never part of it).  Serialised into `policy_requests` (migration 0012).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedPolicy {
    pub issuing_ca: String,
    pub delivery_mode: String,
    pub board_validity_days: i32,
    pub workstation_validity_days: i32,
    pub recovery_validity_days: i32,
    pub allowed_key_types: Vec<String>,
    pub rsa_key_sizes: Vec<i32>,
    pub approval_mode: String,
    pub renewal_reminder_days: i32,
    pub bundle_lifetime_days: i32,
}

impl ValidatedPolicy {
    /// The live policy's hospital-owned fields, lists sorted, so two
    /// snapshots compare equal exactly when the policy is the same.
    pub fn from_view(view: &PolicyView) -> Self {
        Self {
            issuing_ca: view.issuing_ca.clone(),
            delivery_mode: view.delivery_mode.clone(),
            board_validity_days: view.board_validity_days,
            workstation_validity_days: view.workstation_validity_days,
            recovery_validity_days: view.recovery_validity_days,
            allowed_key_types: view.allowed_key_types.clone(),
            rsa_key_sizes: view.rsa_key_sizes.clone(),
            approval_mode: view.approval_mode.clone(),
            renewal_reminder_days: view.renewal_reminder_days,
            bundle_lifetime_days: view.bundle_lifetime_days,
        }
        .normalized()
    }

    fn normalized(mut self) -> Self {
        self.allowed_key_types.sort();
        self.allowed_key_types.dedup();
        self.rsa_key_sizes.sort_unstable();
        self.rsa_key_sizes.dedup();
        self
    }

    fn to_form(&self) -> PolicyForm {
        PolicyForm {
            csrf_token: String::new(),
            issuing_ca: self.issuing_ca.clone(),
            delivery_mode: self.delivery_mode.clone(),
            board_validity_days: self.board_validity_days.to_string(),
            workstation_validity_days: self.workstation_validity_days.to_string(),
            recovery_validity_days: self.recovery_validity_days.to_string(),
            allowed_key_types: self.allowed_key_types.join(","),
            rsa_key_sizes: self
                .rsa_key_sizes
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(","),
            approval_mode: self.approval_mode.clone(),
            renewal_reminder_days: self.renewal_reminder_days.to_string(),
            bundle_lifetime_days: self.bundle_lifetime_days.to_string(),
        }
    }

    pub fn defaults() -> Self {
        Self {
            issuing_ca: "shared".to_owned(),
            delivery_mode: "both".to_owned(),
            board_validity_days: 90,
            workstation_validity_days: 365,
            recovery_validity_days: 730,
            allowed_key_types: vec!["p256".to_owned(), "rsa".to_owned()],
            rsa_key_sizes: RSA_SIZES.to_vec(),
            approval_mode: "all".to_owned(),
            renewal_reminder_days: 30,
            bundle_lifetime_days: 90,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PolicyError {
    pub field: &'static str,
    pub message: &'static str,
}

impl PolicyError {
    const fn new(field: &'static str, message: &'static str) -> Self {
        Self { field, message }
    }
}

fn number(
    value: &str,
    field: &'static str,
    minimum: i32,
    maximum: i32,
) -> Result<i32, PolicyError> {
    value
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|value| (minimum..=maximum).contains(value))
        .ok_or_else(|| PolicyError::new(field, "Enter a whole number within the permitted range."))
}

pub fn parse_quota(value: &str, field: &'static str) -> Result<i32, PolicyError> {
    number(value, field, 0, MAX_QUOTA)
}

fn list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl PolicyForm {
    pub fn validate(&self) -> Result<ValidatedPolicy, PolicyError> {
        if !matches!(self.issuing_ca.as_str(), "shared" | "sub-ca") {
            return Err(PolicyError::new(
                "issuing_ca",
                "Choose shared or sub-ca issuing CA.",
            ));
        }
        if !matches!(self.delivery_mode.as_str(), "online" | "offline" | "both") {
            return Err(PolicyError::new(
                "delivery_mode",
                "Choose online, offline, or both delivery modes.",
            ));
        }
        if !matches!(
            self.approval_mode.as_str(),
            "off" | "revoke+recovery" | "all"
        ) {
            return Err(PolicyError::new(
                "approval_mode",
                "Choose off, revoke+recovery, or all approval modes.",
            ));
        }
        let board_validity_days = number(
            &self.board_validity_days,
            "board_validity_days",
            1,
            MAX_VALIDITY_DAYS,
        )?;
        let workstation_validity_days = number(
            &self.workstation_validity_days,
            "workstation_validity_days",
            1,
            MAX_VALIDITY_DAYS,
        )?;
        let recovery_validity_days = number(
            &self.recovery_validity_days,
            "recovery_validity_days",
            1,
            MAX_VALIDITY_DAYS,
        )?;
        let bundle_lifetime_days = number(
            &self.bundle_lifetime_days,
            "bundle_lifetime_days",
            1,
            MAX_BUNDLE_DAYS,
        )?;
        let renewal_reminder_days = number(
            &self.renewal_reminder_days,
            "renewal_reminder_days",
            0,
            MAX_VALIDITY_DAYS,
        )?;
        if renewal_reminder_days >= board_validity_days
            || renewal_reminder_days >= workstation_validity_days
            || renewal_reminder_days >= recovery_validity_days
        {
            return Err(PolicyError::new(
                "renewal_reminder_days",
                "Reminder lead must be shorter than every certificate validity.",
            ));
        }
        let allowed_key_types = list(&self.allowed_key_types);
        if allowed_key_types.is_empty()
            || allowed_key_types
                .iter()
                .any(|kind| !matches!(kind.as_str(), "rsa" | "p256"))
        {
            return Err(PolicyError::new(
                "allowed_key_types",
                "Allowed key types are rsa and p256 only.",
            ));
        }
        let rsa_key_sizes = list(&self.rsa_key_sizes)
            .into_iter()
            .map(|bits| {
                bits.parse::<i32>()
                    .ok()
                    .filter(|bits| RSA_SIZES.contains(bits))
                    .ok_or_else(|| {
                        PolicyError::new("rsa_key_sizes", "RSA sizes are 2048, 3072, or 4096.")
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let allows_rsa = allowed_key_types.iter().any(|kind| kind == "rsa");
        if (allows_rsa && rsa_key_sizes.is_empty()) || (!allows_rsa && !rsa_key_sizes.is_empty()) {
            return Err(PolicyError::new(
                "rsa_key_sizes",
                "Provide RSA sizes exactly when the rsa key type is allowed.",
            ));
        }
        Ok(ValidatedPolicy {
            issuing_ca: self.issuing_ca.clone(),
            delivery_mode: self.delivery_mode.clone(),
            board_validity_days,
            workstation_validity_days,
            recovery_validity_days,
            allowed_key_types,
            rsa_key_sizes,
            approval_mode: self.approval_mode.clone(),
            renewal_reminder_days,
            bundle_lifetime_days,
        })
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PolicyView {
    pub tenant_id: Uuid,
    pub issuing_ca: String,
    pub delivery_mode: String,
    pub board_validity_days: i32,
    pub workstation_validity_days: i32,
    pub recovery_validity_days: i32,
    pub allowed_key_types: Vec<String>,
    pub rsa_key_sizes: Vec<i32>,
    pub board_quota: i32,
    pub workstation_quota: i32,
    pub approval_mode: String,
    pub renewal_reminder_days: i32,
    pub bundle_lifetime_days: i32,
}

impl PolicyView {
    pub fn form(&self, csrf_token: String) -> PolicyForm {
        PolicyForm {
            csrf_token,
            issuing_ca: self.issuing_ca.clone(),
            delivery_mode: self.delivery_mode.clone(),
            board_validity_days: self.board_validity_days.to_string(),
            workstation_validity_days: self.workstation_validity_days.to_string(),
            recovery_validity_days: self.recovery_validity_days.to_string(),
            allowed_key_types: self.allowed_key_types.join(","),
            rsa_key_sizes: self
                .rsa_key_sizes
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(","),
            approval_mode: self.approval_mode.clone(),
            renewal_reminder_days: self.renewal_reminder_days.to_string(),
            bundle_lifetime_days: self.bundle_lifetime_days.to_string(),
        }
    }
}

const POLICY_COLUMNS: &str = "tenant_id, issuing_ca, delivery_mode, board_validity_days, \
     workstation_validity_days, recovery_validity_days, allowed_key_types, rsa_key_sizes, \
     board_quota, workstation_quota, approval_mode, renewal_reminder_days, bundle_lifetime_days";

pub async fn load(pool: &PgPool, scope: TenantScope) -> Result<Option<PolicyView>, sqlx::Error> {
    sqlx::query_as::<_, PolicyView>(&format!(
        "SELECT {POLICY_COLUMNS} FROM policies WHERE tenant_id = $1"
    ))
    .bind(scope.tenant_id())
    .fetch_optional(pool)
    .await
}

pub async fn create(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    policy: &ValidatedPolicy,
    board_quota: i32,
    workstation_quota: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO policies \
         (tenant_id, issuing_ca, delivery_mode, board_validity_days, workstation_validity_days, \
          recovery_validity_days, allowed_key_types, rsa_key_sizes, board_quota, \
          workstation_quota, approval_mode, renewal_reminder_days, bundle_lifetime_days) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(tenant_id)
    .bind(&policy.issuing_ca)
    .bind(&policy.delivery_mode)
    .bind(policy.board_validity_days)
    .bind(policy.workstation_validity_days)
    .bind(policy.recovery_validity_days)
    .bind(&policy.allowed_key_types)
    .bind(&policy.rsa_key_sizes)
    .bind(board_quota)
    .bind(workstation_quota)
    .bind(&policy.approval_mode)
    .bind(policy.renewal_reminder_days)
    .bind(policy.bundle_lifetime_days)
    .execute(&mut *connection)
    .await?;
    crate::scheduler::enqueue_dirty(connection, tenant_id, tenant_id).await
}

/// Rank of `approval_mode`: a lower rank needs fewer approvals.
fn approval_rank(mode: &str) -> u8 {
    match mode {
        "off" => 0,
        "revoke+recovery" => 1,
        _ => 2,
    }
}

/// `(online, offline)` delivery allowed by `mode`.
fn delivery(mode: &str) -> (bool, bool) {
    match mode {
        "online" => (true, false),
        "offline" => (false, true),
        _ => (true, true),
    }
}

/// The fields of `proposed` that WEAKEN control compared with `current`
/// (whole-service review C1).  A change with any weakening field needs a
/// second person (`update` files a `policy_requests` row); a change with
/// none applies at once.
///
/// Weakening:
/// - `approval_mode` toward `off` (all > revoke+recovery > off);
/// - `issuing_ca`: any change (a different CA is a trust change, neither
///   stronger nor weaker, so it is never one person's decision);
/// - `delivery_mode`: allowing a channel that was not allowed (offline or
///   online -> both, online <-> offline);
/// - any certificate validity raised (board, workstation, recovery);
/// - `bundle_lifetime_days` raised (a bundle, and the revocation state it
///   carries, stays acceptable to boards for longer);
/// - `allowed_key_types` or `rsa_key_sizes` gaining an entry.
///
/// Not weakening (apply at once): the reverse of each of the above, and
/// `renewal_reminder_days` in either direction (an operational notice that
/// only writes a log line today, M11, not an access control).
///
/// Quotas and plan are not here: they are operator-owned
/// (`update_operator_plan_and_quotas`, audited), a hospital admin cannot
/// change them, and raising one lets nobody issue anything without the
/// tenant's own approval policy.
pub fn weakened_fields(current: &ValidatedPolicy, proposed: &ValidatedPolicy) -> Vec<&'static str> {
    // Exhaustive destructuring, no `..` (final-fix review m6): a policy field
    // added later is a compile error here until someone classifies it.
    let ValidatedPolicy {
        issuing_ca,
        delivery_mode,
        board_validity_days,
        workstation_validity_days,
        recovery_validity_days,
        allowed_key_types,
        rsa_key_sizes,
        approval_mode,
        // Not a control: an operational notice (see above).
        renewal_reminder_days: _,
        bundle_lifetime_days,
    } = proposed;
    let mut weakened = Vec::new();
    if approval_rank(approval_mode) < approval_rank(&current.approval_mode) {
        weakened.push("approval_mode");
    }
    if *issuing_ca != current.issuing_ca {
        weakened.push("issuing_ca");
    }
    let (now_online, now_offline) = delivery(&current.delivery_mode);
    let (online, offline) = delivery(delivery_mode);
    if (online && !now_online) || (offline && !now_offline) {
        weakened.push("delivery_mode");
    }
    if *board_validity_days > current.board_validity_days {
        weakened.push("board_validity_days");
    }
    if *workstation_validity_days > current.workstation_validity_days {
        weakened.push("workstation_validity_days");
    }
    if *recovery_validity_days > current.recovery_validity_days {
        weakened.push("recovery_validity_days");
    }
    if *bundle_lifetime_days > current.bundle_lifetime_days {
        weakened.push("bundle_lifetime_days");
    }
    if allowed_key_types
        .iter()
        .any(|kind| !current.allowed_key_types.contains(kind))
    {
        weakened.push("allowed_key_types");
    }
    if rsa_key_sizes
        .iter()
        .any(|bits| !current.rsa_key_sizes.contains(bits))
    {
        weakened.push("rsa_key_sizes");
    }
    weakened
}

/// `{field: {"from": .., "to": ..}}` for every field that differs.
fn changes(from: &ValidatedPolicy, to: &ValidatedPolicy) -> serde_json::Value {
    let from = serde_json::to_value(from).unwrap_or_default();
    let to = serde_json::to_value(to).unwrap_or_default();
    let mut changed = serde_json::Map::new();
    if let (Some(from), Some(to)) = (from.as_object(), to.as_object()) {
        for (field, value) in to {
            if from.get(field) != Some(value) {
                changed.insert(
                    field.clone(),
                    serde_json::json!({ "from": from.get(field), "to": value }),
                );
            }
        }
    }
    serde_json::Value::Object(changed)
}

/// What `update` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyUpdate {
    /// No weakening field: applied at once (`policy_updated`).
    Applied,
    /// At least one weakening field: filed for approval by another person
    /// (`policy_change_requested`); the live policy is unchanged.
    Pending {
        request_id: Uuid,
        weakened: Vec<&'static str>,
    },
}

#[derive(Debug)]
pub enum PolicyRequestError {
    Forbidden,
    /// The approver and the requester are not independent
    /// (`users::inviter_related`, gate I6).
    NotIndependent,
    NotFound,
    /// Not pending any more, or a second change while one is pending.
    Conflict,
    /// A weakening change is already waiting for a decision.
    PendingExists,
    /// The change needs a second person and the tenant has no active
    /// approver.
    NoEligibleApprover,
    /// Pending longer than `issuance::PENDING_REQUEST_TTL_DAYS`.
    Expired,
    /// The live policy changed since the request was filed: the approver
    /// would not approve the change that was shown.
    Stale,
    RequesterInactive,
    InvalidInput,
    Database,
}

impl From<sqlx::Error> for PolicyRequestError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

impl fmt::Display for PolicyRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Forbidden => "actor is not authorized for this policy change",
            Self::NotIndependent => "the approver and the requester are not independent",
            Self::NotFound => "policy or policy request not found",
            Self::Conflict => "policy request is not pending",
            Self::PendingExists => "a policy change is already waiting for approval",
            Self::NoEligibleApprover => "the change needs a second person and none is eligible",
            Self::Expired => "the policy request expired",
            Self::Stale => "the policy changed since the request was filed",
            Self::RequesterInactive => "the requester's account is deactivated",
            Self::InvalidInput => "policy request fields are invalid",
            Self::Database => "database operation failed",
        })
    }
}

impl std::error::Error for PolicyRequestError {}

async fn require_user(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> Result<(), PolicyRequestError> {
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
        Err(PolicyRequestError::Forbidden)
    }
}

async fn lock_view(
    connection: &mut PgConnection,
    tenant_id: Uuid,
) -> Result<PolicyView, PolicyRequestError> {
    sqlx::query_as::<_, PolicyView>(&format!(
        "SELECT {POLICY_COLUMNS} FROM policies WHERE tenant_id = $1 FOR UPDATE"
    ))
    .bind(tenant_id)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(PolicyRequestError::NotFound)
}

async fn apply(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    policy: &ValidatedPolicy,
) -> Result<(), PolicyRequestError> {
    let result = sqlx::query(
        "UPDATE policies SET issuing_ca = $2, delivery_mode = $3, board_validity_days = $4, \
             workstation_validity_days = $5, recovery_validity_days = $6, \
             allowed_key_types = $7, rsa_key_sizes = $8, approval_mode = $9, \
             renewal_reminder_days = $10, bundle_lifetime_days = $11, updated_at = now() \
         WHERE tenant_id = $1",
    )
    .bind(tenant_id)
    .bind(&policy.issuing_ca)
    .bind(&policy.delivery_mode)
    .bind(policy.board_validity_days)
    .bind(policy.workstation_validity_days)
    .bind(policy.recovery_validity_days)
    .bind(&policy.allowed_key_types)
    .bind(&policy.rsa_key_sizes)
    .bind(&policy.approval_mode)
    .bind(policy.renewal_reminder_days)
    .bind(policy.bundle_lifetime_days)
    .execute(&mut *connection)
    .await?;
    if result.rows_affected() != 1 {
        return Err(PolicyRequestError::NotFound);
    }
    crate::scheduler::enqueue_all_groups(connection, tenant_id).await?;
    Ok(())
}

async fn audit(
    connection: &mut PgConnection,
    scope: TenantScope,
    actor: &str,
    action: &str,
    details: serde_json::Value,
) -> Result<(), PolicyRequestError> {
    record_change(connection, scope, actor, action, details)
        .await
        .map_err(Into::into)
}

/// Marks the tenant's pending policy request `expired` (with its audit row)
/// when it is older than the TTL.  The caller holds the policy row.
async fn expire_stale(
    connection: &mut PgConnection,
    scope: TenantScope,
) -> Result<Option<Uuid>, PolicyRequestError> {
    let expired = sqlx::query_scalar::<_, Uuid>(&format!(
        "UPDATE policy_requests r SET status = 'expired', decided_at = now() \
         WHERE r.tenant_id = $1 AND r.status = 'pending' AND NOT {} RETURNING r.id",
        crate::issuance::pending_live_sql("r")
    ))
    .bind(scope.tenant_id())
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(request_id) = expired {
        audit(
            connection,
            scope,
            "system:request-expiry",
            "policy_change_expired",
            serde_json::json!({
                "policy_request_id": request_id,
                "ttl_days": crate::issuance::PENDING_REQUEST_TTL_DAYS,
            }),
        )
        .await?;
    }
    Ok(expired)
}

/// A hospital admin's policy change (whole-service review C1).
///
/// Strengthening-only changes (no `weakened_fields`) apply at once with a
/// `policy_updated` row naming every changed field (from/to).  A change with
/// any weakening field is filed as a pending `policy_requests` row
/// (`policy_change_requested`) and takes effect only when an active approver
/// of the tenant other than the requester approves it
/// (`decide_request`).  Refused when another weakening change is pending, or
/// when the tenant has no approver who could approve it.  The dev bootstrap
/// writes the initial policy directly (`create`).
pub async fn update(
    pool: &PgPool,
    scope: TenantScope,
    policy: &ValidatedPolicy,
    requester: Uuid,
) -> Result<PolicyUpdate, PolicyRequestError> {
    let tenant_id = scope.tenant_id();
    let actor = format!("user:{requester}");
    let mut transaction = pool.begin().await?;
    require_user(&mut transaction, tenant_id, requester, "hospital_admin").await?;
    let current = ValidatedPolicy::from_view(&lock_view(&mut transaction, tenant_id).await?);
    // Final review S-4: re-checked under the policy lock.
    require_user(&mut transaction, tenant_id, requester, "hospital_admin").await?;
    let proposed = policy.clone().normalized();
    let weakened = weakened_fields(&current, &proposed);
    if weakened.is_empty() {
        apply(&mut transaction, tenant_id, &proposed).await?;
        audit(
            &mut transaction,
            scope,
            &actor,
            "policy_updated",
            serde_json::json!({
                "approval_mode": proposed.approval_mode,
                "issuing_ca": proposed.issuing_ca,
                "delivery_mode": proposed.delivery_mode,
                "bundle_lifetime_days": proposed.bundle_lifetime_days,
                "changed": changes(&current, &proposed),
            }),
        )
        .await?;
        transaction.commit().await?;
        return Ok(PolicyUpdate::Applied);
    }
    // An expired pending request does not block a new one.
    expire_stale(&mut transaction, scope).await?;
    let pending = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM policy_requests WHERE tenant_id = $1 AND status = 'pending')",
    )
    .bind(tenant_id)
    .fetch_one(&mut *transaction)
    .await?;
    if pending {
        // Keep the expiry row (if any) even though the change is refused.
        transaction.commit().await?;
        return Err(PolicyRequestError::PendingExists);
    }
    // Final review S-3: only an approver independent of the requester
    // counts (`users::has_independent_approver`).
    let eligible =
        crate::users::has_independent_approver(&mut transaction, tenant_id, requester).await?;
    if !eligible {
        transaction.commit().await?;
        return Err(PolicyRequestError::NoEligibleApprover);
    }
    let request_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO policy_requests \
         (id, tenant_id, requested_by, base_policy, proposed_policy, weakened_fields) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(request_id)
    .bind(tenant_id)
    .bind(requester)
    .bind(serde_json::to_value(&current).map_err(|_| PolicyRequestError::InvalidInput)?)
    .bind(serde_json::to_value(&proposed).map_err(|_| PolicyRequestError::InvalidInput)?)
    .bind(&weakened)
    .execute(&mut *transaction)
    .await?;
    audit(
        &mut transaction,
        scope,
        &actor,
        "policy_change_requested",
        serde_json::json!({
            "policy_request_id": request_id,
            "weakened_fields": weakened,
            "changed": changes(&current, &proposed),
        }),
    )
    .await?;
    transaction.commit().await?;
    Ok(PolicyUpdate::Pending {
        request_id,
        weakened,
    })
}

/// A decision on a pending policy request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDecision {
    /// An approver other than the requester applies the change.
    Approve,
    /// An approver other than the requester declines it (reason required).
    Refuse,
    /// The requester takes it back.  Allowed: withdrawing can only stop a
    /// change that has not happened, it is audited, and only the requester
    /// may withdraw (another admin cannot cancel it).
    Withdraw,
}

#[derive(sqlx::FromRow)]
struct PolicyRequestRow {
    requested_by: Uuid,
    status: String,
    base_policy: serde_json::Value,
    proposed_policy: serde_json::Value,
    weakened_fields: Vec<String>,
    live: bool,
}

/// Approves, refuses or withdraws pending policy request `request_id`.
/// Approval re-validates the proposed policy, refuses a stale request (the
/// live policy is no longer the one the request was filed against), and
/// re-checks that the requester is still active.  Every outcome is audited
/// (`policy_change_approved` / `_refused` / `_withdrawn` / `_expired`).
pub async fn decide_request(
    pool: &PgPool,
    scope: TenantScope,
    actor_id: Uuid,
    request_id: Uuid,
    decision: PolicyDecision,
    reason: Option<&str>,
) -> Result<&'static str, PolicyRequestError> {
    let tenant_id = scope.tenant_id();
    let actor = format!("user:{actor_id}");
    let reason = match decision {
        PolicyDecision::Refuse => {
            let reason = reason.unwrap_or_default().trim();
            if reason.is_empty() || reason.len() > 256 || reason.chars().any(char::is_control) {
                return Err(PolicyRequestError::InvalidInput);
            }
            Some(reason.to_owned())
        }
        _ => None,
    };
    let role = match decision {
        PolicyDecision::Withdraw => "hospital_admin",
        _ => "hospital_approver",
    };
    let mut transaction = pool.begin().await?;
    require_user(&mut transaction, tenant_id, actor_id, role).await?;
    let current = ValidatedPolicy::from_view(&lock_view(&mut transaction, tenant_id).await?);
    // Final review S-4: re-checked under the policy lock.
    require_user(&mut transaction, tenant_id, actor_id, role).await?;
    let row = sqlx::query_as::<_, PolicyRequestRow>(&format!(
        "SELECT r.requested_by, r.status, r.base_policy, r.proposed_policy, r.weakened_fields, \
                {} AS live \
         FROM policy_requests r WHERE r.tenant_id = $1 AND r.id = $2 FOR UPDATE",
        crate::issuance::pending_live_sql("r")
    ))
    .bind(tenant_id)
    .bind(request_id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(PolicyRequestError::NotFound)?;
    if row.status != "pending" {
        return Err(PolicyRequestError::Conflict);
    }
    let own = row.requested_by == actor_id;
    if own != (decision == PolicyDecision::Withdraw) {
        return Err(PolicyRequestError::Forbidden);
    }
    // Gate I6 review fix round 1 (`users::inviter_related`): approval only;
    // refusing stays allowed.
    if decision == PolicyDecision::Approve
        && crate::users::inviter_related(&mut transaction, actor_id, row.requested_by).await?
    {
        return Err(PolicyRequestError::NotIndependent);
    }
    if !row.live {
        expire_stale(&mut transaction, scope).await?;
        transaction.commit().await?;
        return Err(PolicyRequestError::Expired);
    }
    let (status, action) = match decision {
        PolicyDecision::Approve => ("applied", "policy_change_approved"),
        PolicyDecision::Refuse => ("refused", "policy_change_refused"),
        PolicyDecision::Withdraw => ("withdrawn", "policy_change_withdrawn"),
    };
    let mut details = serde_json::json!({
        "policy_request_id": request_id,
        "requested_by": row.requested_by,
        "weakened_fields": row.weakened_fields,
    });
    if decision == PolicyDecision::Approve {
        let requester_active = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM users WHERE tenant_id = $1 AND id = $2 AND is_active)",
        )
        .bind(tenant_id)
        .bind(row.requested_by)
        .fetch_one(&mut *transaction)
        .await?;
        if !requester_active {
            return Err(PolicyRequestError::RequesterInactive);
        }
        let base = serde_json::from_value::<ValidatedPolicy>(row.base_policy)
            .map_err(|_| PolicyRequestError::InvalidInput)?
            .normalized();
        if base != current {
            return Err(PolicyRequestError::Stale);
        }
        let stored = serde_json::from_value::<ValidatedPolicy>(row.proposed_policy)
            .map_err(|_| PolicyRequestError::InvalidInput)?;
        let proposed = stored
            .to_form()
            .validate()
            .map_err(|_| PolicyRequestError::InvalidInput)?
            .normalized();
        if proposed != stored.normalized() {
            return Err(PolicyRequestError::InvalidInput);
        }
        apply(&mut transaction, tenant_id, &proposed).await?;
        details["changed"] = changes(&current, &proposed);
        details["approval_mode"] = serde_json::Value::from(proposed.approval_mode.clone());
    }
    if let Some(reason) = &reason {
        details["reason"] = serde_json::Value::from(reason.clone());
    }
    let changed = sqlx::query(
        "UPDATE policy_requests SET status = $3, decided_by = $4, refusal_reason = $5, \
                decided_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'pending'",
    )
    .bind(tenant_id)
    .bind(request_id)
    .bind(status)
    .bind(actor_id)
    .bind(reason.as_deref())
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(PolicyRequestError::Conflict);
    }
    audit(&mut transaction, scope, &actor, action, details).await?;
    transaction.commit().await?;
    Ok(status)
}

/// Scheduler sweep: expires stale pending policy requests (one per tenant
/// at most, by the unique index), each in its own short transaction.
pub async fn expire_stale_requests(pool: &PgPool) -> Result<usize, PolicyRequestError> {
    let tenants = stale_request_tenants(pool).await?;
    let mut expired = 0;
    for tenant_id in tenants {
        let mut transaction = pool.begin().await?;
        lock_view(&mut transaction, tenant_id).await?;
        if expire_stale(&mut transaction, TenantScope::new(tenant_id))
            .await?
            .is_some()
        {
            expired += 1;
        }
        transaction.commit().await?;
    }
    Ok(expired)
}

/// Tenants with a pending policy request past the TTL (at most 256 per
/// sweep).  Joins `tenants_visible` (migration 0017): the sweep never
/// iterates the reserved system tenant.
pub async fn stale_request_tenants(pool: &PgPool) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar::<_, Uuid>(&format!(
        "SELECT r.tenant_id FROM policy_requests r \
         JOIN tenants_visible t ON t.id = r.tenant_id \
         WHERE r.status = 'pending' AND NOT {} LIMIT 256",
        crate::issuance::pending_live_sql("r")
    ))
    .fetch_all(pool)
    .await
}

/// A policy request as approvers and admins see it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PolicyRequestView {
    pub id: Uuid,
    pub requested_by: Uuid,
    pub requester_email: Option<String>,
    /// `pending`, `applied`, `refused`, `withdrawn`, `expired` (a pending
    /// request past the TTL shows as `expired` before the sweep marks it)
    /// or `cancelled` (the requester was disabled or removed; `decided_by`
    /// is who did it, migration 0019).
    pub status: String,
    pub weakened_fields: Vec<String>,
    #[serde(skip)]
    base_policy: serde_json::Value,
    #[serde(skip)]
    proposed_policy: serde_json::Value,
    pub requested_at: String,
    pub expires_at: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<Uuid>,
    pub refusal_reason: Option<String>,
    /// `field: from -> to` for every changed field.
    #[sqlx(skip)]
    pub changes: Vec<String>,
}

impl PolicyRequestView {
    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }

    /// Final-fix review m7: the approver is told what lowering the mode
    /// lets one admin do.
    pub fn weakens_approval_mode(&self) -> bool {
        self.weakened_fields
            .iter()
            .any(|field| field == "approval_mode")
    }
}

/// The tenant's policy requests, newest first (at most 50).
pub async fn list_requests(
    pool: &PgPool,
    scope: TenantScope,
) -> Result<Vec<PolicyRequestView>, sqlx::Error> {
    let mut rows = sqlx::query_as::<_, PolicyRequestView>(&format!(
        "SELECT r.id, r.requested_by, u.email AS requester_email, \
                CASE WHEN r.status = 'pending' AND NOT {live} THEN 'expired' \
                     ELSE r.status END AS status, \
                r.weakened_fields, r.base_policy, r.proposed_policy, \
                r.requested_at::text AS requested_at, \
                (r.requested_at + make_interval(days => {ttl}))::text AS expires_at, \
                r.decided_at::text AS decided_at, r.decided_by, r.refusal_reason \
         FROM policy_requests r \
         LEFT JOIN users u ON u.tenant_id = r.tenant_id AND u.id = r.requested_by \
         WHERE r.tenant_id = $1 ORDER BY r.requested_at DESC LIMIT 50",
        live = crate::issuance::pending_live_sql("r"),
        ttl = crate::issuance::PENDING_REQUEST_TTL_DAYS,
    ))
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await?;
    for row in &mut rows {
        if let Some(changed) = changes_between(&row.base_policy, &row.proposed_policy) {
            row.changes = changed;
        }
    }
    Ok(rows)
}

fn changes_between(base: &serde_json::Value, proposed: &serde_json::Value) -> Option<Vec<String>> {
    let base = base.as_object()?;
    let proposed = proposed.as_object()?;
    Some(
        proposed
            .iter()
            .filter(|(field, value)| base.get(*field) != Some(value))
            .map(|(field, value)| {
                format!(
                    "{field}: {} -> {value}",
                    base.get(field).cloned().unwrap_or_default()
                )
            })
            .collect(),
    )
}

/// One policy-related audit row, for the read-only history approvers see.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct PolicyHistoryEntry {
    pub created_at: String,
    pub actor: String,
    pub action: String,
    pub details: String,
}

/// The tenant's last 50 policy audit rows (applied changes, requests and
/// decisions), so approvers, who cannot open the audit page, see every
/// policy change (C1(c)).
pub async fn history(
    pool: &PgPool,
    scope: TenantScope,
) -> Result<Vec<PolicyHistoryEntry>, sqlx::Error> {
    sqlx::query_as::<_, PolicyHistoryEntry>(
        "SELECT created_at::text AS created_at, actor, action, details::text AS details \
         FROM audit WHERE tenant_id = $1 AND action LIKE 'policy\\_%' \
         ORDER BY chain_seq DESC LIMIT 50",
    )
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await
}

/// Audit rows for configuration changes (SOC 2 CC8.1).  A field the audit
/// layer refuses (empty/control characters) is a caller bug; it fails the
/// change rather than committing it unaudited.
pub async fn record_change(
    connection: &mut PgConnection,
    scope: TenantScope,
    actor: &str,
    action: &str,
    details: serde_json::Value,
) -> Result<(), sqlx::Error> {
    match crate::audit::record_with_details(
        &mut *connection,
        scope,
        actor,
        action,
        None,
        "ok",
        &details,
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(crate::audit::AuditError::Database(error)) => Err(error),
        Err(crate::audit::AuditError::InvalidField(field)) => Err(sqlx::Error::Protocol(format!(
            "invalid audit field: {field}"
        ))),
    }
}

pub async fn update_operator_plan_and_quotas(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    plan: &str,
    board_quota: i32,
    workstation_quota: i32,
) -> Result<bool, sqlx::Error> {
    let tenant = sqlx::query(
        "UPDATE tenants SET plan = $2, updated_at = now() WHERE id = $1 AND NOT is_system",
    )
    .bind(tenant_id)
    .bind(plan)
    .execute(&mut *connection)
    .await?;
    if tenant.rows_affected() != 1 {
        return Ok(false);
    }
    let policy = sqlx::query(
        "UPDATE policies SET board_quota = $2, workstation_quota = $3, updated_at = now() \
         WHERE tenant_id = $1",
    )
    .bind(tenant_id)
    .bind(board_quota)
    .bind(workstation_quota)
    .execute(&mut *connection)
    .await?;
    Ok(policy.rows_affected() == 1)
}
