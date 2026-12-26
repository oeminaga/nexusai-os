//! Account lifecycle, part 2 (production gate I6; SOC 2 CC6.1/CC6.2/CC6.3,
//! ISO 27001 A.5.3 segregation of duties / A.5.16 / A.5.18, HIPAA
//! 164.308(a)(3)(ii)(C) termination procedures, 164.308(a)(4)): disable,
//! enable, tombstone removal, role change and credential reset of an
//! account, the two-person requests behind the changes that weaken
//! two-person control, and the console's break-glass reset.  Re-exported
//! by `users` (the portal and CLI call `users::act`, ...).
//!
//! # Two persons (design section 3, ruling 3)
//!
//! [`needs_second_person`] decides; [`act`] applies a single-person change
//! at once and otherwise files a `user_requests` row (migration 0019) that
//! [`decide_request`] applies when a SECOND person approves it.  Nobody
//! approves (or refuses) their own request or one aimed at their own
//! account.  A hospital request is approved by an active admin or approver
//! of the same tenant, or by an operator other than the requester; a
//! system-tenant request (an operator account) only by another operator.
//! The token of an approved reset or creation goes to the APPROVER.
//!
//! # Invariants
//!
//! The last active admin of a tenant and the last active operator are never
//! disabled, removed or demoted: checked under the tenant-row lock (system
//! row for operators) in every path, and by the deferred triggers
//! `users_keep_one_admin` / `users_keep_one_operator` for any writer.
//! Removal is a tombstone (row and id stay, credentials wiped, sessions
//! deleted, invites voided, address replaced by `removed+<id>@invalid`).
//! Disabling or removing an account cancels its pending requests AS
//! REQUESTER (`cancelled`, `decided_by` = whoever applied the change,
//! ruling 6), except a revocation that already diverged in OpenBao
//! (`requests.retry_needed`, migration 0013): it stays pending for an
//! approver to complete.
//!
//! Lock order and audit: see `users` (module docs) and audit.rs.  Audit
//! rows carry ids and counts only; operational log lines likewise.  No
//! function here calls OpenBao.

use std::fmt;

use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    auth::AuthenticatedUser,
    issuance::{pending_live_sql, PENDING_REQUEST_TTL_DAYS},
    model::{Role, TenantScope},
    users::{
        active_operators, actor_still_active, insert_invited, inviter_related, issue_invite,
        lock_tenant, normalise_email, record_console_override, single_person_creation,
        tenant_has_admin, Actor, AuditBatch, InvitePurpose, InviteToken, UserError, UserState,
        SYSTEM_TENANT,
    },
};

/// Most stale requests [`expire_user_requests`] closes per call (one short
/// transaction each), so a scheduler tick stays bounded.
const EXPIRY_BATCH: i64 = 256;
/// Longest refusal reason (`user_requests.refusal_reason` CHECK).
const MAX_REASON_BYTES: usize = 256;
/// Audit actor of the expiry sweep (as issuance's).
const EXPIRY_ACTOR: &str = "system:request-expiry";

/// An account change.  `Create` names the new account's address and role;
/// every other action acts on an existing account.
#[derive(Clone, PartialEq, Eq)]
pub enum UserAction {
    Create { email: String, role: Role },
    Enable,
    Disable,
    Remove,
    ChangeRole(Role),
    ResetCredentials,
}

impl UserAction {
    /// `user_requests.action`.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Create { .. } => "create",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Remove => "remove",
            Self::ChangeRole(_) => "change_role",
            Self::ResetCredentials => "reset_credentials",
        }
    }

    fn payload(&self) -> Value {
        match self {
            Self::Create { email, role } => json!({ "email": email, "role": role.as_str() }),
            Self::ChangeRole(role) => json!({ "role": role.as_str() }),
            _ => json!({}),
        }
    }

    fn from_db(action: &str, payload: &Value) -> Option<Self> {
        let role = || {
            payload
                .get("role")
                .and_then(Value::as_str)
                .and_then(Role::from_db)
        };
        Some(match action {
            "create" => Self::Create {
                email: payload.get("email")?.as_str()?.to_owned(),
                role: role()?,
            },
            "enable" => Self::Enable,
            "disable" => Self::Disable,
            "remove" => Self::Remove,
            "change_role" => Self::ChangeRole(role()?),
            "reset_credentials" => Self::ResetCredentials,
            _ => return None,
        })
    }

    /// The audit action and outcome of the applied change (`Create` is
    /// audited as `user_invited`).
    const fn applied_event(&self) -> (&'static str, &'static str) {
        match self {
            Self::Create { .. } => ("user_invited", "invited"),
            Self::Enable => ("user_enabled", "enabled"),
            Self::Disable => ("user_disabled", "disabled"),
            Self::Remove => ("user_removed", "removed"),
            Self::ChangeRole(_) => ("user_role_changed", "changed"),
            Self::ResetCredentials => ("user_credentials_reset", "reset"),
        }
    }

    /// The role an audit row names: the created role or the new role.
    fn role(&self) -> Option<Role> {
        match self {
            Self::Create { role, .. } | Self::ChangeRole(role) => Some(*role),
            _ => None,
        }
    }
}

/// Never prints the address (operational logs carry ids only).
impl fmt::Debug for UserAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Create { role, .. } => formatter
                .debug_struct("Create")
                .field("email", &"<redacted>")
                .field("role", role)
                .finish(),
            Self::ChangeRole(role) => formatter.debug_tuple("ChangeRole").field(role).finish(),
            Self::Enable => formatter.write_str("Enable"),
            Self::Disable => formatter.write_str("Disable"),
            Self::Remove => formatter.write_str("Remove"),
            Self::ResetCredentials => formatter.write_str("ResetCredentials"),
        }
    }
}

/// What [`act`] or [`decide_request`] did.
#[derive(Debug)]
pub enum ActOutcome {
    /// Applied.  `invite` is the one-time token of a created, re-enabled
    /// (without credentials) or reset account, for the person who did it
    /// (for an approved request: the APPROVER) to pass on out of band.
    Done { invite: Option<InviteToken> },
    /// Filed as a two-person request with this id.
    Requested(Uuid),
}

/// A second person's decision on a pending request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Approve,
    /// Refuse with a reason (1 to 256 bytes, stored on the request, not in
    /// the audit).
    Refuse(String),
}

