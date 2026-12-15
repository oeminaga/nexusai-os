use std::{error::Error, fmt};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use sqlx::{postgres::PgRow, FromRow, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::{
    audit,
    csr::{self, CsrError},
    model::{CertificateKind, TenantScope},
    openbao::{OpenBaoClient, OpenBaoError, SignInstruction},
    shutdown::Shutdown,
};

/// How long a renewed board certificate's predecessor may keep fetching the
/// bundle while its successor has not checked in (SOC 2 CC6.1, Plan D Task 4
/// review, 2026-11-26; migration 0009).
///
/// The board polls every 6 h and backs off to at most 6 h on failure, so a
/// healthy board completes the hand-off (one predecessor fetch, one successor
/// check-in) within about two poll periods, 12 h.  Seven days is 14 such
/// windows: it survives a board that is powered off or offline over a long
/// weekend or a maintenance week, and is still a hard ceiling far below a
/// board certificate's validity.  A board that misses it is re-enrolled.
///
/// Renewal is NOT a key rotation: the successor carries the SAME public key
/// (second review, 2026-11-26).  Revoking the predecessor ends the hand-off
/// at once, but it does not remove trust in the key.  For a suspect key,
/// revoke every certificate that carries it (`RevocationScope::Key`, which
/// also bans the key) and re-enrol the board with a new key.
pub const RENEWAL_HANDOFF_DAYS: i32 = 7;

/// How long a pending request (certificate request or policy change request)
/// may wait for a decision (whole-service review I2, 2026-11-26).  After this
/// it can never execute: approval re-checks the age in the same statement
/// that moves it out of `pending`, and the scheduler marks it `expired` with
/// an audit row (`expire_stale_requests`, `policy::expire_stale_requests`).
/// Seven days covers a long weekend plus an approver's absence; a request
/// older than that describes a situation nobody checked recently (validity
/// and issuer are frozen at request time), so it must be filed again.
pub const PENDING_REQUEST_TTL_DAYS: i32 = 7;

/// SQL predicate: revocation request `alias` DIVERGED: an earlier attempt
/// had OpenBao revoke at least one of its serials and then rolled back
/// (`requests.retry_needed`, set by `RevocationFailure::finish`; migration
/// 0013).  A failure with nothing revoked in OpenBao leaves an ordinary
/// pending request (final-fix review I-2).  A retry-needed revocation is not
/// refused, withdrawn or expired, because nothing would then ever reconcile
/// OpenBao with the database (security review of 57d3792f, finding 1).  It
/// closes by a successful retry, or by `abandon` (approver, reason, audited
/// as unreconciled) when the retry cannot succeed.
pub(crate) fn retry_needed_sql(alias: &str) -> String {
    format!("{alias}.retry_needed")
}

/// SQL predicate: request row `alias` is younger than
/// `PENDING_REQUEST_TTL_DAYS` (database clock).  For CERTIFICATE requests
/// use `counts_as_pending_sql`; this alone is right only for policy
/// requests, which have no retry-needed state.
pub(crate) fn pending_live_sql(alias: &str) -> String {
    format!("({alias}.requested_at > now() - make_interval(days => {PENDING_REQUEST_TTL_DAYS}))")
}

/// THE predicate for "certificate request `alias` still counts as pending"
/// (security review of 6d518694, finding 3): stored `pending` AND either
/// younger than the TTL or retry-needed.  Every gate uses it: approval, the
/// m3 renewal refusal, the expiry sweep (its negation), the queue's
/// `expired` display and the dashboard count.  A retry-needed revocation
/// past its TTL therefore still blocks a renewal of its key.
pub fn counts_as_pending_sql(alias: &str) -> String {
    format!(
        "({alias}.status = 'pending' AND ({} OR {}))",
        pending_live_sql(alias),
        retry_needed_sql(alias)
    )
}

/// SQL predicate: certificate `c` is a retired board predecessor whose
/// renewal hand-off is open (migrations 0008/0009).  Open only before its
/// `handoff_expires_at` (database clock) and while its direct successor — the
/// same board in the same group — is issued and has never checked in.  The
/// single definition used by the board listener, the portal and the renewal
/// refusal.
pub const HANDOFF_OPEN_SQL: &str = "(c.status = 'retired' \
     AND COALESCE(c.handoff_expires_at > now(), false) \
     AND EXISTS (SELECT 1 FROM certificates s \
            WHERE s.tenant_id = c.tenant_id AND s.renewed_from_id = c.id \
              AND s.board_id = c.board_id AND s.group_id = c.group_id \
              AND s.kind = 'board' AND s.status = 'issued' \
              AND s.first_checkin_at IS NULL))";

/// SQL predicate: certificate `c` carries the public key bound as `$2`.
/// The digest matches `certificates_tenant_key_idx` (migration 0010); the
/// byte comparison makes the match exact.
const SAME_KEY_SQL: &str = "sha256(c.public_key_der) = sha256($2) AND c.public_key_der = $2";

/// SQL predicate: certificate `c` expired more than the one-day clock-skew
/// margin ago (the same margin as `board_api::load_revoked`, second review
/// M2).  Such a certificate authenticates nowhere, so revoking it is a
/// database-only change: OpenBao is not called (third review N2; OpenBao
/// 2.4.0 answers 400 "not found" for a serial `tidy_cert_store` removed).
const EXPIRED_PAST_MARGIN_SQL: &str = "(c.not_after < now() - interval '1 day')";

/// What an approved revocation revokes (migration 0010) and whether it bans
/// the key (migration 0011).
///
/// Renewal re-signs the same public key, so a key can be on several
/// certificates at once (a retired predecessor and its successor).  `Key`
/// revokes the named certificate and every other non-revoked certificate of
/// the tenant with the same key, in the one approved action, AND bans the
/// key: it is never issued or renewed again in this tenant
/// (`revoked_keys`).  `Certificate` revokes only the named one and bans
/// nothing; the outcome and its audit row then list the certificates on
/// that key that are still live, so the operator is never told a bare
/// "revoked" while the key still authenticates.
///
/// No default (third review N1): a request that names no scope is
/// `Certificate` when the key has no live sibling, and is refused with
/// `IssuanceError::ScopeRequired` when it has one (`request_revocation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationScope {
    Certificate,
    Key,
}

impl RevocationScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Certificate => "certificate",
            Self::Key => "key",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "certificate" => Some(Self::Certificate),
            "key" => Some(Self::Key),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Actor {
    user_id: Uuid,
    tenant_id: Uuid,
}

impl Actor {
    pub const fn new(user_id: Uuid, tenant_id: Uuid) -> Self {
        Self { user_id, tenant_id }
    }

    fn audit_label(self) -> String {
        format!("user:{}", self.user_id)
    }
}

/// Appends the audit row for a request transition inside the same
/// transaction, so the row commits (or rolls back) with the change.
async fn audit_request(
    transaction: &mut Transaction<'_, Postgres>,
    actor: Actor,
    action: &str,
    serial: Option<&str>,
    outcome: &RequestOutcome,
    request_kind: &str,
) -> Result<(), IssuanceError> {
    // A revocation that leaves the same key live elsewhere never audits as
    // a bare "revoked" (second review I1, scenario B).
    let result = match (request_kind, outcome.status.as_str()) {
        ("revocation", "issued") if !outcome.live_key_siblings.is_empty() => {
            "revoked_key_still_live"
        }
        ("revocation", "issued") => "revoked",
        (_, status) => status,
    };
    let mut details = serde_json::json!({
        "request_id": outcome.request_id,
        "request_kind": request_kind,
        "certificate_id": outcome.certificate_id,
    });
    if let Some(scope) = outcome.revocation_scope {
        details["revocation_scope"] = serde_json::Value::from(scope);
    }
    if !outcome.revoked_serials.is_empty() {
        details["revoked_serials"] = serde_json::json!(outcome.revoked_serials);
    }
    if !outcome.live_key_siblings.is_empty() {
        details["live_key_siblings"] = serde_json::json!(outcome.live_key_siblings);
    }
    if !outcome.skipped_openbao_serials.is_empty() {
        details["skipped_openbao_serials"] = serde_json::json!(outcome.skipped_openbao_serials);
    }
    audit::record_with_details(
        &mut **transaction,
        TenantScope::new(actor.tenant_id),
        &actor.audit_label(),
        action,
        serial.or(outcome.serial.as_deref()),
        result,
        &details,
    )
    .await
    .map(|_| ())
    .map_err(|_| IssuanceError::Database)
}

fn pending(request_id: Uuid) -> RequestOutcome {
    RequestOutcome {
        request_id,
        certificate_id: None,
        serial: None,
        status: "pending".to_owned(),
        revocation_scope: None,
        revoked_serials: Vec::new(),
        live_key_siblings: Vec::new(),
        skipped_openbao_serials: Vec::new(),
    }
}

#[derive(Debug, Clone)]
pub struct IssueInput {
    pub certificate_kind: CertificateKind,
    pub group_id: Uuid,
    pub board_id: Option<Uuid>,
    pub csr: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestOutcome {
    pub request_id: Uuid,
    pub certificate_id: Option<Uuid>,
    pub serial: Option<String>,
    pub status: String,
    /// Revocations only: `"key"` or `"certificate"` (migration 0010).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revocation_scope: Option<&'static str>,
    /// Executed key-scope revocations: every serial revoked by this action,
    /// the named certificate first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub revoked_serials: Vec<String>,
    /// Revocations: serials of OTHER certificates on the same public key
    /// that are still live (issued, or retired with an open hand-off).  For
    /// a pending request, what shares the key now; for an executed
    /// certificate-only revocation, what the key still authenticates as.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub live_key_siblings: Vec<String>,
    /// Executed revocations: serials revoked in the database only, because
    /// they expired more than the one-day margin ago (third review N2).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_openbao_serials: Vec<String>,
}

#[derive(Debug)]
pub enum IssuanceError {
    Forbidden,
    /// The approver and the requester are not independent: one enrolled
    /// the other, or one person enrolled both (`users::inviter_related`,
    /// gate I6).  Told apart from `Forbidden` so the portal names the
    /// remedy.
    NotIndependent,
    NotFound,
    Conflict,
    InvalidCsr,
    KeyPolicy,
    InvalidInput,
    QuotaExceeded,
    /// The CSR's public key was banned in this tenant by a key-scope
    /// revocation (second review I1, third review N1; migration 0011): it is
    /// never issued or renewed again.
    KeyRevoked,
    /// A revocation named no scope while the key is live on another
    /// certificate (third review N1): the caller must say `key` or
    /// `certificate`.
    ScopeRequired,
    /// Renewal of a board certificate that has not checked in yet while its
    /// own predecessor's hand-off is open: the board, which still holds only
    /// the predecessor, would be stranded (second review M3).
    HandoffOpen,
    /// The request needs a second person and the tenant has no active
    /// approver who could give it (C1: recovery always needs one).
    NoEligibleApprover,
    /// The request stayed pending longer than `PENDING_REQUEST_TTL_DAYS`.
    Expired,
    /// The requester's account was deactivated while the request waited.
    /// Disabling an account through `users` already marks its pending
    /// requests `cancelled` (migration 0019, except a retry-needed
    /// revocation); this covers an account deactivated any other way.
    RequesterInactive,
    /// The board is deactivated: its certificate is neither issued nor
    /// renewed until it is reactivated.
    BoardInactive,
    /// A renewal of a certificate whose revocation is pending (scoped review
    /// m3): the renewal would carry the suspect key past the revocation.
    RevocationPending,
    /// Workstation/recovery `group_id` names no group of this tenant (M10).
    UnknownGroup,
    /// A revocation whose earlier attempt failed part-way (OpenBao may have
    /// revoked some serials): it cannot be refused, withdrawn or expire,
    /// only retried (`retry_needed_sql`).
    RetryNeeded,
    /// An unapproved revocation whose recomputed targets include a recovery
    /// certificate (C1(b), checked again at execution).
    RecoveryNeedsApproval,
    /// The process is draining (graceful shutdown, CR-008): the operation
    /// was not started, or a revocation stopped between its OpenBao calls
    /// (then retry-needed, migration 0013).  503 with `Retry-After`.
    ShuttingDown,
    OpenBao(OpenBaoError),
    Database,
}

impl fmt::Display for IssuanceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Forbidden => "actor is not authorized for this request",
            Self::NotIndependent => "the approver and the requester are not independent",
            Self::NotFound => "tenant-scoped resource was not found",
            Self::Conflict => "request is terminal or its source is no longer active",
            Self::InvalidCsr => "CSR parsing or proof-of-possession verification failed",
            Self::KeyPolicy => "CSR key is not permitted by tenant policy",
            Self::InvalidInput => "request fields are invalid",
            Self::QuotaExceeded => "live certificate quota is exhausted",
            Self::KeyRevoked => "public key was banned by a key-scope revocation in this tenant",
            Self::ScopeRequired => {
                "the key is live on another certificate; the revocation must name its scope"
            }
            Self::HandoffOpen => {
                "board has not checked in with this certificate; its predecessor's hand-off is open"
            }
            Self::NoEligibleApprover => "the request needs a second person and none is eligible",
            Self::Expired => "the request expired before it was decided",
            Self::RequesterInactive => "the requester's account is deactivated",
            Self::BoardInactive => "the board is deactivated",
            Self::RevocationPending => "a revocation of this certificate is pending",
            Self::UnknownGroup => "the group is not a group of this tenant",
            Self::RetryNeeded => "the revocation failed part-way and must be retried",
            Self::RecoveryNeedsApproval => "the revocation would revoke a recovery certificate",
            Self::ShuttingDown => "the service is shutting down",
            Self::OpenBao(_) => "OpenBao issuance or revocation failed",
            Self::Database => "database operation failed",
        })
    }
}

