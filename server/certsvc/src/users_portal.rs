//! The users portal (production gate I6, part 3; SOC 2 CC6.1/CC6.2/CC6.3,
//! ISO 27001 A.5.3/A.5.16/A.5.18, HIPAA 164.308(a)(3)(ii)(C) termination
//! procedures and 164.308(a)(4)): the HTML pages and JSON twins over the
//! account lifecycle of `users` / `user_requests`.
//!
//! - Tenant pages (`/portal/tenants/{tenant_id}/users`, `.../user-requests`)
//!   for operators (any visible tenant), admins and approvers (their own;
//!   `rbac::require_account_reader` / `require_account_manager`).
//! - The operators page (`/portal/operators`): operator accounts, the
//!   system tenant's requests and the break-glass markers of every tenant.
//! - `/portal/invite` (public): enrolment with an invite or reset token,
//!   taken in a POST body field only; `/portal/account`: own password and
//!   TOTP.  Both go through the SAME per-source limiter as sign-in
//!   (`auth::SourceAttempt`): a wrong token, current password or code is a
//!   failure for the client source.
//!
//! Every handler builds its `users::Actor` from the authenticated session
//! user only.  The console's powers (the console actor, break-glass reset,
//! console operator creation) are not reachable from here: they live in
//! `cli.rs` (test `console_powers_stay_in_the_cli`).
//!
//! A one-time token (invite, reset) is rendered once, in the body of the
//! POST that produced it (HTTP 200, `Cache-Control: no-store`, `Pragma:
//! no-cache`), never in a URL, redirect, cookie, log line or audit row.
//!
//! TOTP enrolment (invite and re-enrolment) is two steps.  The server makes
//! the secret (`users::new_totp_secret`) and keeps it in a server-side,
//! short-lived (10 min), single-use holder ([`hold`] / [`take`]), bound to
//! the invite token (SHA-256) or to the session; the form carries only a
//! random 32-byte handle.  The client never submits a secret, so nobody can
//! choose one for a victim, and a handle is useless without the token or
//! session it is bound to.  The holder is per process: behind a load
//! balancer the two steps must reach the same instance (sticky routing),
//! otherwise the second step answers "start again" (README "Users").
//!
//! Every route is a row of [`ROUTES`]; the router is built from that table
//! only, and the RBAC matrix test iterates it.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use askama::Template;
use axum::{
    extract::{ConnectInfo, Extension, Form, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post, MethodRouter},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    auth::{AuthenticatedUser, LoginError, SourceAttempt},
    model::{Role, TenantScope},
    portal::{self, AppState, Page},
    rbac::{self, RbacError},
    users::{
        self, ActOutcome, Actor, Decision, UserAction, UserError, UserRequestView, UserState,
        UserSummary, SYSTEM_TENANT,
    },
};

/// The refusal of an approval by the inviter relationship, on every approve
/// route (user, certificate and policy requests).  Names the remedy, not who
/// enrolled whom.
pub const NOT_INDEPENDENT_MESSAGE: &str = "You cannot approve this request: your account was \
     enrolled by the requester or by the same person. Ask an independent approver or an operator.";

/// The answer to an address that is already in use, in any tenant: the same
/// words as for any unusable address, so an admin cannot probe other
/// tenants' accounts by its text.
const EMAIL_TAKEN_MESSAGE: &str = "This address cannot be used.";

/// Rows a request list shows.
const REQUEST_LIST_LIMIT: i64 = 100;

/// Lifetime of a held TOTP enrolment secret.
const ENROLMENT_SECONDS: u64 = 10 * 60;
/// Most enrolments held at once (process-wide).  One per invite token and
/// per session: a new one replaces the old.
const ENROLMENTS_MAX: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

/// Every route of the users portal.  A new route needs a variant here, a row
/// in [`ROUTES`] and a row in the RBAC matrix test (an exhaustive match).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteId {
    Users,
    UsersCreate,
    UserDisable,
    UserEnable,
    UserRemove,
    UserRole,
    UserReset,
    UserRequests,
    UserRequestApprove,
    UserRequestRefuse,
    UserRequestWithdraw,
    BreakGlassAcknowledge,
    ApiUsers,
    ApiUsersCreate,
    ApiUserDisable,
    ApiUserEnable,
    ApiUserRemove,
    ApiUserRole,
    ApiUserReset,
    ApiUserRequests,
    ApiUserRequestApprove,
    ApiUserRequestRefuse,
    ApiUserRequestWithdraw,
    ApiBreakGlassAcknowledge,
    Operators,
    OperatorsCreate,
    OperatorDisable,
    OperatorEnable,
    OperatorRemove,
    OperatorReset,
    OperatorRequestApprove,
    OperatorRequestRefuse,
    OperatorRequestWithdraw,
    OperatorsBreakGlassAcknowledge,
    OperatorsAudit,
    OperatorsAuditCsv,
    ApiOperators,
    ApiOperatorsCreate,
    ApiOperatorDisable,
    ApiOperatorEnable,
    ApiOperatorRemove,
    ApiOperatorReset,
    ApiOperatorRequestApprove,
    ApiOperatorRequestRefuse,
    ApiOperatorRequestWithdraw,
    ApiOperatorsBreakGlassAcknowledge,
    Invite,
    InviteSubmit,
    Account,
    AccountSubmit,
}

#[derive(Debug, Clone, Copy)]
pub struct Route {
    pub id: RouteId,
    pub method: Method,
    pub path: &'static str,
}

const fn route(id: RouteId, method: Method, path: &'static str) -> Route {
    Route { id, method, path }
}