/// Ruling 3 (and the re-invite ruling): does `action` need a second
/// person?  Pure.
///
/// - `target_role`: the role of the account acted on (`None` for `Create`);
/// - `operators_active`: active operator accounts;
/// - `actor_role`: the actor's role, `None` for the server console, which
///   never files a request (what it may do is decided by `creation_rule`;
///   once two operators are active its operator actions are overrides);
/// - `tenant_has_admin`: the tenant has an admin in any state but removed
///   OTHER than the target ("first admin");
/// - `target_ever_enrolled`: the target has held credentials at some point
///   (`users.ever_enrolled`);
/// - `target_has_credentials`: the target holds credentials now (an
///   `Enable` without them issues a fresh invite, so it follows the
///   re-invite rule; review fix round 1).
///
/// True for: any `ResetCredentials`, and any `Enable` that issues an
/// invite, except re-inviting a never-enrolled account its actor could have
/// created alone; `Create`/`Enable`/`ChangeRole` to admin, except the first
/// admin of a tenant by an operator; EVERY `ChangeRole` of an admin
/// (demote-then-disable would otherwise get round the admin rule, review
/// fix round 1); `Disable`/`Remove` of an admin; `Create` and `Enable` of
/// an operator from the portal (always: below two active operators that
/// is `NoEligibleApprover`, and the console does it); any other action on
/// an operator once two operators are active.  False otherwise (an
/// approver's account, which does not carry the power to request).
pub fn needs_second_person(
    action: &UserAction,
    target_role: Option<Role>,
    operators_active: i64,
    actor_role: Option<Role>,
    tenant_has_admin: bool,
    target_ever_enrolled: bool,
    target_has_credentials: bool,
) -> bool {
    let Some(actor) = actor_role else {
        return false;
    };
    let first_admin_by_operator = actor == Role::Operator && !tenant_has_admin;
    match action {
        UserAction::Create { role, .. } => match role {
            Role::Operator => true,
            Role::HospitalAdmin => !first_admin_by_operator,
            Role::HospitalApprover => false,
        },
        UserAction::ResetCredentials => match target_role {
            Some(role) => {
                target_ever_enrolled || !single_person_creation(Some(actor), role, tenant_has_admin)
            }
            None => true,
        },
        UserAction::Enable => match target_role {
            // Re-activating an operator identity is creating one.
            Some(Role::Operator) | None => true,
            // Enabling without credentials issues an invite: a re-invite.
            Some(role) if !target_has_credentials => {
                target_ever_enrolled || !single_person_creation(Some(actor), role, tenant_has_admin)
            }
            Some(Role::HospitalAdmin) => !first_admin_by_operator,
            Some(Role::HospitalApprover) => false,
        },
        UserAction::ChangeRole(to) => match target_role {
            Some(Role::Operator) => operators_active >= 2,
            Some(Role::HospitalAdmin) => true,
            _ => *to == Role::HospitalAdmin && !first_admin_by_operator,
        },
        UserAction::Disable | UserAction::Remove => match target_role {
            Some(Role::HospitalAdmin) => true,
            Some(Role::Operator) => operators_active >= 2,
            _ => false,
        },
    }
}

/// The account an action targets, as read under its row lock.
struct Target {
    id: Uuid,
    tenant_id: Option<Uuid>,
    role: Role,
    state: UserState,
    has_credentials: bool,
    ever_enrolled: bool,
}

async fn load_target(
    connection: &mut PgConnection,
    user_id: Uuid,
    lock: bool,
) -> Result<Option<Target>, UserError> {
    // FOR NO KEY UPDATE, not FOR UPDATE: a concurrent issuance transaction
    // that holds the tenant's policy row may still take FOR KEY SHARE on
    // this row for a foreign-key check (requests.requested_by), so taking
    // the policy row after this lock (cancellations) cannot deadlock.
    let statement = if lock {
        "SELECT tenant_id, role, state, password_hash IS NOT NULL, ever_enrolled \
         FROM users WHERE id = $1 FOR NO KEY UPDATE"
    } else {
        "SELECT tenant_id, role, state, password_hash IS NOT NULL, ever_enrolled \
         FROM users WHERE id = $1"
    };
    let row = sqlx::query_as::<_, (Option<Uuid>, String, String, bool, bool)>(statement)
        .bind(user_id)
        .fetch_optional(connection)
        .await?;
    let Some((tenant_id, role, state, has_credentials, ever_enrolled)) = row else {
        return Ok(None);
    };
    let (Some(role), Some(state)) = (Role::from_db(&role), UserState::from_db(&state)) else {
        eprintln!("event=user_database_error kind=unparseable_account user_id={user_id}");
        return Err(UserError::Database);
    };
    Ok(Some(Target {
        id: user_id,
        tenant_id,
        role,
        state,
        has_credentials,
        ever_enrolled,
    }))
}

/// `tenant` as a row id (`None`, the system tenant, for operators).
const fn chain_of(tenant_id: Option<Uuid>) -> Uuid {
    match tenant_id {
        Some(tenant_id) => tenant_id,
        None => SYSTEM_TENANT,
    }
}

fn tenant_of(chain: Uuid) -> Option<Uuid> {
    (chain != SYSTEM_TENANT).then_some(chain)
}

/// Applies `action` to an existing account, or files it as a two-person
/// request, or creates an account (`Create`, `target` `None`).  `tenant` is
/// the account's tenant (`None` for operators); a hospital admin acts only
/// in their own tenant, an operator anywhere, an approver never.  The
/// console may only create operators and re-invite a never-enrolled
/// operator (overrides once two operators are active); its break-glass
/// path is [`break_glass_reset`].  Nobody acts on their own account (the
/// self-service functions exist for that).
pub async fn act(
    pool: &PgPool,
    actor: &Actor,
    tenant: Option<TenantScope>,
    target: Option<Uuid>,
    action: UserAction,
) -> Result<ActOutcome, UserError> {
    let tenant_id = tenant.map(TenantScope::tenant_id);
    if tenant_id == Some(SYSTEM_TENANT) {
        return Err(UserError::NotFound);
    }
    if let Actor::User(user) = actor {
        match user.role {
            Role::HospitalApprover => return Err(UserError::Forbidden),
            Role::HospitalAdmin if tenant_id.is_none() || tenant_id != user.tenant_id => {
                return Err(UserError::NotFound)
            }
            _ => {}
        }
    }
    match (action, target) {
        (UserAction::Create { email, role }, None) => {
            act_create(pool, actor, tenant_id, &email, role).await
        }
        (UserAction::Create { .. }, Some(_)) => Err(UserError::Forbidden),
        (_, None) => Err(UserError::NotFound),
        (action, Some(target)) => act_on(pool, actor, tenant_id, target, action).await,
    }
}

async fn act_create(
    pool: &PgPool,
    actor: &Actor,
    tenant_id: Option<Uuid>,
    email: &str,
    role: Role,
) -> Result<ActOutcome, UserError> {
    let email = normalise_email(email)?;
    let mut transaction = pool.begin().await?;
    let mut audit = AuditBatch::default();
    let created =
        crate::users::create_in(&mut transaction, actor, tenant_id, &email, role, &mut audit).await;
    let outcome = match created {
        Ok((user_id, token)) => {
            audit.write(&mut transaction).await?;
            transaction.commit().await?;
            crate::users::log_invited(user_id, role, tenant_id);
            ActOutcome::Done {
                invite: Some(token),
            }
        }
        Err(UserError::NeedsApproval) => {
            let Actor::User(user) = actor else {
                return Err(UserError::Forbidden);
            };
            let taken = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM users WHERE email = $1)",
            )
            .bind(&email)
            .fetch_one(&mut *transaction)
            .await?;
            if taken {
                return Err(UserError::EmailTaken);
            }
            let action = UserAction::Create { email, role };
            let request_id =
                file_request(&mut transaction, user, tenant_id, None, &action, &mut audit).await?;
            audit.write(&mut transaction).await?;
            transaction.commit().await?;
            log_requested(request_id, &action, None);
            ActOutcome::Requested(request_id)
        }
        Err(error) => return Err(error),
    };
    Ok(outcome)
}

