//! Account lifecycle (production gate I6; SOC 2 CC6.1/CC6.2/CC6.3,
//! ISO 27001 A.5.3/A.5.16/A.5.18, HIPAA 164.308(a)(3)(ii)(C), 164.308(a)(4)).
//!
//! Accounts are created by INVITE: the creator gets a single-use token
//! (32 random bytes, base64url, 72 h; only its SHA-256 is stored,
//! migration 0016) to pass on out of band, and the invitee sets the
//! password and enrols TOTP (confirming one code) with [`accept_invite`].
//! The creator never learns either factor.  Signed-in users change their
//! own password or TOTP secret with the current password and a current
//! code; their other sessions end.
//!
//! [`create_user`] performs only the SINGLE-PERSON cases of design ruling
//! 3: an admin inviting an approver of their own tenant, an operator
//! inviting the FIRST admin of a tenant, and the console inviting an
//! operator (an override, with a banner, once two operators are active).
//! Every other permitted case answers [`UserError::NeedsApproval`]; a case
//! nobody may perform answers [`UserError::Forbidden`].  Disable, enable,
//! removal, role change, credential reset, the two-person requests and
//! break-glass live in `user_requests.rs` and are re-exported here
//! ([`act`], [`decide_request`], [`break_glass_reset`], ...).
//!
//! Audit (ids only, never an address, token, secret or password): an
//! action on a hospital account goes on that tenant's chain; an operator
//! account's actions, and anything an operator or the console does, also
//! (or only, without a tenant) go on the system chain
//! ([`audit::SYSTEM_TENANT`], migration 0017).
//!
//! Lock order (audit.rs): the tenant row (system row for operator
//! accounts), then `users` rows, then `user_invites` / `user_requests` /
//! `break_glass_events` rows, then (cancellations) the tenant's `policies`
//! row and its request rows, then the hospital audit heads, then the system
//! audit head ([`AuditBatch`] writes every row at the end, in that order).

use std::{error::Error, fmt, time::Duration};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use totp_rs::Secret;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::{
    audit::{self, AuditError},
    auth::{self, AuthenticatedUser},
    model::{Role, TenantScope},
};

pub use crate::user_requests::{
    acknowledge_break_glass, act, break_glass_reset, decide_request, expire_user_requests,
    get_user_request, list_user_requests, needs_second_person, pending_break_glass,
    pending_break_glass_all, withdraw_request, ActOutcome, Decision, UserAction, UserRequestView,
    USER_REQUEST_LIST_MAX,
};

/// The reserved system tenant (nil UUID, migration 0017).
pub const SYSTEM_TENANT: Uuid = audit::SYSTEM_TENANT;

/// Lifetime of an invite or reset token.
pub const INVITE_TTL: Duration = Duration::from_secs(72 * 60 * 60);

/// Raw bytes of an invite token.
const INVITE_TOKEN_BYTES: usize = 32;
/// Raw bytes of a TOTP secret from [`new_totp_secret`] (160 bits, RFC 4226
/// section 4 recommendation).
const TOTP_SECRET_BYTES: usize = 20;
/// Longest e-mail address accepted (RFC 5321 path limit).
const MAX_EMAIL_BYTES: usize = 254;

/// `users.state` (migration 0016).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserState {
    Invited,
    Active,
    Disabled,
    Removed,
}

impl UserState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invited => "invited",
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::Removed => "removed",
        }
    }

    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "invited" => Some(Self::Invited),
            "active" => Some(Self::Active),
            "disabled" => Some(Self::Disabled),
            "removed" => Some(Self::Removed),
            _ => None,
        }
    }
}

/// Who performs an account change: a signed-in portal user, or the server
/// console (`certsvc user ...`, Task 7), which only server access reaches.
#[derive(Clone)]
pub enum Actor {
    User(AuthenticatedUser),
    Console,
}

impl Actor {
    /// The audit `actor` field: `user:<uuid>` or `console`.
    pub fn audit_name(&self) -> String {
        match self {
            Self::User(user) => format!("user:{}", user.id),
            Self::Console => "console".to_owned(),
        }
    }

    pub(crate) const fn user_id(&self) -> Option<Uuid> {
        match self {
            Self::User(user) => Some(user.id),
            Self::Console => None,
        }
    }

    /// The actor's role; `None` for the console.
    pub(crate) const fn role(&self) -> Option<Role> {
        match self {
            Self::User(user) => Some(user.role),
            Self::Console => None,
        }
    }

    /// True for actions that also belong on the system chain.
    pub(crate) fn is_operator_level(&self) -> bool {
        match self {
            Self::User(user) => user.role == Role::Operator,
            Self::Console => true,
        }
    }
}

impl fmt::Debug for Actor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User(user) => formatter
                .debug_tuple("User")
                .field(&user.id)
                .field(&user.role)
                .finish(),
            Self::Console => formatter.write_str("Console"),
        }
    }
}

/// `user_invites.purpose`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitePurpose {
    Invite,
    Reset,
}

impl InvitePurpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Reset => "reset",
        }
    }
}

/// An invite or reset token: shown once to the person who must pass it on,
/// never stored, logged or audited (only its SHA-256 is kept).  `Debug`
/// prints `<redacted>`; the bytes are zeroed on drop.
pub struct InviteToken(String);

impl InviteToken {
    fn generate() -> Self {
        let mut bytes = [0_u8; INVITE_TOKEN_BYTES];
        OsRng.fill_bytes(&mut bytes);
        let token = URL_SAFE_NO_PAD.encode(bytes);
        bytes.zeroize();
        Self(token)
    }

    /// The token text, to render once to its recipient.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for InviteToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("InviteToken(<redacted>)")
    }
}