/// The single source of the users portal's routes (router and tests).
pub const ROUTES: &[Route] = &[
    route(
        RouteId::Users,
        Method::Get,
        "/portal/tenants/{tenant_id}/users",
    ),
    route(
        RouteId::UsersCreate,
        Method::Post,
        "/portal/tenants/{tenant_id}/users",
    ),
    route(
        RouteId::UserDisable,
        Method::Post,
        "/portal/tenants/{tenant_id}/users/{user_id}/disable",
    ),
    route(
        RouteId::UserEnable,
        Method::Post,
        "/portal/tenants/{tenant_id}/users/{user_id}/enable",
    ),
    route(
        RouteId::UserRemove,
        Method::Post,
        "/portal/tenants/{tenant_id}/users/{user_id}/remove",
    ),
    route(
        RouteId::UserRole,
        Method::Post,
        "/portal/tenants/{tenant_id}/users/{user_id}/role",
    ),
    route(
        RouteId::UserReset,
        Method::Post,
        "/portal/tenants/{tenant_id}/users/{user_id}/reset",
    ),
    route(
        RouteId::UserRequests,
        Method::Get,
        "/portal/tenants/{tenant_id}/user-requests",
    ),
    route(
        RouteId::UserRequestApprove,
        Method::Post,
        "/portal/tenants/{tenant_id}/user-requests/{request_id}/approve",
    ),
    route(
        RouteId::UserRequestRefuse,
        Method::Post,
        "/portal/tenants/{tenant_id}/user-requests/{request_id}/refuse",
    ),
    route(
        RouteId::UserRequestWithdraw,
        Method::Post,
        "/portal/tenants/{tenant_id}/user-requests/{request_id}/withdraw",
    ),
    route(
        RouteId::BreakGlassAcknowledge,
        Method::Post,
        "/portal/tenants/{tenant_id}/break-glass/acknowledge",
    ),
    route(
        RouteId::ApiUsers,
        Method::Get,
        "/portal/api/tenants/{tenant_id}/users",
    ),
    route(
        RouteId::ApiUsersCreate,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/users",
    ),
    route(
        RouteId::ApiUserDisable,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/users/{user_id}/disable",
    ),
    route(
        RouteId::ApiUserEnable,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/users/{user_id}/enable",
    ),
    route(
        RouteId::ApiUserRemove,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/users/{user_id}/remove",
    ),
    route(
        RouteId::ApiUserRole,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/users/{user_id}/role",
    ),
    route(
        RouteId::ApiUserReset,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/users/{user_id}/reset",
    ),
    route(
        RouteId::ApiUserRequests,
        Method::Get,
        "/portal/api/tenants/{tenant_id}/user-requests",
    ),
    route(
        RouteId::ApiUserRequestApprove,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/user-requests/{request_id}/approve",
    ),
    route(
        RouteId::ApiUserRequestRefuse,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/user-requests/{request_id}/refuse",
    ),
    route(
        RouteId::ApiUserRequestWithdraw,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/user-requests/{request_id}/withdraw",
    ),
    route(
        RouteId::ApiBreakGlassAcknowledge,
        Method::Post,
        "/portal/api/tenants/{tenant_id}/break-glass/acknowledge",
    ),
    route(RouteId::Operators, Method::Get, "/portal/operators"),
    route(RouteId::OperatorsCreate, Method::Post, "/portal/operators"),
    route(
        RouteId::OperatorDisable,
        Method::Post,
        "/portal/operators/{user_id}/disable",
    ),
    route(
        RouteId::OperatorEnable,
        Method::Post,
        "/portal/operators/{user_id}/enable",
    ),
    route(
        RouteId::OperatorRemove,
        Method::Post,
        "/portal/operators/{user_id}/remove",
    ),
    route(
        RouteId::OperatorReset,
        Method::Post,
        "/portal/operators/{user_id}/reset",
    ),
    route(
        RouteId::OperatorRequestApprove,
        Method::Post,
        "/portal/operators/user-requests/{request_id}/approve",
    ),
    route(
        RouteId::OperatorRequestRefuse,
        Method::Post,
        "/portal/operators/user-requests/{request_id}/refuse",
    ),
    route(
        RouteId::OperatorRequestWithdraw,
        Method::Post,
        "/portal/operators/user-requests/{request_id}/withdraw",
    ),
    route(
        RouteId::OperatorsBreakGlassAcknowledge,
        Method::Post,
        "/portal/operators/break-glass/acknowledge",
    ),
    route(
        RouteId::OperatorsAudit,
        Method::Get,
        "/portal/operators/audit",
    ),
    route(
        RouteId::OperatorsAuditCsv,
        Method::Get,
        "/portal/operators/audit.csv",
    ),
    route(RouteId::ApiOperators, Method::Get, "/portal/api/operators"),
    route(
        RouteId::ApiOperatorsCreate,
        Method::Post,
        "/portal/api/operators",
    ),
    route(
        RouteId::ApiOperatorDisable,
        Method::Post,
        "/portal/api/operators/{user_id}/disable",
    ),
    route(
        RouteId::ApiOperatorEnable,
        Method::Post,
        "/portal/api/operators/{user_id}/enable",
    ),
    route(
        RouteId::ApiOperatorRemove,
        Method::Post,
        "/portal/api/operators/{user_id}/remove",
    ),
    route(
        RouteId::ApiOperatorReset,
        Method::Post,
        "/portal/api/operators/{user_id}/reset",
    ),
    route(
        RouteId::ApiOperatorRequestApprove,
        Method::Post,
        "/portal/api/operators/user-requests/{request_id}/approve",
    ),
    route(
        RouteId::ApiOperatorRequestRefuse,
        Method::Post,
        "/portal/api/operators/user-requests/{request_id}/refuse",
    ),
    route(
        RouteId::ApiOperatorRequestWithdraw,
        Method::Post,
        "/portal/api/operators/user-requests/{request_id}/withdraw",
    ),
    route(
        RouteId::ApiOperatorsBreakGlassAcknowledge,
        Method::Post,
        "/portal/api/operators/break-glass/acknowledge",
    ),
    route(RouteId::Invite, Method::Get, "/portal/invite"),
    route(RouteId::InviteSubmit, Method::Post, "/portal/invite"),
    route(RouteId::Account, Method::Get, "/portal/account"),
    route(RouteId::AccountSubmit, Method::Post, "/portal/account"),
];

/// Where a route acts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Area {
    Tenant,
    System,
    Invite,
    Account,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Disable,
    Enable,
    Remove,
    Role,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Approve,
    Refuse,
    Withdraw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// The users page (tenant) / the operators page (system).
    List,
    /// The tenant's request page.
    Requests,
    Create,
    Act(Change),
    Decide(Verdict),
    Acknowledge,
    /// The system audit chain: verification and recent rows (operators).
    Audit,
    /// The system audit chain as CSV (operators).
    AuditCsv,
    Page,
    Submit,
}

/// What a route does: its area, its operation and whether it is the JSON
/// twin.  Exhaustive: a new `RouteId` must say what it is.
const fn describe(id: RouteId) -> (Area, Op, bool) {
    use Area::{Account, Invite, System, Tenant};
    use RouteId as R;
    match id {
        R::Users => (Tenant, Op::List, false),
        R::UsersCreate => (Tenant, Op::Create, false),
        R::UserDisable => (Tenant, Op::Act(Change::Disable), false),
        R::UserEnable => (Tenant, Op::Act(Change::Enable), false),
        R::UserRemove => (Tenant, Op::Act(Change::Remove), false),
        R::UserRole => (Tenant, Op::Act(Change::Role), false),
        R::UserReset => (Tenant, Op::Act(Change::Reset), false),
        R::UserRequests => (Tenant, Op::Requests, false),
        R::UserRequestApprove => (Tenant, Op::Decide(Verdict::Approve), false),
        R::UserRequestRefuse => (Tenant, Op::Decide(Verdict::Refuse), false),
        R::UserRequestWithdraw => (Tenant, Op::Decide(Verdict::Withdraw), false),
        R::BreakGlassAcknowledge => (Tenant, Op::Acknowledge, false),
        R::ApiUsers => (Tenant, Op::List, true),
        R::ApiUsersCreate => (Tenant, Op::Create, true),
        R::ApiUserDisable => (Tenant, Op::Act(Change::Disable), true),
        R::ApiUserEnable => (Tenant, Op::Act(Change::Enable), true),
        R::ApiUserRemove => (Tenant, Op::Act(Change::Remove), true),
        R::ApiUserRole => (Tenant, Op::Act(Change::Role), true),
        R::ApiUserReset => (Tenant, Op::Act(Change::Reset), true),
        R::ApiUserRequests => (Tenant, Op::Requests, true),
        R::ApiUserRequestApprove => (Tenant, Op::Decide(Verdict::Approve), true),
        R::ApiUserRequestRefuse => (Tenant, Op::Decide(Verdict::Refuse), true),
        R::ApiUserRequestWithdraw => (Tenant, Op::Decide(Verdict::Withdraw), true),
        R::ApiBreakGlassAcknowledge => (Tenant, Op::Acknowledge, true),
        R::Operators => (System, Op::List, false),
        R::OperatorsCreate => (System, Op::Create, false),
        R::OperatorDisable => (System, Op::Act(Change::Disable), false),
        R::OperatorEnable => (System, Op::Act(Change::Enable), false),
        R::OperatorRemove => (System, Op::Act(Change::Remove), false),
        R::OperatorReset => (System, Op::Act(Change::Reset), false),
        R::OperatorRequestApprove => (System, Op::Decide(Verdict::Approve), false),
        R::OperatorRequestRefuse => (System, Op::Decide(Verdict::Refuse), false),
        R::OperatorRequestWithdraw => (System, Op::Decide(Verdict::Withdraw), false),
        R::OperatorsBreakGlassAcknowledge => (System, Op::Acknowledge, false),
        R::OperatorsAudit => (System, Op::Audit, false),
        R::OperatorsAuditCsv => (System, Op::AuditCsv, false),
        R::ApiOperators => (System, Op::List, true),
        R::ApiOperatorsCreate => (System, Op::Create, true),
        R::ApiOperatorDisable => (System, Op::Act(Change::Disable), true),
        R::ApiOperatorEnable => (System, Op::Act(Change::Enable), true),
        R::ApiOperatorRemove => (System, Op::Act(Change::Remove), true),
        R::ApiOperatorReset => (System, Op::Act(Change::Reset), true),
        R::ApiOperatorRequestApprove => (System, Op::Decide(Verdict::Approve), true),
        R::ApiOperatorRequestRefuse => (System, Op::Decide(Verdict::Refuse), true),
        R::ApiOperatorRequestWithdraw => (System, Op::Decide(Verdict::Withdraw), true),
        R::ApiOperatorsBreakGlassAcknowledge => (System, Op::Acknowledge, true),
        R::Invite => (Invite, Op::Page, false),
        R::InviteSubmit => (Invite, Op::Submit, false),
        R::Account => (Account, Op::Page, false),
        R::AccountSubmit => (Account, Op::Submit, false),
    }
}