async fn act_on(
    pool: &PgPool,
    actor: &Actor,
    tenant_id: Option<Uuid>,
    target_id: Uuid,
    action: UserAction,
) -> Result<ActOutcome, UserError> {
    let mut transaction = pool.begin().await?;
    // The target's tenant first, unlocked: the tenant row is locked before
    // any users row (lock order).
    let peek = load_target(&mut transaction, target_id, false)
        .await?
        .ok_or(UserError::NotFound)?;
    if peek.tenant_id != tenant_id {
        return Err(UserError::NotFound);
    }
    if !lock_tenant(&mut transaction, tenant_id).await? {
        return Err(UserError::NotFound);
    }
    // Checked under the tenant lock: an actor disabled by a transaction
    // that committed while this one waited is refused.
    if let Actor::User(user) = actor {
        if !actor_still_active(&mut transaction, user).await? {
            return Err(UserError::Forbidden);
        }
        if user.id == target_id {
            return Err(UserError::Forbidden);
        }
    }
    let target = load_target(&mut transaction, target_id, true)
        .await?
        .ok_or(UserError::NotFound)?;
    if target.tenant_id != tenant_id {
        return Err(UserError::Conflict);
    }
    permitted(actor, &target, &action)?;
    check_state(&target, &action)?;
    check_last(&mut transaction, &target, &action).await?;
    let operators_active = active_operators(&mut transaction).await?;
    let has_admin = tenant_has_admin(&mut transaction, tenant_id, Some(target.id)).await?;
    let mut audit = AuditBatch::default();
    let outcome = if needs_second_person(
        &action,
        Some(target.role),
        operators_active,
        actor.role(),
        has_admin,
        target.ever_enrolled,
        target.has_credentials,
    ) {
        let Actor::User(user) = actor else {
            return Err(UserError::Forbidden);
        };
        let request_id = file_request(
            &mut transaction,
            user,
            tenant_id,
            Some(target.id),
            &action,
            &mut audit,
        )
        .await?;
        log_requested(request_id, &action, Some(target.id));
        ActOutcome::Requested(request_id)
    } else {
        let invite = apply(&mut transaction, actor, &target, &action, None, &mut audit).await?;
        if matches!(actor, Actor::Console) && operators_active >= 2 {
            record_console_override(&mut transaction, target.id, operators_active, &mut audit)
                .await?;
        }
        ActOutcome::Done { invite }
    };
    audit.write(&mut transaction).await?;
    transaction.commit().await?;
    if let ActOutcome::Done { invite } = &outcome {
        log_applied(&action, target.id, None, invite.is_some());
    }
    Ok(outcome)
}

/// Who may perform `action` on `target` at all (two persons aside).  The
/// tenant boundary was checked by the caller.
fn permitted(actor: &Actor, target: &Target, action: &UserAction) -> Result<(), UserError> {
    match actor {
        // The console re-invites only an operator that never enrolled (it
        // could have created it alone); a reset of anything else from the
        // console is break-glass.  It also enables operator accounts: an
        // operator identity coming back is the console's to grant while
        // fewer than two operators are active (review fix round 1).
        Actor::Console => {
            let reinvite = matches!(action, UserAction::ResetCredentials)
                && target.state == UserState::Invited
                && !target.ever_enrolled;
            if target.role == Role::Operator && (reinvite || matches!(action, UserAction::Enable)) {
                Ok(())
            } else {
                Err(UserError::Forbidden)
            }
        }
        Actor::User(user) => match (user.role, action) {
            (Role::HospitalApprover, _) => Err(UserError::Forbidden),
            // A role change stays between the two hospital roles.
            (_, UserAction::ChangeRole(to))
                if *to == Role::Operator || target.role == Role::Operator =>
            {
                Err(UserError::Forbidden)
            }
            _ => Ok(()),
        },
    }
}

/// Does the target's state allow `action`?
fn check_state(target: &Target, action: &UserAction) -> Result<(), UserError> {
    let allowed = match action {
        UserAction::Create { .. } => false,
        UserAction::Enable => target.state == UserState::Disabled,
        UserAction::Disable | UserAction::ResetCredentials => {
            matches!(target.state, UserState::Active | UserState::Invited)
        }
        UserAction::Remove => target.state != UserState::Removed,
        UserAction::ChangeRole(to) => target.state != UserState::Removed && *to != target.role,
    };
    if allowed {
        Ok(())
    } else {
        Err(UserError::WrongState)
    }
}

/// The last active admin of a tenant / the last active operator stays.
/// The caller holds the tenant (or system) row, so the count is stable.
async fn check_last(
    connection: &mut PgConnection,
    target: &Target,
    action: &UserAction,
) -> Result<(), UserError> {
    if target.state != UserState::Active {
        return Ok(());
    }
    let takes_away = match action {
        UserAction::Disable | UserAction::Remove => true,
        UserAction::ChangeRole(to) => *to != target.role,
        _ => false,
    };
    if !takes_away {
        return Ok(());
    }
    match target.role {
        Role::HospitalAdmin => {
            let others = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM users WHERE tenant_id = $1 \
                     AND role = 'hospital_admin' AND state = 'active' AND id <> $2)",
            )
            .bind(target.tenant_id)
            .bind(target.id)
            .fetch_one(connection)
            .await?;
            if others {
                Ok(())
            } else {
                Err(UserError::LastAdmin)
            }
        }
        Role::Operator => {
            let others = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM users \
                     WHERE role = 'operator' AND state = 'active' AND id <> $1)",
            )
            .bind(target.id)
            .fetch_one(connection)
            .await?;
            if others {
                Ok(())
            } else {
                Err(UserError::LastOperator)
            }
        }
        Role::HospitalApprover => Ok(()),
    }
}

/// Files `action` as a pending two-person request of `requester`.  Refused
/// with `NoEligibleApprover` when nobody could approve it, `PendingExists`
/// when the target (or the created address) already has one.
async fn file_request(
    connection: &mut PgConnection,
    requester: &AuthenticatedUser,
    tenant_id: Option<Uuid>,
    target: Option<Uuid>,
    action: &UserAction,
    audit: &mut AuditBatch,
) -> Result<Uuid, UserError> {
    let eligible = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM users \
             WHERE state = 'active' AND id <> $2 AND id IS DISTINCT FROM $3::uuid \
               AND (role = 'operator' \
                    OR ($1::uuid IS NOT NULL AND tenant_id = $1 \
                        AND role IN ('hospital_admin', 'hospital_approver'))))",
    )
    .bind(tenant_id)
    .bind(requester.id)
    .bind(target)
    .fetch_one(&mut *connection)
    .await?;
    if !eligible {
        return Err(UserError::NoEligibleApprover);
    }
    let request_id = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO user_requests (tenant_id, target_user, action, payload, requested_by) \
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(chain_of(tenant_id))
    .bind(target)
    .bind(action.as_str())
    .bind(action.payload())
    .bind(requester.id)
    .fetch_one(&mut *connection)
    .await?;
    audit.account(
        &Actor::User(requester.clone()),
        tenant_id,
        "user_request_created",
        "requested",
        json!({
            "request_id": request_id,
            "action": action.as_str(),
            "target_user": target,
            "role": action.role().map(Role::as_str),
        }),
    );
    Ok(request_id)
}