impl Drop for InviteToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserError {
    /// The tenant or user does not exist, or is not visible to the actor.
    NotFound,
    /// The actor may never perform this action.
    Forbidden,
    /// Permitted only as a two-person request ([`act`] files it).
    NeedsApproval,
    /// Unknown, used, expired or voided invite token, or the account is no
    /// longer waiting for enrolment.  Deliberately one answer for all.
    InvalidInvite,
    /// Outside `auth::PASSWORD_MIN_BYTES..=auth::PASSWORD_MAX_BYTES`.
    WeakPassword,
    /// Wrong current password, wrong or replayed TOTP code, or an unusable
    /// TOTP secret.
    BadCredentials,
    /// The action would leave a tenant without an active admin (checked
    /// under the tenant-row lock, and by trigger `users_keep_one_admin`).
    LastAdmin,
    /// The action would leave no active operator (trigger
    /// `users_keep_one_operator` likewise).
    LastOperator,
    /// The address belongs to another account (e-mail is the global sign-in
    /// identifier).  A removed account no longer holds its address: removal
    /// replaces it by `removed+<id>@invalid`.
    EmailTaken,
    /// Not a plausible e-mail address (empty, no `@` after the first
    /// character, longer than 254 bytes, or containing whitespace/control
    /// characters).
    InvalidEmail,
    /// The account changed concurrently, or the request is no longer
    /// pending (applied, refused, withdrawn, expired or cancelled); retry
    /// from a fresh read.
    Conflict,
    /// The account's state does not allow the action (enable an account
    /// that is not disabled, reset a disabled one, anything on a removed
    /// one, a role change to the role it has).
    WrongState,
    /// A request for this account (or this address) is already pending.
    PendingExists,
    /// The change needs a second person and nobody could approve it (a
    /// further operator while only one is active: use the server console).
    NoEligibleApprover,
    /// The request stayed pending longer than
    /// `issuance::PENDING_REQUEST_TTL_DAYS`; it is now `expired`.
    Expired,
    /// A refusal needs a reason of 1 to 256 bytes without control
    /// characters.
    InvalidReason,
    /// An approval refused by the inviter relationship ([`inviter_related`]):
    /// the approver's and the requester's accounts were enrolled by each
    /// other or by the same person (gate I6 part 3: told apart from
    /// `Forbidden` so the portal can name the remedy; the rule itself is
    /// unchanged).
    NotIndependent,
    Database,
}

impl fmt::Display for UserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "not found",
            Self::Forbidden => "forbidden",
            Self::NeedsApproval => "this change needs a second person's approval",
            Self::InvalidInvite => "the invite is invalid, used or expired",
            Self::WeakPassword => "the password must contain 12 to 1024 bytes",
            Self::BadCredentials => "invalid password or authentication code",
            Self::LastAdmin => "the last active admin of a tenant must stay",
            Self::LastOperator => "the last active operator must stay",
            Self::EmailTaken => "the address belongs to another account",
            Self::InvalidEmail => "invalid e-mail address",
            Self::Conflict => "the account or request changed concurrently",
            Self::WrongState => "the account's state does not allow this change",
            Self::PendingExists => "a request for this account is already pending",
            Self::NoEligibleApprover => {
                "this change needs a second person and nobody could approve it"
            }
            Self::Expired => "the request expired",
            Self::InvalidReason => "a refusal needs a reason of 1 to 256 characters",
            Self::NotIndependent => {
                "the approver and the requester are not independent (inviter relationship)"
            }
            Self::Database => "user database operation failed",
        })
    }
}

impl Error for UserError {}

impl From<sqlx::Error> for UserError {
    fn from(error: sqlx::Error) -> Self {
        let mapped = error
            .as_database_error()
            .and_then(|database| database.constraint())
            .and_then(|constraint| match constraint {
                "users_email_global_unique"
                | "users_operator_email_unique"
                | "users_tenant_email_unique" => Some(Self::EmailTaken),
                // Deferred constraint triggers of migration 0019 (raised at
                // COMMIT, so they surface from `commit()`).
                "users_keep_one_admin" => Some(Self::LastAdmin),
                "users_keep_one_operator" => Some(Self::LastOperator),
                "user_requests_one_pending_target" | "user_requests_one_pending_create" => {
                    Some(Self::PendingExists)
                }
                _ => None,
            });
        if let Some(mapped) = mapped {
            return mapped;
        }
        eprintln!("event=user_database_error kind={}", error_kind(&error));
        Self::Database
    }
}

impl From<AuditError> for UserError {
    fn from(error: AuditError) -> Self {
        match error {
            AuditError::Database(error) => error.into(),
            AuditError::InvalidField(_) => Self::Database,
        }
    }
}

/// A coarse, secret-free classification for the operational log (a
/// database error message can quote a value, such as an address).
fn error_kind(error: &sqlx::Error) -> &'static str {
    match error {
        sqlx::Error::Database(_) => "database",
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => "pool",
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) => "connection",
        _ => "other",
    }
}

/// A fresh TOTP secret (160 random bits, base32), to show the invitee once
/// with the enrolment form.
pub fn new_totp_secret() -> String {
    let mut bytes = vec![0_u8; TOTP_SECRET_BYTES];
    OsRng.fill_bytes(&mut bytes);
    let encoded = match Secret::Raw(bytes.clone()).to_encoded() {
        Secret::Encoded(encoded) => encoded,
        Secret::Raw(_) => unreachable!("to_encoded returns an encoded secret"),
    };
    bytes.zeroize();
    encoded
}

pub(crate) fn normalise_email(email: &str) -> Result<String, UserError> {
    let email = email.trim().to_lowercase();
    let at = email.find('@');
    if email.is_empty()
        || email.len() > MAX_EMAIL_BYTES
        || !at.is_some_and(|at| at > 0 && at + 1 < email.len())
        || email
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(UserError::InvalidEmail);
    }
    Ok(email)
}

/// Is the signed-in actor still an active account with the role its
/// session claims?  A session outlives nothing (disable deletes sessions),
/// but the check is cheap and closes the window between authentication and
/// this transaction.
pub(crate) async fn actor_still_active(
    connection: &mut PgConnection,
    user: &AuthenticatedUser,
) -> Result<bool, UserError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM users \
             WHERE id = $1 AND tenant_id IS NOT DISTINCT FROM $2::uuid \
               AND role = $3 AND state = 'active')",
    )
    .bind(user.id)
    .bind(user.tenant_id)
    .bind(user.role.as_str())
    .fetch_one(connection)
    .await?)
}