impl Error for IssuanceError {}

impl From<sqlx::Error> for IssuanceError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

impl From<OpenBaoError> for IssuanceError {
    fn from(error: OpenBaoError) -> Self {
        Self::OpenBao(error)
    }
}

impl From<CsrError> for IssuanceError {
    fn from(error: CsrError) -> Self {
        match error {
            CsrError::KeyPolicy => Self::KeyPolicy,
            _ => Self::InvalidCsr,
        }
    }
}

#[derive(Debug, FromRow)]
struct PolicyRow {
    issuing_ca: String,
    board_validity_days: i32,
    workstation_validity_days: i32,
    recovery_validity_days: i32,
    allowed_key_types: Vec<String>,
    rsa_key_sizes: Vec<i32>,
    board_quota: i32,
    workstation_quota: i32,
    approval_mode: String,
}

impl PolicyRow {
    fn validity(&self, kind: CertificateKind) -> i32 {
        match kind {
            CertificateKind::Board => self.board_validity_days,
            CertificateKind::Workstation => self.workstation_validity_days,
            CertificateKind::Recovery => self.recovery_validity_days,
        }
    }

    /// Recovery requests (issue, renewal = replacement, revocation) ALWAYS
    /// need a second person, whatever `approval_mode` says (whole-service
    /// review C1): the recovery certificate is the recipient every USB
    /// export of the group is encrypted to, the one the hospital holds for
    /// recovery, so swapping it is never a one-person action.  Workstation
    /// certificates are export recipients too (final-fix review m7): with
    /// `approval_mode = all` they need a second person as well, in the
    /// weaker modes one admin can add one alone (the portal warns), and
    /// leaving `all` is itself a weakening change that needs a second
    /// person.  A tenant without an active approver cannot get a recovery
    /// certificate (`ensure_eligible_approver`).
    fn requires_approval(&self, request_kind: &str, kind: CertificateKind) -> bool {
        if kind == CertificateKind::Recovery {
            return true;
        }
        match self.approval_mode.as_str() {
            "all" => true,
            "revoke+recovery" => request_kind == "revocation" || kind == CertificateKind::Recovery,
            "off" => false,
            _ => true,
        }
    }
}

#[derive(Debug, FromRow)]
struct IssuerRow {
    id: Uuid,
    mount: String,
    role_board: String,
    role_workstation: String,
    role_recovery: String,
    certificate_der: Vec<u8>,
}

impl IssuerRow {
    fn role(&self, kind: CertificateKind) -> &str {
        match kind {
            CertificateKind::Board => &self.role_board,
            CertificateKind::Workstation => &self.role_workstation,
            CertificateKind::Recovery => &self.role_recovery,
        }
    }
}

#[derive(Debug, FromRow)]
struct RequestRow {
    id: Uuid,
    tenant_id: Uuid,
    certificate_id: Option<Uuid>,
    requested_by: Uuid,
    approved_by: Option<Uuid>,
    request_kind: String,
    certificate_kind: String,
    status: String,
    csr_der: Option<Vec<u8>>,
    group_id: Option<Uuid>,
    board_id: Option<Uuid>,
    assigned_name: Option<String>,
    public_key_der: Option<Vec<u8>>,
    validity_days: Option<i32>,
    issuing_ca_id: Option<Uuid>,
    replaces_certificate_id: Option<Uuid>,
    revocation_scope: Option<String>,
    /// Diverged revocation (migration 0013, `retry_needed_sql`).
    retry_needed: bool,
}

impl RequestRow {
    fn kind(&self) -> Result<CertificateKind, IssuanceError> {
        CertificateKind::parse(&self.certificate_kind).ok_or(IssuanceError::Conflict)
    }
}

pub async fn submit_issue(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    input: IssueInput,
) -> Result<RequestOutcome, IssuanceError> {
    submit_issue_with(pool, client, actor, input, &OpenBaoLimits::default()).await
}