/// Applies `action` to `target` (states, last-admin rule re-checked: a
/// request approved later sees the current account).  `actor` is the person
/// who applies it (for a request: the approver), named in the audit and as
/// `decided_by` of what it cancels.  Returns the new invite token, if any.
async fn apply(
    connection: &mut PgConnection,
    actor: &Actor,
    target: &Target,
    action: &UserAction,
    request_id: Option<Uuid>,
    audit: &mut AuditBatch,
) -> Result<Option<InviteToken>, UserError> {
    check_state(target, action)?;
    check_last(connection, target, action).await?;
    let mut details = json!({
        "user_id": target.id,
        "role": target.role.as_str(),
        "request_id": request_id,
    });
    let mut invite = None;
    match action {
        UserAction::Create { .. } => return Err(UserError::Forbidden),
        UserAction::Disable => {
            let decider = actor.user_id().ok_or(UserError::Forbidden)?;
            let cancelled =
                cancel_requests_of(connection, actor, target, decider, false, audit).await?;
            sqlx::query("UPDATE users SET state = 'disabled', updated_at = now() WHERE id = $1")
                .bind(target.id)
                .execute(&mut *connection)
                .await?;
            let (sessions, invites) = end_sessions_and_invites(connection, target.id).await?;
            merge(&mut details, &cancelled);
            merge(
                &mut details,
                &json!({ "sessions_revoked": sessions, "invites_voided": invites }),
            );
        }
        UserAction::Enable => {
            if target.has_credentials {
                sqlx::query("UPDATE users SET state = 'active', updated_at = now() WHERE id = $1")
                    .bind(target.id)
                    .execute(&mut *connection)
                    .await?;
            } else {
                // An account disabled before it enrolled goes back to
                // waiting for its invitee, with a fresh invite.
                sqlx::query("UPDATE users SET state = 'invited', updated_at = now() WHERE id = $1")
                    .bind(target.id)
                    .execute(&mut *connection)
                    .await?;
                let (_, voided) = end_sessions_and_invites(connection, target.id).await?;
                let (invite_id, token) = issue_invite(
                    &mut *connection,
                    target.id,
                    InvitePurpose::Invite,
                    actor.user_id(),
                )
                .await?;
                merge(
                    &mut details,
                    &json!({ "invite_id": invite_id, "invites_voided": voided }),
                );
                invite = Some(token);
            }
        }
        UserAction::Remove => {
            let decider = actor.user_id().ok_or(UserError::Forbidden)?;
            // Cancellations take the policy row BEFORE the tombstone update
            // changes the (unique) address, which needs FOR UPDATE on this
            // row and would conflict with a foreign-key check of a
            // concurrent issuance transaction holding that policy row.
            let cancelled =
                cancel_requests_of(connection, actor, target, decider, true, audit).await?;
            sqlx::query(
                "UPDATE users SET state = 'removed', removed_at = now(), password_hash = NULL, \
                     totp_secret = NULL, totp_last_step = NULL, email = $2, updated_at = now() \
                 WHERE id = $1",
            )
            .bind(target.id)
            .bind(format!("removed+{}@invalid", target.id.simple()))
            .execute(&mut *connection)
            .await?;
            let (sessions, invites) = end_sessions_and_invites(connection, target.id).await?;
            merge(&mut details, &cancelled);
            merge(
                &mut details,
                &json!({ "sessions_revoked": sessions, "invites_voided": invites }),
            );
        }
        UserAction::ChangeRole(to) => {
            sqlx::query("UPDATE users SET role = $2, updated_at = now() WHERE id = $1")
                .bind(target.id)
                .bind(to.as_str())
                .execute(&mut *connection)
                .await?;
            let sessions = delete_sessions(connection, target.id).await?;
            merge(
                &mut details,
                &json!({
                    "from_role": target.role.as_str(),
                    "to_role": to.as_str(),
                    "sessions_revoked": sessions,
                }),
            );
        }
        UserAction::ResetCredentials => {
            let (invite_id, purpose, token, sessions, invites) =
                wipe_and_reinvite(connection, target, actor.user_id()).await?;
            merge(
                &mut details,
                &json!({
                    "invite_id": invite_id,
                    "purpose": purpose.as_str(),
                    "sessions_revoked": sessions,
                    "invites_voided": invites,
                }),
            );
            invite = Some(token);
        }
    }
    let (event, outcome) = action.applied_event();
    audit.account(actor, target.tenant_id, event, outcome, details);
    Ok(invite)
}

fn merge(details: &mut Value, extra: &Value) {
    if let (Value::Object(map), Value::Object(extra)) = (details, extra) {
        for (key, value) in extra {
            map.insert(key.clone(), value.clone());
        }
    }
}

async fn delete_sessions(connection: &mut PgConnection, user_id: Uuid) -> Result<u64, UserError> {
    Ok(sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(connection)
        .await?
        .rows_affected())
}

/// Ends every session of `user_id` and voids its open invites (lock order:
/// the users row is held, then its invites).
async fn end_sessions_and_invites(
    connection: &mut PgConnection,
    user_id: Uuid,
) -> Result<(u64, u64), UserError> {
    let sessions = delete_sessions(connection, user_id).await?;
    let invites = sqlx::query(
        "UPDATE user_invites SET used_at = statement_timestamp() \
         WHERE user_id = $1 AND used_at IS NULL",
    )
    .bind(user_id)
    .execute(connection)
    .await?
    .rows_affected();
    Ok((sessions, invites))
}

/// The reset itself: credentials wiped (an active account becomes
/// `invited`, which the last-admin trigger allows), sessions deleted, open
/// invites voided, a fresh invite issued (`reset` for an account that ever
/// enrolled, `invite` for a re-invite).
async fn wipe_and_reinvite(
    connection: &mut PgConnection,
    target: &Target,
    created_by: Option<Uuid>,
) -> Result<(Uuid, InvitePurpose, InviteToken, u64, u64), UserError> {
    sqlx::query(
        "UPDATE users SET state = 'invited', password_hash = NULL, totp_secret = NULL, \
             totp_last_step = NULL, updated_at = now() \
         WHERE id = $1",
    )
    .bind(target.id)
    .execute(&mut *connection)
    .await?;
    let (sessions, invites) = end_sessions_and_invites(connection, target.id).await?;
    let purpose = if target.ever_enrolled {
        InvitePurpose::Reset
    } else {
        InvitePurpose::Invite
    };
    let (invite_id, token) = issue_invite(&mut *connection, target.id, purpose, created_by).await?;
    Ok((invite_id, purpose, token, sessions, invites))
}