/// Locks the visible tenant row `tenant_id` (`None`: the system row, for
/// operator accounts).  Serialises account changes of one tenant, so the
/// "first admin" decision and the last-admin rule see a stable count.
pub(crate) async fn lock_tenant(
    connection: &mut PgConnection,
    tenant_id: Option<Uuid>,
) -> Result<bool, UserError> {
    let locked = match tenant_id {
        Some(tenant_id) => {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM tenants WHERE id = $1 AND NOT is_system FOR UPDATE",
            )
            .bind(tenant_id)
            .fetch_optional(connection)
            .await?
        }
        None => {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM tenants WHERE id = $1 AND is_system FOR UPDATE",
            )
            .bind(SYSTEM_TENANT)
            .fetch_optional(connection)
            .await?
        }
    };
    Ok(locked.is_some())
}

/// What a single-person [`create_user`] may do, decided from the actor, the
/// target tenant and role, and whether the tenant already has an admin.
pub(crate) fn creation_rule(
    actor: &Actor,
    tenant: Option<Uuid>,
    role: Role,
    tenant_has_admin: bool,
) -> Result<(), UserError> {
    match (actor, tenant, role) {
        // Operators carry no tenant; hospital roles always do.
        (_, Some(_), Role::Operator) | (_, None, Role::HospitalAdmin | Role::HospitalApprover) => {
            Err(UserError::Forbidden)
        }
        // Ruling 3: the console creates operators (the first, further ones
        // while one is active, and as an audited override once two are).
        // It never creates hospital accounts.
        (Actor::Console, None, Role::Operator) => Ok(()),
        (Actor::Console, Some(_), _) => Err(UserError::Forbidden),
        (Actor::User(user), _, _) => {
            if single_person_creation(Some(user.role), role, tenant_has_admin) {
                return Ok(());
            }
            match (user.role, role) {
                // Further operators from the portal always need a second
                // operator (ruling 3); further admins a second person.
                (Role::Operator, Role::Operator)
                | (Role::Operator | Role::HospitalAdmin, Role::HospitalAdmin) => {
                    Err(UserError::NeedsApproval)
                }
                // Operators create admins, not approvers (design section
                // 3); approvers create nobody; hospital users never create
                // operators.
                _ => Err(UserError::Forbidden),
            }
        }
    }
}

/// True when `actor_role` (`None`: the console) may create an account of
/// `role` alone: an operator the FIRST admin of a tenant, an admin an
/// approver, the console an operator.  The single source of
/// [`creation_rule`]'s single-person cases and of the re-invite rule in
/// [`needs_second_person`].
pub(crate) const fn single_person_creation(
    actor_role: Option<Role>,
    role: Role,
    tenant_has_admin: bool,
) -> bool {
    matches!(
        (actor_role, role, tenant_has_admin),
        (Some(Role::Operator), Role::HospitalAdmin, false)
            | (Some(Role::HospitalAdmin), Role::HospitalApprover, _)
            | (None, Role::Operator, _)
    )
}

/// Does tenant `tenant_id` have an admin in any state but `removed`, other
/// than `excluding`?  ("first admin", Task 5 concern 4.)  `None` (the
/// system tenant) has none.
pub(crate) async fn tenant_has_admin(
    connection: &mut PgConnection,
    tenant_id: Option<Uuid>,
    excluding: Option<Uuid>,
) -> Result<bool, UserError> {
    let Some(tenant_id) = tenant_id else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM users \
             WHERE tenant_id = $1 AND role = 'hospital_admin' AND state <> 'removed' \
               AND id IS DISTINCT FROM $2::uuid)",
    )
    .bind(tenant_id)
    .bind(excluding)
    .fetch_one(connection)
    .await?)
}

/// Active operator accounts (ruling 3: two or more make operator changes
/// two-person and the console path an override).
pub(crate) async fn active_operators(connection: &mut PgConnection) -> Result<i64, UserError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM users WHERE role = 'operator' AND state = 'active'",
    )
    .fetch_one(connection)
    .await?)
}

/// Creates an account in state `invited` and returns its id and the invite
/// token, shown once to the creator.  `tenant` is `None` for operators.
/// Single-person cases only (module docs); `NeedsApproval` otherwise.
pub async fn create_user(
    pool: &PgPool,
    actor: &Actor,
    tenant: Option<TenantScope>,
    email: &str,
    role: Role,
) -> Result<(Uuid, InviteToken), UserError> {
    let tenant_id = tenant.map(TenantScope::tenant_id);
    // A hospital user acts only inside their own tenant; another tenant
    // (or the system tenant) is answered as absent, like every other
    // cross-tenant portal access (rbac::tenant_scope).
    if let (Actor::User(user), Some(tenant_id)) = (actor, tenant_id) {
        if user.role != Role::Operator && user.tenant_id != Some(tenant_id) {
            return Err(UserError::NotFound);
        }
    }
    let email = normalise_email(email)?;
    let mut transaction = pool.begin().await?;
    let mut audit = AuditBatch::default();
    let created = create_in(&mut transaction, actor, tenant_id, &email, role, &mut audit).await?;
    audit.write(&mut transaction).await?;
    transaction.commit().await?;
    log_invited(created.0, role, tenant_id);
    Ok(created)
}

pub(crate) fn log_invited(user_id: Uuid, role: Role, tenant_id: Option<Uuid>) {
    eprintln!(
        "event=user_invited user_id={user_id} role={} tenant_id={}",
        role.as_str(),
        tenant_id.map_or_else(|| "none".to_owned(), |id| id.to_string())
    );
}

/// [`create_user`] inside `connection`'s transaction, `email` normalised:
/// re-checks the actor, takes the tenant lock and applies [`creation_rule`]
/// (an `Err(NeedsApproval)` leaves the transaction usable, so [`act`] can
/// file the request in it).  The console creating an operator while two or
/// more are active also records the override (`user_console_override` and
/// a break-glass marker, ruling 3).
pub(crate) async fn create_in(
    connection: &mut PgConnection,
    actor: &Actor,
    tenant_id: Option<Uuid>,
    email: &str,
    role: Role,
    audit: &mut AuditBatch,
) -> Result<(Uuid, InviteToken), UserError> {
    if let Actor::User(user) = actor {
        if !actor_still_active(connection, user).await? {
            return Err(UserError::Forbidden);
        }
    }
    // Refuse what nobody may do before touching the tenant (no existence
    // oracle for a caller who could never act there).
    creation_rule(actor, tenant_id, role, false).or_else(|error| match error {
        UserError::NeedsApproval => Ok(()),
        other => Err(other),
    })?;
    if !lock_tenant(connection, tenant_id).await? {
        return Err(UserError::NotFound);
    }
    let has_admin = tenant_has_admin(connection, tenant_id, None).await?;
    creation_rule(actor, tenant_id, role, has_admin)?;
    let created = insert_invited(connection, actor, tenant_id, email, role, None, audit).await?;
    if matches!(actor, Actor::Console) {
        let operators = active_operators(connection).await?;
        if operators >= 2 {
            record_console_override(connection, created.0, operators, audit).await?;
        }
    }
    Ok(created)
}