/// [`submit_issue`] under `limits` (the portal passes the process drain
/// state, graceful shutdown CR-008).
pub async fn submit_issue_with(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    input: IssueInput,
    limits: &OpenBaoLimits,
) -> Result<RequestOutcome, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_admin").await?;
    let verified = csr::parse_and_verify(&input.csr)?;
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    let policy = lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    verified.check_policy(&policy.allowed_key_types, &policy.rsa_key_sizes)?;
    ensure_key_not_revoked(&mut transaction, actor.tenant_id, verified.public_key_der()).await?;
    validate_board_shape(&mut transaction, actor.tenant_id, &input).await?;
    validate_group(&mut transaction, actor.tenant_id, &input).await?;
    let issuer = load_issuer_by_selection(&mut transaction, actor.tenant_id, &policy.issuing_ca)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let request_id = Uuid::new_v4();
    let kind = input.certificate_kind;
    let assigned_name = format!("{}-{}", kind.as_str(), request_id.simple());
    let approval_required = policy.requires_approval("issue", kind);
    if kind == CertificateKind::Recovery {
        ensure_eligible_approver(&mut transaction, actor).await?;
    }
    let replaces_certificate_id = if kind == CertificateKind::Recovery {
        active_recovery_row_for_update(&mut transaction, actor.tenant_id, input.group_id).await?
    } else {
        None
    };
    let status = if approval_required {
        "pending"
    } else {
        "approved"
    };
    sqlx::query(
        "INSERT INTO requests \
         (id, tenant_id, requested_by, request_kind, certificate_kind, status, csr_der, \
          group_id, board_id, assigned_name, public_key_der, validity_days, issuing_ca_id, \
          replaces_certificate_id, approval_required) \
         VALUES ($1, $2, $3, 'issue', $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(request_id)
    .bind(actor.tenant_id)
    .bind(actor.user_id)
    .bind(kind.as_str())
    .bind(status)
    .bind(verified.der())
    .bind(input.group_id)
    .bind(input.board_id)
    .bind(&assigned_name)
    .bind(verified.public_key_der())
    .bind(policy.validity(kind))
    .bind(issuer.id)
    .bind(replaces_certificate_id)
    .bind(approval_required)
    .execute(&mut *transaction)
    .await?;
    if approval_required {
        let outcome = pending(request_id);
        audit_request(
            &mut transaction,
            actor,
            "certificate_requested",
            None,
            &outcome,
            "issue",
        )
        .await?;
        transaction.commit().await?;
        return Ok(outcome);
    }
    let request = load_request_for_update(&mut transaction, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let outcome =
        execute_certificate_request(&mut transaction, client, &policy, &request, limits).await?;
    audit_request(
        &mut transaction,
        actor,
        "certificate_requested",
        None,
        &outcome,
        "issue",
    )
    .await?;
    transaction.commit().await?;
    Ok(outcome)
}

pub async fn request_renewal(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    certificate_id: Uuid,
) -> Result<RequestOutcome, IssuanceError> {
    request_renewal_with(
        pool,
        client,
        actor,
        certificate_id,
        &OpenBaoLimits::default(),
    )
    .await
}

/// [`request_renewal`] under `limits` (the portal passes the process drain
/// state, graceful shutdown CR-008).
pub async fn request_renewal_with(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    certificate_id: Uuid,
    limits: &OpenBaoLimits,
) -> Result<RequestOutcome, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_admin").await?;
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    let policy = lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    let source = load_certificate_for_update(&mut transaction, actor.tenant_id, certificate_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    ensure_source_active(&source)?;
    let kind = source_kind(&source)?;
    let source_serial = source
        .try_get::<String, _>("serial")
        .map_err(|_| IssuanceError::Database)?;
    let csr_der = source
        .try_get::<Option<Vec<u8>>, _>("csr_der")
        .map_err(|_| IssuanceError::Database)?
        .ok_or(IssuanceError::Conflict)?;
    let public_key_der = source
        .try_get::<Option<Vec<u8>>, _>("public_key_der")
        .map_err(|_| IssuanceError::Database)?
        .ok_or(IssuanceError::Conflict)?;
    let assigned_name = source
        .try_get::<Option<String>, _>("assigned_name")
        .map_err(|_| IssuanceError::Database)?
        .ok_or(IssuanceError::Conflict)?;
    let verified = csr::parse_and_verify(&csr_der)?;
    if verified.public_key_der() != public_key_der {
        return Err(IssuanceError::Conflict);
    }
    verified.check_policy(&policy.allowed_key_types, &policy.rsa_key_sizes)?;
    ensure_key_not_revoked(&mut transaction, actor.tenant_id, &public_key_der).await?;
    ensure_no_open_predecessor_handoff(&mut transaction, actor.tenant_id, certificate_id).await?;
    ensure_no_pending_revocation(&mut transaction, actor.tenant_id, &public_key_der).await?;
    let issuer = load_issuer_by_selection(&mut transaction, actor.tenant_id, &policy.issuing_ca)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let request_id = Uuid::new_v4();
    let approval_required = policy.requires_approval("renewal", kind);
    if kind == CertificateKind::Recovery {
        ensure_eligible_approver(&mut transaction, actor).await?;
    }
    let status = if approval_required {
        "pending"
    } else {
        "approved"
    };
    sqlx::query(
        "INSERT INTO requests \
         (id, tenant_id, certificate_id, requested_by, request_kind, certificate_kind, status, \
          csr_der, group_id, board_id, assigned_name, public_key_der, validity_days, \
          issuing_ca_id, replaces_certificate_id, approval_required) \
         VALUES ($1, $2, $3, $4, 'renewal', $5, $6, $7, $8, $9, $10, $11, $12, $13, $3, $14)",
    )
    .bind(request_id)
    .bind(actor.tenant_id)
    .bind(certificate_id)
    .bind(actor.user_id)
    .bind(kind.as_str())
    .bind(status)
    .bind(csr_der)
    .bind(source.get::<Uuid, _>("group_id"))
    .bind(source.get::<Option<Uuid>, _>("board_id"))
    .bind(assigned_name)
    .bind(public_key_der)
    .bind(policy.validity(kind))
    .bind(issuer.id)
    .bind(approval_required)
    .execute(&mut *transaction)
    .await?;
    if approval_required {
        let outcome = pending(request_id);
        audit_request(
            &mut transaction,
            actor,
            "certificate_renewal_requested",
            Some(&source_serial),
            &outcome,
            "renewal",
        )
        .await?;
        transaction.commit().await?;
        return Ok(outcome);
    }
    let request = load_request_for_update(&mut transaction, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let outcome =
        execute_certificate_request(&mut transaction, client, &policy, &request, limits).await?;
    audit_request(
        &mut transaction,
        actor,
        "certificate_renewal_requested",
        None,
        &outcome,
        "renewal",
    )
    .await?;
    transaction.commit().await?;
    Ok(outcome)
}

pub async fn request_revocation(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    certificate_id: Uuid,
    reason: &str,
    scope: Option<RevocationScope>,
) -> Result<RequestOutcome, IssuanceError> {
    request_revocation_with(
        pool,
        client,
        actor,
        certificate_id,
        reason,
        scope,
        &OpenBaoLimits::default(),
    )
    .await
}

/// [`request_revocation`] under `limits` (the portal passes the process
/// drain state, graceful shutdown CR-008).
pub async fn request_revocation_with(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    certificate_id: Uuid,
    reason: &str,
    scope: Option<RevocationScope>,
    limits: &OpenBaoLimits,
) -> Result<RequestOutcome, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_admin").await?;
    let reason = validate_reason(reason)?;
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    let policy = lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    let source = load_certificate_for_update(&mut transaction, actor.tenant_id, certificate_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    ensure_revocable(&source)?;
    let kind = source_kind(&source)?;
    let siblings_now = live_key_siblings(
        &mut transaction,
        actor.tenant_id,
        &source.get::<Vec<u8>, _>("public_key_der"),
        certificate_id,
    )
    .await?;
    // Third review N1: with a live sibling on the key the two scopes differ
    // in what keeps working, so the caller must choose.  Without one, an
    // absent scope means what "revoke this certificate" says and nothing
    // more: this certificate only, key NOT banned (a ban is always explicit,
    // `scope=key`).
    let scope = match scope {
        Some(scope) => scope,
        None if siblings_now.is_empty() => RevocationScope::Certificate,
        None => return Err(IssuanceError::ScopeRequired),
    };
    let source_serial = source
        .try_get::<String, _>("serial")
        .map_err(|_| IssuanceError::Database)?;
    let issuer_id = source
        .try_get::<Option<Uuid>, _>("issuing_ca_id")
        .map_err(|_| IssuanceError::Database)?
        .ok_or(IssuanceError::Conflict)?;
    let request_id = Uuid::new_v4();
    // C1(b) applies to every certificate the revocation would revoke, not
    // only the named one (security review of 57d3792f, finding 2): a
    // key-scope revocation named on a workstation also revokes a recovery
    // certificate that shares the key.  Re-checked at execution
    // (`execute_revocation`) with the recomputed set.
    let touches_recovery = kind == CertificateKind::Recovery
        || (scope == RevocationScope::Key
            && key_has_live_recovery(
                &mut transaction,
                actor.tenant_id,
                &source.get::<Vec<u8>, _>("public_key_der"),
            )
            .await?);
    let approval_required = policy.requires_approval("revocation", kind) || touches_recovery;
    if touches_recovery {
        ensure_eligible_approver(&mut transaction, actor).await?;
    }
    let status = if approval_required {
        "pending"
    } else {
        "approved"
    };
    sqlx::query(
        "INSERT INTO requests \
         (id, tenant_id, certificate_id, requested_by, request_kind, certificate_kind, status, \
          group_id, board_id, assigned_name, public_key_der, issuing_ca_id, approval_required, \
          revocation_reason, revocation_scope) \
         VALUES ($1, $2, $3, $4, 'revocation', $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(request_id)
    .bind(actor.tenant_id)
    .bind(certificate_id)
    .bind(actor.user_id)
    .bind(kind.as_str())
    .bind(status)
    .bind(source.get::<Uuid, _>("group_id"))
    .bind(source.get::<Option<Uuid>, _>("board_id"))
    .bind(source.get::<Option<String>, _>("assigned_name"))
    .bind(source.get::<Vec<u8>, _>("public_key_der"))
    .bind(issuer_id)
    .bind(approval_required)
    .bind(&reason)
    .bind(scope.as_str())
    .execute(&mut *transaction)
    .await?;
    if approval_required {
        // The pending row records what shares the key NOW, so the requester's
        // audit trail shows it even for a certificate-only request.
        let mut outcome = pending(request_id);
        outcome.revocation_scope = Some(scope.as_str());
        outcome.live_key_siblings = siblings_now;
        audit_request(
            &mut transaction,
            actor,
            "certificate_revocation_requested",
            Some(&source_serial),
            &outcome,
            "revocation",
        )
        .await?;
        transaction.commit().await?;
        return Ok(outcome);
    }
    let request = load_request_for_update(&mut transaction, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let executed = match execute_revocation(
        pool,
        &mut transaction,
        actor,
        client,
        &request,
        &reason,
        limits,
    )
    .await
    {
        Ok(executed) => executed,
        // Review round 1 (controller ruling): an interrupted multi-target
        // revocation that OpenBao already partly executed is kept, not rolled
        // back with its never-stored request (`park_direct`).
        Err(failure) if failure.interrupted_after_revoke() => {
            return Err(failure.park_direct(pool, transaction, actor).await)
        }
        Err(failure) => return Err(failure.finish(pool, transaction, actor, false).await),
    };
    // F-1: OpenBao has revoked; a failure from here on is a divergence with
    // a failure row (the direct request was never stored: nothing to mark).
    if let Err(cause) = audit_request(
        &mut transaction,
        actor,
        "certificate_revocation_requested",
        None,
        &executed.outcome,
        "revocation",
    )
    .await
    {
        return Err(executed
            .diverged(cause)
            .finish(pool, transaction, actor, false)
            .await);
    }
    if let Err(error) = transaction.commit().await {
        return Err(executed
            .diverged(error.into())
            .recover_unheld(pool, actor, false)
            .await);
    }
    Ok(executed.outcome)
}

pub async fn approve(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    request_id: Uuid,
) -> Result<RequestOutcome, IssuanceError> {
    approve_with(pool, client, actor, request_id, &OpenBaoLimits::default()).await
}

/// [`approve`] under `limits` (the portal passes the process drain state,
/// graceful shutdown CR-008).
pub async fn approve_with(
    pool: &PgPool,
    client: &OpenBaoClient,
    actor: Actor,
    request_id: Uuid,
    limits: &OpenBaoLimits,
) -> Result<RequestOutcome, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_approver").await?;
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, "hospital_approver").await?;
    let policy = lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, "hospital_approver").await?;
    let request = load_request_for_update(&mut transaction, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    if request.status != "pending" {
        return Err(IssuanceError::Conflict);
    }
    if request.requested_by == actor.user_id || request.approved_by.is_some() {
        return Err(IssuanceError::Forbidden);
    }
    // Gate I6 review fix round 1: the approver is not the requester's
    // second person when either held the other's enrolment token
    // (`users::inviter_related`).  Refused before any OpenBao call or
    // started row, and not audited (like every refused approval).
    if crate::users::inviter_related(&mut transaction, actor.user_id, request.requested_by).await? {
        return Err(IssuanceError::NotIndependent);
    }
    if expire_if_stale(&mut transaction, request.tenant_id, request.id).await? {
        transaction.commit().await?;
        return Err(IssuanceError::Expired);
    }
    // Minor M4: a request filed by an account that was deactivated while it
    // waited is not executed; the approver refuses it instead.  Not for a
    // retry-needed revocation (final-fix review I-2): its retry reconciles
    // what OpenBao already did, it is not a new action of the requester.
    if !request.retry_needed
        && !user_is_active(&mut transaction, request.tenant_id, request.requested_by).await?
    {
        return Err(IssuanceError::RequesterInactive);
    }
    // SAVEPOINT after the policy and request rows are locked (security
    // review of 53c317e9, finding 2): a diverged revocation rolls back to
    // here, keeps both locks, and marks itself retry-needed before anyone
    // else can decide the row (`RevocationFailure::record_held`).
    let mut execution = sqlx::Acquire::begin(&mut *transaction).await?;
    let changed = sqlx::query(&format!(
        "UPDATE requests r SET status = 'approved', approved_by = $3, decided_at = now() \
         WHERE r.tenant_id = $1 AND r.id = $2 AND r.requested_by <> $3 AND {}",
        counts_as_pending_sql("r")
    ))
    .bind(actor.tenant_id)
    .bind(request_id)
    .bind(actor.user_id)
    .execute(&mut *execution)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(IssuanceError::Conflict);
    }
    let request = load_request_for_update(&mut execution, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let outcome = if request.request_kind == "revocation" {
        let reason = sqlx::query_scalar::<_, String>(
            "SELECT revocation_reason FROM requests WHERE tenant_id = $1 AND id = $2",
        )
        .bind(actor.tenant_id)
        .bind(request_id)
        .fetch_one(&mut *execution)
        .await?;
        let failure = match execute_revocation(
            pool,
            &mut execution,
            actor,
            client,
            &request,
            &reason,
            limits,
        )
        .await
        {
            Ok(executed) => {
                // F-1: `request_approved` is appended INSIDE the savepoint,
                // so its failure is handled like any divergence below.
                match audit_request(
                    &mut execution,
                    actor,
                    "request_approved",
                    None,
                    &executed.outcome,
                    "revocation",
                )
                .await
                {
                    Ok(()) => {
                        if let Err(error) = execution.commit().await {
                            // RELEASE failed: the transaction is unusable.
                            return Err(executed
                                .diverged(error.into())
                                .finish(pool, transaction, actor, true)
                                .await);
                        }
                        if let Err(error) = transaction.commit().await {
                            return Err(executed
                                .diverged(error.into())
                                .recover_unheld(pool, actor, true)
                                .await);
                        }
                        return Ok(executed.outcome);
                    }
                    Err(cause) => executed.diverged(cause),
                }
            }
            Err(failure) => failure,
        };
        match failure {
            // Nothing diverged: drop both levels, the request stays pending.
            RevocationFailure::Refused(error) => return Err(error),
            // Rolled back to the savepoint: the request is `pending` again
            // (retry-needed when OpenBao revoked anything), still locked.
            failure => {
                if execution.rollback().await.is_err() {
                    // Fallback: everything rolls back; the mark is still
                    // attempted as its own statement (`finish`, mark=true).
                    return Err(failure.finish(pool, transaction, actor, true).await);
                }
                return Err(failure.record_held(pool, transaction, actor).await);
            }
        }
    } else {
        execute_certificate_request(&mut execution, client, &policy, &request, limits).await?
    };
    execution.commit().await?;
    audit_request(
        &mut transaction,
        actor,
        "request_approved",
        None,
        &outcome,
        &request.request_kind,
    )
    .await?;
    transaction.commit().await?;
    Ok(outcome)
}

async fn execute_certificate_request(
    transaction: &mut Transaction<'_, Postgres>,
    client: &OpenBaoClient,
    policy: &PolicyRow,
    request: &RequestRow,
    limits: &OpenBaoLimits,
) -> Result<RequestOutcome, IssuanceError> {
    if request.status != "approved" || request.request_kind == "revocation" {
        return Err(IssuanceError::Conflict);
    }
    let kind = request.kind()?;
    let group_id = request.group_id.ok_or(IssuanceError::Conflict)?;
    let csr_der = request.csr_der.as_deref().ok_or(IssuanceError::Conflict)?;
    let public_key_der = request
        .public_key_der
        .as_deref()
        .ok_or(IssuanceError::Conflict)?;
    let assigned_name = request
        .assigned_name
        .as_deref()
        .ok_or(IssuanceError::Conflict)?;
    let validity_days = request.validity_days.ok_or(IssuanceError::Conflict)?;
    let verified = csr::parse_and_verify(csr_der)?;
    if verified.public_key_der() != public_key_der {
        return Err(IssuanceError::Conflict);
    }
    verified.check_policy(&policy.allowed_key_types, &policy.rsa_key_sizes)?;
    // Re-checked at execution: a key revoked while this request was pending
    // is refused here too.
    ensure_key_not_revoked(transaction, request.tenant_id, public_key_der).await?;
    let issuer_id = request.issuing_ca_id.ok_or(IssuanceError::Conflict)?;
    let issuer = load_issuer_by_id(transaction, request.tenant_id, issuer_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    let mut predecessor = request.replaces_certificate_id;
    if request.request_kind == "renewal" {
        let source = predecessor.ok_or(IssuanceError::Conflict)?;
        let source_row = load_certificate_for_update(transaction, request.tenant_id, source)
            .await?
            .ok_or(IssuanceError::NotFound)?;
        ensure_source_active(&source_row)?;
        ensure_no_open_predecessor_handoff(transaction, request.tenant_id, source).await?;
        ensure_no_pending_revocation(transaction, request.tenant_id, public_key_der).await?;
        if kind == CertificateKind::Board {
            let board_id = request.board_id.ok_or(IssuanceError::Conflict)?;
            ensure_board_active(transaction, request.tenant_id, board_id).await?;
        }
    } else {
        match kind {
            CertificateKind::Recovery => {
                predecessor =
                    active_recovery_row_for_update(transaction, request.tenant_id, group_id)
                        .await?;
                sqlx::query(
                    "UPDATE requests SET replaces_certificate_id = $3 \
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(request.tenant_id)
                .bind(request.id)
                .bind(predecessor)
                .execute(&mut **transaction)
                .await?;
            }
            CertificateKind::Board => {
                let board_id = request.board_id.ok_or(IssuanceError::Conflict)?;
                ensure_board_active(transaction, request.tenant_id, board_id).await?;
                let existing = sqlx::query_scalar::<_, Uuid>(
                    "SELECT id FROM certificates \
                     WHERE tenant_id = $1 AND board_id = $2 AND kind = 'board' \
                       AND status = 'issued' LIMIT 1",
                )
                .bind(request.tenant_id)
                .bind(board_id)
                .fetch_optional(&mut **transaction)
                .await?;
                if existing.is_some() {
                    return Err(IssuanceError::Conflict);
                }
                enforce_quota(transaction, request.tenant_id, kind, policy.board_quota).await?;
            }
            CertificateKind::Workstation => {
                enforce_quota(
                    transaction,
                    request.tenant_id,
                    kind,
                    policy.workstation_quota,
                )
                .await?;
            }
        }
    }
    // Graceful shutdown (CR-008, review round 1): no OpenBao call STARTS
    // after the drain began.  A task admitted before it may have waited
    // here for the pool or the policy row lock (up to sqlx's 30 s acquire
    // timeout); a sign started now could outlive the grace.  Nothing reached
    // OpenBao: the caller's transaction rolls back, a pending request stays
    // pending, and the client gets 503 + Retry-After.
    if limits.shutdown.is_draining() {
        return Err(IssuanceError::ShuttingDown);
    }
    let csr_pem = der_to_pem(csr_der, "CERTIFICATE REQUEST");
    let signed = client
        .sign(&SignInstruction {
            mount: &issuer.mount,
            role: issuer.role(kind),
            csr_pem: &csr_pem,
            assigned_name,
            tenant_id: request.tenant_id,
            kind,
            validity_days,
            expected_public_key_der: public_key_der,
            issuing_ca_der: &issuer.certificate_der,
        })
        .await?;
    if let Some(predecessor) = predecessor {
        // A renewed BOARD certificate opens a bounded hand-off (migrations
        // 0008/0009): the predecessor may fetch the bundle carrying its
        // successor until the successor checks in, for at most
        // RENEWAL_HANDOFF_DAYS.  Every other retirement opens none.
        let handoff = request.request_kind == "renewal" && kind == CertificateKind::Board;
        let retired = sqlx::query(
            "UPDATE certificates SET status = 'retired', \
                    handoff_expires_at = CASE WHEN $3 THEN now() + make_interval(days => $4) END \
             WHERE tenant_id = $1 AND id = $2 AND status = 'issued'",
        )
        .bind(request.tenant_id)
        .bind(predecessor)
        .bind(handoff)
        .bind(RENEWAL_HANDOFF_DAYS)
        .execute(&mut **transaction)
        .await?;
        if retired.rows_affected() != 1 {
            return Err(IssuanceError::Conflict);
        }
    }
    let certificate_id = Uuid::new_v4();
    let renewed_from = (request.request_kind == "renewal")
        .then_some(predecessor)
        .flatten();
    sqlx::query(
        "INSERT INTO certificates \
         (id, tenant_id, group_id, board_id, serial, kind, certificate_der, public_key_der, \
          not_before, not_after, request_id, issuing_ca_id, csr_der, assigned_name, renewed_from_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
    )
    .bind(certificate_id)
    .bind(request.tenant_id)
    .bind(group_id)
    .bind(request.board_id)
    .bind(&signed.serial)
    .bind(kind.as_str())
    .bind(&signed.certificate_der)
    .bind(public_key_der)
    .bind(signed.not_before)
    .bind(signed.not_after)
    .bind(request.id)
    .bind(issuer.id)
    .bind(csr_der)
    .bind(assigned_name)
    .bind(renewed_from)
    .execute(&mut **transaction)
    .await?;
    mark_request_issued(transaction, request, certificate_id).await?;
    // Zero-trust grants follow a renewal (migration 0022): same scope, new
    // fingerprint, the old one revoked in its group.  No approval: the
    // scope does not change.  Before the group locks; audited after them
    // (audit.rs lock order).
    let carries = match renewed_from {
        Some(predecessor) => {
            crate::zt_clients::carry_on_renewal(
                transaction,
                request.tenant_id,
                predecessor,
                certificate_id,
                group_id,
                &signed.certificate_der,
            )
            .await?
        }
        None => Vec::new(),
    };
    let mut groups = carries
        .iter()
        .map(|carry| carry.old_group_id)
        .collect::<std::collections::BTreeSet<_>>();
    groups.insert(group_id);
    for group in groups {
        crate::scheduler::enqueue_dirty(transaction, request.tenant_id, group).await?;
    }
    if let Some(predecessor) = renewed_from {
        crate::zt_clients::audit_carries(
            transaction,
            TenantScope::new(request.tenant_id),
            "system:renewal",
            predecessor,
            certificate_id,
            &carries,
        )
        .await
        .map_err(|error| match error {
            crate::audit::AuditError::Database(error) => IssuanceError::from(error),
            crate::audit::AuditError::InvalidField(_) => IssuanceError::Conflict,
        })?;
    }
    Ok(RequestOutcome {
        request_id: request.id,
        certificate_id: Some(certificate_id),
        serial: Some(signed.serial),
        status: "issued".to_owned(),
        revocation_scope: None,
        revoked_serials: Vec::new(),
        live_key_siblings: Vec::new(),
        skipped_openbao_serials: Vec::new(),
    })
}

/// Executes an approved revocation (third review N2: ordered so a partial
/// OpenBao failure always leaves a trace).
///
/// Phase 1 calls OpenBao: the siblings first (key scope, in id order), the
/// NAMED certificate last, so a failing sibling never leaves the named
/// certificate revoked in OpenBao but `issued` here.  Targets that expired
/// more than the one-day margin ago are not sent to OpenBao at all
/// (`EXPIRED_PAST_MARGIN_SQL`).  Phase 2 then updates the database and
/// writes the per-certificate audit rows, and for key scope bans the key
/// (`revoked_keys`, migration 0011).
///
/// OpenBao 2.4.0 `pki/revoke`, measured against the dev container
/// (2026-11-26): an already revoked serial answers 200 with the original
/// `revocation_time` (idempotent); an expired serial still in storage
/// answers 200 with a warning and is not added to the CRL; an unknown or
/// tidied serial answers 400 "certificate with serial … not found".  So a
/// retry after a partial failure converges: what OpenBao already revoked
/// succeeds again.
///
/// On any failure the caller hands the transaction to
/// `RevocationFailure::finish`, which rolls back and, when OpenBao was
/// involved, audits the attempt (with the serials OpenBao DID revoke)
/// outside the rolled-back transaction.
async fn execute_revocation(
    pool: &PgPool,
    transaction: &mut Transaction<'_, Postgres>,
    actor: Actor,
    client: &OpenBaoClient,
    request: &RequestRow,
    reason: &str,
    limits: &OpenBaoLimits,
) -> Result<Executed, RevocationFailure> {
    if request.status != "approved" || request.request_kind != "revocation" {
        return Err(IssuanceError::Conflict.into());
    }
    // NULL = a request filed before migration 0010: certificate only, as
    // asked at the time.
    let scope = match request.revocation_scope.as_deref() {
        None => RevocationScope::Certificate,
        Some(value) => RevocationScope::parse(value).ok_or(IssuanceError::Conflict)?,
    };
    let certificate_id = request.certificate_id.ok_or(IssuanceError::Conflict)?;
    let certificate = load_certificate_for_update(transaction, request.tenant_id, certificate_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    // A retry of a diverged revocation converges when another request
    // revoked the named certificate meanwhile (final-fix review I-2):
    // already-revoked targets are skipped below, not a Conflict.
    if !(request.retry_needed && certificate.get::<String, _>("status") == "revoked") {
        ensure_revocable(&certificate)?;
    }
    let public_key_der = certificate.get::<Vec<u8>, _>("public_key_der");
    // The named certificate plus, for key scope, every other issued or
    // retired certificate on the key.  Recomputed now, not at request time:
    // a successor created by a renewal approved while this request was
    // pending is covered too (second review I1, scenario B).  Locked in id
    // order.  Serialised against a concurrent issue of the same key by the
    // tenant policy row lock every caller holds (`ensure_key_not_revoked`).
    let rows = sqlx::query(&format!(
        "SELECT c.id, c.serial, c.issuing_ca_id, c.group_id, c.kind, \
                {EXPIRED_PAST_MARGIN_SQL} AS long_expired, \
                c.status = 'revoked' AS already_revoked \
         FROM certificates c \
         WHERE c.tenant_id = $1 \
           AND (c.id = $3 OR ($4 AND {SAME_KEY_SQL} AND c.status IN ('issued', 'retired'))) \
         ORDER BY c.id FOR UPDATE"
    ))
    .bind(request.tenant_id)
    .bind(&public_key_der)
    .bind(certificate_id)
    .bind(scope == RevocationScope::Key)
    .fetch_all(&mut **transaction)
    .await
    .map_err(IssuanceError::from)?;
    let mut named = None;
    let mut siblings = Vec::new();
    for row in &rows {
        let target = RevocationTarget::from_row(row)?;
        if target.id == certificate_id {
            named = Some(target);
        } else {
            siblings.push(target);
        }
    }
    let named = named.ok_or(IssuanceError::Conflict)?;
    // C1(b) on the RECOMPUTED set: a recovery certificate that joined the
    // key after the request was filed is never revoked without a second
    // person (security review of 57d3792f, finding 2).
    if request.approved_by.is_none()
        && (named.recovery || siblings.iter().any(|target| target.recovery))
    {
        return Err(IssuanceError::RecoveryNeedsApproval.into());
    }
    let named_serial = named.serial.clone();
    // The named certificate first in every report, as before.
    let targets = std::iter::once(named).chain(siblings).collect::<Vec<_>>();

    // Every issuer mount is loaded BEFORE the first OpenBao call (scoped
    // review m1): a database error inside the loop, after earlier targets
    // were revoked in OpenBao, would otherwise be reported as an ordinary
    // refusal with no failure audit row.
    let mut mounts = Vec::with_capacity(targets.len());
    for target in &targets {
        let issuer = load_issuer_by_id(transaction, request.tenant_id, target.issuer_id)
            .await?
            .ok_or(IssuanceError::NotFound)?;
        mounts.push(issuer.mount);
    }

    // Graceful shutdown (CR-008, review round 1): the locks are held and
    // nothing reached OpenBao yet.  A task admitted before the drain but
    // delayed on the pool or a lock does not start its FIRST call after the
    // drain began (the in-loop check below covers the calls after the
    // first): a refusal, everything rolls back, no started row, 503 +
    // Retry-After, a pending request stays pending.
    if limits.shutdown.is_draining() {
        return Err(IssuanceError::ShuttingDown.into());
    }

    // Final-fix3 review F-1: a `certificate_revocation_started` row through
    // the POOL, in its own transaction, before the first OpenBao call, so
    // even a process death in phase 1 leaves a trace (scoped review m2).
    // Lock order: this transaction holds the policy, request and
    // certificate rows but no audit head yet; the pool statement takes the
    // head and commits at once (1 -> 2 -> 4, audit.rs).  Never an UPDATE of
    // the locked request row through the pool (it would wait on ourselves).
    // Best effort: a failure is logged and the revocation goes on.
    // Bounded (merge-gate M-2): at most STARTED_ROW_TIMEOUT, pool acquire
    // included, so a busy pool cannot hold this transaction's locks.
    let started = tokio::time::timeout(
        STARTED_ROW_TIMEOUT,
        audit::record_with_details(
            pool,
            TenantScope::new(request.tenant_id),
            &actor.audit_label(),
            "certificate_revocation_started",
            Some(&named_serial),
            "started",
            &serde_json::json!({
                "request_id": request.id,
                "revocation_scope": scope.as_str(),
                "targets": targets.iter().map(|target| target.serial.as_str()).collect::<Vec<_>>(),
            }),
        ),
    )
    .await;
    match started {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => eprintln!(
            "event=revocation_started_audit_failed tenant_id={} request_id={} error={error}",
            request.tenant_id, request.id
        ),
        Err(_) => eprintln!(
            "event=revocation_started_audit_timeout tenant_id={} request_id={}",
            request.tenant_id, request.id
        ),
    }

    // Phase 1: OpenBao, siblings first, the named certificate last.  No
    // audit row has been written in this transaction yet, so the tenant
    // audit head is NOT held across these HTTP calls (lock order, audit.rs).
    //
    // Graceful shutdown (design ruling 4, CR-008): before every OpenBao call
    // after the first, the loop stops when the process drains or the loop
    // deadline passed.  It stops BETWEEN calls, never inside one, and leaves
    // through the divergence path below (retry-needed with the serials
    // OpenBao revoked, migration 0013, which converges on retry), so a drain
    // waits for at most the one call in flight.  At least one call was made
    // by then, so `revoked_in_openbao` is never empty there.
    let deadline = std::time::Instant::now() + limits.loop_deadline;
    let mut revoked_in_openbao = Vec::new();
    let order = (1..targets.len()).chain(std::iter::once(0));
    for index in order {
        let target = &targets[index];
        // Already revoked in certsvc (only on a retry, see above): the
        // request that revoked it also revoked it in OpenBao.
        if target.long_expired || target.already_revoked {
            continue;
        }
        if !revoked_in_openbao.is_empty() {
            let stop = if limits.shutdown.is_draining() {
                Some(("shutdown", IssuanceError::ShuttingDown))
            } else if std::time::Instant::now() >= deadline {
                Some(("deadline", IssuanceError::OpenBao(OpenBaoError::Timeout)))
            } else {
                None
            };
            if let Some((by, cause)) = stop {
                eprintln!(
                    "event=revocation_interrupted tenant_id={} request_id={} by={by} \
                     targets={} revoked={}",
                    request.tenant_id,
                    request.id,
                    targets.len(),
                    revoked_in_openbao.len()
                );
                return Err(RevocationFailure::Diverged {
                    request_id: request.id,
                    scope,
                    named_serial,
                    failed_serial: None,
                    revoked_in_openbao,
                    cause,
                    interrupted: Some(Interrupted {
                        by,
                        target_count: targets.len(),
                    }),
                });
            }
        }
        if let Err(error) = client.revoke(&mounts[index], &target.serial).await {
            return Err(RevocationFailure::Diverged {
                request_id: request.id,
                scope,
                named_serial,
                failed_serial: Some(target.serial.clone()),
                revoked_in_openbao,
                cause: IssuanceError::OpenBao(error),
                interrupted: None,
            });
        }
        revoked_in_openbao.push(target.serial.clone());
    }

    // Phase 2: the database.  A failure here, after OpenBao revoked
    // something, is audited like an OpenBao failure: OpenBao and the
    // database disagree until the retry.
    match apply_revocation(
        transaction,
        actor,
        request,
        reason,
        scope,
        certificate_id,
        &public_key_der,
        targets,
    )
    .await
    {
        Ok(outcome) => Ok(Executed {
            outcome,
            request_id: request.id,
            scope,
            named_serial,
            revoked_in_openbao,
        }),
        Err(cause) if revoked_in_openbao.is_empty() => Err(RevocationFailure::Refused(cause)),
        Err(cause) => Err(RevocationFailure::Diverged {
            request_id: request.id,
            scope,
            named_serial,
            failed_serial: None,
            revoked_in_openbao,
            cause,
            interrupted: None,
        }),
    }
}

/// Phase 2 of `execute_revocation`: the certificate rows, their audit rows,
/// the key ban (key scope), the request row and the dirty groups.
#[allow(clippy::too_many_arguments)]
async fn apply_revocation(
    transaction: &mut Transaction<'_, Postgres>,
    actor: Actor,
    request: &RequestRow,
    reason: &str,
    scope: RevocationScope,
    certificate_id: Uuid,
    public_key_der: &[u8],
    targets: Vec<RevocationTarget>,
) -> Result<RequestOutcome, IssuanceError> {
    let named_serial = targets
        .first()
        .map(|target| target.serial.clone())
        .ok_or(IssuanceError::Conflict)?;
    for target in targets.iter().filter(|target| !target.already_revoked) {
        let changed = sqlx::query(
            "UPDATE certificates SET status = 'revoked', revoked_at = now(), \
                    revocation_reason = $3 \
             WHERE tenant_id = $1 AND id = $2 AND status IN ('issued', 'retired')",
        )
        .bind(request.tenant_id)
        .bind(target.id)
        .bind(reason)
        .execute(&mut **transaction)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(IssuanceError::Conflict);
        }
    }
    // Zero-trust grants of a revoked certificate end with it (migration
    // 0022, fix round 1); audited after the group locks below.
    let mut zt_revoked = Vec::new();
    for target in &targets {
        zt_revoked.extend(
            crate::zt_clients::revoke_for_certificate(
                transaction,
                request.tenant_id,
                target.id,
                request.id,
                &actor.audit_label(),
            )
            .await?,
        );
    }
    // Lock order (audit.rs): the group rows BEFORE the first audit row, as
    // the bundle builder takes them (whole-service review I3).  Writing the
    // per-certificate audit rows first took the tenant audit head and then
    // waited for a group row the builder held while it waited for the head.
    let mut groups = targets
        .iter()
        .map(|target| target.group_id)
        .collect::<Vec<_>>();
    groups.sort_unstable();
    groups.dedup();
    for group in groups {
        crate::scheduler::enqueue_dirty(transaction, request.tenant_id, group).await?;
    }
    crate::zt_clients::audit_certificate_revocations(
        transaction,
        TenantScope::new(request.tenant_id),
        &actor.audit_label(),
        request.id,
        &zt_revoked,
    )
    .await
    .map_err(|_| IssuanceError::Database)?;
    for target in &targets {
        if scope == RevocationScope::Key {
            // One audit row per certificate of the key.
            audit::record_with_details(
                &mut **transaction,
                TenantScope::new(request.tenant_id),
                &actor.audit_label(),
                "certificate_revoked",
                Some(&target.serial),
                "revoked",
                &serde_json::json!({
                    "request_id": request.id,
                    "certificate_id": target.id,
                    "revocation_scope": scope.as_str(),
                    "named_certificate_id": certificate_id,
                    // Final-fix2 review N-4: a retry does not claim to have
                    // revoked what another request already revoked.
                    "openbao": if target.already_revoked {
                        "already_revoked"
                    } else if target.long_expired {
                        "skipped_expired"
                    } else {
                        "revoked"
                    },
                }),
            )
            .await
            .map_err(|_| IssuanceError::Database)?;
        }
    }
    if scope == RevocationScope::Key {
        // Third review N1: the ban is an explicit fact, written only here.
        sqlx::query(
            "INSERT INTO revoked_keys (tenant_id, key_digest, public_key_der, request_id) \
             VALUES ($1, sha256($2), $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(request.tenant_id)
        .bind(public_key_der)
        .bind(request.id)
        .execute(&mut **transaction)
        .await?;
    }
    let completed = sqlx::query(
        "UPDATE requests SET status = 'issued', decided_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'approved'",
    )
    .bind(request.tenant_id)
    .bind(request.id)
    .execute(&mut **transaction)
    .await?;
    if completed.rows_affected() != 1 {
        return Err(IssuanceError::Conflict);
    }
    // Certificate-only: say what the key still authenticates as.  Empty
    // after a key-scope revocation (everything on the key is revoked).
    let live_key_siblings = live_key_siblings(
        transaction,
        request.tenant_id,
        public_key_der,
        certificate_id,
    )
    .await?;
    let skipped_openbao_serials = targets
        .iter()
        .filter(|target| target.long_expired)
        .map(|target| target.serial.clone())
        .collect();
    let revoked_serials = if scope == RevocationScope::Key {
        targets.into_iter().map(|target| target.serial).collect()
    } else {
        Vec::new()
    };
    Ok(RequestOutcome {
        request_id: request.id,
        certificate_id: Some(certificate_id),
        serial: Some(named_serial),
        status: "issued".to_owned(),
        revocation_scope: Some(scope.as_str()),
        revoked_serials,
        live_key_siblings,
        skipped_openbao_serials,
    })
}

/// Bound of the `certificate_revocation_started` write (merge-gate M-2).
const STARTED_ROW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Overall deadline of a revocation's OpenBao loop (design ruling 4): no
/// further OpenBao call STARTS once it has passed, so a key with many
/// certificates cannot hold its row locks for many 30 s OpenBao timeouts in
/// a row; a call started before the deadline still runs to its own timeout.
/// A drain stops the loop at the next call boundary whatever the deadline,
/// so it waits for at most the one call in flight (<= 30 s) plus the 2 s
/// started-row bound: inside the 45 s default grace.
pub const REVOCATION_LOOP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(40);

/// When a running revocation stops between its OpenBao calls: the process
/// drain and the loop deadline (graceful shutdown, CR-008).
#[derive(Clone)]
pub struct OpenBaoLimits {
    shutdown: Shutdown,
    loop_deadline: std::time::Duration,
}

impl OpenBaoLimits {
    /// `REVOCATION_LOOP_DEADLINE`, stopping when `shutdown` drains.
    #[must_use]
    pub fn new(shutdown: Shutdown) -> Self {
        Self {
            shutdown,
            loop_deadline: REVOCATION_LOOP_DEADLINE,
        }
    }

    /// Another loop deadline (tests).
    #[must_use]
    pub fn with_loop_deadline(mut self, loop_deadline: std::time::Duration) -> Self {
        self.loop_deadline = loop_deadline;
        self
    }
}

impl Default for OpenBaoLimits {
    /// A drain state of its own that never drains: the deadline only.
    fn default() -> Self {
        Self::new(Shutdown::new())
    }
}

/// Why a revocation's OpenBao loop stopped between calls.
struct Interrupted {
    /// `shutdown` or `deadline` (audit `interrupted_by`).
    by: &'static str,
    target_count: usize,
}

/// A revocation whose OpenBao calls and database step succeeded, not yet
/// committed.  A failure from here on (the `request_approved` append, the
/// savepoint release, the commit) is still a divergence: OpenBao revoked
/// `revoked_in_openbao` (final-fix3 review F-1).
struct Executed {
    outcome: RequestOutcome,
    request_id: Uuid,
    scope: RevocationScope,
    named_serial: String,
    revoked_in_openbao: Vec<String>,
}

impl Executed {
    /// The failure to handle when a step after phase 2 fails with `cause`:
    /// `Diverged` when OpenBao revoked anything, else a plain refusal.
    fn diverged(&self, cause: IssuanceError) -> RevocationFailure {
        if self.revoked_in_openbao.is_empty() {
            RevocationFailure::Refused(cause)
        } else {
            RevocationFailure::Diverged {
                request_id: self.request_id,
                scope: self.scope,
                named_serial: self.named_serial.clone(),
                failed_serial: None,
                revoked_in_openbao: self.revoked_in_openbao.clone(),
                cause,
                interrupted: None,
            }
        }
    }
}

/// Why `execute_revocation` failed.
enum RevocationFailure {
    /// OpenBao revoked nothing: an ordinary refusal or database error, the
    /// rollback leaves no trace to keep.
    Refused(IssuanceError),
    /// OpenBao and the database may disagree: an OpenBao call failed
    /// (`failed_serial`), or the database step after OpenBao failed (`None`).
    /// `revoked_in_openbao` are the serials OpenBao revoked; the named
    /// certificate goes last, so it is among them only when every sibling
    /// was revoked first.
    Diverged {
        request_id: Uuid,
        scope: RevocationScope,
        named_serial: String,
        failed_serial: Option<String>,
        revoked_in_openbao: Vec<String>,
        cause: IssuanceError,
        /// The loop stopped between calls (drain or deadline), not on a
        /// failure: no call failed, `failed_serial` is `None`.
        interrupted: Option<Interrupted>,
    },
}

impl From<IssuanceError> for RevocationFailure {
    fn from(error: IssuanceError) -> Self {
        Self::Refused(error)
    }
}

impl From<sqlx::Error> for RevocationFailure {
    fn from(error: sqlx::Error) -> Self {
        Self::Refused(error.into())
    }
}

impl RevocationFailure {
    /// The loop stopped between calls (drain or deadline) after OpenBao
    /// revoked at least one serial.
    fn interrupted_after_revoke(&self) -> bool {
        matches!(
            self,
            Self::Diverged {
                interrupted: Some(_),
                revoked_in_openbao,
                ..
            } if !revoked_in_openbao.is_empty()
        )
    }

    /// DIRECT request path, interrupted after OpenBao revoked something
    /// (graceful shutdown CR-008, review round 1 controller ruling).  An
    /// ordinary direct divergence rolls back its never-stored request and
    /// the admin files it again (`finish`); an interrupted one is the
    /// service's own stop and would leave siblings revoked in OpenBao but
    /// live in certsvc with no durable retry handle.  So the request row this
    /// transaction inserted is kept: turned `pending` (phase 1 wrote nothing
    /// else in this transaction, phase 2 never ran), its
    /// `certificate_revocation_requested` row appended, then `record_held`
    /// marks it retry-needed with the revoked serials and audits
    /// `certificate_revocation_failed` under the held locks, exactly the
    /// approval path's state (migration 0013).  It closes like every
    /// retry-needed revocation: an approver other than the requester
    /// approves it again (converges) or abandons it unreconciled.  Lock
    /// order: phase 1 is over, so taking the audit head now is the
    /// documented order.  If parking fails, falls back to `finish` (failure
    /// row only, as before).
    async fn park_direct(
        self,
        pool: &PgPool,
        mut transaction: Transaction<'_, Postgres>,
        actor: Actor,
    ) -> IssuanceError {
        let (request_id, scope, named_serial) = match &self {
            Self::Diverged {
                request_id,
                scope,
                named_serial,
                ..
            } => (*request_id, *scope, named_serial.clone()),
            Self::Refused(_) => return self.finish(pool, transaction, actor, false).await,
        };
        let parked = async {
            let changed = sqlx::query(
                "UPDATE requests SET status = 'pending' \
                 WHERE tenant_id = $1 AND id = $2 AND status = 'approved'",
            )
            .bind(actor.tenant_id)
            .bind(request_id)
            .execute(&mut *transaction)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(IssuanceError::Conflict);
            }
            let mut outcome = pending(request_id);
            outcome.revocation_scope = Some(scope.as_str());
            audit_request(
                &mut transaction,
                actor,
                "certificate_revocation_requested",
                Some(&named_serial),
                &outcome,
                "revocation",
            )
            .await
        }
        .await;
        match parked {
            Ok(()) => self.record_held(pool, transaction, actor).await,
            Err(_) => self.finish(pool, transaction, actor, false).await,
        }
    }

    /// The `certificate_revocation_failed` audit details.  An interrupted
    /// loop (graceful shutdown, CR-008) adds `reason = "interrupted"`, what
    /// stopped it and the counts.
    fn details(
        request_id: Uuid,
        scope: RevocationScope,
        failed_serial: Option<&String>,
        revoked_in_openbao: &[String],
        cause: &IssuanceError,
        retry_needed: bool,
        interrupted: Option<&Interrupted>,
    ) -> serde_json::Value {
        let mut details = serde_json::json!({
            "request_id": request_id,
            "revocation_scope": scope.as_str(),
            "failed_serial": failed_serial,
            "revoked_in_openbao": revoked_in_openbao,
            "error": cause.to_string(),
            "retryable": true,
            "retry_needed": retry_needed,
        });
        if let (Some(interrupted), Some(object)) = (interrupted, details.as_object_mut()) {
            object.insert("reason".to_owned(), "interrupted".into());
            object.insert("interrupted_by".to_owned(), interrupted.by.into());
            object.insert("target_count".to_owned(), interrupted.target_count.into());
            object.insert("revoked_count".to_owned(), revoked_in_openbao.len().into());
        }
        details
    }

    /// DIRECT request path (`request_revocation` without approval): rolls
    /// everything back, then appends the `certificate_revocation_failed`
    /// row in its own statement.  The request was never stored, so there is
    /// nothing to mark; the admin submits it again and OpenBao answers 200
    /// for the serials it already revoked (third review N2).  If even this
    /// row cannot be written the failure is logged (`event=`).
    ///
    /// `mark`: the approval path's fallback (the savepoint rollback failed),
    /// where the request row exists: the retry-needed mark is then written
    /// as its own pool statement first (`pool_mark`).
    async fn finish(
        self,
        pool: &PgPool,
        transaction: Transaction<'_, Postgres>,
        actor: Actor,
        mark: bool,
    ) -> IssuanceError {
        let _ = transaction.rollback().await;
        self.recover_unheld(pool, actor, mark).await
    }

    /// `finish` after the transaction is already gone (a failed COMMIT):
    /// the mark as its own pool statement when `mark`, then the failure row.
    async fn recover_unheld(self, pool: &PgPool, actor: Actor, mark: bool) -> IssuanceError {
        match self {
            Self::Refused(error) => error,
            Self::Diverged {
                request_id,
                scope,
                named_serial,
                failed_serial,
                revoked_in_openbao,
                cause,
                interrupted,
            } => {
                let marked =
                    mark && Self::pool_mark(pool, actor, request_id, &revoked_in_openbao).await;
                let details = Self::details(
                    request_id,
                    scope,
                    failed_serial.as_ref(),
                    &revoked_in_openbao,
                    &cause,
                    marked,
                    interrupted.as_ref(),
                );
                Self::record_or_log(pool, actor, &named_serial, &details, &revoked_in_openbao)
                    .await;
                cause
            }
        }
    }

    /// The retry-needed mark as its own pool statement (fallback paths;
    /// review of the savepoint change).  Returns whether it marked the row.
    /// A failure or a 0-row match is logged loudly with the serials.
    async fn pool_mark(
        pool: &PgPool,
        actor: Actor,
        request_id: Uuid,
        revoked_in_openbao: &[String],
    ) -> bool {
        if revoked_in_openbao.is_empty() {
            return false;
        }
        match sqlx::query(MARK_RETRY_NEEDED_SQL)
            .bind(actor.tenant_id)
            .bind(request_id)
            .bind(revoked_in_openbao)
            .execute(pool)
            .await
        {
            Ok(result) if result.rows_affected() == 1 => true,
            Ok(_) => {
                eprintln!(
                    "event=revocation_retry_mark_lost tenant_id={} request_id={request_id} \
                     revoked_in_openbao={}",
                    actor.tenant_id,
                    revoked_in_openbao.join(",")
                );
                false
            }
            Err(error) => {
                eprintln!(
                    "event=revocation_retry_mark_failed tenant_id={} request_id={request_id} \
                     revoked_in_openbao={} error={error}",
                    actor.tenant_id,
                    revoked_in_openbao.join(",")
                );
                false
            }
        }
    }

    async fn record_or_log(
        pool: &PgPool,
        actor: Actor,
        named_serial: &str,
        details: &serde_json::Value,
        revoked_in_openbao: &[String],
    ) {
        if audit::record_with_details(
            pool,
            TenantScope::new(actor.tenant_id),
            &actor.audit_label(),
            "certificate_revocation_failed",
            Some(named_serial),
            "openbao_failed",
            details,
        )
        .await
        .is_err()
        {
            eprintln!(
                "event=revocation_failure_audit_failed tenant_id={} details={details} \
                 revoked_in_openbao={}",
                actor.tenant_id,
                revoked_in_openbao.join(",")
            );
        }
    }

    /// APPROVAL path (security review of 53c317e9, finding 2).  The caller
    /// has rolled back to the savepoint taken after it locked the policy and
    /// request rows, so the revocation's writes are undone while both locks
    /// are STILL held: no refuse, withdraw or expiry can see the row as an
    /// ordinary pending request before the retry-needed mark (when OpenBao
    /// revoked anything) and the failure row commit with it.  A mark that
    /// matches no row is impossible under these locks; if it ever happens a
    /// loud `revocation_retry_mark_lost` row records the serials.  If this
    /// transaction cannot commit, falls back to `finish`'s own-statement row.
    async fn record_held(
        self,
        pool: &PgPool,
        transaction: Transaction<'_, Postgres>,
        actor: Actor,
    ) -> IssuanceError {
        let (
            request_id,
            scope,
            named_serial,
            failed_serial,
            revoked_in_openbao,
            cause,
            interrupted,
        ) = match self {
            Self::Refused(error) => {
                let _ = transaction.rollback().await;
                return error;
            }
            Self::Diverged {
                request_id,
                scope,
                named_serial,
                failed_serial,
                revoked_in_openbao,
                cause,
                interrupted,
            } => (
                request_id,
                scope,
                named_serial,
                failed_serial,
                revoked_in_openbao,
                cause,
                interrupted,
            ),
        };
        let (marked, audited) = match Self::mark_and_record(
            transaction,
            actor,
            request_id,
            scope,
            &named_serial,
            failed_serial.as_ref(),
            &revoked_in_openbao,
            &cause,
            interrupted.as_ref(),
        )
        .await
        {
            Ok(result) => result,
            // The held transaction failed: the mark as its own statement.
            Err(_) => (
                Self::pool_mark(pool, actor, request_id, &revoked_in_openbao).await,
                false,
            ),
        };
        if !audited {
            let details = Self::details(
                request_id,
                scope,
                failed_serial.as_ref(),
                &revoked_in_openbao,
                &cause,
                marked,
                interrupted.as_ref(),
            );
            Self::record_or_log(pool, actor, &named_serial, &details, &revoked_in_openbao).await;
        }
        cause
    }

    /// Marks (when OpenBao revoked anything) and audits under the held
    /// locks, then commits.  The audit rows run inside their own savepoint:
    /// an audit-append failure rolls back only them, never the mark, which
    /// commits regardless.  Returns `(marked, audited)`.
    #[allow(clippy::too_many_arguments)]
    async fn mark_and_record(
        mut transaction: Transaction<'_, Postgres>,
        actor: Actor,
        request_id: Uuid,
        scope: RevocationScope,
        named_serial: &str,
        failed_serial: Option<&String>,
        revoked_in_openbao: &[String],
        cause: &IssuanceError,
        interrupted: Option<&Interrupted>,
    ) -> Result<(bool, bool), sqlx::Error> {
        let scope_label = TenantScope::new(actor.tenant_id);
        let mut marked = false;
        // Final-fix review I-2: retry-needed ONLY when OpenBao revoked
        // something.
        if !revoked_in_openbao.is_empty() {
            marked = sqlx::query(MARK_RETRY_NEEDED_SQL)
                .bind(actor.tenant_id)
                .bind(request_id)
                .bind(revoked_in_openbao)
                .execute(&mut *transaction)
                .await?
                .rows_affected()
                == 1;
        }
        let audited = {
            let mut rows = sqlx::Acquire::begin(&mut *transaction).await?;
            let mut ok = true;
            if !revoked_in_openbao.is_empty() && !marked {
                eprintln!(
                    "event=revocation_retry_mark_lost tenant_id={} request_id={request_id} \
                     revoked_in_openbao={}",
                    actor.tenant_id,
                    revoked_in_openbao.join(",")
                );
                ok = audit::record_with_details(
                    &mut *rows,
                    scope_label,
                    &actor.audit_label(),
                    "revocation_retry_mark_lost",
                    Some(named_serial),
                    "mark_lost",
                    &serde_json::json!({
                        "request_id": request_id,
                        "revoked_in_openbao": revoked_in_openbao,
                        "reconciled": false,
                    }),
                )
                .await
                .is_ok();
            }
            ok = ok
                && audit::record_with_details(
                    &mut *rows,
                    scope_label,
                    &actor.audit_label(),
                    "certificate_revocation_failed",
                    Some(named_serial),
                    "openbao_failed",
                    &Self::details(
                        request_id,
                        scope,
                        failed_serial,
                        revoked_in_openbao,
                        cause,
                        marked,
                        interrupted,
                    ),
                )
                .await
                .is_ok();
            if ok {
                rows.commit().await.is_ok()
            } else {
                rows.rollback().await?;
                false
            }
        };
        transaction.commit().await?;
        Ok((marked, audited))
    }
}

/// The retry-needed mark: `$1` tenant, `$2` request, `$3` revoked serials
/// (merged into the stored list).
const MARK_RETRY_NEEDED_SQL: &str = "UPDATE requests SET retry_needed = true, \
     openbao_revoked_serials = ARRAY(SELECT DISTINCT unnest( \
         openbao_revoked_serials || $3::text[]) ORDER BY 1) \
     WHERE tenant_id = $1 AND id = $2 AND status = 'pending'";

/// One certificate an approved revocation revokes.
struct RevocationTarget {
    id: Uuid,
    serial: String,
    issuer_id: Uuid,
    group_id: Uuid,
    /// Expired more than the one-day margin ago: database-only revocation.
    long_expired: bool,
    /// A recovery certificate (always two-person, C1(b)).
    recovery: bool,
    /// Already revoked in certsvc (a retry of a diverged revocation whose
    /// named certificate another request revoked meanwhile).
    already_revoked: bool,
}

impl RevocationTarget {
    fn from_row(row: &PgRow) -> Result<Self, IssuanceError> {
        Ok(Self {
            id: row.try_get("id").map_err(|_| IssuanceError::Database)?,
            serial: row.try_get("serial").map_err(|_| IssuanceError::Database)?,
            issuer_id: row
                .try_get::<Option<Uuid>, _>("issuing_ca_id")
                .map_err(|_| IssuanceError::Database)?
                .ok_or(IssuanceError::Conflict)?,
            group_id: row
                .try_get("group_id")
                .map_err(|_| IssuanceError::Database)?,
            long_expired: row
                .try_get("long_expired")
                .map_err(|_| IssuanceError::Database)?,
            recovery: row
                .try_get::<String, _>("kind")
                .map_err(|_| IssuanceError::Database)?
                == "recovery",
            already_revoked: row
                .try_get("already_revoked")
                .map_err(|_| IssuanceError::Database)?,
        })
    }
}

/// Serials of the OTHER certificates of `tenant_id` that carry
/// `public_key_der` and still authenticate: issued, or retired with an open
/// renewal hand-off.
async fn live_key_siblings(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    public_key_der: &[u8],
    exclude: Uuid,
) -> Result<Vec<String>, IssuanceError> {
    sqlx::query_scalar::<_, String>(&format!(
        "SELECT c.serial FROM certificates c \
         WHERE c.tenant_id = $1 AND {SAME_KEY_SQL} AND c.id <> $3 \
           AND (c.status = 'issued' OR {HANDOFF_OPEN_SQL}) \
         ORDER BY c.serial"
    ))
    .bind(tenant_id)
    .bind(public_key_der)
    .bind(exclude)
    .fetch_all(&mut **transaction)
    .await
    .map_err(Into::into)
}

/// Refuses a key that a KEY-scope revocation banned in this tenant
/// (`revoked_keys`, migration 0011; second review I1, third review N1).  A
/// certificate-scope revocation bans nothing: the other certificates on the
/// key keep working and stay renewable, as the portal says.  Tenant-scoped:
/// another tenant's bans say nothing here, and the refusal reveals nothing
/// about other tenants.  Like every other issuance refusal it rolls the
/// transaction back and is not audited (the request is never recorded).
///
/// Concurrency (third review N3): this is a plain check-then-insert with no
/// constraint behind it.  It is race-free ONLY because every path that
/// issues, renews or revokes first takes the tenant's policy row
/// `FOR UPDATE` (`lock_policy` in `submit_issue`, `request_renewal`,
/// `request_revocation` and `approve`), which serialises them per tenant;
/// under READ COMMITTED each statement after the lock sees every ban
/// committed before it.  A new issuing path (scheduler auto-renewal, import)
/// MUST take `lock_policy` before calling this, or a key-scope revocation
/// and an issue of the same key can both commit.
async fn ensure_key_not_revoked(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    public_key_der: &[u8],
) -> Result<(), IssuanceError> {
    let revoked = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM revoked_keys \
                WHERE tenant_id = $1 AND key_digest = sha256($2) AND public_key_der = $2)",
    )
    .bind(tenant_id)
    .bind(public_key_der)
    .fetch_one(&mut **transaction)
    .await?;
    if revoked {
        Err(IssuanceError::KeyRevoked)
    } else {
        Ok(())
    }
}

/// Refuses renewing `source` while its OWN predecessor's hand-off is open
/// (second review M3).  Then `source` has never checked in, so the board
/// still holds only the predecessor; renewing would retire `source`, the
/// predecessor's hand-off would lose its issued successor and the board
/// would get 403 for good.  Once the board has checked in with `source`
/// (or the hand-off expired), renewal is allowed again.
async fn ensure_no_open_predecessor_handoff(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    source: Uuid,
) -> Result<(), IssuanceError> {
    let open = sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS (SELECT 1 FROM certificates c \
                JOIN certificates b ON b.tenant_id = c.tenant_id AND b.renewed_from_id = c.id \
                WHERE c.tenant_id = $1 AND b.id = $2 AND {HANDOFF_OPEN_SQL})"
    ))
    .bind(tenant_id)
    .bind(source)
    .fetch_one(&mut **transaction)
    .await?;
    if open {
        Err(IssuanceError::HandoffOpen)
    } else {
        Ok(())
    }
}