/// The routes outside the session guard (`portal::router` merges them into
/// its public router).
pub(crate) fn public_router() -> Router<AppState> {
    build(true)
}

/// The routes behind the session guard.
pub(crate) fn protected_router() -> Router<AppState> {
    build(false)
}

fn build(public: bool) -> Router<AppState> {
    ROUTES
        .iter()
        .filter(|route| (describe(route.id).0 == Area::Invite) == public)
        .fold(Router::new(), |router, route| {
            router.route(route.path, handler(*route))
        })
}

/// Path parameters of every route (absent ones stay `None`).
#[derive(Debug, Default, Deserialize)]
struct Params {
    tenant_id: Option<Uuid>,
    user_id: Option<Uuid>,
    request_id: Option<Uuid>,
}

/// Every field a users-portal form or JSON body may carry; each handler
/// reads its own.  All default to empty, so a missing field reaches the
/// CSRF check (and then a 422) instead of a body rejection.
#[derive(Default, Deserialize)]
struct ActionForm {
    #[serde(default)]
    csrf_token: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    enrolment: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    totp: String,
    #[serde(default)]
    action: String,
    #[serde(default)]
    current_password: String,
    #[serde(default)]
    new_password: String,
    #[serde(default)]
    new_totp: String,
}

/// Request context shared by every handler.
struct Call {
    id: RouteId,
    state: AppState,
    user: Option<AuthenticatedUser>,
    source: Option<String>,
    params: Params,
    headers: HeaderMap,
}

type Connection = Option<Extension<ConnectInfo<SocketAddr>>>;

fn handler(route: Route) -> MethodRouter<AppState> {
    let id = route.id;
    let api = describe(id).2;
    match (route.method, api) {
        (Method::Get, _) => get(
            move |State(state): State<AppState>,
                  user: Option<Extension<AuthenticatedUser>>,
                  connection: Connection,
                  Path(params): Path<Params>,
                  headers: HeaderMap| async move {
                let call = Call::new(id, state, user, connection, params, headers);
                dispatch(call, ActionForm::default()).await
            },
        ),
        (Method::Post, false) => post(
            move |State(state): State<AppState>,
                  user: Option<Extension<AuthenticatedUser>>,
                  connection: Connection,
                  Path(params): Path<Params>,
                  headers: HeaderMap,
                  Form(form): Form<ActionForm>| async move {
                let call = Call::new(id, state, user, connection, params, headers);
                dispatch(call, form).await
            },
        ),
        (Method::Post, true) => post(
            move |State(state): State<AppState>,
                  user: Option<Extension<AuthenticatedUser>>,
                  connection: Connection,
                  Path(params): Path<Params>,
                  headers: HeaderMap,
                  Json(form): Json<ActionForm>| async move {
                let call = Call::new(id, state, user, connection, params, headers);
                dispatch(call, form).await
            },
        ),
    }
}

impl Call {
    fn new(
        id: RouteId,
        state: AppState,
        user: Option<Extension<AuthenticatedUser>>,
        connection: Connection,
        params: Params,
        headers: HeaderMap,
    ) -> Self {
        let source = portal::client_source_key(&state, connection, &headers);
        Self {
            id,
            state,
            user: user.map(|Extension(user)| user),
            source,
            params,
            headers,
        }
    }

    fn api(&self) -> bool {
        describe(self.id).2
    }

    fn csrf(&self) -> String {
        portal::csrf_from_headers(&self.headers)
    }
}

async fn dispatch(call: Call, form: ActionForm) -> Response {
    let (area, op, _) = describe(call.id);
    if area == Area::Invite {
        return invite(&call, op, form).await;
    }
    // Behind the session guard; a missing user is answered like it.
    let Some(user) = call.user.clone() else {
        return Redirect::to("/portal/login").into_response();
    };
    match area {
        Area::Account => account(&call, &user, op, form).await,
        Area::Tenant | Area::System => accounts(&call, &user, area, op, form).await,
        Area::Invite => unreachable!("handled above"),
    }
}

// ---------------------------------------------------------------------------
// Tenant and operator account pages.
// ---------------------------------------------------------------------------

/// A tenant (`Some`) or the system tenant (`None`: operator accounts).
#[derive(Clone, Copy)]
struct Scope(Option<TenantScope>);

impl Scope {
    fn tenant(self) -> Option<TenantScope> {
        self.0
    }

    fn chain(self) -> Uuid {
        self.0.map_or(SYSTEM_TENANT, TenantScope::tenant_id)
    }

    fn users_url(self) -> String {
        match self.0 {
            Some(scope) => format!("/portal/tenants/{}/users", scope.tenant_id()),
            None => "/portal/operators".to_owned(),
        }
    }

    fn requests_url(self) -> String {
        match self.0 {
            Some(scope) => format!("/portal/tenants/{}/user-requests", scope.tenant_id()),
            None => "/portal/operators".to_owned(),
        }
    }

    /// Prefix of the request action URLs.
    fn request_base(self) -> String {
        match self.0 {
            Some(scope) => format!("/portal/tenants/{}/user-requests", scope.tenant_id()),
            None => "/portal/operators/user-requests".to_owned(),
        }
    }

    /// Prefix of the account action URLs.
    fn user_base(self) -> String {
        match self.0 {
            Some(scope) => format!("/portal/tenants/{}/users", scope.tenant_id()),
            None => "/portal/operators".to_owned(),
        }
    }
}

/// RBAC of the account routes.  Reading, approving, refusing and
/// acknowledging: `rbac::require_account_reader`; creating, changing and
/// withdrawing: `require_account_manager`; the operators page: operators.
fn authorize(
    user: &AuthenticatedUser,
    area: Area,
    op: Op,
    tenant: Option<Uuid>,
) -> Result<Scope, RbacError> {
    let manage = matches!(op, Op::Create | Op::Act(_) | Op::Decide(Verdict::Withdraw));
    match area {
        Area::System => rbac::require_operator(user).map(|()| Scope(None)),
        _ => {
            let tenant_id = tenant.ok_or(RbacError::NotFound)?;
            let checked = if manage {
                rbac::require_account_manager(user, tenant_id)
            } else {
                rbac::require_account_reader(user, tenant_id)
            };
            checked.map(|scope| Scope(Some(scope)))
        }
    }
}