/// Inserts the invited account and its invite, and queues `user_invited`
/// (with `request_id` when a two-person request was approved).  The caller
/// holds the tenant lock and has decided that `actor` may do this.
pub(crate) async fn insert_invited(
    connection: &mut PgConnection,
    actor: &Actor,
    tenant_id: Option<Uuid>,
    email: &str,
    role: Role,
    request_id: Option<Uuid>,
    audit: &mut AuditBatch,
) -> Result<(Uuid, InviteToken), UserError> {
    let taken =
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM users WHERE email = $1)")
            .bind(email)
            .fetch_one(&mut *connection)
            .await?;
    if taken {
        return Err(UserError::EmailTaken);
    }
    let user_id = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO users (tenant_id, email, role, state) \
         VALUES ($1, $2, $3, 'invited') RETURNING id",
    )
    .bind(tenant_id)
    .bind(email)
    .bind(role.as_str())
    .fetch_one(&mut *connection)
    .await?;
    let (invite_id, token) = issue_invite(
        &mut *connection,
        user_id,
        InvitePurpose::Invite,
        actor.user_id(),
    )
    .await?;
    let mut details = json!({
        "user_id": user_id,
        "role": role.as_str(),
        "invite_id": invite_id,
        "purpose": InvitePurpose::Invite.as_str(),
    });
    if let (Some(request_id), Value::Object(map)) = (request_id, &mut details) {
        map.insert("request_id".to_owned(), json!(request_id));
    }
    audit.account(actor, tenant_id, "user_invited", "invited", details);
    Ok((user_id, token))
}

/// Ruling 3: the console acting on operators while two or more are active
/// is an override.  It still works (server access), but leaves
/// `user_console_override` on the system chain and a break-glass marker
/// that keeps the operator-page banner up until another operator
/// acknowledges it.
pub(crate) async fn record_console_override(
    connection: &mut PgConnection,
    user_id: Uuid,
    operators_active: i64,
    audit: &mut AuditBatch,
) -> Result<(), UserError> {
    let event_id = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO break_glass_events (tenant_id, target_user, kind) \
         VALUES ($1, $2, 'console_override') RETURNING id",
    )
    .bind(SYSTEM_TENANT)
    .bind(user_id)
    .fetch_one(connection)
    .await?;
    audit.account(
        &Actor::Console,
        None,
        "user_console_override",
        "override",
        json!({
            "user_id": user_id,
            "event_id": event_id,
            "operators_active": operators_active,
        }),
    );
    eprintln!("event=user_console_override user_id={user_id} event_id={event_id}");
    Ok(())
}

/// Inserts a fresh invite of `purpose` for `user_id` (expiry `INVITE_TTL`
/// on the database clock) and returns its row id and the token.  The
/// caller holds the account's row (lock order) and writes the audit row.
/// Shared with the credential reset and break-glass.
pub async fn issue_invite(
    connection: &mut PgConnection,
    user_id: Uuid,
    purpose: InvitePurpose,
    created_by: Option<Uuid>,
) -> Result<(Uuid, InviteToken), UserError> {
    let token = InviteToken::generate();
    let invite_id = sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO user_invites (user_id, token_hash, purpose, created_by, expires_at) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5)) RETURNING id",
    )
    .bind(user_id)
    .bind(auth::hash_token(token.as_str()))
    .bind(purpose.as_str())
    .bind(created_by)
    .bind(INVITE_TTL.as_secs_f64())
    .fetch_one(connection)
    .await?;
    Ok((invite_id, token))
}

/// Longest holder chain [`inviter_related`] follows; a longer one reads as
/// related (fail closed).
const HOLDER_CHAIN_MAX_DEPTH: i32 = 32;

/// The "inviter relationship" (review fix rounds 1 and 2, rulings; final
/// review I-2): whoever held an enrolment token of an account could have
/// chosen its password and TOTP secret, and so could act as both people.
/// holders(u) are the creators (`user_invites.created_by`) of EVERY invite
/// u was ever enrolled with (`user_invites.accepted_at`, migration 0021:
/// the first invite and each completed reset), not only the current one,
/// so neither an honest reset nor a reset cycle sheds an ancestor.  NULL
/// creators (console invites) are no holder.  u's holder chain is every
/// account reachable over holders: for a hospital user it stops BEFORE an
/// operator (operators are the platform trust root and never an ancestor of
/// hospital users, or every tenant would share its bootstrapping operator);
/// for an operator it runs through operators.  `a` and `b` are related
/// when one is in the other's chain or the two chains share an account.
/// Between an operator and a hospital user it never matches (operators
/// deciding hospital requests are exempt).  The walk is a breadth-first
/// UNION over (node, depth): a cycle cannot loop (each depth level holds
/// each node at most once) and cannot hide anything (every edge of every
/// node is followed); a node first reached deeper than
/// `HOLDER_CHAIN_MAX_DEPTH` reads as related (fail closed).  Checked by
/// every two-person APPROVAL against the requester (account changes,
/// certificate requests, policy changes) and, for account requests, by
/// every decision against the target (final review I-1).
/// [`tenant_has_independent_pair`] repeats this walk set-based; the test
/// `holder_walks_agree_with_reference` pins both to one reference model.
pub(crate) async fn inviter_related(
    connection: &mut PgConnection,
    a: Uuid,
    b: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "WITH RECURSIVE pair AS ( \
             SELECT id, role = 'operator' AS operator FROM users WHERE id IN ($1, $2) \
         ), chain (root, root_operator, node, depth) AS ( \
             SELECT p.id, p.operator, i.created_by, 1 \
             FROM pair p \
             JOIN user_invites i ON i.user_id = p.id \
             WHERE i.accepted_at IS NOT NULL AND i.created_by IS NOT NULL \
           UNION \
             SELECT c.root, c.root_operator, i.created_by, c.depth + 1 \
             FROM chain c \
             JOIN users n ON n.id = c.node \
             JOIN user_invites i ON i.user_id = c.node \
             WHERE i.accepted_at IS NOT NULL AND i.created_by IS NOT NULL \
               AND c.depth <= $3 \
               AND (c.root_operator OR n.role <> 'operator') \
         ), counted AS ( \
             SELECT c.root, c.node, min(c.depth) AS depth \
             FROM chain c JOIN users n ON n.id = c.node \
             WHERE c.root_operator OR n.role <> 'operator' \
             GROUP BY c.root, c.node \
         ) \
         SELECT (SELECT count(DISTINCT operator) FROM pair) = 1 AND ( \
             EXISTS (SELECT 1 FROM counted WHERE root = $1 AND node = $2) \
             OR EXISTS (SELECT 1 FROM counted WHERE root = $2 AND node = $1) \
             OR EXISTS (SELECT 1 FROM counted x JOIN counted y ON x.node = y.node \
                        WHERE x.root = $1 AND y.root = $2) \
             OR EXISTS (SELECT 1 FROM counted WHERE depth > $3))",
    )
    .bind(a)
    .bind(b)
    .bind(HOLDER_CHAIN_MAX_DEPTH)
    .fetch_one(connection)
    .await
}