/// Ruling 6: the pending requests `target` filed become `cancelled`, with
/// `decided_by` = `decider` (who disabled or removed it).  Certificate and
/// policy requests of a hospital account (under the tenant's policy row,
/// lock order), and its account-change requests in any tenant.  A
/// revocation that already diverged in OpenBao (`retry_needed`) is left
/// pending: it has revoked serials and must be completed or abandoned by an
/// approver.  The account-change requests of an OPERATOR may sit in other
/// tenants: they are updated under the operator's (system) tenant-row lock
/// and their own row locks only, without those tenants' row locks, which is
/// safe because no transaction takes a `user_requests` row before its own
/// tenant row and then waits on the system row.  With `targeting` (removal)
/// the pending request aimed AT the
/// account is closed too: `cancelled`, or `withdrawn` when the decider
/// filed it.  Returns counts for the action's audit row.
async fn cancel_requests_of(
    connection: &mut PgConnection,
    actor: &Actor,
    target: &Target,
    decider: Uuid,
    targeting: bool,
    audit: &mut AuditBatch,
) -> Result<Value, UserError> {
    let actor_name = actor.audit_name();
    let mut certificate_requests = 0_u64;
    let mut policy_requests = 0_u64;
    let mut zt_requests = 0_u64;
    let mut mdm_profiles = 0_u64;
    if let Some(tenant_id) = target.tenant_id {
        sqlx::query("SELECT 1 FROM policies WHERE tenant_id = $1 FOR UPDATE")
            .bind(tenant_id)
            .fetch_optional(&mut *connection)
            .await?;
        let cancelled = sqlx::query_as::<_, (Uuid, String, String)>(
            "UPDATE requests SET status = 'cancelled', decided_by = $3, decided_at = now() \
             WHERE tenant_id = $1 AND requested_by = $2 AND status = 'pending' \
               AND NOT retry_needed \
             RETURNING id, request_kind, certificate_kind",
        )
        .bind(tenant_id)
        .bind(target.id)
        .bind(decider)
        .fetch_all(&mut *connection)
        .await?;
        for (request_id, request_kind, certificate_kind) in cancelled {
            certificate_requests += 1;
            audit.on(
                tenant_id,
                actor_name.clone(),
                "request_cancelled",
                "cancelled",
                json!({
                    "request_id": request_id,
                    "request_kind": request_kind,
                    "certificate_kind": certificate_kind,
                    "requested_by": target.id,
                }),
            );
        }
        let cancelled = sqlx::query_scalar::<_, Uuid>(
            "UPDATE policy_requests SET status = 'cancelled', decided_by = $3, \
                    decided_at = now() \
             WHERE tenant_id = $1 AND requested_by = $2 AND status = 'pending' \
             RETURNING id",
        )
        .bind(tenant_id)
        .bind(target.id)
        .bind(decider)
        .fetch_all(&mut *connection)
        .await?;
        for request_id in cancelled {
            policy_requests += 1;
            audit.on(
                tenant_id,
                actor_name.clone(),
                "policy_change_cancelled",
                "cancelled",
                json!({ "request_id": request_id, "requested_by": target.id }),
            );
        }
        // Zero-trust client requests (migration 0022), same rule.
        let cancelled = sqlx::query_as::<_, (Uuid, String)>(
            "UPDATE zt_client_requests SET status = 'cancelled', decided_by = $3, \
                    decided_at = now() \
             WHERE tenant_id = $1 AND requested_by = $2 AND status = 'pending' \
             RETURNING id, request_kind",
        )
        .bind(tenant_id)
        .bind(target.id)
        .bind(decider)
        .fetch_all(&mut *connection)
        .await?;
        for (request_id, request_kind) in cancelled {
            zt_requests += 1;
            audit.on(
                tenant_id,
                actor_name.clone(),
                "zt_client.request_cancelled",
                "cancelled",
                json!({
                    "zt_request_id": request_id,
                    "request_kind": request_kind,
                    "requested_by": target.id,
                }),
            );
        }
        // Device profiles waiting for approval (migration 0023), same rule.
        let cancelled = sqlx::query_as::<_, (Uuid, Uuid, i64)>(
            "UPDATE mdm_profiles SET status = 'cancelled', decided_by = $3, decided_at = now() \
             WHERE tenant_id = $1 AND uploaded_by = $2 AND status = 'pending' \
             RETURNING id, board_id, seq",
        )
        .bind(tenant_id)
        .bind(target.id)
        .bind(decider)
        .fetch_all(&mut *connection)
        .await?;
        for (profile_id, board_id, seq) in cancelled {
            mdm_profiles += 1;
            audit.on(
                tenant_id,
                actor_name.clone(),
                "mdm_profile_cancelled",
                "cancelled",
                json!({
                    "profile_id": profile_id,
                    "board_id": board_id,
                    "seq": seq,
                    "uploaded_by": target.id,
                }),
            );
        }
    }
    let closed = sqlx::query_as::<_, (Uuid, Uuid, String, String, Uuid, Option<Uuid>)>(
        "UPDATE user_requests SET \
             status = CASE WHEN requested_by = $2 THEN 'withdrawn' ELSE 'cancelled' END, \
             decided_by = $2, decided_at = now() \
         WHERE status = 'pending' AND (requested_by = $1 OR ($3 AND target_user = $1)) \
         RETURNING id, tenant_id, action, status, requested_by, target_user",
    )
    .bind(target.id)
    .bind(decider)
    .bind(targeting)
    .fetch_all(&mut *connection)
    .await?;
    let user_requests = closed.len();
    for (request_id, chain, action, status, requested_by, target_user) in closed {
        let (event, outcome) = if status == "withdrawn" {
            ("user_request_withdrawn", "withdrawn")
        } else {
            ("user_request_cancelled", "cancelled")
        };
        audit.on(
            chain,
            actor_name.clone(),
            event,
            outcome,
            json!({
                "request_id": request_id,
                "action": action,
                "requested_by": requested_by,
                "target_user": target_user,
            }),
        );
    }
    Ok(json!({
        "requests_cancelled": certificate_requests,
        "policy_requests_cancelled": policy_requests,
        "zt_client_requests_cancelled": zt_requests,
        "mdm_profiles_cancelled": mdm_profiles,
        "user_requests_closed": user_requests,
    }))
}

/// The pending-request columns [`decide_request`] and [`withdraw_request`]
/// read under the row lock.
struct RequestRow {
    target_user: Option<Uuid>,
    action: String,
    payload: Value,
    requested_by: Uuid,
    status: String,
    stale: bool,
}

/// The request's tenant, read unlocked (to lock the tenant row first), and
/// whether `user` may see it: an operator sees all, a hospital user only
/// their own tenant's.  Invisible is `NotFound`.
async fn peek_request(
    pool: &PgPool,
    user: &AuthenticatedUser,
    request_id: Uuid,
) -> Result<(Option<Uuid>, Option<Uuid>), UserError> {
    let row = sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
        "SELECT tenant_id, target_user FROM user_requests WHERE id = $1",
    )
    .bind(request_id)
    .fetch_optional(pool)
    .await?
    .ok_or(UserError::NotFound)?;
    let tenant_id = tenant_of(row.0);
    let visible =
        user.role == Role::Operator || (tenant_id.is_some() && user.tenant_id == tenant_id);
    if visible {
        Ok((tenant_id, row.1))
    } else {
        Err(UserError::NotFound)
    }
}

async fn lock_request(
    connection: &mut PgConnection,
    request_id: Uuid,
) -> Result<RequestRow, UserError> {
    let row = sqlx::query_as::<_, (Option<Uuid>, String, Value, Uuid, String, bool)>(&format!(
        "SELECT r.target_user, r.action, r.payload, r.requested_by, r.status, \
                NOT {} AS stale \
         FROM user_requests r WHERE r.id = $1 FOR UPDATE",
        pending_live_sql("r")
    ))
    .bind(request_id)
    .fetch_optional(connection)
    .await?
    .ok_or(UserError::NotFound)?;
    Ok(RequestRow {
        target_user: row.0,
        action: row.1,
        payload: row.2,
        requested_by: row.3,
        status: row.4,
        stale: row.5,
    })
}