async fn accounts(
    call: &Call,
    user: &AuthenticatedUser,
    area: Area,
    op: Op,
    form: ActionForm,
) -> Response {
    let scope = match authorize(user, area, op, call.params.tenant_id) {
        Ok(scope) => scope,
        Err(failure) => return portal::rbac_error(failure),
    };
    // An operator may name any tenant: an unknown or invisible one is 404
    // (the system row is never visible).
    if let Some(tenant) = scope.tenant() {
        match tenant_name(&call.state, tenant.tenant_id()).await {
            Ok(Some(_)) => {}
            Ok(None) => return portal::not_found(),
            Err(response) => return response,
        }
    }
    if !matches!(op, Op::List | Op::Requests | Op::Audit | Op::AuditCsv) {
        if let Err(response) =
            portal::check_csrf(&call.state, user, &call.headers, &form.csrf_token).await
        {
            return response;
        }
    }
    let actor = Actor::User(user.clone());
    let pool = call.state.pool();
    match op {
        Op::List => list_page(call, user, scope, None).await,
        Op::Requests => requests_page(call, user, scope, None).await,
        Op::Create => {
            let role = match scope.tenant() {
                None => Role::Operator,
                Some(_) => match parse_hospital_role(&form.role) {
                    Some(role) => role,
                    None => return portal::error(StatusCode::UNPROCESSABLE_ENTITY, "Choose the role hospital_admin or hospital_approver."),
                },
            };
            let subject = form.email.trim().to_owned();
            let result = users::act(
                pool,
                &actor,
                scope.tenant(),
                None,
                UserAction::Create {
                    email: form.email,
                    role,
                },
            )
            .await;
            outcome(call, user, scope, result, Shown::Users, subject).await
        }
        Op::Act(change) => {
            let Some(target) = call.params.user_id else {
                return portal::not_found();
            };
            let action = match change {
                Change::Disable => UserAction::Disable,
                Change::Enable => UserAction::Enable,
                Change::Remove => UserAction::Remove,
                Change::Reset => UserAction::ResetCredentials,
                Change::Role => match parse_hospital_role(&form.role) {
                    Some(role) => UserAction::ChangeRole(role),
                    None => return portal::error(StatusCode::UNPROCESSABLE_ENTITY, "Choose the role hospital_admin or hospital_approver."),
                },
            };
            let subject = account_label(call, scope, target).await;
            let result = users::act(pool, &actor, scope.tenant(), Some(target), action).await;
            outcome(call, user, scope, result, Shown::Users, subject).await
        }
        Op::Decide(verdict) => {
            let Some(request_id) = call.params.request_id else {
                return portal::not_found();
            };
            // The request must belong to this page's tenant (or the system
            // tenant): an id from elsewhere is absent here.
            let request = match users::get_user_request(pool, scope.tenant(), request_id).await {
                Ok(Some(request)) => request,
                Ok(None) => return portal::not_found(),
                Err(error) => return user_error(error),
            };
            match verdict {
                Verdict::Approve => {
                    let subject = request_subject(call, scope, &request).await;
                    let result = users::decide_request(pool, &actor, request_id, Decision::Approve).await;
                    outcome(call, user, scope, result, Shown::Requests, subject).await
                }
                Verdict::Refuse => {
                    match users::decide_request(pool, &actor, request_id, Decision::Refuse(form.reason)).await {
                        Ok(_) => finished(call, scope.requests_url(), json!({ "status": "refused", "request_id": request_id })),
                        Err(error) => user_error(error),
                    }
                }
                Verdict::Withdraw => match users::withdraw_request(pool, &actor, request_id).await {
                    Ok(()) => finished(call, scope.requests_url(), json!({ "status": "withdrawn", "request_id": request_id })),
                    Err(error) => user_error(error),
                },
            }
        }
        Op::Acknowledge => match users::acknowledge_break_glass(pool, &actor, scope.chain()).await {
            Ok(count) => finished(call, scope.users_url(), json!({ "acknowledged": count })),
            Err(UserError::Forbidden) => portal::error(
                StatusCode::FORBIDDEN,
                "Another person must acknowledge this: the break-glass reset concerns your own account.",
            ),
            Err(error) => user_error(error),
        },
        Op::Audit => system_audit_page(call, user).await,
        Op::AuditCsv => system_audit_csv(call, user).await,
        Op::Page | Op::Submit => portal::not_found(),
    }
}

/// The verification line of a chain (no hash material beyond the head).
fn chain_verdict(status: &crate::audit::ChainStatus) -> (bool, i64, String, String) {
    match status {
        crate::audit::ChainStatus::Valid(head) => (
            true,
            head.seq,
            head.hash.iter().map(|byte| format!("{byte:02x}")).collect(),
            "verified".to_owned(),
        ),
        crate::audit::ChainStatus::Broken { at_seq, reason } => (
            false,
            at_seq - 1,
            String::new(),
            format!("broken at {at_seq}: {reason}"),
        ),
    }
}

#[derive(Template)]
#[template(path = "operators_audit.html")]
struct OperatorsAuditTemplate {
    page: Page,
    verified: bool,
    rows: i64,
    head: String,
    verdict: String,
    entries: Vec<portal::AuditView>,
}

/// The system audit chain for operators (final review I-3): operator
/// accounts, console overrides, break-glass resets and issuer registrations
/// are recorded there, and no tenant admin can read it.  Verified on every
/// view; the latest 500 rows, ids and actions as stored.  Reading is not
/// audited (as the tenant audit page); the CSV export is.
async fn system_audit_page(call: &Call, user: &AuthenticatedUser) -> Response {
    let pool = call.state.pool();
    let status = match crate::audit::verify(pool, crate::audit::SYSTEM_SCOPE).await {
        Ok(status) => status,
        Err(_) => return portal::database_error(),
    };
    let entries = match portal::list_audit(pool, crate::audit::SYSTEM_SCOPE).await {
        Ok(entries) => entries,
        Err(_) => return portal::database_error(),
    };
    let (verified, rows, head, verdict) = chain_verdict(&status);
    portal::render(OperatorsAuditTemplate {
        page: Page::new("System audit", user, call.csrf()),
        verified,
        rows,
        head,
        verdict,
        entries,
    })
}

/// The system chain as CSV with chain head, the same formula-safe export as
/// a tenant's.  Recorded (`audit_exported`, HIPAA 164.312(b)) on the system
/// chain before the file is built, so it appears in what it exports.
async fn system_audit_csv(call: &Call, user: &AuthenticatedUser) -> Response {
    let pool = call.state.pool();
    if crate::audit::record(
        pool,
        crate::audit::SYSTEM_SCOPE,
        &format!("user:{}", user.id),
        "audit_exported",
        None,
        "ok",
    )
    .await
    .is_err()
    {
        return portal::database_error();
    }
    portal::audit_csv_response(pool, crate::audit::SYSTEM_SCOPE, "audit-system.csv").await
}

fn parse_hospital_role(role: &str) -> Option<Role> {
    match Role::from_db(role.trim()) {
        Some(role @ (Role::HospitalAdmin | Role::HospitalApprover)) => Some(role),
        _ => None,
    }
}

async fn tenant_name(state: &AppState, tenant_id: Uuid) -> Result<Option<String>, Response> {
    sqlx::query_scalar::<_, String>("SELECT display_name FROM tenants_visible WHERE id = $1")
        .bind(tenant_id)
        .fetch_optional(state.pool())
        .await
        .map_err(|_| portal::database_error())
}

/// Which page shows a one-time token.
#[derive(Clone, Copy)]
enum Shown {
    Users,
    Requests,
}

/// A redirect (HTML) or a small JSON body (API) after a change that
/// produced no token.
fn finished(call: &Call, destination: String, body: serde_json::Value) -> Response {
    if call.api() {
        Json(body).into_response()
    } else {
        Redirect::to(&destination).into_response()
    }
}