/// Refuses a recovery request when nobody could approve it (C1): an active
/// `hospital_approver` of the tenant other than the requester AND
/// independent of them (final review S-3, `users::has_independent_approver`:
/// in a tenant whose only admin enrolled every approver nobody could).  The
/// request would otherwise sit pending until it expires.
async fn ensure_eligible_approver(
    transaction: &mut Transaction<'_, Postgres>,
    actor: Actor,
) -> Result<(), IssuanceError> {
    let eligible =
        crate::users::has_independent_approver(transaction, actor.tenant_id, actor.user_id).await?;
    if eligible {
        Ok(())
    } else {
        Err(IssuanceError::NoEligibleApprover)
    }
}

/// Minor M10: groups have no table, so a typo in `group_id` used to create
/// a group no board ever uses (and that the scheduler retried forever when
/// it had no recovery certificate).  A workstation or recovery request must
/// name the tenant's default group (`group_id = tenant_id`), a group with an
/// enrolled board, or a group that already has a certificate.  Board
/// requests are checked by `validate_board_shape` (the board's own group).
async fn validate_group(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    input: &IssueInput,
) -> Result<(), IssuanceError> {
    if input.certificate_kind == CertificateKind::Board || input.group_id == tenant_id {
        return Ok(());
    }
    let known = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM boards WHERE tenant_id = $1 AND group_id = $2) \
             OR EXISTS (SELECT 1 FROM certificates WHERE tenant_id = $1 AND group_id = $2)",
    )
    .bind(tenant_id)
    .bind(input.group_id)
    .fetch_one(&mut **transaction)
    .await?;
    if known {
        Ok(())
    } else {
        Err(IssuanceError::UnknownGroup)
    }
}