/// Does `tenant_id` have an active approver (other than `requester`) that
/// is independent of `requester` ([`inviter_related`] false)?  The
/// eligibility pre-check of certificate and policy requests that need a
/// second person (final review S-3): without one the request could only
/// wait until it expires.  Bounded: the first `INDEPENDENCE_CHECK_MAX`
/// approvers (oldest first), one bounded walk each; past that it answers
/// "none" (a false refusal, never a stuck request).
pub(crate) async fn has_independent_approver(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    requester: Uuid,
) -> Result<bool, sqlx::Error> {
    let candidates = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM users \
         WHERE tenant_id = $1 AND id <> $2 AND role = 'hospital_approver' AND is_active \
         ORDER BY created_at, id LIMIT $3",
    )
    .bind(tenant_id)
    .bind(requester)
    .bind(i64::try_from(INDEPENDENCE_CHECK_MAX).unwrap_or(i64::MAX))
    .fetch_all(&mut *connection)
    .await?;
    for candidate in candidates {
        if !inviter_related(&mut *connection, requester, candidate).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Most requesters [`not_independent_of`] checks per call (a request page
/// shows at most a few hundred rows; one bounded query each).
const INDEPENDENCE_CHECK_MAX: usize = 500;

/// The accounts among `requesters` that `viewer` may NOT approve for under
/// the inviter relationship ([`inviter_related`]), so a request page can
/// mark those requests instead of showing an approve button that will be
/// refused.  Advisory only: every approval re-checks under its own locks.
/// Duplicates are checked once; at most `INDEPENDENCE_CHECK_MAX` distinct
/// requesters (the rest read as related, so the page never offers a button
/// it did not check).
pub async fn not_independent_of(
    pool: &PgPool,
    viewer: Uuid,
    requesters: &[Uuid],
) -> Result<Vec<Uuid>, UserError> {
    let mut distinct = requesters.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    let mut connection = pool.acquire().await?;
    let mut related = Vec::new();
    for (index, requester) in distinct.into_iter().enumerate() {
        if index >= INDEPENDENCE_CHECK_MAX
            || inviter_related(&mut connection, viewer, requester).await?
        {
            related.push(requester);
        }
    }
    Ok(related)
}

/// Most active accounts of one tenant [`tenant_has_independent_pair`]
/// considers (oldest first).
const INDEPENDENT_PAIR_MEMBERS_MAX: i64 = 200;

/// Does `tenant` have an ACTIVE admin A and another active admin or
/// approver B that are independent ([`inviter_related`] false), so that B
/// can approve A's requests?  While it has none, no two-person approval in
/// the tenant can complete (a tenant whose only admin created its
/// approvers), and the users page shows the onboarding recipe: the admin
/// requests a second admin and an OPERATOR approves it (operators never
/// count as a hospital user's holder).  The same holder-chain walk as
/// `inviter_related` for hospital pairs (every accepted invite, migration
/// 0021), set-based over the tenant's first
/// `INDEPENDENT_PAIR_MEMBERS_MAX` active accounts (a larger tenant can only
/// get a false notice, never a missing one for the accounts it checks).
pub async fn tenant_has_independent_pair(
    pool: &PgPool,
    tenant: TenantScope,
) -> Result<bool, UserError> {
    Ok(sqlx::query_scalar::<_, bool>(
        "WITH RECURSIVE members AS ( \
             SELECT id, role FROM users \
             WHERE tenant_id = $1 AND state = 'active' \
               AND role IN ('hospital_admin', 'hospital_approver') \
             ORDER BY created_at, id LIMIT $3 \
         ), chain (root, node, depth) AS ( \
             SELECT m.id, i.created_by, 1 \
             FROM members m \
             JOIN user_invites i ON i.user_id = m.id \
             WHERE i.accepted_at IS NOT NULL AND i.created_by IS NOT NULL \
           UNION \
             SELECT c.root, i.created_by, c.depth + 1 \
             FROM chain c \
             JOIN users n ON n.id = c.node \
             JOIN user_invites i ON i.user_id = c.node \
             WHERE i.accepted_at IS NOT NULL AND i.created_by IS NOT NULL \
               AND c.depth <= $2 \
               AND n.role <> 'operator' \
         ), counted AS ( \
             SELECT c.root, c.node, min(c.depth) AS depth \
             FROM chain c JOIN users n ON n.id = c.node \
             WHERE n.role <> 'operator' \
             GROUP BY c.root, c.node \
         ), deep AS ( \
             SELECT DISTINCT root FROM counted WHERE depth > $2 \
         ) \
         SELECT EXISTS ( \
             SELECT 1 FROM members a JOIN members b ON a.id <> b.id \
             WHERE a.role = 'hospital_admin' \
               AND a.id NOT IN (SELECT root FROM deep) \
               AND b.id NOT IN (SELECT root FROM deep) \
               AND NOT EXISTS (SELECT 1 FROM counted WHERE root = a.id AND node = b.id) \
               AND NOT EXISTS (SELECT 1 FROM counted WHERE root = b.id AND node = a.id) \
               AND NOT EXISTS (SELECT 1 FROM counted x JOIN counted y ON x.node = y.node \
                               WHERE x.root = a.id AND y.root = b.id))",
    )
    .bind(tenant.tenant_id())
    .bind(HOLDER_CHAIN_MAX_DEPTH)
    .bind(INDEPENDENT_PAIR_MEMBERS_MAX)
    .fetch_one(pool)
    .await?)
}

/// An account as the users and operators pages list it.  `email` is for
/// display to the caller only: never log it (`Debug` redacts it).
#[derive(Clone, PartialEq, Eq)]
pub struct UserSummary {
    pub id: Uuid,
    pub tenant_id: Option<Uuid>,
    pub email: String,
    pub role: Role,
    pub state: UserState,
    pub ever_enrolled: bool,
    pub created_at: OffsetDateTime,
    pub removed_at: Option<OffsetDateTime>,
}

impl fmt::Debug for UserSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserSummary")
            .field("id", &self.id)
            .field("tenant_id", &self.tenant_id)
            .field("email", &"<redacted>")
            .field("role", &self.role)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

type SummaryRow = (
    Uuid,
    Option<Uuid>,
    String,
    String,
    String,
    bool,
    OffsetDateTime,
    Option<OffsetDateTime>,
);

const SUMMARY_COLUMNS: &str =
    "id, tenant_id, email, role, state, ever_enrolled, created_at, removed_at";

fn summaries(rows: Vec<SummaryRow>) -> Result<Vec<UserSummary>, UserError> {
    rows.into_iter()
        .map(
            |(id, tenant_id, email, role, state, ever_enrolled, created_at, removed_at)| {
                Ok(UserSummary {
                    id,
                    tenant_id,
                    email,
                    role: Role::from_db(&role).ok_or(UserError::Database)?,
                    state: UserState::from_db(&state).ok_or(UserError::Database)?,
                    ever_enrolled,
                    created_at,
                    removed_at,
                })
            },
        )
        .collect()
}

/// Every account of `tenant` (removed ones included, as tombstones), by
/// role then creation.  RBAC-neutral: the portal decides who may call it.
pub async fn list_users(pool: &PgPool, tenant: TenantScope) -> Result<Vec<UserSummary>, UserError> {
    let rows = sqlx::query_as::<_, SummaryRow>(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM users WHERE tenant_id = $1 ORDER BY role, created_at, id"
    ))
    .bind(tenant.tenant_id())
    .fetch_all(pool)
    .await?;
    summaries(rows)
}

/// Every operator account (removed ones included), by creation.
pub async fn list_operators(pool: &PgPool) -> Result<Vec<UserSummary>, UserError> {
    let rows = sqlx::query_as::<_, SummaryRow>(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM users WHERE role = 'operator' ORDER BY created_at, id"
    ))
    .fetch_all(pool)
    .await?;
    summaries(rows)
}