/// The answer to `users::act` / `decide_request`.  A token is rendered once
/// in THIS response (200), never redirected; a filed request goes to the
/// request page (HTML) or answers 202 (API).
async fn outcome(
    call: &Call,
    user: &AuthenticatedUser,
    scope: Scope,
    result: Result<ActOutcome, UserError>,
    shown: Shown,
    subject: String,
) -> Response {
    match result {
        Ok(ActOutcome::Done {
            invite: Some(token),
        }) => {
            if call.api() {
                return secret_response(
                    Json(json!({ "status": "done", "invite_token": token.as_str() }))
                        .into_response(),
                );
            }
            let issued = Issued {
                token: Zeroizing::new(token.as_str().to_owned()),
                subject,
            };
            let page = match shown {
                Shown::Users => list_page(call, user, scope, Some(issued)).await,
                Shown::Requests if scope.tenant().is_none() => {
                    list_page(call, user, scope, Some(issued)).await
                }
                Shown::Requests => requests_page(call, user, scope, Some(issued)).await,
            };
            secret_response(page)
        }
        Ok(ActOutcome::Done { invite: None }) => {
            finished(call, scope.users_url(), json!({ "status": "done" }))
        }
        Ok(ActOutcome::Requested(request_id)) => {
            if call.api() {
                (
                    StatusCode::ACCEPTED,
                    Json(json!({ "status": "requested", "request_id": request_id })),
                )
                    .into_response()
            } else {
                Redirect::to(&scope.requests_url()).into_response()
            }
        }
        Err(error) => user_error(error),
    }
}

/// `no-store` (also set for every portal response) plus `Pragma: no-cache`
/// for responses that carry a one-time token or a TOTP secret.
fn secret_response(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

fn user_error(failure: UserError) -> Response {
    let (status, message) = match failure {
        UserError::NotFound => (StatusCode::NOT_FOUND, "Not found"),
        UserError::Forbidden => (StatusCode::FORBIDDEN, "You may not make this change."),
        UserError::NotIndependent => (StatusCode::FORBIDDEN, NOT_INDEPENDENT_MESSAGE),
        UserError::NeedsApproval => (
            StatusCode::CONFLICT,
            "This change needs a second person's approval.",
        ),
        UserError::InvalidInvite => (
            StatusCode::BAD_REQUEST,
            "This invite is invalid, used or expired.",
        ),
        UserError::WeakPassword => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "The password must contain 12 to 1024 bytes.",
        ),
        UserError::BadCredentials => (
            StatusCode::BAD_REQUEST,
            "Invalid password or authentication code.",
        ),
        UserError::LastAdmin => (
            StatusCode::CONFLICT,
            "The last active admin of a tenant must stay: add another admin first.",
        ),
        UserError::LastOperator => (StatusCode::CONFLICT, "The last active operator must stay."),
        UserError::EmailTaken => (StatusCode::CONFLICT, EMAIL_TAKEN_MESSAGE),
        UserError::InvalidEmail => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Enter a valid e-mail address.",
        ),
        UserError::Conflict => (
            StatusCode::CONFLICT,
            "The account or request changed in the meantime (a request may no longer be \
             pending); reload the page.",
        ),
        UserError::WrongState => (
            StatusCode::CONFLICT,
            "The account's current state does not allow this change.",
        ),
        UserError::PendingExists => (
            StatusCode::CONFLICT,
            "A request for this account or address is already waiting for a decision.",
        ),
        UserError::NoEligibleApprover => (
            StatusCode::CONFLICT,
            "This change needs a second person and nobody can approve it yet. While only one \
             operator is active, further operators come from the server console.",
        ),
        UserError::Expired => (
            StatusCode::CONFLICT,
            "This request expired and can never be applied; file it again if it is still needed.",
        ),
        UserError::InvalidReason => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "A refusal needs a reason of 1 to 256 characters without line breaks.",
        ),
        UserError::Database => return portal::database_error(),
    };
    portal::error(status, message)
}

/// The address of `target` for the token page ("for <address>"), or its id.
async fn account_label(call: &Call, scope: Scope, target: Uuid) -> String {
    let accounts = match scope.tenant() {
        Some(tenant) => users::list_users(call.state.pool(), tenant).await,
        None => users::list_operators(call.state.pool()).await,
    };
    accounts
        .ok()
        .and_then(|accounts| accounts.into_iter().find(|account| account.id == target))
        .map_or_else(|| target.to_string(), |account| account.email)
}

async fn request_subject(call: &Call, scope: Scope, request: &UserRequestView) -> String {
    match (&request.action, request.target_user) {
        (UserAction::Create { email, .. }, _) => email.clone(),
        (_, Some(target)) => account_label(call, scope, target).await,
        (_, None) => request.id.to_string(),
    }
}

/// A token for its recipient, rendered once.
struct Issued {
    token: Zeroizing<String>,
    subject: String,
}

struct UserRow {
    id: Uuid,
    email: String,
    role: &'static str,
    state: &'static str,
    created_at: String,
    is_self: bool,
    /// The other hospital role (role change), `None` for operators.
    other_role: Option<&'static str>,
}

impl UserRow {
    fn from(summary: UserSummary, viewer: Uuid) -> Self {
        let other_role = match summary.role {
            Role::HospitalAdmin => Some(Role::HospitalApprover.as_str()),
            Role::HospitalApprover => Some(Role::HospitalAdmin.as_str()),
            Role::Operator => None,
        };
        Self {
            id: summary.id,
            is_self: summary.id == viewer,
            email: summary.email,
            role: summary.role.as_str(),
            state: summary.state.as_str(),
            created_at: timestamp(summary.created_at),
            other_role,
        }
    }

    fn active_or_invited(&self) -> bool {
        self.state == UserState::Active.as_str() || self.state == UserState::Invited.as_str()
    }

    fn disabled(&self) -> bool {
        self.state == UserState::Disabled.as_str()
    }

    fn removed(&self) -> bool {
        self.state == UserState::Removed.as_str()
    }
}

#[derive(Serialize)]
struct UserJson {
    id: Uuid,
    tenant_id: Option<Uuid>,
    email: String,
    role: &'static str,
    state: &'static str,
    ever_enrolled: bool,
    created_at: String,
}

impl From<UserSummary> for UserJson {
    fn from(summary: UserSummary) -> Self {
        Self {
            id: summary.id,
            tenant_id: summary.tenant_id,
            email: summary.email,
            role: summary.role.as_str(),
            state: summary.state.as_str(),
            ever_enrolled: summary.ever_enrolled,
            created_at: timestamp(summary.created_at),
        }
    }
}

fn timestamp(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).unwrap_or_default()
}

#[derive(Serialize)]
struct RequestRow {
    id: Uuid,
    action: String,
    subject: String,
    requested_by: String,
    status: String,
    refusal_reason: Option<String>,
    requested_at: String,
    expires_at: String,
    pending: bool,
    /// The viewer may approve (and refuse) it.
    approvable: bool,
    /// The viewer may refuse it (also when not independent).
    refusable: bool,
    /// The viewer filed it and may withdraw it.
    withdrawable: bool,
    /// Why a pending request is not the viewer's to approve.
    blocked_reason: Option<&'static str>,
}

/// Reasons a pending request is not the viewer's to approve.
const OWN_REQUEST: &str = "You filed this request: a second person decides it.";
const OWN_ACCOUNT: &str = "This request concerns your own account: someone else decides it.";
const NOT_INDEPENDENT_SHORT: &str = "Not yours to approve: your account and the requester's \
     were enrolled by each other or by the same person. An independent approver or an \
     operator can approve it.";
const NOT_INDEPENDENT_OF_TARGET: &str = "Not yours to decide: your account and the account \
     this request concerns were enrolled by each other or by the same person. An \
     independent approver or an operator can decide it.";