/// Scoped review m3: a renewal is refused (at request time and again when a
/// pending renewal executes) while a CERTIFICATE-scope revocation of a
/// certificate with the same public key is pending.  Otherwise that
/// revocation, filed when the key had no sibling, executes after the
/// renewal: the old certificate is revoked, the suspect key lives on in the
/// new one and nothing is banned.  A pending KEY-scope revocation does not
/// block: it recomputes its targets at execution and covers the successor.
async fn ensure_no_pending_revocation(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    public_key_der: &[u8],
) -> Result<(), IssuanceError> {
    let pending = sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS (SELECT 1 FROM requests r \
                WHERE r.tenant_id = $1 AND r.request_kind = 'revocation' AND {} \
                  AND r.revocation_scope IS DISTINCT FROM 'key' \
                  AND sha256(r.public_key_der) = sha256($2) AND r.public_key_der = $2)",
        counts_as_pending_sql("r")
    ))
    .bind(tenant_id)
    .bind(public_key_der)
    .fetch_one(&mut **transaction)
    .await?;
    if pending {
        Err(IssuanceError::RevocationPending)
    } else {
        Ok(())
    }
}

/// Whether a live (issued or retired) RECOVERY certificate of the tenant
/// carries `public_key_der`: a key-scope revocation of that key revokes it.
async fn key_has_live_recovery(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    public_key_der: &[u8],
) -> Result<bool, IssuanceError> {
    sqlx::query_scalar::<_, bool>(&format!(
        "SELECT EXISTS (SELECT 1 FROM certificates c \
                WHERE c.tenant_id = $1 AND {SAME_KEY_SQL} AND c.kind = 'recovery' \
                  AND c.status IN ('issued', 'retired'))"
    ))
    .bind(tenant_id)
    .bind(public_key_der)
    .fetch_one(&mut **transaction)
    .await
    .map_err(Into::into)
}