/// Audit rows of one account-changing transaction, written together at
/// the end ([`AuditBatch::write`]) so the audit heads are taken in the
/// documented order whatever order the change produced them in: every
/// hospital chain first (tenant-id order), the system chain last
/// (audit.rs).  Inside one chain the rows keep their order.  Ids only:
/// never an address, token, secret or password.
#[derive(Default)]
pub(crate) struct AuditBatch {
    rows: Vec<AuditRow>,
}

struct AuditRow {
    chain: Uuid,
    actor: String,
    action: &'static str,
    outcome: &'static str,
    details: Value,
}

impl AuditBatch {
    /// One row on `chain` only (`SYSTEM_TENANT` for the system chain).
    pub(crate) fn on(
        &mut self,
        chain: Uuid,
        actor: String,
        action: &'static str,
        outcome: &'static str,
        details: Value,
    ) {
        self.rows.push(AuditRow {
            chain,
            actor,
            action,
            outcome,
            details,
        });
    }

    /// An account-change row: on the hospital chain when the account has a
    /// tenant, and on the system chain when the account is an operator's
    /// (no tenant) or the actor is an operator or the console (rulings 3
    /// and 7).  The system row also names the tenant.
    pub(crate) fn account(
        &mut self,
        actor: &Actor,
        tenant_id: Option<Uuid>,
        action: &'static str,
        outcome: &'static str,
        details: Value,
    ) {
        let actor_name = actor.audit_name();
        if let Some(tenant_id) = tenant_id {
            self.on(
                tenant_id,
                actor_name.clone(),
                action,
                outcome,
                details.clone(),
            );
        }
        if tenant_id.is_none() || actor.is_operator_level() {
            let mut details = details;
            if let (Some(tenant_id), Value::Object(map)) = (tenant_id, &mut details) {
                map.insert("tenant_id".to_owned(), json!(tenant_id));
            }
            self.on(SYSTEM_TENANT, actor_name, action, outcome, details);
        }
    }

    pub(crate) async fn write(self, connection: &mut PgConnection) -> Result<(), UserError> {
        let mut rows = self.rows;
        // Stable: rows of one chain keep their order.
        rows.sort_by_key(|row| (row.chain == SYSTEM_TENANT, row.chain));
        for row in rows {
            audit::record_with_details(
                &mut *connection,
                TenantScope::new(row.chain),
                &row.actor,
                row.action,
                None,
                row.outcome,
                &row.details,
            )
            .await?;
        }
        Ok(())
    }
}

/// The invite-token text is 32 bytes in unpadded base64url.
fn plausible_token(token: &str) -> bool {
    token.len() == 43
        && URL_SAFE_NO_PAD
            .decode(token)
            .is_ok_and(|bytes| bytes.len() == INVITE_TOKEN_BYTES)
}