/// The request rows of `scope` as `viewer` may act on them, with labels from
/// the account lists (an operator's address only for operators).
async fn request_rows(
    call: &Call,
    viewer: &AuthenticatedUser,
    scope: Scope,
) -> Result<Vec<RequestRow>, UserError> {
    let pool = call.state.pool();
    let requests =
        users::list_user_requests(pool, scope.tenant(), None, REQUEST_LIST_LIMIT).await?;
    let mut labels = HashMap::new();
    if let Some(tenant) = scope.tenant() {
        for account in users::list_users(pool, tenant).await? {
            labels.insert(account.id, account.email);
        }
    }
    for account in users::list_operators(pool).await? {
        let label = if viewer.role == Role::Operator {
            account.email
        } else {
            "an operator".to_owned()
        };
        labels.insert(account.id, label);
    }
    let candidates = requests
        .iter()
        .filter(|request| {
            request.status == "pending"
                && request.requested_by != viewer.id
                && request.target_user != Some(viewer.id)
        })
        .map(|request| request.requested_by)
        .collect::<Vec<_>>();
    let related = users::not_independent_of(pool, viewer.id, &candidates).await?;
    // Final review I-1: a request about an account the viewer is related to
    // is not theirs to decide either way (no approve, no refuse button).
    let targets = requests
        .iter()
        .filter(|request| {
            request.status == "pending"
                && request.requested_by != viewer.id
                && request.target_user != Some(viewer.id)
        })
        .filter_map(|request| request.target_user)
        .collect::<Vec<_>>();
    let related_targets = users::not_independent_of(pool, viewer.id, &targets).await?;
    let label = |id: Uuid| labels.get(&id).cloned().unwrap_or_else(|| id.to_string());
    Ok(requests
        .into_iter()
        .map(|request| {
            let pending = request.status == "pending";
            let own = request.requested_by == viewer.id;
            let about_self = request.target_user == Some(viewer.id);
            let about_related = request
                .target_user
                .is_some_and(|target| related_targets.contains(&target));
            let blocked_reason = if !pending {
                None
            } else if own {
                Some(OWN_REQUEST)
            } else if about_self {
                Some(OWN_ACCOUNT)
            } else if about_related {
                Some(NOT_INDEPENDENT_OF_TARGET)
            } else if related.contains(&request.requested_by) {
                Some(NOT_INDEPENDENT_SHORT)
            } else {
                None
            };
            let (action, subject) = match &request.action {
                UserAction::Create { email, role } => {
                    (format!("create {}", role.as_str()), email.clone())
                }
                UserAction::ChangeRole(role) => (
                    format!("change role to {}", role.as_str()),
                    request.target_user.map(label).unwrap_or_default(),
                ),
                other => (
                    other.as_str().replace('_', " "),
                    request.target_user.map(label).unwrap_or_default(),
                ),
            };
            RequestRow {
                id: request.id,
                action,
                subject,
                requested_by: label(request.requested_by),
                status: request.status,
                refusal_reason: request.refusal_reason,
                requested_at: timestamp(request.requested_at),
                expires_at: timestamp(request.expires_at),
                pending,
                approvable: pending && blocked_reason.is_none(),
                refusable: pending && !own && !about_self && !about_related,
                withdrawable: pending && own,
                blocked_reason,
            }
        })
        .collect())
}

#[derive(Template)]
#[template(path = "users.html")]
struct UsersTemplate {
    page: Page,
    tenant_name: String,
    users: Vec<UserRow>,
    can_manage: bool,
    user_base: String,
    requests_url: String,
    break_glass: i64,
    acknowledge_url: String,
    onboarding: bool,
    issued: Option<Issued>,
}

#[derive(Template)]
#[template(path = "user_requests.html")]
struct UserRequestsTemplate {
    page: Page,
    tenant_name: String,
    users_url: String,
    requests: Vec<RequestRow>,
    request_base: String,
    break_glass: i64,
    acknowledge_url: String,
    ttl_days: i32,
    issued: Option<Issued>,
}

struct BreakGlassRow {
    label: String,
    count: i64,
    acknowledge_url: String,
}

#[derive(Template)]
#[template(path = "operators.html")]
struct OperatorsTemplate {
    page: Page,
    users: Vec<UserRow>,
    can_manage: bool,
    user_base: String,
    requests: Vec<RequestRow>,
    request_base: String,
    break_glass_total: i64,
    break_glass: Vec<BreakGlassRow>,
    ttl_days: i32,
    issued: Option<Issued>,
}

/// The users page (tenant) or the operators page (system), optionally with
/// a one-time token at the top.
async fn list_page(
    call: &Call,
    user: &AuthenticatedUser,
    scope: Scope,
    issued: Option<Issued>,
) -> Response {
    let pool = call.state.pool();
    let Some(tenant) = scope.tenant() else {
        return operators_page(call, user, issued).await;
    };
    let tenant_id = tenant.tenant_id();
    let loaded = async {
        let users = users::list_users(pool, tenant).await?;
        let break_glass = users::pending_break_glass(pool, tenant_id).await?;
        let pair = users::tenant_has_independent_pair(pool, tenant).await?;
        Ok::<_, UserError>((users, break_glass, pair))
    }
    .await;
    let (accounts, break_glass, pair) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => return user_error(error),
    };
    let tenant_name = match tenant_name(&call.state, tenant_id).await {
        Ok(Some(name)) => name,
        Ok(None) => return portal::not_found(),
        Err(response) => return response,
    };
    if call.api() {
        return Json(json!({
            "users": accounts.into_iter().map(UserJson::from).collect::<Vec<_>>(),
            "break_glass_pending": break_glass,
            "independent_pair": pair,
        }))
        .into_response();
    }
    portal::render(UsersTemplate {
        page: Page::new("Users", user, call.csrf()),
        tenant_name,
        users: accounts
            .into_iter()
            .map(|account| UserRow::from(account, user.id))
            .collect(),
        can_manage: matches!(user.role, Role::Operator | Role::HospitalAdmin),
        user_base: scope.user_base(),
        requests_url: scope.requests_url(),
        break_glass,
        acknowledge_url: format!("/portal/tenants/{tenant_id}/break-glass/acknowledge"),
        onboarding: !pair,
        issued,
    })
}

async fn requests_page(
    call: &Call,
    user: &AuthenticatedUser,
    scope: Scope,
    issued: Option<Issued>,
) -> Response {
    let Some(tenant) = scope.tenant() else {
        return operators_page(call, user, issued).await;
    };
    let tenant_id = tenant.tenant_id();
    let rows = match request_rows(call, user, scope).await {
        Ok(rows) => rows,
        Err(error) => return user_error(error),
    };
    if call.api() {
        return Json(json!({ "requests": rows })).into_response();
    }
    let break_glass = match users::pending_break_glass(call.state.pool(), tenant_id).await {
        Ok(count) => count,
        Err(error) => return user_error(error),
    };
    let tenant_name = match tenant_name(&call.state, tenant_id).await {
        Ok(Some(name)) => name,
        Ok(None) => return portal::not_found(),
        Err(response) => return response,
    };
    portal::render(UserRequestsTemplate {
        page: Page::new("Account requests", user, call.csrf()),
        tenant_name,
        users_url: scope.users_url(),
        requests: rows,
        request_base: scope.request_base(),
        break_glass,
        acknowledge_url: format!("/portal/tenants/{tenant_id}/break-glass/acknowledge"),
        ttl_days: crate::issuance::PENDING_REQUEST_TTL_DAYS,
        issued,
    })
}