async fn user_is_active(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<bool, IssuanceError> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM users WHERE tenant_id = $1 AND id = $2 AND is_active)",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(Into::into)
}

/// Minor M4: re-checked when a board certificate is issued or renewed, so a
/// board deactivated while the request waited gets nothing.
async fn ensure_board_active(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    board_id: Uuid,
) -> Result<(), IssuanceError> {
    let active = sqlx::query_scalar::<_, bool>(
        // No row lock (final-fix review m2): `FOR SHARE` here was held across
        // the OpenBao sign call and blocked the board listener's
        // `last_seen_at` UPDATE on the board pool.  The caller holds the
        // tenant policy row, which `set_board_active` takes too, so the
        // board cannot be deactivated before this transaction commits.
        "SELECT is_active FROM boards WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(board_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(IssuanceError::NotFound)?;
    if active {
        Ok(())
    } else {
        Err(IssuanceError::BoardInactive)
    }
}

/// Marks request `request_id` `expired` (with its audit row) when it is
/// pending and older than `PENDING_REQUEST_TTL_DAYS`.  Returns whether it
/// did.  The caller holds the tenant policy row (lock order, audit.rs).
async fn expire_if_stale(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    request_id: Uuid,
) -> Result<bool, IssuanceError> {
    let expired = sqlx::query_as::<_, (String, String, Uuid)>(&format!(
        "UPDATE requests r SET status = 'expired', decided_at = now() \
         WHERE r.tenant_id = $1 AND r.id = $2 AND r.status = 'pending' AND NOT {} \
         RETURNING r.request_kind, r.certificate_kind, r.requested_by",
        counts_as_pending_sql("r")
    ))
    .bind(tenant_id)
    .bind(request_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some((request_kind, certificate_kind, requested_by)) = expired else {
        return Ok(false);
    };
    audit::record_with_details(
        &mut **transaction,
        TenantScope::new(tenant_id),
        "system:request-expiry",
        "request_expired",
        None,
        "expired",
        &serde_json::json!({
            "request_id": request_id,
            "request_kind": request_kind,
            "certificate_kind": certificate_kind,
            "requested_by": requested_by,
            "ttl_days": PENDING_REQUEST_TTL_DAYS,
        }),
    )
    .await
    .map_err(|_| IssuanceError::Database)?;
    Ok(true)
}

/// Outcome of a refusal or withdrawal.
#[derive(Debug, Clone, Serialize)]
pub struct RequestDecision {
    pub request_id: Uuid,
    pub status: &'static str,
}

/// An approver declines a pending request (whole-service review I2).  Only
/// an active `hospital_approver` other than the requester; the reason is
/// required and audited (`request_refused`).  A refused request never
/// executes.
pub async fn refuse(
    pool: &PgPool,
    actor: Actor,
    request_id: Uuid,
    reason: &str,
) -> Result<RequestDecision, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_approver").await?;
    let reason = validate_reason(reason)?;
    decide(
        pool,
        actor,
        request_id,
        "hospital_approver",
        "refused",
        Some(&reason),
    )
    .await
}

/// The requester takes back their own pending request (I2).
///
/// The requester may withdraw, and only their own request: a withdrawal can
/// only stop an action that has not happened, it executes nothing, and it is
/// audited (`request_withdrawn`).  An admin who could withdraw a request
/// could equally have never filed it.  Another admin's request cannot be
/// withdrawn; refusing it is an approver's decision.
pub async fn withdraw(
    pool: &PgPool,
    actor: Actor,
    request_id: Uuid,
) -> Result<RequestDecision, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_admin").await?;
    decide(pool, actor, request_id, "hospital_admin", "withdrawn", None).await
}