fn valid_reason(reason: &str) -> Option<String> {
    let reason = reason.trim();
    (!reason.is_empty()
        && reason.len() <= MAX_REASON_BYTES
        && !reason.chars().any(char::is_control))
    .then(|| reason.to_owned())
}

/// A second person approves or refuses pending request `request_id`.
/// Refused (`Forbidden`) for the requester, the target, a hospital user of
/// another tenant (`NotFound`) and, for a system-tenant request, anybody but
/// an operator; an approval by someone the inviter relationship ties to the
/// requester, and any decision by someone it ties to the target (final
/// review I-1), is `NotIndependent`.  Approval applies the change with the approver as actor
/// and re-checks it against the current account (`LastAdmin`, `WrongState`,
/// `EmailTaken` leave the request pending); the token of a creation or
/// reset goes to the approver.  A request past
/// `issuance::PENDING_REQUEST_TTL_DAYS` is marked `expired` instead
/// (`Expired`).  Refusal returns `Done { invite: None }`.
pub async fn decide_request(
    pool: &PgPool,
    actor: &Actor,
    request_id: Uuid,
    decision: Decision,
) -> Result<ActOutcome, UserError> {
    let Actor::User(user) = actor else {
        return Err(UserError::Forbidden);
    };
    let reason = match &decision {
        Decision::Approve => None,
        Decision::Refuse(reason) => Some(valid_reason(reason).ok_or(UserError::InvalidReason)?),
    };
    let (tenant_id, target_id) = peek_request(pool, user, request_id).await?;
    let mut transaction = pool.begin().await?;
    if !lock_tenant(&mut transaction, tenant_id).await? {
        return Err(UserError::NotFound);
    }
    if !actor_still_active(&mut transaction, user).await? {
        return Err(UserError::Forbidden);
    }
    let target = match target_id {
        Some(target_id) => Some(
            load_target(&mut transaction, target_id, true)
                .await?
                .ok_or(UserError::NotFound)?,
        ),
        None => None,
    };
    let row = lock_request(&mut transaction, request_id).await?;
    if row.status != "pending" {
        return Err(UserError::Conflict);
    }
    let eligible = user.id != row.requested_by
        && Some(user.id) != row.target_user
        && (user.role == Role::Operator
            || (tenant_id.is_some()
                && user.tenant_id == tenant_id
                && matches!(user.role, Role::HospitalAdmin | Role::HospitalApprover)));
    if !eligible {
        return Err(UserError::Forbidden);
    }
    // The inviter relationship (review fix round 1): nobody approves for
    // the person who held their enrolment token, or whose token they held.
    // Not audited, like every other refused approval attempt.
    if matches!(decision, Decision::Approve)
        && inviter_related(&mut transaction, user.id, row.requested_by).await?
    {
        return Err(UserError::NotIndependent);
    }
    // Final review I-1: nobody decides, EITHER way, a request about an
    // account they are related to.  Otherwise an approver the target
    // enrolled himself refuses every "disable/remove <target>" request (a
    // terminal veto of the termination procedure, HIPAA
    // 164.308(a)(3)(ii)(C)).  Operators deciding hospital requests are
    // exempt as for approvals (`inviter_related` never relates an operator
    // to a hospital user).
    if let Some(target_user) = row.target_user {
        if inviter_related(&mut transaction, user.id, target_user).await? {
            return Err(UserError::NotIndependent);
        }
    }
    let mut audit = AuditBatch::default();
    if row.stale {
        expire_locked(&mut transaction, request_id, tenant_id, &row, &mut audit).await?;
        audit.write(&mut transaction).await?;
        transaction.commit().await?;
        return Err(UserError::Expired);
    }
    let summary = json!({
        "request_id": request_id,
        "action": row.action,
        "target_user": row.target_user,
        "requested_by": row.requested_by,
    });
    let outcome = if let Some(reason) = reason {
        // Final review S-2: the reason goes on the chain exactly as for
        // certificate and policy refusals (`request_refused`,
        // `policy_change_refused`): the same bound (1 to 256 bytes, no
        // control characters, `valid_reason`) and the same `reason` field.
        let mut summary = summary;
        summary["reason"] = Value::from(reason.clone());
        sqlx::query(
            "UPDATE user_requests SET status = 'refused', decided_by = $2, refusal_reason = $3, \
                 decided_at = now() \
             WHERE id = $1 AND status = 'pending'",
        )
        .bind(request_id)
        .bind(user.id)
        .bind(&reason)
        .execute(&mut *transaction)
        .await?;
        audit.account(actor, tenant_id, "user_request_refused", "refused", summary);
        ActOutcome::Done { invite: None }
    } else {
        // The request executes what its requester asked for: they must
        // still hold a role that may request (a demoted or disabled
        // requester's request does not run).
        let requester_may_request = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM users WHERE id = $1 AND state = 'active' \
                 AND role IN ('operator', 'hospital_admin'))",
        )
        .bind(row.requested_by)
        .fetch_one(&mut *transaction)
        .await?;
        if !requester_may_request {
            return Err(UserError::Forbidden);
        }
        // Applied first, so the change's own cancellations never touch it.
        sqlx::query(
            "UPDATE user_requests SET status = 'applied', decided_by = $2, decided_at = now() \
             WHERE id = $1 AND status = 'pending'",
        )
        .bind(request_id)
        .bind(user.id)
        .execute(&mut *transaction)
        .await?;
        audit.account(
            actor,
            tenant_id,
            "user_request_approved",
            "approved",
            summary,
        );
        let action = UserAction::from_db(&row.action, &row.payload).ok_or(UserError::Database)?;
        let invite = match (&action, &target) {
            (UserAction::Create { email, role }, None) => {
                let (user_id, token) = insert_invited(
                    &mut transaction,
                    actor,
                    tenant_id,
                    email,
                    *role,
                    Some(request_id),
                    &mut audit,
                )
                .await?;
                crate::users::log_invited(user_id, *role, tenant_id);
                Some(token)
            }
            (_, Some(target)) => {
                apply(
                    &mut transaction,
                    actor,
                    target,
                    &action,
                    Some(request_id),
                    &mut audit,
                )
                .await?
            }
            (_, None) => return Err(UserError::Database),
        };
        if let Some(target) = &target {
            log_applied(&action, target.id, Some(request_id), invite.is_some());
        }
        ActOutcome::Done { invite }
    };
    audit.write(&mut transaction).await?;
    transaction.commit().await?;
    eprintln!(
        "event=user_request_decided request_id={request_id} decision={}",
        if matches!(decision, Decision::Approve) {
            "approved"
        } else {
            "refused"
        }
    );
    Ok(outcome)
}