/// The account an open invite `token` enrols (unused, unexpired, account
/// still `invited`), by one unlocked read; `None` for anything else.
async fn open_invite(pool: &PgPool, token: &str) -> Result<Option<Uuid>, UserError> {
    if !plausible_token(token) {
        return Ok(None);
    }
    Ok(sqlx::query_scalar::<_, Uuid>(
        "SELECT i.user_id FROM user_invites i JOIN users u ON u.id = i.user_id \
         WHERE i.token_hash = $1 AND i.used_at IS NULL \
           AND i.expires_at > statement_timestamp() AND u.state = 'invited'",
    )
    .bind(auth::hash_token(token))
    .fetch_optional(pool)
    .await?)
}

/// Is `token` an open invite?  The invite page's first step (gate I6 part
/// 3): it shows the enrolment form, with a server-made TOTP secret, only for
/// an open invite.  Spends nothing; [`accept_invite`] decides again under
/// locks.
pub async fn invite_is_open(pool: &PgPool, token: &str) -> Result<bool, UserError> {
    Ok(open_invite(pool, token).await?.is_some())
}

/// Enrols the invitee of `token`: sets `password` and the TOTP secret
/// `totp_secret` (confirmed by `totp_code` at unix time `now`) and makes
/// the account `active`.  The token is spent only on success; a wrong code
/// or weak password leaves it usable.  Expiry is checked on the database
/// clock (the one that set it).  The confirmed TOTP step counts as used,
/// so the same code cannot also open a session.  Returns the account id.
pub async fn accept_invite(
    pool: &PgPool,
    token: &str,
    password: &str,
    totp_secret: &str,
    totp_code: &str,
    now: u64,
) -> Result<Uuid, UserError> {
    // A cheap read first, so an invalid token costs no argon2 hash.  The
    // decision is repeated under locks below.
    let Some(user_id) = open_invite(pool, token).await? else {
        return Err(UserError::InvalidInvite);
    };
    let token_hash = auth::hash_token(token);
    if !auth::password_acceptable(password) {
        return Err(UserError::WeakPassword);
    }
    if !auth::valid_totp_secret(totp_secret) {
        return Err(UserError::BadCredentials);
    }
    let step = auth::matched_totp_step(totp_secret, totp_code, now)
        .and_then(|step| i64::try_from(step).ok())
        .ok_or(UserError::BadCredentials)?;
    let password_hash = auth::hash_password_blocking(password)
        .await
        .ok_or(UserError::Database)?;

    let mut transaction = pool.begin().await?;
    // Lock order: the account row, then its invites.
    let account = sqlx::query_as::<_, (Option<Uuid>, String)>(
        "SELECT tenant_id, role FROM users WHERE id = $1 AND state = 'invited' FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some((tenant_id, role)) = account else {
        return Err(UserError::InvalidInvite);
    };
    // Spent AND accepted in one write (migration 0021): the holder walks
    // take every accepted invite's creator as a holder of this account.
    let claimed = sqlx::query_as::<_, (Uuid, String)>(
        "UPDATE user_invites SET used_at = statement_timestamp(), \
             accepted_at = statement_timestamp() \
         WHERE token_hash = $1 AND user_id = $2 AND used_at IS NULL \
           AND expires_at > statement_timestamp() \
         RETURNING id, purpose",
    )
    .bind(&token_hash)
    .bind(user_id)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some((invite_id, purpose)) = claimed else {
        return Err(UserError::InvalidInvite);
    };
    sqlx::query(
        "UPDATE users SET state = 'active', password_hash = $2, totp_secret = $3, \
             totp_last_step = $4, enrolled_invite_id = $5, updated_at = now() \
         WHERE id = $1 AND state = 'invited'",
    )
    .bind(user_id)
    .bind(&password_hash)
    .bind(totp_secret)
    .bind(step)
    // Who held this token could have chosen these factors: they are not
    // this account's second person (`inviter_related`, migration 0020).
    .bind(invite_id)
    .execute(&mut *transaction)
    .await?;
    // Any other open invite of this account is void now (spent, never
    // accepted: its holder chose no credential).
    sqlx::query(
        "UPDATE user_invites SET used_at = statement_timestamp() \
         WHERE user_id = $1 AND used_at IS NULL",
    )
    .bind(user_id)
    .execute(&mut *transaction)
    .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut *transaction)
        .await?;
    let actor_name = format!("user:{user_id}");
    let details = json!({
        "user_id": user_id,
        "role": role,
        "invite_id": invite_id,
        "purpose": purpose,
    });
    audit::record_with_details(
        &mut *transaction,
        TenantScope::new(tenant_id.unwrap_or(SYSTEM_TENANT)),
        &actor_name,
        "user_enrolled",
        None,
        "enrolled",
        &details,
    )
    .await?;
    transaction.commit().await?;
    eprintln!("event=user_enrolled user_id={user_id}");
    Ok(user_id)
}

fn unix_now() -> u64 {
    u64::try_from(OffsetDateTime::now_utc().unix_timestamp()).unwrap_or(0)
}

/// The signed-in user's stored factors, when the account is still active.
async fn own_credentials(
    pool: &PgPool,
    user: &AuthenticatedUser,
) -> Result<Option<(String, String)>, UserError> {
    Ok(sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT password_hash, totp_secret FROM users \
         WHERE id = $1 AND tenant_id IS NOT DISTINCT FROM $2::uuid AND state = 'active'",
    )
    .bind(user.id)
    .bind(user.tenant_id)
    .fetch_optional(pool)
    .await?
    .and_then(|(hash, secret)| Some((hash?, secret?))))
}

/// Verifies the current password and a current TOTP code (at `now`) of
/// `user`.  Returns the stored factors and the matched step, or
/// `BadCredentials`.  The password is always verified (dummy hash for a
/// vanished account), so the answer costs the same either way.
async fn verify_current(
    pool: &PgPool,
    user: &AuthenticatedUser,
    current_password: &str,
    current_code: &str,
    now: u64,
) -> Result<(String, String, i64), UserError> {
    let stored = own_credentials(pool, user).await?;
    let password_ok = auth::password_matches_blocking(
        stored.as_ref().map(|(hash, _)| hash.clone()),
        current_password,
    )
    .await;
    let (hash, secret) = stored.ok_or(UserError::BadCredentials)?;
    if !password_ok {
        return Err(UserError::BadCredentials);
    }
    let step = auth::matched_totp_step(&secret, current_code, now)
        .and_then(|step| i64::try_from(step).ok())
        .ok_or(UserError::BadCredentials)?;
    Ok((hash, secret, step))
}