async fn decide(
    pool: &PgPool,
    actor: Actor,
    request_id: Uuid,
    role: &str,
    status: &'static str,
    reason: Option<&str>,
) -> Result<RequestDecision, IssuanceError> {
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, role).await?;
    lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, role).await?;
    let request = load_request_for_update(&mut transaction, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    if request.status != "pending" {
        return Err(IssuanceError::Conflict);
    }
    let own = request.requested_by == actor.user_id;
    if (status == "refused" && own) || (status == "withdrawn" && !own) {
        return Err(IssuanceError::Forbidden);
    }
    if request.retry_needed {
        // Refusing or withdrawing would look like "nothing happened" while
        // OpenBao may have revoked serials: closing it is `abandon`, a
        // distinct, audited outcome.
        return Err(IssuanceError::RetryNeeded);
    }
    if expire_if_stale(&mut transaction, actor.tenant_id, request_id).await? {
        transaction.commit().await?;
        return Err(IssuanceError::Expired);
    }
    let changed = sqlx::query(
        "UPDATE requests SET status = $3, decided_by = $4, refusal_reason = $5, \
                decided_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'pending'",
    )
    .bind(actor.tenant_id)
    .bind(request_id)
    .bind(status)
    .bind(actor.user_id)
    .bind(reason)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(IssuanceError::Conflict);
    }
    let serial = match request.certificate_id {
        Some(id) => {
            sqlx::query_scalar::<_, String>(
                "SELECT serial FROM certificates WHERE tenant_id = $1 AND id = $2",
            )
            .bind(actor.tenant_id)
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await?
        }
        None => None,
    };
    audit::record_with_details(
        &mut *transaction,
        TenantScope::new(actor.tenant_id),
        &actor.audit_label(),
        if status == "refused" {
            "request_refused"
        } else {
            "request_withdrawn"
        },
        serial.as_deref(),
        status,
        &serde_json::json!({
            "request_id": request_id,
            "request_kind": request.request_kind,
            "certificate_kind": request.certificate_kind,
            "requested_by": request.requested_by,
            "reason": reason,
        }),
    )
    .await
    .map_err(|_| IssuanceError::Database)?;
    transaction.commit().await?;
    Ok(RequestDecision { request_id, status })
}

/// Closes a retry-needed revocation WITHOUT executing it (security review
/// of 6d518694, finding 4), for when the retry cannot succeed: the
/// requester was deactivated, the target is no longer revocable, or a
/// sibling is unknown to OpenBao after a restore (README m4).
///
/// Only an active approver other than the requester, only for a pending
/// request that is retry-needed, and only with a written reason.  The
/// request becomes `abandoned` (migration 0013); the audit row
/// `revocation_abandoned_unreconciled` lists every serial the failed
/// attempts report OpenBao revoked and states that certsvc was NOT
/// reconciled.  Nothing is reconciled automatically: the operator must
/// compare those serials with OpenBao's revoked list and, for each one
/// certsvc still shows live, file a new revocation (OpenBao answers 200 for
/// a serial it already revoked) or re-enrol the device.
pub async fn abandon(
    pool: &PgPool,
    actor: Actor,
    request_id: Uuid,
    reason: &str,
) -> Result<RequestDecision, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_approver").await?;
    let reason = validate_reason(reason)?;
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, "hospital_approver").await?;
    lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, "hospital_approver").await?;
    let request = load_request_for_update(&mut transaction, actor.tenant_id, request_id)
        .await?
        .ok_or(IssuanceError::NotFound)?;
    if request.status != "pending" || !request.retry_needed {
        return Err(IssuanceError::Conflict);
    }
    if request.requested_by == actor.user_id {
        return Err(IssuanceError::Forbidden);
    }
    let revoked_in_openbao = sqlx::query_scalar::<_, Vec<String>>(
        "SELECT openbao_revoked_serials FROM requests WHERE tenant_id = $1 AND id = $2",
    )
    .bind(actor.tenant_id)
    .bind(request_id)
    .fetch_one(&mut *transaction)
    .await?;
    let changed = sqlx::query(
        "UPDATE requests SET status = 'abandoned', decided_by = $3, refusal_reason = $4, \
                decided_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'pending'",
    )
    .bind(actor.tenant_id)
    .bind(request_id)
    .bind(actor.user_id)
    .bind(&reason)
    .execute(&mut *transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(IssuanceError::Conflict);
    }
    let serial = match request.certificate_id {
        Some(id) => {
            sqlx::query_scalar::<_, String>(
                "SELECT serial FROM certificates WHERE tenant_id = $1 AND id = $2",
            )
            .bind(actor.tenant_id)
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await?
        }
        None => None,
    };
    audit::record_with_details(
        &mut *transaction,
        TenantScope::new(actor.tenant_id),
        &actor.audit_label(),
        "revocation_abandoned_unreconciled",
        serial.as_deref(),
        "abandoned",
        &serde_json::json!({
            "request_id": request_id,
            "requested_by": request.requested_by,
            "reason": reason,
            // Empty only for a row the 0013 backfill marked from an
            // unreadable failure row: the serials are then unknown.
            "serials_known": !revoked_in_openbao.is_empty(),
            "revoked_in_openbao": revoked_in_openbao,
            "reconciled": false,
        }),
    )
    .await
    .map_err(|_| IssuanceError::Database)?;
    transaction.commit().await?;
    Ok(RequestDecision {
        request_id,
        status: "abandoned",
    })
}

/// Scheduler sweep (I2): marks up to `limit` stale pending certificate
/// requests `expired`, one short transaction each (policy row, request row,
/// audit head: the documented lock order).  Returns how many it expired.
pub async fn expire_stale_requests(pool: &PgPool, limit: i64) -> Result<usize, IssuanceError> {
    let stale = sqlx::query_as::<_, (Uuid, Uuid)>(&format!(
        "SELECT r.tenant_id, r.id FROM requests r \
         WHERE r.status = 'pending' AND NOT {} \
         ORDER BY r.requested_at LIMIT $1",
        counts_as_pending_sql("r")
    ))
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut expired = 0;
    for (tenant_id, request_id) in stale {
        let mut transaction = pool.begin().await?;
        lock_policy(&mut transaction, tenant_id).await?;
        if expire_if_stale(&mut transaction, tenant_id, request_id).await? {
            expired += 1;
        }
        transaction.commit().await?;
    }
    Ok(expired)
}

async fn mark_request_issued(
    transaction: &mut Transaction<'_, Postgres>,
    request: &RequestRow,
    certificate_id: Uuid,
) -> Result<(), IssuanceError> {
    let changed = sqlx::query(
        "UPDATE requests SET status = 'issued', result_certificate_id = $3, decided_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'approved'",
    )
    .bind(request.tenant_id)
    .bind(request.id)
    .bind(certificate_id)
    .execute(&mut **transaction)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(IssuanceError::Conflict);
    }
    Ok(())
}