/// The requester takes back their own pending request (a withdrawal only
/// stops what has not happened; nobody withdraws another's request).
pub async fn withdraw_request(
    pool: &PgPool,
    actor: &Actor,
    request_id: Uuid,
) -> Result<(), UserError> {
    let Actor::User(user) = actor else {
        return Err(UserError::Forbidden);
    };
    let (tenant_id, _) = peek_request(pool, user, request_id).await?;
    let mut transaction = pool.begin().await?;
    if !lock_tenant(&mut transaction, tenant_id).await? {
        return Err(UserError::NotFound);
    }
    if !actor_still_active(&mut transaction, user).await? {
        return Err(UserError::Forbidden);
    }
    let row = lock_request(&mut transaction, request_id).await?;
    if row.requested_by != user.id {
        return Err(UserError::Forbidden);
    }
    if row.status != "pending" {
        return Err(UserError::Conflict);
    }
    sqlx::query(
        "UPDATE user_requests SET status = 'withdrawn', decided_by = $2, decided_at = now() \
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(request_id)
    .bind(user.id)
    .execute(&mut *transaction)
    .await?;
    let mut audit = AuditBatch::default();
    audit.account(
        actor,
        tenant_id,
        "user_request_withdrawn",
        "withdrawn",
        json!({
            "request_id": request_id,
            "action": row.action,
            "target_user": row.target_user,
        }),
    );
    audit.write(&mut transaction).await?;
    transaction.commit().await?;
    eprintln!("event=user_request_withdrawn request_id={request_id}");
    Ok(())
}

/// Marks the locked pending request `expired` and queues its audit row.
async fn expire_locked(
    connection: &mut PgConnection,
    request_id: Uuid,
    tenant_id: Option<Uuid>,
    row: &RequestRow,
    audit: &mut AuditBatch,
) -> Result<(), UserError> {
    sqlx::query(
        "UPDATE user_requests SET status = 'expired', decided_at = now() \
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(request_id)
    .execute(connection)
    .await?;
    audit.on(
        chain_of(tenant_id),
        EXPIRY_ACTOR.to_owned(),
        "user_request_expired",
        "expired",
        json!({
            "request_id": request_id,
            "action": row.action,
            "target_user": row.target_user,
            "requested_by": row.requested_by,
            "ttl_days": PENDING_REQUEST_TTL_DAYS,
        }),
    );
    Ok(())
}

/// Scheduler sweep: marks up to 256 pending account-change requests older
/// than `issuance::PENDING_REQUEST_TTL_DAYS` `expired` (audit row
/// `user_request_expired` on the request's chain), one short transaction
/// each (tenant row, request row, audit head).  Approval re-checks the age
/// itself, so a request is never applied late even before this runs.
/// Returns how many it expired.
pub async fn expire_user_requests(pool: &PgPool) -> Result<u64, UserError> {
    let stale = sqlx::query_as::<_, (Uuid, Uuid)>(&format!(
        "SELECT r.id, r.tenant_id FROM user_requests r \
         WHERE r.status = 'pending' AND NOT {} \
         ORDER BY r.requested_at LIMIT $1",
        pending_live_sql("r")
    ))
    .bind(EXPIRY_BATCH)
    .fetch_all(pool)
    .await?;
    let mut expired = 0;
    for (request_id, chain) in stale {
        let tenant_id = tenant_of(chain);
        let mut transaction = pool.begin().await?;
        if !lock_tenant(&mut transaction, tenant_id).await? {
            continue;
        }
        let row = lock_request(&mut transaction, request_id).await?;
        if row.status != "pending" || !row.stale {
            continue;
        }
        let mut audit = AuditBatch::default();
        expire_locked(&mut transaction, request_id, tenant_id, &row, &mut audit).await?;
        audit.write(&mut transaction).await?;
        transaction.commit().await?;
        expired += 1;
    }
    if expired > 0 {
        eprintln!("event=user_requests_expired count={expired}");
    }
    Ok(expired)
}

/// Break-glass (`certsvc user reset <email> --break-glass`, console only;
/// design section 3): resets the account of `email` when no second person
/// exists (a tenant's only admin, an operator).  Credentials wiped,
/// sessions deleted, invites voided, a fresh invite issued and RETURNED to
/// the caller (who prints it on the console; it is never logged or
/// audited).  Writes `user_break_glass_reset` on the account's chain and the
/// system chain, in the same transaction (it cannot be suppressed), and a
/// marker that keeps a banner on the tenant dashboard (operator page for an
/// operator) until ANOTHER user acknowledges it.  Active and invited
/// accounts only (`WrongState` for a disabled one: enable it first).
pub async fn break_glass_reset(pool: &PgPool, email: &str) -> Result<InviteToken, UserError> {
    let email = normalise_email(email)?;
    let user_id = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM users WHERE email = $1 AND state <> 'removed'",
    )
    .bind(&email)
    .fetch_optional(pool)
    .await?
    .ok_or(UserError::NotFound)?;
    let mut transaction = pool.begin().await?;
    let peek = load_target(&mut transaction, user_id, false)
        .await?
        .ok_or(UserError::NotFound)?;
    if !lock_tenant(&mut transaction, peek.tenant_id).await? {
        return Err(UserError::NotFound);
    }
    let target = load_target(&mut transaction, user_id, true)
        .await?
        .ok_or(UserError::NotFound)?;
    if !matches!(target.state, UserState::Active | UserState::Invited) {
        return Err(UserError::WrongState);
    }
    let (invite_id, purpose, token, sessions, invites) =
        wipe_and_reinvite(&mut transaction, &target, None).await?;
    let event_id = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO break_glass_events (tenant_id, target_user, kind) \
         VALUES ($1, $2, 'reset') RETURNING id",
    )
    .bind(chain_of(target.tenant_id))
    .bind(target.id)
    .fetch_one(&mut *transaction)
    .await?;
    let mut audit = AuditBatch::default();
    audit.account(
        &Actor::Console,
        target.tenant_id,
        "user_break_glass_reset",
        "reset",
        json!({
            "user_id": target.id,
            "role": target.role.as_str(),
            "invite_id": invite_id,
            "purpose": purpose.as_str(),
            "sessions_revoked": sessions,
            "invites_voided": invites,
            "event_id": event_id,
        }),
    );
    audit.write(&mut transaction).await?;
    transaction.commit().await?;
    eprintln!(
        "event=user_break_glass_reset user_id={} event_id={event_id}",
        target.id
    );
    Ok(token)
}

/// Unacknowledged break-glass markers of every tenant that has any, the
/// system tenant included, by tenant id: the operator page shows hospital
/// break-glass resets too (design section 3).
pub async fn pending_break_glass_all(pool: &PgPool) -> Result<Vec<(Uuid, i64)>, UserError> {
    Ok(sqlx::query_as::<_, (Uuid, i64)>(
        "SELECT tenant_id, count(*) FROM break_glass_events \
         WHERE acknowledged_at IS NULL GROUP BY tenant_id ORDER BY tenant_id",
    )
    .fetch_all(pool)
    .await?)
}

/// An account-change request as the request pages show it.  `status`
/// reads `expired` for a pending request past the TTL even before the
/// sweep marks it.  `action` carries the created address of a `Create`
/// (for the approver to check; `Debug` redacts it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRequestView {
    pub id: Uuid,
    /// `None`: the system tenant (operator accounts).
    pub tenant_id: Option<Uuid>,
    pub target_user: Option<Uuid>,
    pub action: UserAction,
    pub requested_by: Uuid,
    pub decided_by: Option<Uuid>,
    pub status: String,
    pub refusal_reason: Option<String>,
    pub requested_at: time::OffsetDateTime,
    pub expires_at: time::OffsetDateTime,
    pub decided_at: Option<time::OffsetDateTime>,
}

/// Most rows [`list_user_requests`] returns.
pub const USER_REQUEST_LIST_MAX: i64 = 500;

type RequestViewRow = (
    Uuid,
    Uuid,
    Option<Uuid>,
    String,
    Value,
    Uuid,
    Option<Uuid>,
    String,
    Option<String>,
    time::OffsetDateTime,
    time::OffsetDateTime,
    Option<time::OffsetDateTime>,
);