async fn operators_page(call: &Call, user: &AuthenticatedUser, issued: Option<Issued>) -> Response {
    let pool = call.state.pool();
    let scope = Scope(None);
    let loaded = async {
        let operators = users::list_operators(pool).await?;
        let markers = users::pending_break_glass_all(pool).await?;
        let rows = request_rows(call, user, scope).await?;
        Ok::<_, UserError>((operators, markers, rows))
    }
    .await;
    let (operators, markers, rows) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => return user_error(error),
    };
    if call.api() {
        return Json(json!({
            "operators": operators.into_iter().map(UserJson::from).collect::<Vec<_>>(),
            "requests": rows,
            "break_glass": markers
                .iter()
                .map(|(tenant_id, count)| json!({ "tenant_id": tenant_id, "count": count }))
                .collect::<Vec<_>>(),
            "break_glass_total": markers.iter().map(|(_, count)| count).sum::<i64>(),
        }))
        .into_response();
    }
    let tenants = match portal::list_tenants(pool).await {
        Ok(tenants) => tenants
            .into_iter()
            .map(|tenant| (tenant.id, tenant.display_name))
            .collect::<HashMap<_, _>>(),
        Err(_) => return portal::database_error(),
    };
    let break_glass = markers
        .iter()
        .map(|(tenant_id, count)| BreakGlassRow {
            label: if *tenant_id == SYSTEM_TENANT {
                "Operator accounts".to_owned()
            } else {
                tenants
                    .get(tenant_id)
                    .cloned()
                    .unwrap_or_else(|| tenant_id.to_string())
            },
            count: *count,
            acknowledge_url: if *tenant_id == SYSTEM_TENANT {
                "/portal/operators/break-glass/acknowledge".to_owned()
            } else {
                format!("/portal/tenants/{tenant_id}/break-glass/acknowledge")
            },
        })
        .collect::<Vec<_>>();
    portal::render(OperatorsTemplate {
        page: Page::new("Operators", user, call.csrf()),
        users: operators
            .into_iter()
            .map(|account| UserRow::from(account, user.id))
            .collect(),
        can_manage: true,
        user_base: scope.user_base(),
        requests: rows,
        request_base: scope.request_base(),
        break_glass_total: break_glass.iter().map(|row| row.count).sum(),
        break_glass,
        ttl_days: crate::issuance::PENDING_REQUEST_TTL_DAYS,
        issued,
    })
}

// ---------------------------------------------------------------------------
// Enrolment secrets held between the two steps.
// ---------------------------------------------------------------------------

struct Held {
    secret: Zeroizing<String>,
    binding: [u8; 32],
    expires_at: Instant,
}

fn enrolments() -> &'static Mutex<HashMap<String, Held>> {
    static HELD: OnceLock<Mutex<HashMap<String, Held>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What a held secret is bound to: the invite token, or the session.
fn binding(purpose: &[u8], value: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"certsvc-totp-enrolment-v1")
        .chain_update(purpose)
        .chain_update([0])
        .chain_update(value)
        .finalize()
        .into()
}

/// Holds `secret` for `binding` until `expires_at` and returns the random
/// handle the form carries, or `None` when the holder is full.  An older
/// enrolment of the same binding is dropped (one per invite or session).
fn hold(binding: [u8; 32], secret: Zeroizing<String>, expires_at: Instant) -> Option<String> {
    let mut held = enrolments()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    held.retain(|_, entry| entry.expires_at > now && entry.binding != binding);
    if held.len() >= ENROLMENTS_MAX || expires_at <= now {
        return None;
    }
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let handle = URL_SAFE_NO_PAD.encode(bytes);
    held.insert(
        handle.clone(),
        Held {
            secret,
            binding,
            expires_at,
        },
    );
    Some(handle)
}

/// Takes (removes) the enrolment `handle` if it is bound to `binding` and
/// not expired.  Single use: a wrong binding also spends it.
fn take(handle: &str, binding: [u8; 32]) -> Option<(Zeroizing<String>, Instant)> {
    let entry = enrolments()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(handle)?;
    let usable = entry.binding == binding && entry.expires_at > Instant::now();
    usable.then_some((entry.secret, entry.expires_at))
}

fn fresh_expiry() -> Instant {
    Instant::now() + Duration::from_secs(ENROLMENT_SECONDS)
}

/// The Key URI an authenticator app reads (no external QR service).
fn otpauth(secret: &str) -> String {
    format!(
        "otpauth://totp/NexusAI%20certsvc?secret={secret}&issuer=NexusAI%20certsvc\
         &algorithm=SHA1&digits=6&period=30"
    )
}

fn unix_now() -> u64 {
    u64::try_from(OffsetDateTime::now_utc().unix_timestamp()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Invite (public).
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "invite.html")]
struct InviteTemplate {
    page: Page,
    /// `token`, `enrol`, `done` or `limited`.
    step: &'static str,
    error: Option<&'static str>,
    token: Zeroizing<String>,
    enrolment: String,
    secret: Zeroizing<String>,
    otpauth: Zeroizing<String>,
}

impl InviteTemplate {
    fn new(step: &'static str, error: Option<&'static str>) -> Self {
        Self {
            page: Page::anonymous("Accept invite"),
            step,
            error,
            token: Zeroizing::new(String::new()),
            enrolment: String::new(),
            secret: Zeroizing::new(String::new()),
            otpauth: Zeroizing::new(String::new()),
        }
    }
}

fn render_invite(template: InviteTemplate, status: StatusCode) -> Response {
    secret_response(portal::render_with_status(template, status))
}

fn invite_limited() -> Response {
    render_invite(
        InviteTemplate::new("limited", Some("Too many attempts. Try again later.")),
        StatusCode::TOO_MANY_REQUESTS,
    )
}

fn begin<'a>(call: &'a Call) -> Result<SourceAttempt<'a>, LoginError> {
    call.state
        .login_limiter()
        .begin_source_attempt(call.source.as_deref(), OffsetDateTime::now_utc())
}

/// `GET /portal/invite` shows the empty form (a `token` query parameter is
/// ignored and never echoed); `POST` step 1 checks the token and shows the
/// server-made secret, step 2 (with the `enrolment` handle) enrols.
async fn invite(call: &Call, op: Op, form: ActionForm) -> Response {
    let attempt = match begin(call) {
        Ok(attempt) => attempt,
        Err(_) => return invite_limited(),
    };
    if op == Op::Page {
        attempt.done();
        return render_invite(InviteTemplate::new("token", None), StatusCode::OK);
    }
    let token = Zeroizing::new(form.token.trim().to_owned());
    let invite_binding = binding(b"invite", token.as_bytes());
    if form.enrolment.is_empty() {
        return match users::invite_is_open(call.state.pool(), &token).await {
            Ok(true) => {
                attempt.done();
                let secret = Zeroizing::new(users::new_totp_secret());
                enrol_step(
                    token,
                    secret,
                    fresh_expiry(),
                    invite_binding,
                    None,
                    StatusCode::OK,
                )
            }
            Ok(false) => {
                attempt.fail();
                render_invite(
                    InviteTemplate::new("token", Some("This invite is invalid, used or expired.")),
                    StatusCode::BAD_REQUEST,
                )
            }
            Err(error) => {
                attempt.done();
                user_error(error)
            }
        };
    }
    let Some((secret, expires_at)) = take(&form.enrolment, invite_binding) else {
        attempt.fail();
        return render_invite(
            InviteTemplate::new(
                "token",
                Some(
                    "The enrolment form expired or was already used: enter the invite token again.",
                ),
            ),
            StatusCode::BAD_REQUEST,
        );
    };
    match users::accept_invite(
        call.state.pool(),
        &token,
        &form.password,
        &secret,
        form.totp.trim(),
        unix_now(),
    )
    .await
    {
        Ok(user_id) => {
            attempt.done();
            eprintln!("event=portal_invite_accepted user_id={user_id}");
            render_invite(InviteTemplate::new("done", None), StatusCode::OK)
        }
        Err(UserError::WeakPassword) => {
            attempt.done();
            enrol_step(
                token,
                secret,
                expires_at,
                invite_binding,
                Some("The password must contain 12 to 1024 bytes."),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        Err(UserError::BadCredentials) => {
            attempt.fail();
            enrol_step(
                token,
                secret,
                expires_at,
                invite_binding,
                Some("The authentication code does not match. Check the app's clock and enter the current code."),
                StatusCode::BAD_REQUEST,
            )
        }
        Err(UserError::InvalidInvite) => {
            attempt.fail();
            render_invite(
                InviteTemplate::new("token", Some("This invite is invalid, used or expired.")),
                StatusCode::BAD_REQUEST,
            )
        }
        Err(error) => {
            attempt.done();
            user_error(error)
        }
    }
}

/// The second invite step: the held secret, shown again (same secret, a
/// fresh single-use handle) until it is confirmed or expires.
fn enrol_step(
    token: Zeroizing<String>,
    secret: Zeroizing<String>,
    expires_at: Instant,
    invite_binding: [u8; 32],
    error: Option<&'static str>,
    status: StatusCode,
) -> Response {
    let shown = secret.clone();
    let Some(handle) = hold(invite_binding, secret, expires_at) else {
        return render_invite(
            InviteTemplate::new(
                "token",
                Some("The enrolment form expired or too many are open: enter the invite token again."),
            ),
            StatusCode::SERVICE_UNAVAILABLE,
        );
    };
    let mut template = InviteTemplate::new("enrol", error);
    template.otpauth = Zeroizing::new(otpauth(&shown));
    template.secret = shown;
    template.token = token;
    template.enrolment = handle;
    render_invite(template, status)
}

// ---------------------------------------------------------------------------
// Own account.
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "account.html")]
struct AccountTemplate {
    page: Page,
    notice: Option<&'static str>,
    error: Option<&'static str>,
    /// The TOTP confirmation step (secret, otpauth URI, handle).
    confirm: bool,
    enrolment: String,
    secret: Zeroizing<String>,
    otpauth: Zeroizing<String>,
}