async fn enforce_quota(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    kind: CertificateKind,
    quota: i32,
) -> Result<(), IssuanceError> {
    let live = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM certificates \
         WHERE tenant_id = $1 AND kind = $2 AND status = 'issued' AND not_after > now()",
    )
    .bind(tenant_id)
    .bind(kind.as_str())
    .fetch_one(&mut **transaction)
    .await?;
    if live >= i64::from(quota) {
        Err(IssuanceError::QuotaExceeded)
    } else {
        Ok(())
    }
}

async fn lock_policy(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> Result<PolicyRow, IssuanceError> {
    sqlx::query_as::<_, PolicyRow>(
        "SELECT issuing_ca, board_validity_days, workstation_validity_days, \
                recovery_validity_days, allowed_key_types, rsa_key_sizes, board_quota, \
                workstation_quota, approval_mode \
         FROM policies WHERE tenant_id = $1 FOR UPDATE",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(IssuanceError::NotFound)
}

async fn require_actor_pool(pool: &PgPool, actor: Actor, role: &str) -> Result<(), IssuanceError> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM users \
         WHERE id = $1 AND tenant_id = $2 AND role = $3 AND is_active",
    )
    .bind(actor.user_id)
    .bind(actor.tenant_id)
    .bind(role)
    .fetch_one(pool)
    .await?;
    if count == 1 {
        Ok(())
    } else {
        Err(IssuanceError::Forbidden)
    }
}

/// The actor is an active `role` of its tenant.  Every actor path calls it
/// twice: once before taking the policy lock (a cheap refusal) and once
/// right after it (final review S-4), as the user-request path re-checks
/// `actor_still_active` under its tenant lock.  A disable that committed
/// while the request waited for the lock is seen by the second read (READ
/// COMMITTED takes a fresh snapshot per statement), so the request does
/// not land or execute for an account disabled before it got the lock.
async fn require_actor(
    transaction: &mut Transaction<'_, Postgres>,
    actor: Actor,
    role: &str,
) -> Result<(), IssuanceError> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM users \
         WHERE id = $1 AND tenant_id = $2 AND role = $3 AND is_active",
    )
    .bind(actor.user_id)
    .bind(actor.tenant_id)
    .bind(role)
    .fetch_one(&mut **transaction)
    .await?;
    if count == 1 {
        Ok(())
    } else {
        Err(IssuanceError::Forbidden)
    }
}

async fn load_issuer_by_selection(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    selection: &str,
) -> Result<Option<IssuerRow>, IssuanceError> {
    sqlx::query_as::<_, IssuerRow>(
        "SELECT id, mount, role_board, role_workstation, role_recovery, certificate_der \
         FROM issuing_cas WHERE tenant_id = $1 AND selection = $2",
    )
    .bind(tenant_id)
    .bind(selection)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(Into::into)
}

async fn load_issuer_by_id(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    issuer_id: Uuid,
) -> Result<Option<IssuerRow>, IssuanceError> {
    sqlx::query_as::<_, IssuerRow>(
        "SELECT id, mount, role_board, role_workstation, role_recovery, certificate_der \
         FROM issuing_cas WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(issuer_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(Into::into)
}

async fn load_request_for_update(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    request_id: Uuid,
) -> Result<Option<RequestRow>, IssuanceError> {
    sqlx::query_as::<_, RequestRow>(
        "SELECT id, tenant_id, certificate_id, requested_by, approved_by, request_kind, \
                certificate_kind, status, csr_der, group_id, board_id, assigned_name, \
                public_key_der, validity_days, issuing_ca_id, replaces_certificate_id, \
                revocation_scope, retry_needed \
         FROM requests WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(request_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(Into::into)
}

async fn load_certificate_for_update(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    certificate_id: Uuid,
) -> Result<Option<PgRow>, IssuanceError> {
    sqlx::query("SELECT * FROM certificates WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
        .bind(tenant_id)
        .bind(certificate_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(Into::into)
}

async fn active_recovery_row_for_update(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    group_id: Uuid,
) -> Result<Option<Uuid>, IssuanceError> {
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM certificates \
         WHERE tenant_id = $1 AND group_id = $2 AND kind = 'recovery' AND status = 'issued' \
         ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(group_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(Into::into)
}

async fn validate_board_shape(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    input: &IssueInput,
) -> Result<(), IssuanceError> {
    match input.certificate_kind {
        CertificateKind::Board => {
            let board_id = input.board_id.ok_or(IssuanceError::InvalidInput)?;
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM boards \
                 WHERE tenant_id = $1 AND id = $2 AND group_id = $3 AND is_active",
            )
            .bind(tenant_id)
            .bind(board_id)
            .bind(input.group_id)
            .fetch_one(&mut **transaction)
            .await?;
            if exists == 1 {
                Ok(())
            } else {
                Err(IssuanceError::NotFound)
            }
        }
        CertificateKind::Workstation | CertificateKind::Recovery => {
            if input.board_id.is_none() {
                Ok(())
            } else {
                Err(IssuanceError::InvalidInput)
            }
        }
    }
}

fn ensure_source_active(source: &PgRow) -> Result<(), IssuanceError> {
    if source.get::<String, _>("status") == "issued" {
        Ok(())
    } else {
        Err(IssuanceError::Conflict)
    }
}

/// Revocation accepts an issued OR a retired certificate (Plan D Task 4
/// review, 2026-11-26).  A retired board certificate may still authenticate
/// during its renewal hand-off (migrations 0008/0009); refusing to revoke it
/// left the operator no way to end the hand-off.  Revoking an already
/// revoked certificate stays a conflict.  Same request path, approval policy
/// and audit rows as any revocation.  Revoking only the retired predecessor
/// ends its hand-off but leaves its key live in the successor (renewal is
/// same-key); a suspect key needs `RevocationScope::Key`.
fn ensure_revocable(source: &PgRow) -> Result<(), IssuanceError> {
    match source.get::<String, _>("status").as_str() {
        "issued" | "retired" => Ok(()),
        _ => Err(IssuanceError::Conflict),
    }
}

fn source_kind(source: &PgRow) -> Result<CertificateKind, IssuanceError> {
    CertificateKind::parse(&source.get::<String, _>("kind")).ok_or(IssuanceError::Conflict)
}

fn validate_reason(reason: &str) -> Result<String, IssuanceError> {
    let reason = reason.trim();
    if reason.is_empty()
        || reason.len() > 256
        || reason.chars().any(|character| character.is_control())
    {
        Err(IssuanceError::InvalidInput)
    } else {
        Ok(reason.to_owned())
    }
}

pub async fn enroll_board(
    pool: &PgPool,
    actor: Actor,
    group_id: Uuid,
    board_serial: &str,
    display_name: &str,
) -> Result<Uuid, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_admin").await?;
    let display_name = display_name.trim();
    if !nxcb_serial(board_serial)
        || display_name.is_empty()
        || display_name.len() > 128
        || display_name.chars().any(|character| character.is_control())
    {
        return Err(IssuanceError::InvalidInput);
    }
    let id = Uuid::new_v4();
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "INSERT INTO boards \
         (id, tenant_id, group_id, board_serial, display_name, enrolled_by) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(actor.tenant_id)
    .bind(group_id)
    .bind(board_serial)
    .bind(display_name)
    .bind(actor.user_id)
    .execute(&mut *transaction)
    .await?;
    audit::record_with_details(
        &mut *transaction,
        TenantScope::new(actor.tenant_id),
        &actor.audit_label(),
        "board_enrolled",
        None,
        "ok",
        &serde_json::json!({ "board_id": id, "group_id": group_id }),
    )
    .await
    .map_err(|_| IssuanceError::Database)?;
    transaction.commit().await?;
    Ok(id)
}

/// The NXCB board-serial rule (1-32 printable ASCII bytes): what
/// `enroll_board` accepts and what migration 0004's CHECK enforces.
fn nxcb_serial(serial: &str) -> bool {
    !serial.is_empty()
        && serial.len() <= 32
        && serial.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

#[derive(Debug, Clone, Serialize)]
pub struct BoardActivation {
    pub board_id: Uuid,
    pub group_id: Uuid,
    pub is_active: bool,
}

/// Deactivates (`active = false`) or reactivates a board (Plan D Task 4,
/// 2026-11-26).  Hospital admin only, tenant-scoped by the actor.
///
/// Not under the two-person approval policy: `approval_mode` governs
/// certificate requests (issue/renewal/revocation rows in `requests`), and
/// board enrolment — the change this reverses — is admin-only too.  A
/// deactivated board gets HTTP 403 at check-in and its identity leaves the
/// group's next bundle (the group is marked dirty in the same transaction);
/// its certificates are untouched, so reactivation restores both.  To end a
/// board's identity for good, revoke its certificate (approval applies).
///
/// Reactivation refuses a board whose serial NXCB cannot encode: migration
/// 0004 quarantined those rows (`is_active = false`) under a NOT VALID CHECK,
/// and reactivating one would put an unencodable serial back into the bundle
/// build.  The CHECK would also refuse the UPDATE; this test gives a 409
/// instead of a database error.  Already in the requested state: 409, no row.
pub async fn set_board_active(
    pool: &PgPool,
    actor: Actor,
    board_id: Uuid,
    active: bool,
) -> Result<BoardActivation, IssuanceError> {
    require_actor_pool(pool, actor, "hospital_admin").await?;
    let mut transaction = pool.begin().await?;
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    // The tenant policy row first (lock order, audit.rs): every issuance
    // and renewal holds it from its board-activity check to its commit,
    // across the OpenBao call, so a (de)activation waits for an issuance in
    // flight and an issuance after it sees the new state.  A certificate is
    // therefore never issued for a board deactivated while the request ran
    // (security review of the m2 fix).  Deactivation is rare and operator-
    // driven, so waiting behind one OpenBao call is acceptable; the board
    // listener takes no policy lock and is not coupled.
    lock_policy(&mut transaction, actor.tenant_id).await?;
    // Final review S-4: re-checked under the policy lock.
    require_actor(&mut transaction, actor, "hospital_admin").await?;
    let row = sqlx::query(
        "SELECT group_id, board_serial, is_active FROM boards \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(actor.tenant_id)
    .bind(board_id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(IssuanceError::NotFound)?;
    let group_id = row.get::<Uuid, _>("group_id");
    if row.get::<bool, _>("is_active") == active
        || (active && !nxcb_serial(&row.get::<String, _>("board_serial")))
    {
        return Err(IssuanceError::Conflict);
    }
    sqlx::query(
        "UPDATE boards SET is_active = $3, updated_at = now() WHERE tenant_id = $1 AND id = $2",
    )
    .bind(actor.tenant_id)
    .bind(board_id)
    .bind(active)
    .execute(&mut *transaction)
    .await?;
    crate::scheduler::enqueue_dirty(&mut transaction, actor.tenant_id, group_id).await?;
    audit::record_with_details(
        &mut *transaction,
        TenantScope::new(actor.tenant_id),
        &actor.audit_label(),
        if active {
            "board_reactivated"
        } else {
            "board_deactivated"
        },
        None,
        "ok",
        &serde_json::json!({ "board_id": board_id, "group_id": group_id }),
    )
    .await
    .map_err(|_| IssuanceError::Database)?;
    transaction.commit().await?;
    Ok(BoardActivation {
        board_id,
        group_id,
        is_active: active,
    })
}

/// The stored certificate of `certificate_id` as PEM (public material only:
/// the service never holds private keys).  Tenant-scoped.
pub async fn certificate_pem(
    pool: &PgPool,
    scope: TenantScope,
    certificate_id: Uuid,
) -> Result<Option<String>, IssuanceError> {
    let der = sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT certificate_der FROM certificates WHERE tenant_id = $1 AND id = $2",
    )
    .bind(scope.tenant_id())
    .bind(certificate_id)
    .fetch_optional(pool)
    .await?;
    Ok(der.map(|der| der_to_pem(&der, "CERTIFICATE")))
}

pub async fn revoked_serials_for_bundle(
    pool: &PgPool,
    scope: TenantScope,
    group_id: Uuid,
) -> Result<Vec<String>, IssuanceError> {
    sqlx::query_scalar(
        "SELECT serial FROM certificates \
         WHERE tenant_id = $1 AND group_id = $2 AND status = 'revoked' ORDER BY serial",
    )
    .bind(scope.tenant_id())
    .bind(group_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

pub async fn active_recovery_for_bundle(
    pool: &PgPool,
    scope: TenantScope,
    group_id: Uuid,
) -> Result<Option<Uuid>, IssuanceError> {
    sqlx::query_scalar(
        "SELECT id FROM certificates \
         WHERE tenant_id = $1 AND group_id = $2 AND kind = 'recovery' \
           AND status = 'issued' AND not_after > now() \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(scope.tenant_id())
    .bind(group_id)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

fn der_to_pem(der: &[u8], label: &str) -> String {
    let encoded = STANDARD.encode(der);
    let mut pem = format!("-----BEGIN {label}-----\n");
    for line in encoded.as_bytes().chunks(64) {
        // Base64 is ASCII by construction.
        pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str(&format!("-----END {label}-----\n"));
    pem
}