/// Ends every session of `user` except the one making the change.
async fn revoke_other_sessions(
    connection: &mut PgConnection,
    user: &AuthenticatedUser,
) -> Result<u64, UserError> {
    Ok(
        sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash <> $2")
            .bind(user.id)
            .bind(&user.token_hash)
            .execute(connection)
            .await?
            .rows_affected(),
    )
}

/// Changes the signed-in user's password.  Needs the current password and
/// a current TOTP code (claimed like a sign-in: a code works once); ends
/// the user's other sessions.
pub async fn change_own_password(
    pool: &PgPool,
    user: &AuthenticatedUser,
    current_password: &str,
    totp_code: &str,
    new_password: &str,
) -> Result<(), UserError> {
    if !auth::password_acceptable(new_password) {
        return Err(UserError::WeakPassword);
    }
    let (old_hash, _, step) =
        verify_current(pool, user, current_password, totp_code, unix_now()).await?;
    let new_hash = auth::hash_password_blocking(new_password)
        .await
        .ok_or(UserError::Database)?;
    let mut transaction = pool.begin().await?;
    // One conditional UPDATE: still active, the password verified above
    // still current, the code's step not yet used.  Otherwise a concurrent
    // change or a replayed code won; refuse like a wrong code.
    let changed = sqlx::query(
        "UPDATE users SET password_hash = $3, totp_last_step = $4, updated_at = now() \
         WHERE id = $1 AND tenant_id IS NOT DISTINCT FROM $2::uuid AND state = 'active' \
           AND password_hash = $5 \
           AND (totp_last_step IS NULL OR totp_last_step < $4)",
    )
    .bind(user.id)
    .bind(user.tenant_id)
    .bind(&new_hash)
    .bind(step)
    .bind(&old_hash)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(UserError::BadCredentials);
    }
    let revoked = revoke_other_sessions(&mut transaction, user).await?;
    record_self_service(
        &mut transaction,
        user,
        "user_password_changed",
        "changed",
        revoked,
    )
    .await?;
    transaction.commit().await?;
    eprintln!(
        "event=user_password_changed user_id={} sessions_revoked={revoked}",
        user.id
    );
    Ok(())
}

/// Replaces the signed-in user's TOTP secret with `new_secret`, confirmed
/// by `new_code`.  Needs the current password and a current code of the
/// old secret; ends the user's other sessions.
pub async fn reenrol_own_totp(
    pool: &PgPool,
    user: &AuthenticatedUser,
    current_password: &str,
    current_code: &str,
    new_secret: &str,
    new_code: &str,
) -> Result<(), UserError> {
    let now = unix_now();
    let (old_hash, old_secret, old_step) =
        verify_current(pool, user, current_password, current_code, now).await?;
    if !auth::valid_totp_secret(new_secret) {
        return Err(UserError::BadCredentials);
    }
    let new_step = auth::matched_totp_step(new_secret, new_code, now)
        .and_then(|step| i64::try_from(step).ok())
        .ok_or(UserError::BadCredentials)?;
    let mut transaction = pool.begin().await?;
    let changed = sqlx::query(
        "UPDATE users SET totp_secret = $3, totp_last_step = $4, updated_at = now() \
         WHERE id = $1 AND tenant_id IS NOT DISTINCT FROM $2::uuid AND state = 'active' \
           AND password_hash = $5 AND totp_secret = $6 \
           AND (totp_last_step IS NULL OR totp_last_step < $7)",
    )
    .bind(user.id)
    .bind(user.tenant_id)
    .bind(new_secret)
    .bind(old_step.max(new_step))
    .bind(&old_hash)
    .bind(&old_secret)
    .bind(old_step)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(UserError::BadCredentials);
    }
    let revoked = revoke_other_sessions(&mut transaction, user).await?;
    record_self_service(
        &mut transaction,
        user,
        "user_totp_reenrolled",
        "reenrolled",
        revoked,
    )
    .await?;
    transaction.commit().await?;
    eprintln!(
        "event=user_totp_reenrolled user_id={} sessions_revoked={revoked}",
        user.id
    );
    Ok(())
}

/// Self-service rows go on the user's own chain (the system chain for an
/// operator).
async fn record_self_service(
    connection: &mut PgConnection,
    user: &AuthenticatedUser,
    action: &str,
    outcome: &str,
    sessions_revoked: u64,
) -> Result<(), UserError> {
    audit::record_with_details(
        connection,
        TenantScope::new(user.tenant_id.unwrap_or(SYSTEM_TENANT)),
        &format!("user:{}", user.id),
        action,
        None,
        outcome,
        &json!({ "user_id": user.id, "sessions_revoked": sessions_revoked }),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{normalise_email, plausible_token, InviteToken, UserError, UserState};

    #[test]
    fn token_is_43_url_safe_characters_and_redacted() {
        let token = InviteToken::generate();
        assert!(plausible_token(token.as_str()));
        assert_eq!(format!("{token:?}"), "InviteToken(<redacted>)");
        assert_ne!(token.as_str(), InviteToken::generate().as_str());
        assert!(!plausible_token(&"!".repeat(43)));
        assert!(!plausible_token(&"A".repeat(44)));
    }

    #[test]
    fn email_is_normalised_and_checked() {
        assert_eq!(
            normalise_email("  Admin@Example.ORG "),
            Ok("admin@example.org".to_owned())
        );
        for bad in ["", "@example.org", "admin@", "no-at", "a b@example.org"] {
            assert_eq!(normalise_email(bad), Err(UserError::InvalidEmail), "{bad}");
        }
        let long = format!("{}@example.org", "a".repeat(250));
        assert_eq!(normalise_email(&long), Err(UserError::InvalidEmail));
    }

    #[test]
    fn states_round_trip() {
        for state in [
            UserState::Invited,
            UserState::Active,
            UserState::Disabled,
            UserState::Removed,
        ] {
            assert_eq!(UserState::from_db(state.as_str()), Some(state));
        }
        assert_eq!(UserState::from_db("deleted"), None);
    }
}