fn request_view_sql(filter: &str) -> String {
    format!(
        "SELECT r.id, r.tenant_id, r.target_user, r.action, r.payload, r.requested_by, \
                r.decided_by, \
                CASE WHEN r.status = 'pending' AND NOT {live} THEN 'expired' \
                     ELSE r.status END AS status, \
                r.refusal_reason, r.requested_at, \
                r.requested_at + make_interval(days => {ttl}) AS expires_at, r.decided_at \
         FROM user_requests r WHERE r.tenant_id = $1 {filter}",
        live = pending_live_sql("r"),
        ttl = PENDING_REQUEST_TTL_DAYS
    )
}

fn request_view(row: RequestViewRow) -> Result<UserRequestView, UserError> {
    let action = UserAction::from_db(&row.3, &row.4).ok_or_else(|| {
        eprintln!(
            "event=user_database_error kind=unparseable_request request_id={}",
            row.0
        );
        UserError::Database
    })?;
    Ok(UserRequestView {
        id: row.0,
        tenant_id: tenant_of(row.1),
        target_user: row.2,
        action,
        requested_by: row.5,
        decided_by: row.6,
        status: row.7,
        refusal_reason: row.8,
        requested_at: row.9,
        expires_at: row.10,
        decided_at: row.11,
    })
}

/// Account-change requests of `tenant` (`None`: the system tenant), newest
/// first, optionally only those whose shown `status` equals `status`, at
/// most `limit` (clamped to 1..=[`USER_REQUEST_LIST_MAX`]).  RBAC-neutral:
/// the portal decides who may call it.
pub async fn list_user_requests(
    pool: &PgPool,
    tenant: Option<TenantScope>,
    status: Option<&str>,
    limit: i64,
) -> Result<Vec<UserRequestView>, UserError> {
    let rows = sqlx::query_as::<_, RequestViewRow>(&format!(
        "SELECT * FROM ({}) v WHERE $2::text IS NULL OR v.status = $2 \
         ORDER BY v.requested_at DESC, v.id LIMIT $3",
        request_view_sql("")
    ))
    .bind(chain_of(tenant.map(TenantScope::tenant_id)))
    .bind(status)
    .bind(limit.clamp(1, USER_REQUEST_LIST_MAX))
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(request_view).collect()
}

/// One account-change request of `tenant` (`None`: the system tenant);
/// `None` when it does not exist there.
pub async fn get_user_request(
    pool: &PgPool,
    tenant: Option<TenantScope>,
    request_id: Uuid,
) -> Result<Option<UserRequestView>, UserError> {
    let row = sqlx::query_as::<_, RequestViewRow>(&request_view_sql("AND r.id = $2"))
        .bind(chain_of(tenant.map(TenantScope::tenant_id)))
        .bind(request_id)
        .fetch_optional(pool)
        .await?;
    row.map(request_view).transpose()
}

/// Unacknowledged break-glass markers of `tenant` (the system tenant: the
/// operator page): a banner shows while this is not zero.
pub async fn pending_break_glass(pool: &PgPool, tenant: Uuid) -> Result<i64, UserError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM break_glass_events \
         WHERE tenant_id = $1 AND acknowledged_at IS NULL",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await?)
}

/// `actor` acknowledges the pending break-glass markers of `tenant`: an
/// active admin or approver of that tenant or an operator (the system
/// tenant: operators only).  Nobody acknowledges a marker about their own
/// account: those stay pending (`Forbidden` when they are all that is
/// pending).  Returns how many it acknowledged; audited
/// `user_break_glass_acknowledged`.
pub async fn acknowledge_break_glass(
    pool: &PgPool,
    actor: &Actor,
    tenant: Uuid,
) -> Result<u64, UserError> {
    let Actor::User(user) = actor else {
        return Err(UserError::Forbidden);
    };
    let tenant_id = tenant_of(tenant);
    let visible =
        user.role == Role::Operator || (tenant_id.is_some() && user.tenant_id == tenant_id);
    if !visible {
        return Err(UserError::NotFound);
    }
    let mut transaction = pool.begin().await?;
    if !lock_tenant(&mut transaction, tenant_id).await? {
        return Err(UserError::NotFound);
    }
    if !actor_still_active(&mut transaction, user).await? {
        return Err(UserError::Forbidden);
    }
    let pending = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT id, target_user FROM break_glass_events \
         WHERE tenant_id = $1 AND acknowledged_at IS NULL ORDER BY created_at, id FOR UPDATE",
    )
    .bind(tenant)
    .fetch_all(&mut *transaction)
    .await?;
    if pending.is_empty() {
        return Ok(0);
    }
    let ids = pending
        .iter()
        .filter(|(_, target)| *target != user.id)
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Err(UserError::Forbidden);
    }
    sqlx::query(
        "UPDATE break_glass_events SET acknowledged_by = $2, acknowledged_at = now() \
         WHERE id = ANY($1) AND acknowledged_at IS NULL",
    )
    .bind(&ids)
    .bind(user.id)
    .execute(&mut *transaction)
    .await?;
    let count = u64::try_from(ids.len()).unwrap_or(u64::MAX);
    let mut audit = AuditBatch::default();
    audit.account(
        actor,
        tenant_id,
        "user_break_glass_acknowledged",
        "acknowledged",
        json!({ "event_ids": ids, "count": count }),
    );
    audit.write(&mut transaction).await?;
    transaction.commit().await?;
    eprintln!("event=user_break_glass_acknowledged tenant_id={tenant} count={count}");
    Ok(count)
}

fn log_requested(request_id: Uuid, action: &UserAction, target: Option<Uuid>) {
    eprintln!(
        "event=user_request_created request_id={request_id} action={} target_user={}",
        action.as_str(),
        target.map_or_else(|| "none".to_owned(), |id| id.to_string())
    );
}

fn log_applied(action: &UserAction, target: Uuid, request_id: Option<Uuid>, invite: bool) {
    eprintln!(
        "event={} user_id={target} request_id={} invite_issued={invite}",
        action.applied_event().0,
        request_id.map_or_else(|| "none".to_owned(), |id| id.to_string())
    );
}

#[cfg(test)]
mod tests {
    use super::{valid_reason, UserAction};
    use crate::model::Role;
    use serde_json::json;

    #[test]
    fn actions_round_trip_through_the_table() {
        for action in [
            UserAction::Create {
                email: "a@test-only.example".to_owned(),
                role: Role::HospitalAdmin,
            },
            UserAction::Enable,
            UserAction::Disable,
            UserAction::Remove,
            UserAction::ChangeRole(Role::HospitalApprover),
            UserAction::ResetCredentials,
        ] {
            assert_eq!(
                UserAction::from_db(action.as_str(), &action.payload()),
                Some(action)
            );
        }
        assert_eq!(UserAction::from_db("delete", &json!({})), None);
        assert_eq!(UserAction::from_db("change_role", &json!({})), None);
    }

    #[test]
    fn reasons_are_bounded() {
        assert_eq!(valid_reason("  why  "), Some("why".to_owned()));
        assert_eq!(valid_reason(" "), None);
        assert_eq!(valid_reason("a\nb"), None);
        assert_eq!(valid_reason(&"x".repeat(257)), None);
    }
}