fn account_page(
    call: &Call,
    user: &AuthenticatedUser,
    notice: Option<&'static str>,
    error: Option<&'static str>,
    status: StatusCode,
) -> Response {
    secret_response(portal::render_with_status(
        AccountTemplate {
            page: Page::new("Account", user, call.csrf()),
            notice,
            error,
            confirm: false,
            enrolment: String::new(),
            secret: Zeroizing::new(String::new()),
            otpauth: Zeroizing::new(String::new()),
        },
        status,
    ))
}

fn account_confirm(
    call: &Call,
    user: &AuthenticatedUser,
    secret: Zeroizing<String>,
    expires_at: Instant,
    error: Option<&'static str>,
    status: StatusCode,
) -> Response {
    let shown = secret.clone();
    let Some(handle) = hold(session_binding(user), secret, expires_at) else {
        return account_page(
            call,
            user,
            None,
            Some("The re-enrolment expired or too many are open: start again."),
            StatusCode::SERVICE_UNAVAILABLE,
        );
    };
    secret_response(portal::render_with_status(
        AccountTemplate {
            page: Page::new("Account", user, call.csrf()),
            notice: None,
            error,
            confirm: true,
            enrolment: handle,
            otpauth: Zeroizing::new(otpauth(&shown)),
            secret: shown,
        },
        status,
    ))
}

fn session_binding(user: &AuthenticatedUser) -> [u8; 32] {
    binding(b"account", &user.token_hash)
}

async fn account(call: &Call, user: &AuthenticatedUser, op: Op, form: ActionForm) -> Response {
    if op == Op::Page {
        return account_page(call, user, None, None, StatusCode::OK);
    }
    if let Err(response) =
        portal::check_csrf(&call.state, user, &call.headers, &form.csrf_token).await
    {
        return response;
    }
    let attempt = match begin(call) {
        Ok(attempt) => attempt,
        Err(_) => {
            return account_page(
                call,
                user,
                None,
                Some("Too many attempts. Try again later."),
                StatusCode::TOO_MANY_REQUESTS,
            )
        }
    };
    let pool = call.state.pool();
    match form.action.as_str() {
        "password" => match users::change_own_password(
            pool,
            user,
            &form.current_password,
            form.totp.trim(),
            &form.new_password,
        )
        .await
        {
            Ok(()) => {
                attempt.done();
                account_page(
                    call,
                    user,
                    Some("Password changed. Your other sessions were signed out."),
                    None,
                    StatusCode::OK,
                )
            }
            Err(UserError::BadCredentials) => {
                attempt.fail();
                account_page(
                    call,
                    user,
                    None,
                    Some("Invalid password or authentication code."),
                    StatusCode::BAD_REQUEST,
                )
            }
            Err(UserError::WeakPassword) => {
                attempt.done();
                account_page(
                    call,
                    user,
                    None,
                    Some("The new password must contain 12 to 1024 bytes."),
                    StatusCode::UNPROCESSABLE_ENTITY,
                )
            }
            Err(error) => {
                attempt.done();
                user_error(error)
            }
        },
        "totp_start" => {
            attempt.done();
            let secret = Zeroizing::new(users::new_totp_secret());
            account_confirm(call, user, secret, fresh_expiry(), None, StatusCode::OK)
        }
        "totp_confirm" => {
            let Some((secret, expires_at)) = take(&form.enrolment, session_binding(user)) else {
                attempt.fail();
                return account_page(
                    call,
                    user,
                    None,
                    Some("The re-enrolment expired or was already used: start again."),
                    StatusCode::BAD_REQUEST,
                );
            };
            match users::reenrol_own_totp(
                pool,
                user,
                &form.current_password,
                form.totp.trim(),
                &secret,
                form.new_totp.trim(),
            )
            .await
            {
                Ok(()) => {
                    attempt.done();
                    account_page(
                        call,
                        user,
                        Some("Authenticator changed. Your other sessions were signed out."),
                        None,
                        StatusCode::OK,
                    )
                }
                Err(UserError::BadCredentials) => {
                    attempt.fail();
                    account_confirm(
                        call,
                        user,
                        secret,
                        expires_at,
                        Some("Invalid password or authentication code."),
                        StatusCode::BAD_REQUEST,
                    )
                }
                Err(error) => {
                    attempt.done();
                    user_error(error)
                }
            }
        }
        _ => {
            attempt.done();
            portal::error(StatusCode::BAD_REQUEST, "Unknown account action")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{binding, describe, hold, otpauth, take, Area, Method, RouteId, ROUTES};
    use std::time::{Duration, Instant};
    use zeroize::Zeroizing;

    #[test]
    fn held_secrets_are_single_use_and_bound() {
        let bound = binding(b"invite", b"token-test-only");
        let expires = Instant::now() + Duration::from_secs(60);
        let handle = hold(bound, Zeroizing::new("SECRET".to_owned()), expires).unwrap();
        assert!(
            take(&handle, binding(b"invite", b"other")).is_none(),
            "wrong binding"
        );
        assert!(take(&handle, bound).is_none(), "spent by the wrong attempt");
        let handle = hold(bound, Zeroizing::new("SECRET".to_owned()), expires).unwrap();
        let (secret, _) = take(&handle, bound).unwrap();
        assert_eq!(secret.as_str(), "SECRET");
        assert!(take(&handle, bound).is_none(), "single use");
        // A newer enrolment of the same binding replaces the older one.
        let old = hold(bound, Zeroizing::new("A".to_owned()), expires).unwrap();
        let new = hold(bound, Zeroizing::new("B".to_owned()), expires).unwrap();
        assert!(take(&old, bound).is_none());
        assert_eq!(take(&new, bound).unwrap().0.as_str(), "B");
        // Expired ones are never handed out.
        assert!(hold(bound, Zeroizing::new("C".to_owned()), Instant::now()).is_none());
    }

    #[test]
    fn routes_are_described_and_shaped() {
        for route in ROUTES {
            let (area, _, api) = describe(route.id);
            assert_eq!(
                api,
                route.path.starts_with("/portal/api/"),
                "{}",
                route.path
            );
            match area {
                Area::Invite => assert!(route.path.starts_with("/portal/invite")),
                Area::Account => assert!(route.path.starts_with("/portal/account")),
                Area::System => assert!(route.path.contains("/operators")),
                Area::Tenant => assert!(route.path.contains("/tenants/{tenant_id}/")),
            }
            if route.id == RouteId::Invite {
                assert_eq!(route.method, Method::Get);
            }
        }
        assert!(otpauth("ABC").starts_with("otpauth://totp/"));
    }
}
