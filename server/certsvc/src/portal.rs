use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use askama::Template;
use axum::{
    body::Body,
    extract::{ConnectInfo, Extension, Form, Path, RawQuery, State},
    http::{
        header::{self, HeaderValue},
        HeaderMap, Request, StatusCode,
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    audit,
    auth::{self, AuthenticatedUser, LoginError, LoginRateLimiter, SESSION_ABSOLUTE_SECONDS},
    board_api::{download_response, error_response},
    bundles,
    config::Environment,
    csr,
    issuance::{
        self, Actor, IssuanceError, IssueInput, OpenBaoLimits, RequestOutcome, RevocationScope,
    },
    model::{CertificateKind, Role, TenantScope},
    openbao::OpenBaoClient,
    policy::{self, PolicyError, PolicyForm},
    rbac::{self, RbacError},
    shutdown::Shutdown,
    users, users_portal, zt_clients,
};

pub const SESSION_COOKIE: &str = "certsvc_session";
pub const CSRF_COOKIE: &str = "certsvc_csrf";
const LOGIN_ERROR: &str = "Invalid email, password, or authentication code.";
const CSP: &str = "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

#[derive(Clone)]
pub struct AppState {
    pool: PgPool,
    environment: Environment,
    login_limiter: Arc<LoginRateLimiter>,
    openbao: Option<OpenBaoClient>,
    /// Reverse proxies trusted to name the client in `X-Forwarded-For`
    /// (`auth::client_source`).
    trusted_proxies: Arc<Vec<IpAddr>>,
    /// Drain state and task tracker of the process (CR-008, `detached`).
    /// A fresh one that never drains unless `with_shutdown` replaces it.
    shutdown: Shutdown,
}

impl AppState {
    pub fn new(pool: PgPool, environment: Environment) -> Self {
        Self {
            pool,
            environment,
            login_limiter: Arc::new(LoginRateLimiter::default()),
            openbao: None,
            trusted_proxies: Arc::new(Vec::new()),
            shutdown: Shutdown::new(),
        }
    }

    pub fn with_openbao(pool: PgPool, environment: Environment, openbao: OpenBaoClient) -> Self {
        Self {
            pool,
            environment,
            login_limiter: Arc::new(LoginRateLimiter::default()),
            openbao: Some(openbao),
            trusted_proxies: Arc::new(Vec::new()),
            shutdown: Shutdown::new(),
        }
    }

    /// The key of the durable per-address sign-in counter
    /// (`CERTSVC_LOGIN_THROTTLE_KEY`; the same on every instance).
    #[must_use]
    pub fn with_login_throttle_key(mut self, key: [u8; 32]) -> Self {
        self.login_limiter = Arc::new(LoginRateLimiter::with_account_key(key));
        self
    }

    #[must_use]
    pub fn with_trusted_proxies(mut self, trusted_proxies: Vec<IpAddr>) -> Self {
        self.trusted_proxies = Arc::new(trusted_proxies);
        self
    }

    /// The process drain state (main.rs): detached operations run on its
    /// tracker and new ones are refused once it drains.
    #[must_use]
    pub fn with_shutdown(mut self, shutdown: Shutdown) -> Self {
        self.shutdown = shutdown;
        self
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub(crate) fn shutdown(&self) -> &Shutdown {
        &self.shutdown
    }

    /// The per-source limiter sign-in uses; the invite and account pages
    /// count their guesses in it too (`auth::SourceAttempt`, gate I6).
    pub(crate) fn login_limiter(&self) -> &LoginRateLimiter {
        &self.login_limiter
    }

    /// What an approval or revocation started now may spend in OpenBao: the
    /// loop deadline and this process's drain (`issuance::OpenBaoLimits`).
    fn openbao_limits(&self) -> OpenBaoLimits {
        OpenBaoLimits::new(self.shutdown.clone())
    }
}

pub fn router(state: AppState) -> Router {
    let public = Router::new()
        .route("/portal/login", get(login_page).post(login_submit))
        // `/portal/invite` (gate I6): no session, the per-source limiter.
        .merge(users_portal::public_router());
    let protected = Router::new()
        .route("/portal", get(portal_root))
        .route("/portal/logout", post(logout))
        .route("/portal/tenants", get(tenants_page).post(create_tenant))
        .route("/portal/tenants/{tenant_id}/quota", post(update_quota))
        .route("/portal/tenants/{tenant_id}/dashboard", get(dashboard_page))
        .route(
            "/portal/tenants/{tenant_id}/certificates",
            get(certificates_page),
        )
        .route(
            "/portal/tenants/{tenant_id}/certificates/{certificate_id}",
            get(certificate_page),
        )
        .route(
            "/portal/tenants/{tenant_id}/certificates/{certificate_id}/certificate.pem",
            get(download_certificate),
        )
        .route(
            "/portal/tenants/{tenant_id}/certificates/{certificate_id}/renew",
            post(renew_certificate),
        )
        .route(
            "/portal/tenants/{tenant_id}/certificates/{certificate_id}/revoke",
            post(revoke_certificate),
        )
        .route("/portal/tenants/{tenant_id}/requests", get(requests_page))
        .route(
            "/portal/tenants/{tenant_id}/requests/issue",
            post(issue_certificate),
        )
        .route(
            "/portal/tenants/{tenant_id}/requests/{request_id}",
            get(request_page),
        )
        .route(
            "/portal/tenants/{tenant_id}/requests/{request_id}/approve",
            post(approve_request),
        )
        .route(
            "/portal/tenants/{tenant_id}/requests/{request_id}/refuse",
            post(refuse_request),
        )
        .route(
            "/portal/tenants/{tenant_id}/requests/{request_id}/withdraw",
            post(withdraw_request),
        )
        .route(
            "/portal/tenants/{tenant_id}/requests/{request_id}/abandon",
            post(abandon_request),
        )
        .route(
            "/portal/tenants/{tenant_id}/policy/requests/{request_id}/{decision}",
            post(decide_policy_request),
        )
        .route(
            "/portal/tenants/{tenant_id}/zt-clients",
            get(zt_clients_page),
        )
        .route(
            "/portal/tenants/{tenant_id}/zt-clients/requests",
            post(zt_request_form),
        )
        .route(
            "/portal/tenants/{tenant_id}/zt-clients/requests/{request_id}/{decision}",
            post(zt_decide_form),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/zt-clients",
            get(zt_clients_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/zt-clients/requests",
            post(zt_request_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/zt-clients/requests/{request_id}/{decision}",
            post(zt_decide_api),
        )
        .route(
            "/portal/tenants/{tenant_id}/boards",
            get(boards_page).post(enroll_board),
        )
        .route(
            "/portal/tenants/{tenant_id}/boards/{board_id}",
            get(board_page),
        )
        .route(
            "/portal/tenants/{tenant_id}/boards/{board_id}/deactivate",
            post(deactivate_board),
        )
        .route(
            "/portal/tenants/{tenant_id}/boards/{board_id}/reactivate",
            post(reactivate_board),
        )
        .route(
            "/portal/tenants/{tenant_id}/policy",
            get(policy_page).post(policy_update),
        )
        .route("/portal/tenants/{tenant_id}/audit", get(audit_page))
        .route(
            "/portal/tenants/{tenant_id}/audit/export.csv",
            get(audit_export_csv),
        )
        .route(
            "/portal/tenants/{tenant_id}/audit/{audit_id}",
            get(audit_entry_page),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/certificates",
            get(certificates_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/certificates/{certificate_id}",
            get(certificate_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/certificates/{certificate_id}/certificate.pem",
            get(download_certificate),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/certificates/{certificate_id}/renew",
            post(renew_certificate_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/certificates/{certificate_id}/revoke",
            post(revoke_certificate_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests",
            get(requests_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests/issue",
            post(issue_certificate_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests/{request_id}",
            get(request_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests/{request_id}/approve",
            post(approve_request_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/boards",
            get(boards_api).post(enroll_board_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/boards/{board_id}",
            get(board_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/boards/{board_id}/deactivate",
            post(deactivate_board_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/boards/{board_id}/reactivate",
            post(reactivate_board_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests/{request_id}/refuse",
            post(refuse_request_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests/{request_id}/withdraw",
            post(withdraw_request_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/requests/{request_id}/abandon",
            post(abandon_request_api),
        )
        .route("/portal/api/tenants/{tenant_id}/policy", get(policy_api))
        .route(
            "/portal/api/tenants/{tenant_id}/policy/requests",
            get(policy_requests_api),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/policy/requests/{request_id}/{decision}",
            post(decide_policy_request_api),
        )
        .route(
            "/portal/tenants/{tenant_id}/bundles/latest",
            get(download_latest_bundle),
        )
        .route(
            "/portal/api/tenants/{tenant_id}/bundles/latest",
            get(download_latest_bundle),
        )
        .route("/portal/api/tenants/{tenant_id}/audit", get(audit_api))
        .route(
            "/portal/api/tenants/{tenant_id}/audit/{audit_id}",
            get(audit_entry_api),
        )
        // Users, operators, account requests and own account (gate I6).
        .merge(users_portal::protected_router())
        // Device management, nxmdm 2.
        .merge(crate::mdm_portal::router())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    Router::new()
        .merge(public)
        .merge(protected)
        .with_state(state)
        .layer(middleware::from_fn(security_headers))
}

#[derive(Clone)]
pub(crate) struct Page {
    pub(crate) title: String,
    pub(crate) signed_in: bool,
    pub(crate) user_email: String,
    pub(crate) role: String,
    pub(crate) tenant_root: String,
    pub(crate) csrf_token: String,
    pub(crate) show_admin_nav: bool,
    pub(crate) show_approver_nav: bool,
    pub(crate) show_operator_nav: bool,
}

impl Page {
    pub(crate) fn anonymous(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            signed_in: false,
            user_email: String::new(),
            role: String::new(),
            tenant_root: String::new(),
            csrf_token: String::new(),
            show_admin_nav: false,
            show_approver_nav: false,
            show_operator_nav: false,
        }
    }

    pub(crate) fn new(title: &str, user: &AuthenticatedUser, csrf_token: String) -> Self {
        Self {
            title: title.to_owned(),
            signed_in: true,
            user_email: user.email.clone(),
            role: user.role.as_str().to_owned(),
            tenant_root: user
                .tenant_id
                .map(|tenant| format!("/portal/tenants/{tenant}"))
                .unwrap_or_default(),
            csrf_token,
            show_admin_nav: user.role == Role::HospitalAdmin,
            show_approver_nav: user.role == Role::HospitalApprover,
            show_operator_nav: user.role == Role::Operator,
        }
    }
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    page: Page,
    error: Option<String>,
    email: String,
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
    page: Page,
    tenant_name: String,
    certificates: i64,
    expiring: i64,
    pending_requests: i64,
    boards: i64,
    /// Unacknowledged break-glass resets of this tenant (banner, gate I6).
    break_glass: i64,
    acknowledge_url: String,
}

#[derive(Template)]
#[template(path = "tenants.html")]
struct TenantsTemplate {
    page: Page,
    tenants: Vec<TenantView>,
    csrf_token: String,
    error: Option<String>,
}

#[derive(Template)]
#[template(path = "certificates.html")]
struct CertificatesTemplate {
    page: Page,
    certificates: Vec<CertificateView>,
    tenant_root: String,
}

#[derive(Template)]
#[template(path = "requests.html")]
struct RequestsTemplate {
    page: Page,
    requests: Vec<RequestView>,
    tenant_root: String,
    show_approve: bool,
    show_admin: bool,
    csrf_token: String,
    user_id: Uuid,
    ttl_days: i32,
    /// Requesters whose pending requests the viewer may not approve (the
    /// inviter relationship, gate I6): marked instead of an approve button.
    blocked: Vec<Uuid>,
}

#[derive(Template)]
#[template(path = "boards.html")]
struct BoardsTemplate {
    page: Page,
    boards: Vec<BoardView>,
    tenant_root: String,
}

#[derive(Template)]
#[template(path = "policy.html")]
struct PolicyTemplate {
    page: Page,
    form: PolicyForm,
    error: Option<PolicyError>,
    /// Hospital admins edit; approvers read (C1(c)).
    can_edit: bool,
    show_approve: bool,
    user_id: Uuid,
    notice: Option<String>,
    requests: Vec<policy::PolicyRequestView>,
    history: Vec<policy::PolicyHistoryEntry>,
    ttl_days: i32,
    /// As `RequestsTemplate::blocked`.
    blocked: Vec<Uuid>,
}

impl PolicyTemplate {
    fn error_for(&self, field: &str) -> Option<&'static str> {
        self.error
            .and_then(|error| (error.field == field).then_some(error.message))
    }
}

#[derive(Template)]
#[template(path = "audit.html")]
struct AuditTemplate {
    page: Page,
    entries: Vec<AuditView>,
    tenant_root: String,
}

struct DetailField {
    label: &'static str,
    value: String,
}

#[derive(Template)]
#[template(path = "detail.html")]
struct DetailTemplate {
    page: Page,
    heading: String,
    fields: Vec<DetailField>,
    back_url: String,
}

pub(crate) fn render(template: impl Template) -> Response {
    match template.render() {
        Ok(body) => Html(body).into_response(),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Template rendering failed",
        ),
    }
}

pub(crate) fn render_with_status(template: impl Template, status: StatusCode) -> Response {
    let mut response = render(template);
    *response.status_mut() = status;
    response
}

pub(crate) fn error(status: StatusCode, message: &'static str) -> Response {
    (status, message).into_response()
}

pub(crate) fn database_error() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Database operation failed",
    )
}

pub(crate) fn rbac_error(failure: RbacError) -> Response {
    match failure {
        RbacError::Forbidden => error(StatusCode::FORBIDDEN, "Forbidden"),
        RbacError::NotFound => error(StatusCode::NOT_FOUND, "Not found"),
    }
}

pub(crate) fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Not found")
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|cookie| {
        let (key, value) = cookie.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

pub(crate) fn csrf_from_headers(headers: &HeaderMap) -> String {
    cookie(headers, CSRF_COOKIE).unwrap_or_default().to_owned()
}

pub(crate) async fn check_csrf(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    form_token: &str,
) -> Result<(), Response> {
    match auth::verify_csrf(
        &state.pool,
        user,
        form_token,
        cookie(headers, CSRF_COOKIE),
        OffsetDateTime::now_utc(),
    )
    .await
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(error(StatusCode::FORBIDDEN, "CSRF validation failed")),
        Err(_) => Err(database_error()),
    }
}

async fn require_session(
    State(state): State<AppState>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let token = cookie(request.headers(), SESSION_COOKIE).map(str::to_owned);
    let user = match token {
        Some(token) => auth::authenticate(&state.pool, &token, OffsetDateTime::now_utc()).await,
        None => Ok(None),
    };
    match user {
        Ok(Some(user)) => {
            request.extensions_mut().insert(user);
            next.run(request).await
        }
        Ok(None) if path.starts_with("/portal/api/") => {
            error(StatusCode::UNAUTHORIZED, "Authentication required")
        }
        Ok(None) => Redirect::to("/portal/login").into_response(),
        Err(_) => database_error(),
    }
}

async fn security_headers(request: Request<Body>, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert("cache-control", HeaderValue::from_static("no-store"));
    headers.insert("content-security-policy", HeaderValue::from_static(CSP));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    response
}

fn cookie_value(name: &str, value: &str, environment: Environment, max_age: i64) -> String {
    let secure = if environment == Environment::Prod {
        "; Secure"
    } else {
        ""
    };
    format!("{name}={value}; Path=/portal; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}")
}

fn append_cookie(response: &mut Response, value: String) {
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

#[derive(Deserialize)]
struct LoginForm {
    email: String,
    password: String,
    totp: String,
}

/// The per-source limiter key of a portal request (`auth::source_key` of
/// `auth::client_source`).  The served portal always has connection info
/// (main.rs); a router driven without it (tests) gets `None`: the account
/// limit and the global in-flight cap only.
pub(crate) fn client_source_key(
    state: &AppState,
    connection: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> Option<String> {
    connection.map(|Extension(ConnectInfo(peer))| {
        // Final-fix2 review N-5: one non-ASCII header line makes the whole
        // X-Forwarded-For untrusted (`None`), not just that line.
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .map(|value| value.to_str().ok())
            .collect::<Option<Vec<_>>>();
        auth::source_key(auth::client_source(
            peer.ip(),
            forwarded.as_deref(),
            &state.trusted_proxies,
        ))
    })
}

async fn login_page() -> Response {
    render(LoginTemplate {
        page: Page::anonymous("Sign in"),
        error: None,
        email: String::new(),
    })
}

async fn login_submit(
    State(state): State<AppState>,
    connection: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    // I5: throttle per client source as well as per account.
    let source = client_source_key(&state, connection, &headers);
    match auth::login_from(
        &state.pool,
        &state.login_limiter,
        source.as_deref(),
        &form.email,
        &form.password,
        &form.totp,
        OffsetDateTime::now_utc(),
    )
    .await
    {
        Ok(session) => {
            let destination = match session.user.role {
                Role::Operator => "/portal/tenants".to_owned(),
                Role::HospitalAdmin => format!(
                    "/portal/tenants/{}/dashboard",
                    session
                        .user
                        .tenant_id
                        .expect("hospital users have a tenant")
                ),
                Role::HospitalApprover => format!(
                    "/portal/tenants/{}/requests",
                    session
                        .user
                        .tenant_id
                        .expect("hospital users have a tenant")
                ),
            };
            let mut response = Redirect::to(&destination).into_response();
            append_cookie(
                &mut response,
                cookie_value(
                    SESSION_COOKIE,
                    &session.token,
                    state.environment,
                    SESSION_ABSOLUTE_SECONDS,
                ),
            );
            append_cookie(
                &mut response,
                cookie_value(
                    CSRF_COOKIE,
                    &session.csrf_token,
                    state.environment,
                    SESSION_ABSOLUTE_SECONDS,
                ),
            );
            response
        }
        Err(LoginError::Invalid) => render_with_status(
            LoginTemplate {
                page: Page::anonymous("Sign in"),
                error: Some(LOGIN_ERROR.to_owned()),
                email: form.email,
            },
            StatusCode::UNAUTHORIZED,
        ),
        Err(LoginError::RateLimited) => render_with_status(
            LoginTemplate {
                page: Page::anonymous("Sign in"),
                error: Some("Too many sign-in attempts. Try again later.".to_owned()),
                email: form.email,
            },
            StatusCode::TOO_MANY_REQUESTS,
        ),
        Err(LoginError::Database(_)) => database_error(),
    }
}

async fn portal_root(Extension(user): Extension<AuthenticatedUser>) -> Response {
    match user.role {
        Role::Operator => Redirect::to("/portal/tenants").into_response(),
        Role::HospitalAdmin => Redirect::to(&format!(
            "/portal/tenants/{}/dashboard",
            user.tenant_id.expect("hospital users have a tenant")
        ))
        .into_response(),
        Role::HospitalApprover => Redirect::to(&format!(
            "/portal/tenants/{}/requests",
            user.tenant_id.expect("hospital users have a tenant")
        ))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct CsrfForm {
    #[serde(default)]
    csrf_token: String,
}

async fn logout(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    if auth::logout(&state.pool, &user).await.is_err() {
        return database_error();
    }
    let mut response = Redirect::to("/portal/login").into_response();
    append_cookie(
        &mut response,
        cookie_value(SESSION_COOKIE, "", state.environment, 0),
    );
    append_cookie(
        &mut response,
        cookie_value(CSRF_COOKIE, "", state.environment, 0),
    );
    response
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct TenantView {
    pub id: Uuid,
    pub slug: String,
    pub display_name: String,
    pub plan: String,
}

/// The operator's tenant list.  Reads `tenants_visible` (migration 0017),
/// so the reserved system row never appears.
pub async fn list_tenants(pool: &PgPool) -> Result<Vec<TenantView>, sqlx::Error> {
    sqlx::query_as::<_, TenantView>(
        "SELECT id, slug, display_name, plan FROM tenants_visible ORDER BY slug",
    )
    .fetch_all(pool)
    .await
}

async fn render_tenants(
    state: &AppState,
    user: &AuthenticatedUser,
    csrf_token: String,
    message: Option<String>,
    status: StatusCode,
) -> Response {
    let tenants = list_tenants(&state.pool).await;
    match tenants {
        Ok(tenants) => render_with_status(
            TenantsTemplate {
                page: Page::new("Tenants", user, csrf_token.clone()),
                tenants,
                csrf_token,
                error: message,
            },
            status,
        ),
        Err(_) => database_error(),
    }
}

async fn tenants_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    headers: HeaderMap,
) -> Response {
    if let Err(error) = rbac::require_operator(&user) {
        return rbac_error(error);
    }
    render_tenants(
        &state,
        &user,
        csrf_from_headers(&headers),
        None,
        StatusCode::OK,
    )
    .await
}

#[derive(Deserialize)]
struct CreateTenantForm {
    #[serde(default)]
    csrf_token: String,
    slug: String,
    display_name: String,
    plan: String,
    board_quota: String,
    workstation_quota: String,
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 63
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && slug
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn valid_plan(plan: &str) -> bool {
    matches!(plan, "standard" | "enterprise")
}

async fn create_tenant(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    headers: HeaderMap,
    Form(form): Form<CreateTenantForm>,
) -> Response {
    if let Err(error) = rbac::require_operator(&user) {
        return rbac_error(error);
    }
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let validation = (|| {
        if !valid_slug(&form.slug) {
            return Err("slug: use 1-63 lowercase letters, digits, or hyphens".to_owned());
        }
        if form.display_name.trim().is_empty() || form.display_name.chars().count() > 200 {
            return Err("display_name: enter 1-200 characters".to_owned());
        }
        if !valid_plan(&form.plan) {
            return Err("plan: choose standard or enterprise".to_owned());
        }
        let board_quota = policy::parse_quota(&form.board_quota, "board_quota")
            .map_err(|error| format!("{}: {}", error.field, error.message))?;
        let workstation_quota = policy::parse_quota(&form.workstation_quota, "workstation_quota")
            .map_err(|error| format!("{}: {}", error.field, error.message))?;
        Ok((board_quota, workstation_quota))
    })();
    let (board_quota, workstation_quota) = match validation {
        Ok(quotas) => quotas,
        Err(message) => {
            return render_tenants(
                &state,
                &user,
                csrf_from_headers(&headers),
                Some(message),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    };
    let mut transaction = match state.pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => return database_error(),
    };
    let tenant_id = match sqlx::query_scalar::<_, Uuid>(
        "INSERT INTO tenants (id, slug, display_name, plan) \
         VALUES (gen_random_uuid(), $1, $2, $3) RETURNING id",
    )
    .bind(form.slug)
    .bind(form.display_name)
    .bind(form.plan)
    .fetch_one(&mut *transaction)
    .await
    {
        Ok(id) => id,
        Err(_) => return database_error(),
    };
    let policy = policy::ValidatedPolicy::defaults();
    if policy::create(
        &mut transaction,
        tenant_id,
        &policy,
        board_quota,
        workstation_quota,
    )
    .await
    .is_err()
    {
        return database_error();
    }
    if policy::record_change(
        &mut transaction,
        TenantScope::new(tenant_id),
        &format!("user:{}", user.id),
        "tenant_created",
        serde_json::json!({
            "board_quota": board_quota,
            "workstation_quota": workstation_quota,
        }),
    )
    .await
    .is_err()
    {
        return database_error();
    }
    if transaction.commit().await.is_err() {
        return database_error();
    }
    Redirect::to("/portal/tenants").into_response()
}

#[derive(Deserialize)]
struct QuotaForm {
    #[serde(default)]
    csrf_token: String,
    plan: String,
    board_quota: String,
    workstation_quota: String,
}

async fn update_quota(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Form(form): Form<QuotaForm>,
) -> Response {
    if user.role != Role::Operator {
        return if user.tenant_id == Some(tenant_id) {
            error(StatusCode::FORBIDDEN, "Forbidden")
        } else {
            not_found()
        };
    }
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let board_quota = match policy::parse_quota(&form.board_quota, "board_quota") {
        Ok(quota) => quota,
        Err(_) => return error(StatusCode::UNPROCESSABLE_ENTITY, "Invalid board quota"),
    };
    let workstation_quota = match policy::parse_quota(&form.workstation_quota, "workstation_quota")
    {
        Ok(quota) => quota,
        Err(_) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Invalid workstation quota",
            )
        }
    };
    if !valid_plan(&form.plan) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Invalid plan");
    }
    let mut transaction = match state.pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => return database_error(),
    };
    match policy::update_operator_plan_and_quotas(
        &mut transaction,
        tenant_id,
        &form.plan,
        board_quota,
        workstation_quota,
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(_) => return database_error(),
    }
    if policy::record_change(
        &mut transaction,
        TenantScope::new(tenant_id),
        &format!("user:{}", user.id),
        "tenant_quota_updated",
        serde_json::json!({
            "plan": form.plan,
            "board_quota": board_quota,
            "workstation_quota": workstation_quota,
        }),
    )
    .await
    .is_err()
    {
        return database_error();
    }
    if transaction.commit().await.is_err() {
        return database_error();
    }
    Redirect::to("/portal/tenants").into_response()
}

async fn dashboard_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    let tenant_name = match sqlx::query_scalar::<_, String>(
        "SELECT display_name FROM tenants_visible WHERE id = $1",
    )
    .bind(scope.tenant_id())
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(name)) => name,
        Ok(None) => return not_found(),
        Err(_) => return database_error(),
    };
    let counts = sqlx::query_as::<_, (i64, i64, i64, i64)>(&format!(
        "SELECT \
             (SELECT count(*) FROM certificates WHERE tenant_id = $1), \
             (SELECT count(*) FROM certificates WHERE tenant_id = $1 \
                 AND not_after <= now() + interval '30 days'), \
             (SELECT count(*) FROM requests r WHERE r.tenant_id = $1 AND {pending}), \
             (SELECT count(*) FROM boards WHERE tenant_id = $1)",
        pending = issuance::counts_as_pending_sql("r")
    ))
    .bind(scope.tenant_id())
    .fetch_one(&state.pool)
    .await;
    let Ok(break_glass) = users::pending_break_glass(&state.pool, scope.tenant_id()).await else {
        return database_error();
    };
    match counts {
        Ok((certificates, expiring, pending_requests, boards)) => render(DashboardTemplate {
            page: Page::new("Dashboard", &user, csrf_from_headers(&headers)),
            tenant_name,
            certificates,
            expiring,
            pending_requests,
            boards,
            break_glass,
            acknowledge_url: format!(
                "/portal/tenants/{}/break-glass/acknowledge",
                scope.tenant_id()
            ),
        }),
        Err(_) => database_error(),
    }
}

/// Columns of `CertificateView`, over `certificates c`.  `key_siblings`:
/// the other non-revoked certificates of the tenant with the same public key
/// (renewal is same-key), shown before a revocation so the operator sees
/// what "all certificates with this key" covers.  `handoff_open_until`: a
/// retired board predecessor's open hand-off (issuance::HANDOFF_OPEN_SQL);
/// revoking it ends the hand-off and strands a board that has not picked up
/// its successor yet (second review M3).
fn certificate_columns() -> String {
    format!(
        "c.id, c.serial, c.kind, c.status, c.board_id, \
         c.not_before::text AS not_before, c.not_after::text AS not_after, \
         ARRAY(SELECT k.serial || ' (' || k.kind || ', ' || k.status || ')' \
               FROM certificates k \
               WHERE k.tenant_id = c.tenant_id AND k.id <> c.id \
                 AND sha256(k.public_key_der) = sha256(c.public_key_der) \
                 AND k.public_key_der = c.public_key_der AND k.status <> 'revoked' \
               ORDER BY k.serial) AS key_siblings, \
         CASE WHEN {} THEN c.handoff_expires_at::text END AS handoff_open_until",
        issuance::HANDOFF_OPEN_SQL
    )
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
struct CertificateView {
    id: Uuid,
    serial: String,
    kind: String,
    status: String,
    board_id: Option<Uuid>,
    not_before: String,
    not_after: String,
    key_siblings: Vec<String>,
    handoff_open_until: Option<String>,
}

async fn list_certificates(
    pool: &PgPool,
    scope: TenantScope,
) -> Result<Vec<CertificateView>, sqlx::Error> {
    sqlx::query_as::<_, CertificateView>(&format!(
        "SELECT {} FROM certificates c WHERE c.tenant_id = $1 ORDER BY c.not_after",
        certificate_columns()
    ))
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await
}

async fn load_certificate(
    pool: &PgPool,
    scope: TenantScope,
    certificate_id: Uuid,
) -> Result<Option<CertificateView>, sqlx::Error> {
    sqlx::query_as::<_, CertificateView>(&format!(
        "SELECT {} FROM certificates c WHERE c.tenant_id = $1 AND c.id = $2",
        certificate_columns()
    ))
    .bind(scope.tenant_id())
    .bind(certificate_id)
    .fetch_optional(pool)
    .await
}

async fn certificates_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_certificates(&state.pool, scope).await {
        Ok(certificates) => render(CertificatesTemplate {
            page: Page::new("Certificates", &user, csrf_from_headers(&headers)),
            certificates,
            tenant_root: format!("/portal/tenants/{tenant_id}"),
        }),
        Err(_) => database_error(),
    }
}

async fn certificate_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_certificate(&state.pool, scope, certificate_id).await {
        Ok(Some(certificate)) => render(DetailTemplate {
            page: Page::new("Certificate", &user, csrf_from_headers(&headers)),
            heading: format!("Certificate {}", certificate.serial),
            fields: vec![
                DetailField {
                    label: "Identifier",
                    value: certificate.id.to_string(),
                },
                DetailField {
                    label: "Kind",
                    value: certificate.kind,
                },
                DetailField {
                    label: "Status",
                    value: certificate.status,
                },
                DetailField {
                    label: "Not before",
                    value: certificate.not_before,
                },
                DetailField {
                    label: "Expires",
                    value: certificate.not_after,
                },
                DetailField {
                    label: "Other certificates with this public key",
                    value: if certificate.key_siblings.is_empty() {
                        "none".to_owned()
                    } else {
                        certificate.key_siblings.join(", ")
                    },
                },
                DetailField {
                    label: "Renewal hand-off open until",
                    value: certificate
                        .handoff_open_until
                        .unwrap_or_else(|| "not open".to_owned()),
                },
            ],
            back_url: format!("/portal/tenants/{tenant_id}/certificates"),
        }),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

async fn certificates_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_certificates(&state.pool, scope).await {
        Ok(certificates) => Json(certificates).into_response(),
        Err(_) => database_error(),
    }
}

async fn certificate_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_certificate(&state.pool, scope, certificate_id).await {
        Ok(Some(certificate)) => Json(certificate).into_response(),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

/// Columns of `RequestView`, over `requests r` (joins in `REQUEST_FROM`).
///
/// `affected_now` (third review N4): for a revocation that has not executed
/// yet, the certificates it would revoke if it executed NOW, as "serial
/// (kind, status, group <id>)" — the named certificate and, for key scope,
/// every other issued or retired certificate of the tenant on the same key
/// (the `issuance::execute_revocation` set).  Recomputed at execution.
///
/// Whole-service review I1: everything the approver approves.  The public
/// key's SHA-256 (over the stored SPKI DER, the value to compare out of band
/// with the key holder, e.g. `openssl pkey -pubin -outform DER | sha256sum`),
/// the key algorithm, group, board, the subject the issuing role assigns,
/// validity and issuer, the target serial of a renewal or revocation, and for
/// a recovery issue/renewal the active recovery certificate it replaces.
/// `status` shows `expired` for a pending request past the TTL even before
/// the sweep marks it (I2).  `last_failure_at` (scoped review m7): the latest
/// `certificate_revocation_failed` row of this request.
fn request_columns() -> String {
    let pending = issuance::counts_as_pending_sql("r");
    let ttl = issuance::PENDING_REQUEST_TTL_DAYS;
    format!(
        "r.id, r.request_kind, r.certificate_kind, \
     CASE WHEN r.status = 'pending' AND NOT {pending} THEN 'expired' \
          ELSE r.status END AS status, \
     r.requested_by, u.email AS requester_email, r.approved_by, r.decided_by, \
     r.refusal_reason, r.requested_at::text AS requested_at, \
     (r.requested_at + make_interval(days => {ttl}))::text AS expires_at, \
     GREATEST(0, extract(epoch FROM now() - r.requested_at))::bigint AS age_seconds, \
     r.decided_at::text AS decided_at, r.revocation_scope, \
     r.group_id, r.board_id, b.board_serial, b.display_name AS board_name, \
     r.assigned_name, r.validity_days, \
     ca.selection || ' (' || ca.mount || ')' AS issuer, \
     r.public_key_der, encode(sha256(r.public_key_der), 'hex') AS public_key_sha256, \
     t.serial AS target_serial, \
     CASE WHEN r.certificate_kind = 'recovery' AND r.request_kind IN ('issue', 'renewal') THEN \
       CASE WHEN r.status IN ('pending', 'approved') THEN \
         (SELECT k.serial || ' (certificate ' || k.id::text || ', key SHA-256 ' \
                 || encode(sha256(k.public_key_der), 'hex') || ')' \
          FROM certificates k \
          WHERE k.tenant_id = r.tenant_id AND k.group_id = r.group_id \
            AND k.kind = 'recovery' AND k.status = 'issued' \
          ORDER BY k.created_at DESC LIMIT 1) \
       ELSE (SELECT k.serial || ' (certificate ' || k.id::text || ')' FROM certificates k \
             WHERE k.tenant_id = r.tenant_id AND k.id = r.replaces_certificate_id) END \
     END AS replaces, \
     CASE WHEN r.request_kind = 'revocation' AND r.status IN ('pending', 'approved') THEN \
       ARRAY(SELECT k.serial || ' (' || k.kind || ', ' || k.status || ', group ' \
                    || k.group_id::text || ')' \
             FROM certificates k \
             WHERE k.tenant_id = r.tenant_id AND k.status IN ('issued', 'retired') \
               AND (k.id = r.certificate_id \
                    OR (r.revocation_scope = 'key' \
                        AND sha256(k.public_key_der) = sha256(r.public_key_der) \
                        AND k.public_key_der = r.public_key_der)) \
             ORDER BY k.id = r.certificate_id DESC, k.serial) \
     ELSE ARRAY[]::text[] END AS affected_now, \
     r.retry_needed, r.openbao_revoked_serials, \
     CASE WHEN r.retry_needed THEN \
       (SELECT a.created_at::text FROM audit a \
        WHERE a.tenant_id = r.tenant_id AND a.action = 'certificate_revocation_failed' \
          AND a.details->>'request_id' = r.id::text \
        ORDER BY a.chain_seq DESC LIMIT 1) END AS last_failure_at"
    )
}

const REQUEST_FROM: &str = "FROM requests r \
     LEFT JOIN users u ON u.tenant_id = r.tenant_id AND u.id = r.requested_by \
     LEFT JOIN boards b ON b.tenant_id = r.tenant_id AND b.id = r.board_id \
     LEFT JOIN issuing_cas ca ON ca.tenant_id = r.tenant_id AND ca.id = r.issuing_ca_id \
     LEFT JOIN certificates t ON t.tenant_id = r.tenant_id AND t.id = r.certificate_id";

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
struct RequestView {
    id: Uuid,
    request_kind: String,
    certificate_kind: String,
    status: String,
    requested_by: Uuid,
    requester_email: Option<String>,
    approved_by: Option<Uuid>,
    /// Who refused or withdrew it (migration 0012).
    decided_by: Option<Uuid>,
    refusal_reason: Option<String>,
    requested_at: String,
    /// When a pending request stops being approvable.
    expires_at: String,
    age_seconds: i64,
    decided_at: Option<String>,
    revocation_scope: Option<String>,
    group_id: Option<Uuid>,
    board_id: Option<Uuid>,
    board_serial: Option<String>,
    board_name: Option<String>,
    assigned_name: Option<String>,
    validity_days: Option<i32>,
    issuer: Option<String>,
    #[serde(skip)]
    public_key_der: Option<Vec<u8>>,
    /// SHA-256 of the SubjectPublicKeyInfo DER, lower-case hex.
    public_key_sha256: Option<String>,
    /// Renewal and revocation: the serial of the named certificate.
    target_serial: Option<String>,
    /// Recovery issue/renewal: the active recovery certificate that
    /// executing now would retire (recomputed at execution).
    replaces: Option<String>,
    /// Pending/approved revocations: what executing now would revoke.
    affected_now: Vec<String>,
    /// Latest failed execution attempt (OpenBao may already have revoked
    /// some serials; approving again retries, scoped review m7).
    last_failure_at: Option<String>,
    /// Diverged revocation: pending until retried or closed unreconciled
    /// (migration 0013).  Only then is the audit scan above run.
    retry_needed: bool,
    /// Serials OpenBao revoked in failed attempts (retry-needed only).
    openbao_revoked_serials: Vec<String>,
    /// `RSA-3072`, `ECDSA P-256` (from `public_key_der`).
    #[sqlx(skip)]
    key_algorithm: Option<String>,
    /// The subject the issuing role assigns (CN, O = tenant, OU = kind).
    #[sqlx(skip)]
    subject: Option<String>,
    /// `3 d 4 h` style.
    #[sqlx(skip)]
    age: String,
    /// Non-empty for a recovery or workstation issue/renewal: what it does.
    #[sqlx(skip)]
    warning: String,
}

impl RequestView {
    fn complete(mut self, tenant_id: Uuid) -> Self {
        self.key_algorithm = self.public_key_der.as_deref().map(csr::describe_spki);
        self.subject = self
            .assigned_name
            .as_ref()
            .map(|name| format!("CN={name}, O={tenant_id}, OU={}", self.certificate_kind));
        self.age = format_age(self.age_seconds);
        if self.certificate_kind == "recovery"
            && matches!(self.request_kind.as_str(), "issue" | "renewal")
        {
            let fingerprint = self.public_key_sha256.as_deref().unwrap_or("unknown");
            let group = self
                .group_id
                .map(|group| group.to_string())
                .unwrap_or_default();
            self.warning = match &self.replaces {
                Some(replaced) => format!(
                    "RECOVERY KEY CHANGE. Approving retires the active recovery certificate \
                     {replaced} of group {group} and makes the key with SHA-256 {fingerprint} \
                     the only recovery recipient of every future bundle of the group: it can \
                     open every USB export. Confirm this fingerprint with the key holder out \
                     of band before approving."
                ),
                None => format!(
                    "RECOVERY KEY. Approving makes the key with SHA-256 {fingerprint} the \
                     recovery recipient of every future bundle of group {group}: it can open \
                     every USB export. Confirm this fingerprint with the key holder out of \
                     band before approving."
                ),
            };
        } else if self.certificate_kind == "workstation"
            && matches!(self.request_kind.as_str(), "issue" | "renewal")
        {
            // Final-fix review m7: a workstation certificate is an export
            // recipient too.  In approval modes other than `all` one admin
            // issues it alone, so the queue shows what it did.
            let fingerprint = self.public_key_sha256.as_deref().unwrap_or("unknown");
            let group = self
                .group_id
                .map(|group| group.to_string())
                .unwrap_or_default();
            self.warning = format!(
                "EXPORT RECIPIENT. This certificate makes the key with SHA-256 {fingerprint} a \
                 recipient of every future bundle of group {group}: it can open every USB \
                 export made after that. Unless the approval mode is \"all\", one admin can \
                 add such a recipient without a second person."
            );
        }
        self
    }

    fn is_pending(&self) -> bool {
        self.status == "pending"
    }
}

fn format_age(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (days, hours, minutes) = (
        seconds / 86_400,
        seconds % 86_400 / 3600,
        seconds % 3600 / 60,
    );
    if days > 0 {
        format!("{days} d {hours} h")
    } else if hours > 0 {
        format!("{hours} h {minutes} min")
    } else {
        format!("{minutes} min")
    }
}

async fn list_requests(pool: &PgPool, scope: TenantScope) -> Result<Vec<RequestView>, sqlx::Error> {
    Ok(sqlx::query_as::<_, RequestView>(&format!(
        "SELECT {} {REQUEST_FROM} WHERE r.tenant_id = $1 ORDER BY r.requested_at",
        request_columns()
    ))
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|request| request.complete(scope.tenant_id()))
    .collect())
}

async fn load_request(
    pool: &PgPool,
    scope: TenantScope,
    request_id: Uuid,
) -> Result<Option<RequestView>, sqlx::Error> {
    Ok(sqlx::query_as::<_, RequestView>(&format!(
        "SELECT {} {REQUEST_FROM} WHERE r.tenant_id = $1 AND r.id = $2",
        request_columns()
    ))
    .bind(scope.tenant_id())
    .bind(request_id)
    .fetch_optional(pool)
    .await?
    .map(|request| request.complete(scope.tenant_id())))
}

async fn requests_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    let requests = match list_requests(&state.pool, scope).await {
        Ok(requests) => requests,
        Err(_) => return database_error(),
    };
    let blocked = match blocked_requesters(
        &state,
        &user,
        requests
            .iter()
            .filter(|request| request.is_pending())
            .map(|request| request.requested_by),
    )
    .await
    {
        Ok(blocked) => blocked,
        Err(response) => return response,
    };
    render(RequestsTemplate {
        page: Page::new("Requests", &user, csrf_from_headers(&headers)),
        requests,
        tenant_root: format!("/portal/tenants/{tenant_id}"),
        show_approve: user.role == Role::HospitalApprover,
        show_admin: user.role == Role::HospitalAdmin,
        csrf_token: csrf_from_headers(&headers),
        user_id: user.id,
        ttl_days: issuance::PENDING_REQUEST_TTL_DAYS,
        blocked,
    })
}

async fn request_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_request(&state.pool, scope, request_id).await {
        Ok(Some(request)) => render(DetailTemplate {
            page: Page::new("Request", &user, csrf_from_headers(&headers)),
            heading: format!("{} request", request.request_kind),
            fields: request_detail_fields(request),
            back_url: format!("/portal/tenants/{tenant_id}/requests"),
        }),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

/// The requesters among `requesters` whose requests an APPROVER `user` may
/// not approve under the inviter relationship (`users::not_independent_of`);
/// empty for anyone else (only approvers see approve buttons here).
async fn blocked_requesters(
    state: &AppState,
    user: &AuthenticatedUser,
    requesters: impl Iterator<Item = Uuid>,
) -> Result<Vec<Uuid>, Response> {
    if user.role != Role::HospitalApprover {
        return Ok(Vec::new());
    }
    let requesters = requesters.collect::<Vec<_>>();
    users::not_independent_of(&state.pool, user.id, &requesters)
        .await
        .map_err(|_| database_error())
}

fn optional(value: Option<String>, missing: &str) -> String {
    value.unwrap_or_else(|| missing.to_owned())
}

/// The request page (I1): everything the approver approves, the recovery
/// warning first.
fn request_detail_fields(request: RequestView) -> Vec<DetailField> {
    let mut fields = Vec::new();
    if !request.warning.is_empty() {
        fields.push(DetailField {
            label: "WARNING",
            value: request.warning.clone(),
        });
    }
    if let Some(failed) = &request.last_failure_at {
        if request.is_pending() {
            fields.push(DetailField {
                label: "Last attempt failed",
                value: format!(
                    "{failed}: OpenBao may already have revoked some of its serials \
                     (certificate_revocation_failed in the audit). Approve again to retry; \
                     until then certsvc still lists them as live."
                ),
            });
        }
    }
    let revocation_scope = match request.revocation_scope.as_deref() {
        Some("key") => "every certificate with this public key; the key is \
                        banned in this tenant (re-enrol with a new key)"
            .to_owned(),
        Some("certificate") => "this certificate only; the key is not banned".to_owned(),
        Some(other) => other.to_owned(),
        None if request.request_kind == "revocation" => {
            "this certificate only (filed before key scope)".to_owned()
        }
        None => "not a revocation".to_owned(),
    };
    let affected = if request.affected_now.is_empty() {
        "none (not a pending revocation)".to_owned()
    } else {
        format!(
            "{}: {}. The set is recomputed when the request executes.",
            request.affected_now.len(),
            request.affected_now.join(", ")
        )
    };
    let board = match (&request.board_serial, &request.board_id) {
        (Some(serial), Some(id)) => format!(
            "{serial} ({}, board {id})",
            request.board_name.clone().unwrap_or_default()
        ),
        _ => "none".to_owned(),
    };
    for (label, value) in [
        ("Identifier", request.id.to_string()),
        ("Certificate kind", request.certificate_kind.clone()),
        ("Status", request.status.clone()),
        (
            "Requested by",
            format!(
                "{} ({})",
                optional(request.requester_email.clone(), "unknown"),
                request.requested_by
            ),
        ),
        ("Requested", request.requested_at.clone()),
        ("Age", request.age.clone()),
        ("Expires if not decided", request.expires_at.clone()),
        (
            "Group",
            optional(request.group_id.map(|group| group.to_string()), "none"),
        ),
        ("Board", board),
        (
            "Subject (set by the issuing role)",
            optional(request.subject.clone(), "not an issuance"),
        ),
        (
            "Public key SHA-256 (SubjectPublicKeyInfo DER)",
            optional(request.public_key_sha256.clone(), "none"),
        ),
        (
            "Key algorithm",
            optional(request.key_algorithm.clone(), "none"),
        ),
        (
            "Validity (days)",
            optional(request.validity_days.map(|days| days.to_string()), "n/a"),
        ),
        ("Issuer", optional(request.issuer.clone(), "n/a")),
        (
            "Target certificate serial",
            optional(request.target_serial.clone(), "none (new certificate)"),
        ),
        (
            "Replaces recovery certificate",
            optional(request.replaces.clone(), "none"),
        ),
        ("Revocation scope", revocation_scope),
        (
            "Certificates this revocation revokes if executed now",
            affected,
        ),
        (
            "Refusal reason",
            optional(request.refusal_reason.clone(), "none"),
        ),
    ] {
        fields.push(DetailField { label, value });
    }
    fields
}

async fn requests_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_requests(&state.pool, scope).await {
        Ok(requests) => Json(requests).into_response(),
        Err(_) => database_error(),
    }
}

async fn request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_request(&state.pool, scope, request_id).await {
        Ok(Some(request)) => Json(request).into_response(),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

async fn approve_request(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    let actor = match rbac::require_approval_actor(&user, tenant_id) {
        Ok(actor) => actor,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        let scope = TenantScope::new(actor.tenant_id());
        return match load_request(&state.pool, scope, request_id).await {
            Ok(Some(request)) if request.status == "pending" => error(
                StatusCode::NOT_IMPLEMENTED,
                "Approval execution requires an OpenBao client",
            ),
            Ok(Some(_)) => error(StatusCode::CONFLICT, "Request is not pending"),
            Ok(None) => not_found(),
            Err(_) => database_error(),
        };
    };
    html_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let limits = state.openbao_limits();
            async move {
                issuance::approve_with(
                    &pool,
                    &client,
                    Actor::new(actor.user_id(), actor.tenant_id()),
                    request_id,
                    &limits,
                )
                .await
            }
        })
        .await,
        format!("/portal/tenants/{tenant_id}/requests"),
    )
}

async fn approve_request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<CsrfForm>,
) -> Response {
    let actor = match rbac::require_approval_actor(&user, tenant_id) {
        Ok(actor) => actor,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Approval execution requires an OpenBao client",
        );
    };
    api_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let limits = state.openbao_limits();
            async move {
                issuance::approve_with(
                    &pool,
                    &client,
                    Actor::new(actor.user_id(), actor.tenant_id()),
                    request_id,
                    &limits,
                )
                .await
            }
        })
        .await,
    )
}

#[derive(Debug, Deserialize)]
struct RefuseForm {
    #[serde(default)]
    csrf_token: String,
    #[serde(default)]
    reason: String,
}

/// Refusal (approver) and withdrawal (requester) of a certificate request
/// (whole-service review I2).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Refuse,
    Withdraw,
    /// Close a retry-needed revocation unreconciled (`issuance::abandon`).
    Abandon,
}

async fn request_decision(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    tenant_id: Uuid,
    request_id: Uuid,
    form: RefuseForm,
    decision: Decision,
) -> Result<issuance::RequestDecision, Response> {
    let required = if decision == Decision::Withdraw {
        Role::HospitalAdmin
    } else {
        Role::HospitalApprover
    };
    let scope = rbac::require_tenant_role(user, tenant_id, required).map_err(rbac_error)?;
    check_csrf(state, user, headers, &form.csrf_token).await?;
    let actor = Actor::new(user.id, scope.tenant_id());
    let result = match decision {
        Decision::Refuse => issuance::refuse(&state.pool, actor, request_id, &form.reason).await,
        Decision::Withdraw => issuance::withdraw(&state.pool, actor, request_id).await,
        Decision::Abandon => issuance::abandon(&state.pool, actor, request_id, &form.reason).await,
    };
    result.map_err(issuance_error)
}

async fn abandon_request(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<RefuseForm>,
) -> Response {
    match request_decision(
        &state,
        &user,
        &headers,
        tenant_id,
        request_id,
        form,
        Decision::Abandon,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/requests")).into_response(),
        Err(response) => response,
    }
}

async fn abandon_request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<RefuseForm>,
) -> Response {
    match request_decision(
        &state,
        &user,
        &headers,
        tenant_id,
        request_id,
        form,
        Decision::Abandon,
    )
    .await
    {
        Ok(decision) => Json(decision).into_response(),
        Err(response) => response,
    }
}

async fn refuse_request(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<RefuseForm>,
) -> Response {
    match request_decision(
        &state,
        &user,
        &headers,
        tenant_id,
        request_id,
        form,
        Decision::Refuse,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/requests")).into_response(),
        Err(response) => response,
    }
}

async fn withdraw_request(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<RefuseForm>,
) -> Response {
    match request_decision(
        &state,
        &user,
        &headers,
        tenant_id,
        request_id,
        form,
        Decision::Withdraw,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/requests")).into_response(),
        Err(response) => response,
    }
}

async fn refuse_request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<RefuseForm>,
) -> Response {
    match request_decision(
        &state,
        &user,
        &headers,
        tenant_id,
        request_id,
        form,
        Decision::Refuse,
    )
    .await
    {
        Ok(decision) => Json(decision).into_response(),
        Err(response) => response,
    }
}

async fn withdraw_request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<RefuseForm>,
) -> Response {
    match request_decision(
        &state,
        &user,
        &headers,
        tenant_id,
        request_id,
        form,
        Decision::Withdraw,
    )
    .await
    {
        Ok(decision) => Json(decision).into_response(),
        Err(response) => response,
    }
}

#[derive(Debug, Deserialize)]
struct IssueForm {
    #[serde(default)]
    csrf_token: String,
    certificate_kind: String,
    group_id: Uuid,
    board_id: Option<String>,
    csr: String,
}

impl IssueForm {
    fn into_input(self) -> Result<IssueInput, IssuanceError> {
        let certificate_kind =
            CertificateKind::parse(&self.certificate_kind).ok_or(IssuanceError::InvalidInput)?;
        let board_id = self
            .board_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(Uuid::parse_str)
            .transpose()
            .map_err(|_| IssuanceError::InvalidInput)?;
        Ok(IssueInput {
            certificate_kind,
            group_id: self.group_id,
            board_id,
            csr: self.csr.into_bytes(),
        })
    }
}

#[derive(Debug, Deserialize)]
struct RevokeForm {
    #[serde(default)]
    csrf_token: String,
    reason: String,
    /// `"key"` (every certificate with this public key, and the key is
    /// banned in the tenant) or `"certificate"` (this one only, no ban);
    /// migrations 0010/0011.  Required when the key is live on another
    /// certificate (400 otherwise); absent with no live sibling means
    /// `"certificate"` (`issuance::request_revocation`, third review N1).
    #[serde(default)]
    scope: Option<String>,
}

impl RevokeForm {
    fn scope(&self) -> Result<Option<RevocationScope>, IssuanceError> {
        match self.scope.as_deref().map(str::trim) {
            None | Some("") => Ok(None),
            Some(value) => RevocationScope::parse(value)
                .map(Some)
                .ok_or(IssuanceError::InvalidInput),
        }
    }
}

#[derive(Debug, Deserialize)]
struct BoardEnrolmentForm {
    #[serde(default)]
    csrf_token: String,
    group_id: Uuid,
    board_serial: String,
    display_name: String,
}

async fn issue_certificate(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Form(form): Form<IssueForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Issuance requires an OpenBao client",
        );
    };
    let input = match form.into_input() {
        Ok(input) => input,
        Err(error) => return issuance_error(error),
    };
    html_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let limits = state.openbao_limits();
            async move {
                issuance::submit_issue_with(
                    &pool,
                    &client,
                    Actor::new(user.id, scope.tenant_id()),
                    input,
                    &limits,
                )
                .await
            }
        })
        .await,
        format!("/portal/tenants/{tenant_id}/requests"),
    )
}

async fn issue_certificate_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Json(form): Json<IssueForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Issuance requires an OpenBao client",
        );
    };
    let input = match form.into_input() {
        Ok(input) => input,
        Err(error) => return issuance_error(error),
    };
    api_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let limits = state.openbao_limits();
            async move {
                issuance::submit_issue_with(
                    &pool,
                    &client,
                    Actor::new(user.id, scope.tenant_id()),
                    input,
                    &limits,
                )
                .await
            }
        })
        .await,
    )
}

async fn renew_certificate(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Renewal requires an OpenBao client",
        );
    };
    html_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let limits = state.openbao_limits();
            async move {
                issuance::request_renewal_with(
                    &pool,
                    &client,
                    Actor::new(user.id, scope.tenant_id()),
                    certificate_id,
                    &limits,
                )
                .await
            }
        })
        .await,
        format!("/portal/tenants/{tenant_id}/requests"),
    )
}

async fn renew_certificate_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<CsrfForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Renewal requires an OpenBao client",
        );
    };
    api_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let limits = state.openbao_limits();
            async move {
                issuance::request_renewal_with(
                    &pool,
                    &client,
                    Actor::new(user.id, scope.tenant_id()),
                    certificate_id,
                    &limits,
                )
                .await
            }
        })
        .await,
    )
}

async fn revoke_certificate(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<RevokeForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Revocation requires an OpenBao client",
        );
    };
    let revocation_scope = match form.scope() {
        Ok(revocation_scope) => revocation_scope,
        Err(failure) => return issuance_error(failure),
    };
    html_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let reason = form.reason.clone();
            let limits = state.openbao_limits();
            async move {
                issuance::request_revocation_with(
                    &pool,
                    &client,
                    Actor::new(user.id, scope.tenant_id()),
                    certificate_id,
                    &reason,
                    revocation_scope,
                    &limits,
                )
                .await
            }
        })
        .await,
        format!("/portal/tenants/{tenant_id}/requests"),
    )
}

async fn revoke_certificate_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<RevokeForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let Some(client) = state.openbao.as_ref() else {
        return error(
            StatusCode::NOT_IMPLEMENTED,
            "Revocation requires an OpenBao client",
        );
    };
    let revocation_scope = match form.scope() {
        Ok(revocation_scope) => revocation_scope,
        Err(failure) => return issuance_error(failure),
    };
    api_request_outcome(
        detached(&state.shutdown, {
            let (pool, client) = (state.pool.clone(), client.clone());
            let reason = form.reason.clone();
            let limits = state.openbao_limits();
            async move {
                issuance::request_revocation_with(
                    &pool,
                    &client,
                    Actor::new(user.id, scope.tenant_id()),
                    certificate_id,
                    &reason,
                    revocation_scope,
                    &limits,
                )
                .await
            }
        })
        .await,
    )
}

async fn enroll_board(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Form(form): Form<BoardEnrolmentForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    match issuance::enroll_board(
        &state.pool,
        Actor::new(user.id, scope.tenant_id()),
        form.group_id,
        &form.board_serial,
        &form.display_name,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/boards")).into_response(),
        Err(error) => enrollment_error(error),
    }
}

async fn enroll_board_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Json(form): Json<BoardEnrolmentForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let board_serial = form.board_serial.clone();
    match issuance::enroll_board(
        &state.pool,
        Actor::new(user.id, scope.tenant_id()),
        form.group_id,
        &form.board_serial,
        &form.display_name,
    )
    .await
    {
        Ok(board_id) => Json(serde_json::json!({
            "board_id": board_id,
            "board_serial": board_serial,
        }))
        .into_response(),
        Err(error) => enrollment_error(error),
    }
}

fn enrollment_error(failure: IssuanceError) -> Response {
    if matches!(failure, IssuanceError::InvalidInput) {
        error(
            StatusCode::BAD_REQUEST,
            "Board enrollment fields are invalid",
        )
    } else {
        issuance_error(failure)
    }
}

/// Runs an issuance operation that calls OpenBao inside its transaction
/// DETACHED from the HTTP connection (merge-gate review I-1).  hyper drops
/// the handler future when the client or proxy closes the connection; an
/// approval or revocation dropped after OpenBao revoked would roll back
/// with no retry mark and no failure row.  The spawned task always runs to
/// completion (its own failure handling marks and audits), whatever the
/// client does; the handler only awaits its result.  A panicked task
/// answers 500 (its transaction rolled back; a revocation that panicked
/// after OpenBao revoked is covered only by the `..._started` row, like a
/// process death).
///
/// Graceful shutdown (CR-008): the task runs on the process tracker, so a
/// SIGTERM drain waits for it (up to `CERTSVC_SHUTDOWN_GRACE_SECONDS`); once
/// the drain began no new operation starts (`ShuttingDown`: 503 with
/// `Retry-After`).  A multi-target revocation that is running stops between
/// its OpenBao calls (`issuance::OpenBaoLimits`).  A task still running
/// when the grace expires ends like a process death (README).
async fn detached<T, F>(shutdown: &Shutdown, operation: F) -> Result<T, IssuanceError>
where
    F: std::future::Future<Output = Result<T, IssuanceError>> + Send + 'static,
    T: Send + 'static,
{
    if shutdown.is_draining() {
        return Err(IssuanceError::ShuttingDown);
    }
    match shutdown.tracker().spawn(operation).await {
        Ok(result) => result,
        Err(error) => {
            eprintln!("event=issuance_task_failed panic={}", error.is_panic());
            Err(IssuanceError::Database)
        }
    }
}

fn html_request_outcome(
    result: Result<RequestOutcome, IssuanceError>,
    destination: String,
) -> Response {
    match result {
        Ok(_) => Redirect::to(&destination).into_response(),
        Err(error) => issuance_error(error),
    }
}

fn api_request_outcome(result: Result<RequestOutcome, IssuanceError>) -> Response {
    match result {
        Ok(outcome) => Json(outcome).into_response(),
        Err(error) => issuance_error(error),
    }
}

fn issuance_error(failure: IssuanceError) -> Response {
    let (status, message) = match failure {
        IssuanceError::Forbidden => (StatusCode::FORBIDDEN, "Request is forbidden"),
        IssuanceError::NotIndependent => {
            (StatusCode::FORBIDDEN, users_portal::NOT_INDEPENDENT_MESSAGE)
        }
        IssuanceError::NotFound => (StatusCode::NOT_FOUND, "Resource not found"),
        IssuanceError::Conflict => (StatusCode::CONFLICT, "Request conflicts with current state"),
        IssuanceError::InvalidCsr => (StatusCode::UNPROCESSABLE_ENTITY, "CSR validation failed"),
        IssuanceError::KeyPolicy => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "CSR key is outside tenant policy",
        ),
        IssuanceError::InvalidInput => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Request fields are invalid",
        ),
        IssuanceError::QuotaExceeded => (StatusCode::CONFLICT, "Certificate quota is exhausted"),
        IssuanceError::KeyRevoked => (
            StatusCode::CONFLICT,
            "This public key was banned by a key-scope revocation; enrol with a new key",
        ),
        IssuanceError::ScopeRequired => (
            StatusCode::BAD_REQUEST,
            "This public key is also on another live certificate. Name the revocation scope: \
             \"key\" revokes every certificate with this key and bans the key in this tenant \
             (the device must be re-enrolled with a new key); \"certificate\" revokes this \
             certificate only and the others keep working",
        ),
        IssuanceError::HandoffOpen => (
            StatusCode::CONFLICT,
            "The board has not checked in with this certificate yet and its predecessor's \
             hand-off is still open; renewing now would strand the board",
        ),
        IssuanceError::NoEligibleApprover => (
            StatusCode::CONFLICT,
            "Recovery certificates always need a second person: an active approver of this \
             tenant, independent of you, must approve the request, and this tenant has none. \
             An approver is not independent of the person who held its invite token, or of \
             anyone that person also enrolled. To fix it: request a second admin on the users \
             page and have an operator approve that request; the approvers the second admin \
             creates can then approve your requests",
        ),
        IssuanceError::Expired => (
            StatusCode::CONFLICT,
            "This request expired: it waited longer than the pending-request limit and can \
             never execute. File it again if it is still needed",
        ),
        IssuanceError::RequesterInactive => (
            StatusCode::CONFLICT,
            "The requester's account is deactivated; refuse this request instead",
        ),
        IssuanceError::BoardInactive => (
            StatusCode::CONFLICT,
            "The board is deactivated; reactivate it before issuing or renewing its certificate",
        ),
        IssuanceError::RevocationPending => (
            StatusCode::CONFLICT,
            "A certificate-scope revocation of a certificate with this key is pending; decide \
             it before renewing",
        ),
        IssuanceError::UnknownGroup => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "The group is not a group of this tenant: use the tenant identifier (the default \
             group) or the group of an enrolled board",
        ),
        IssuanceError::RetryNeeded => (
            StatusCode::CONFLICT,
            "An earlier attempt of this revocation failed part-way: OpenBao may already have \
             revoked some of its certificates. It cannot be refused, withdrawn or expire; \
             approve it again to retry, or, if the retry cannot succeed, close it with \
             \"Close unreconciled\" and a reason (then reconcile by hand, see README)",
        ),
        IssuanceError::RecoveryNeedsApproval => (
            StatusCode::CONFLICT,
            "This revocation would revoke a recovery certificate, which always needs a second \
             person; file it again so an approver can approve it",
        ),
        IssuanceError::OpenBao(_) => (StatusCode::SERVICE_UNAVAILABLE, "OpenBao operation failed"),
        IssuanceError::ShuttingDown => return shutting_down(),
        IssuanceError::Database => return database_error(),
    };
    error(status, message)
}

/// Seconds a client is told to wait after a refusal during a drain: a
/// restarted or sibling instance takes over by then (CR-008).
const SHUTDOWN_RETRY_AFTER_SECONDS: &str = "5";

/// 503 with `Retry-After` for work refused or stopped by a drain, on the
/// HTML and the JSON routes alike.
fn shutting_down() -> Response {
    let mut response = error(
        StatusCode::SERVICE_UNAVAILABLE,
        "The service is shutting down; retry in a few seconds",
    );
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_static(SHUTDOWN_RETRY_AFTER_SECONDS),
    );
    response
}

const BOARD_COLUMNS: &str = "id, group_id, board_serial, display_name, is_active, \
     last_seen_at::text AS last_seen_at";

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
struct BoardView {
    id: Uuid,
    group_id: Uuid,
    board_serial: String,
    display_name: String,
    is_active: bool,
    last_seen_at: Option<String>,
}

async fn list_boards(pool: &PgPool, scope: TenantScope) -> Result<Vec<BoardView>, sqlx::Error> {
    sqlx::query_as::<_, BoardView>(&format!(
        "SELECT {BOARD_COLUMNS} FROM boards WHERE tenant_id = $1 ORDER BY display_name"
    ))
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await
}

async fn load_board(
    pool: &PgPool,
    scope: TenantScope,
    board_id: Uuid,
) -> Result<Option<BoardView>, sqlx::Error> {
    sqlx::query_as::<_, BoardView>(&format!(
        "SELECT {BOARD_COLUMNS} FROM boards WHERE tenant_id = $1 AND id = $2"
    ))
    .bind(scope.tenant_id())
    .bind(board_id)
    .fetch_optional(pool)
    .await
}

async fn boards_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_boards(&state.pool, scope).await {
        Ok(boards) => render(BoardsTemplate {
            page: Page::new("Boards", &user, csrf_from_headers(&headers)),
            boards,
            tenant_root: format!("/portal/tenants/{tenant_id}"),
        }),
        Err(_) => database_error(),
    }
}

async fn board_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, board_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_board(&state.pool, scope, board_id).await {
        Ok(Some(board)) => render(DetailTemplate {
            page: Page::new("Board", &user, csrf_from_headers(&headers)),
            heading: board.display_name,
            fields: vec![
                DetailField {
                    label: "Identifier",
                    value: board.id.to_string(),
                },
                DetailField {
                    label: "Board serial",
                    value: board.board_serial,
                },
                DetailField {
                    label: "Group",
                    value: board.group_id.to_string(),
                },
                DetailField {
                    label: "Last seen",
                    value: board.last_seen_at.unwrap_or_else(|| "Never".to_owned()),
                },
            ],
            back_url: format!("/portal/tenants/{tenant_id}/boards"),
        }),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

async fn boards_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_boards(&state.pool, scope).await {
        Ok(boards) => Json(boards).into_response(),
        Err(_) => database_error(),
    }
}

async fn board_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, board_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_board(&state.pool, scope, board_id).await {
        Ok(Some(board)) => Json(board).into_response(),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

async fn set_board_active(
    state: &AppState,
    user: &AuthenticatedUser,
    tenant_id: Uuid,
    board_id: Uuid,
    headers: &HeaderMap,
    csrf_token: &str,
    active: bool,
) -> Result<issuance::BoardActivation, Response> {
    let scope =
        rbac::require_tenant_role(user, tenant_id, Role::HospitalAdmin).map_err(rbac_error)?;
    check_csrf(state, user, headers, csrf_token).await?;
    issuance::set_board_active(
        &state.pool,
        Actor::new(user.id, scope.tenant_id()),
        board_id,
        active,
    )
    .await
    .map_err(issuance_error)
}

async fn deactivate_board(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, board_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    match set_board_active(
        &state,
        &user,
        tenant_id,
        board_id,
        &headers,
        &form.csrf_token,
        false,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/boards")).into_response(),
        Err(response) => response,
    }
}

async fn reactivate_board(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, board_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    match set_board_active(
        &state,
        &user,
        tenant_id,
        board_id,
        &headers,
        &form.csrf_token,
        true,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/boards")).into_response(),
        Err(response) => response,
    }
}

async fn deactivate_board_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, board_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<CsrfForm>,
) -> Response {
    match set_board_active(
        &state,
        &user,
        tenant_id,
        board_id,
        &headers,
        &form.csrf_token,
        false,
    )
    .await
    {
        Ok(activation) => Json(activation).into_response(),
        Err(response) => response,
    }
}

async fn reactivate_board_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, board_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(form): Json<CsrfForm>,
) -> Response {
    match set_board_active(
        &state,
        &user,
        tenant_id,
        board_id,
        &headers,
        &form.csrf_token,
        true,
    )
    .await
    {
        Ok(activation) => Json(activation).into_response(),
        Err(response) => response,
    }
}

/// `GET .../certificates/<id>/certificate.pem` (Plan D Task 4): the issued
/// certificate, public material only.  Hospital admins and approvers of the
/// tenant may read it (approvers decide on these certificates); operators
/// and other tenants may not (403 / 404 as for every tenant resource).
async fn download_certificate(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, certificate_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match issuance::certificate_pem(&state.pool, scope, certificate_id).await {
        Ok(Some(pem)) => {
            let mut response = pem.into_response();
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-pem-file"),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(value) = HeaderValue::from_str(&format!(
                "attachment; filename=\"{certificate_id}.crt.pem\""
            )) {
                headers.insert(header::CONTENT_DISPOSITION, value);
            }
            response
        }
        Ok(None) => not_found(),
        Err(error) => issuance_error(error),
    }
}

#[allow(clippy::too_many_arguments)]
async fn render_policy(
    state: &AppState,
    user: &AuthenticatedUser,
    scope: TenantScope,
    csrf_token: String,
    submitted: Option<PolicyForm>,
    policy_error: Option<PolicyError>,
    notice: Option<String>,
    status: StatusCode,
) -> Response {
    let form = match submitted {
        Some(form) => form,
        None => match policy::load(&state.pool, scope).await {
            Ok(Some(policy)) => policy.form(csrf_token.clone()),
            Ok(None) => return not_found(),
            Err(_) => return database_error(),
        },
    };
    let (requests, history) = match (
        policy::list_requests(&state.pool, scope).await,
        policy::history(&state.pool, scope).await,
    ) {
        (Ok(requests), Ok(history)) => (requests, history),
        _ => return database_error(),
    };
    let blocked = match blocked_requesters(
        state,
        user,
        requests
            .iter()
            .filter(|request| request.is_pending())
            .map(|request| request.requested_by),
    )
    .await
    {
        Ok(blocked) => blocked,
        Err(response) => return response,
    };
    render_with_status(
        PolicyTemplate {
            page: Page::new("Policy", user, csrf_token),
            form,
            error: policy_error,
            can_edit: user.role == Role::HospitalAdmin,
            show_approve: user.role == Role::HospitalApprover,
            user_id: user.id,
            notice,
            requests,
            history,
            ttl_days: issuance::PENDING_REQUEST_TTL_DAYS,
            blocked,
        },
        status,
    )
}

async fn policy_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    // Approvers read the policy, its pending requests and its history
    // (whole-service review C1(c)); only admins edit.
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    render_policy(
        &state,
        &user,
        scope,
        csrf_from_headers(&headers),
        None,
        None,
        None,
        StatusCode::OK,
    )
    .await
}

fn policy_request_error(failure: policy::PolicyRequestError) -> Response {
    use policy::PolicyRequestError as E;
    let (status, message) = match failure {
        E::Forbidden => (StatusCode::FORBIDDEN, "Request is forbidden"),
        E::NotIndependent => (StatusCode::FORBIDDEN, users_portal::NOT_INDEPENDENT_MESSAGE),
        E::NotFound => (StatusCode::NOT_FOUND, "Resource not found"),
        E::Conflict => (StatusCode::CONFLICT, "The policy request is not pending"),
        E::PendingExists => (
            StatusCode::CONFLICT,
            "A policy change that weakens control is already waiting for approval; it must be \
             decided or withdrawn first",
        ),
        E::NoEligibleApprover => (
            StatusCode::CONFLICT,
            "This change weakens control and needs a second person: an active approver of \
             this tenant, independent of you, must approve it, and this tenant has none. An \
             approver is not independent of the person who held its invite token, or of anyone \
             that person also enrolled. To fix it: request a second admin on the users page \
             and have an operator approve that request; the approvers the second admin creates \
             can then approve your requests",
        ),
        E::Expired => (
            StatusCode::CONFLICT,
            "The policy request expired and can never be applied; file it again",
        ),
        E::Stale => (
            StatusCode::CONFLICT,
            "The policy changed after this request was filed; refuse it and file a new one",
        ),
        E::RequesterInactive => (
            StatusCode::CONFLICT,
            "The requester's account is deactivated; refuse this request instead",
        ),
        E::InvalidInput => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Request fields are invalid",
        ),
        E::Database => return database_error(),
    };
    error(status, message)
}

async fn policy_update(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Form(form): Form<PolicyForm>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if let Err(response) = check_csrf(&state, &user, &headers, &form.csrf_token).await {
        return response;
    }
    let validated = match form.validate() {
        Ok(policy) => policy,
        Err(policy_error) => {
            return render_policy(
                &state,
                &user,
                scope,
                csrf_from_headers(&headers),
                Some(form),
                Some(policy_error),
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    };
    match policy::update(&state.pool, scope, &validated, user.id).await {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/policy")).into_response(),
        Err(failure) => policy_request_error(failure),
    }
}

async fn policy_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match policy::load(&state.pool, scope).await {
        Ok(Some(policy)) => Json(policy).into_response(),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

async fn policy_requests_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match policy::list_requests(&state.pool, scope).await {
        Ok(requests) => Json(requests).into_response(),
        Err(_) => database_error(),
    }
}

async fn policy_decision(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    tenant_id: Uuid,
    request_id: Uuid,
    decision: &str,
    form: RefuseForm,
) -> Result<&'static str, Response> {
    let decision = match decision {
        "approve" => policy::PolicyDecision::Approve,
        "refuse" => policy::PolicyDecision::Refuse,
        "withdraw" => policy::PolicyDecision::Withdraw,
        _ => return Err(not_found()),
    };
    let required = if decision == policy::PolicyDecision::Withdraw {
        Role::HospitalAdmin
    } else {
        Role::HospitalApprover
    };
    let scope = rbac::require_tenant_role(user, tenant_id, required).map_err(rbac_error)?;
    check_csrf(state, user, headers, &form.csrf_token).await?;
    policy::decide_request(
        &state.pool,
        scope,
        user.id,
        request_id,
        decision,
        Some(&form.reason),
    )
    .await
    .map_err(policy_request_error)
}

async fn decide_policy_request(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id, decision)): Path<(Uuid, Uuid, String)>,
    headers: HeaderMap,
    Form(form): Form<RefuseForm>,
) -> Response {
    match policy_decision(
        &state, &user, &headers, tenant_id, request_id, &decision, form,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/policy")).into_response(),
        Err(response) => response,
    }
}

async fn decide_policy_request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id, decision)): Path<(Uuid, Uuid, String)>,
    headers: HeaderMap,
    Json(form): Json<RefuseForm>,
) -> Response {
    match policy_decision(
        &state, &user, &headers, tenant_id, request_id, &decision, form,
    )
    .await
    {
        Ok(status) => Json(serde_json::json!({
            "policy_request_id": request_id,
            "status": status,
        }))
        .into_response(),
        Err(response) => response,
    }
}

async fn download_latest_bundle(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    RawQuery(query): RawQuery,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    let group_id = match query.as_deref() {
        None => tenant_id,
        Some(query) => {
            let mut fields = query.split('&');
            let group = fields.next().and_then(|field| field.strip_prefix("group="));
            if fields.next().is_some() {
                return error_response(StatusCode::BAD_REQUEST, "invalid group");
            }
            match group.and_then(|value| Uuid::parse_str(value).ok()) {
                Some(group) => group,
                None => return error_response(StatusCode::BAD_REQUEST, "invalid group"),
            }
        }
    };
    match bundles::latest(&state.pool, scope, group_id).await {
        Ok(Some(bundle)) => download_response(bundle),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "no current bundle"),
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "bundle unavailable"),
    }
}

const AUDIT_COLUMNS: &str = "id, actor, action, certificate_serial, outcome, \
     created_at::text AS created_at";

/// One audit row as the portal shows it: ids, actors and actions as stored
/// (never `details` or hash material).  Shared with the operators' view of
/// the system chain (`users_portal`, final review I-3).
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub(crate) struct AuditView {
    pub(crate) id: i64,
    pub(crate) actor: String,
    pub(crate) action: String,
    pub(crate) certificate_serial: Option<String>,
    pub(crate) outcome: String,
    pub(crate) created_at: String,
}

/// The latest 500 rows of `scope`'s chain, newest first.
pub(crate) async fn list_audit(
    pool: &PgPool,
    scope: TenantScope,
) -> Result<Vec<AuditView>, sqlx::Error> {
    sqlx::query_as::<_, AuditView>(&format!(
        "SELECT {AUDIT_COLUMNS} FROM audit WHERE tenant_id = $1 ORDER BY chain_seq DESC LIMIT 500"
    ))
    .bind(scope.tenant_id())
    .fetch_all(pool)
    .await
}

async fn load_audit(
    pool: &PgPool,
    scope: TenantScope,
    audit_id: i64,
) -> Result<Option<AuditView>, sqlx::Error> {
    sqlx::query_as::<_, AuditView>(&format!(
        "SELECT {AUDIT_COLUMNS} FROM audit WHERE tenant_id = $1 AND id = $2"
    ))
    .bind(scope.tenant_id())
    .bind(audit_id)
    .fetch_optional(pool)
    .await
}

async fn audit_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_audit(&state.pool, scope).await {
        Ok(entries) => render(AuditTemplate {
            page: Page::new("Audit", &user, csrf_from_headers(&headers)),
            entries,
            tenant_root: format!("/portal/tenants/{tenant_id}"),
        }),
        Err(_) => database_error(),
    }
}

async fn audit_entry_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, audit_id)): Path<(Uuid, i64)>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_audit(&state.pool, scope, audit_id).await {
        Ok(Some(entry)) => render(DetailTemplate {
            page: Page::new("Audit entry", &user, csrf_from_headers(&headers)),
            heading: format!("Audit entry {}", entry.id),
            fields: vec![
                DetailField {
                    label: "Actor",
                    value: entry.actor,
                },
                DetailField {
                    label: "Action",
                    value: entry.action,
                },
                DetailField {
                    label: "Outcome",
                    value: entry.outcome,
                },
                DetailField {
                    label: "Certificate serial",
                    value: entry
                        .certificate_serial
                        .unwrap_or_else(|| "None".to_owned()),
                },
                DetailField {
                    label: "Created",
                    value: entry.created_at,
                },
            ],
            back_url: format!("/portal/tenants/{tenant_id}/audit"),
        }),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

/// Hospital-admin download of the tenant's whole chain as CSV + chain head.
/// The export is itself recorded (HIPAA 164.312(b) access logging) before
/// the file is built, so it appears in what it exports.
async fn audit_export_csv(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    if audit::record(
        &state.pool,
        scope,
        &format!("user:{}", user.id),
        "audit_exported",
        None,
        "ok",
    )
    .await
    .is_err()
    {
        return database_error();
    }
    audit_csv_response(&state.pool, scope, &format!("audit-{tenant_id}.csv")).await
}

/// `scope`'s whole chain as a CSV download named `filename` (the tenant
/// export and the operators' system-chain export, final review I-3).
pub(crate) async fn audit_csv_response(
    pool: &PgPool,
    scope: TenantScope,
    filename: &str,
) -> Response {
    match audit::export_csv(pool, scope).await {
        Ok(csv) => {
            let disposition = format!("attachment; filename=\"{filename}\"");
            let mut response = csv.into_response();
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            );
            if let Ok(value) = HeaderValue::from_str(&disposition) {
                headers.insert(header::CONTENT_DISPOSITION, value);
            }
            response
        }
        Err(_) => database_error(),
    }
}

async fn audit_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match list_audit(&state.pool, scope).await {
        Ok(entries) => Json(entries).into_response(),
        Err(_) => database_error(),
    }
}

async fn audit_entry_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, audit_id)): Path<(Uuid, i64)>,
) -> Response {
    let scope = match rbac::require_tenant_role(&user, tenant_id, Role::HospitalAdmin) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load_audit(&state.pool, scope, audit_id).await {
        Ok(Some(entry)) => Json(entry).into_response(),
        Ok(None) => not_found(),
        Err(_) => database_error(),
    }
}

// ---------------------------------------------------------------------------
// Zero-trust clients (migration 0022, zt_clients.rs).  Admins file grant,
// scope-change and revoke requests; an independent approver decides them on
// the same page (policy-request rules).

#[derive(Template)]
#[template(path = "zt_clients.html")]
struct ZtClientsTemplate {
    page: Page,
    can_request: bool,
    show_approve: bool,
    user_id: Uuid,
    scopes: &'static [(&'static str, u64, &'static str)],
    clients: Vec<zt_clients::ZtClientView>,
    requests: Vec<zt_clients::ZtRequestView>,
    blocked: Vec<Uuid>,
}

fn zt_error(failure: zt_clients::ZtError) -> Response {
    use zt_clients::ZtError as E;
    let (status, message) = match failure {
        E::Forbidden => (StatusCode::FORBIDDEN, "Request is forbidden"),
        E::NotIndependent => (StatusCode::FORBIDDEN, users_portal::NOT_INDEPENDENT_MESSAGE),
        E::NotFound => (StatusCode::NOT_FOUND, "Resource not found"),
        E::Conflict => (
            StatusCode::CONFLICT,
            "The client or request is not in a state that allows this (already granted, \
             revoked, decided, or a request for it is pending)",
        ),
        E::NoEligibleApprover => (
            StatusCode::CONFLICT,
            "This change needs a second person: an active approver of this tenant, \
             independent of you, must approve it, and this tenant has none",
        ),
        E::Expired => (
            StatusCode::CONFLICT,
            "The client request expired and can never be applied; file it again",
        ),
        E::RequesterInactive => (
            StatusCode::CONFLICT,
            "The requester's account is deactivated; refuse this request instead",
        ),
        E::InvalidInput => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Request fields are invalid",
        ),
        E::UnknownScope(_) | E::UnknownScopeName => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Unknown scope: only the scopes listed on the clients page can be granted",
        ),
        E::NotAClientCertificate => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Only an issued, unexpired workstation certificate can be a client",
        ),
        E::FingerprintRevoked => (
            StatusCode::CONFLICT,
            "This certificate's fingerprint was revoked in its group and cannot be granted again",
        ),
        E::ClientIdExhausted => (
            StatusCode::CONFLICT,
            "Client ids are exhausted for this service",
        ),
        E::Database => return database_error(),
    };
    error(status, message)
}

async fn zt_clients_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    let (clients, requests) = match (
        zt_clients::list_clients(&state.pool, scope).await,
        zt_clients::list_requests(&state.pool, scope).await,
    ) {
        (Ok(clients), Ok(requests)) => (clients, requests),
        _ => return database_error(),
    };
    let blocked = match blocked_requesters(
        &state,
        &user,
        requests
            .iter()
            .filter(|request| request.is_pending())
            .map(|request| request.requested_by),
    )
    .await
    {
        Ok(blocked) => blocked,
        Err(response) => return response,
    };
    render(ZtClientsTemplate {
        page: Page::new("Clients", &user, csrf_from_headers(&headers)),
        can_request: user.role == Role::HospitalAdmin,
        show_approve: user.role == Role::HospitalApprover,
        user_id: user.id,
        scopes: crate::zt_scopes::SCOPES,
        clients,
        requests,
        blocked,
    })
}

async fn zt_clients_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant_id) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match (
        zt_clients::list_clients(&state.pool, scope).await,
        zt_clients::list_requests(&state.pool, scope).await,
    ) {
        (Ok(clients), Ok(requests)) => Json(serde_json::json!({
            "clients": clients,
            "requests": requests,
        }))
        .into_response(),
        _ => database_error(),
    }
}

#[derive(Debug, Default, Deserialize)]
struct ZtRequestInput {
    #[serde(default)]
    csrf_token: String,
    kind: String,
    #[serde(default)]
    certificate_id: Option<Uuid>,
    #[serde(default)]
    client_id: Option<u32>,
    #[serde(default)]
    scopes: Vec<String>,
}

impl ZtRequestInput {
    /// The HTML form (repeated `scopes` checkboxes) as pairs.
    fn from_pairs(pairs: Vec<(String, String)>) -> Option<Self> {
        let mut input = Self::default();
        for (key, value) in pairs {
            match key.as_str() {
                "csrf_token" => input.csrf_token = value,
                "kind" => input.kind = value,
                "certificate_id" => input.certificate_id = Some(value.trim().parse().ok()?),
                "client_id" => input.client_id = Some(value.trim().parse().ok()?),
                "scopes" => input.scopes.push(value),
                _ => return None,
            }
        }
        Some(input)
    }
}

async fn zt_file(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    tenant_id: Uuid,
    input: ZtRequestInput,
) -> Result<Uuid, Response> {
    let scope =
        rbac::require_tenant_role(user, tenant_id, Role::HospitalAdmin).map_err(rbac_error)?;
    check_csrf(state, user, headers, &input.csrf_token).await?;
    let mask = || zt_clients::mask_from_names(input.scopes.iter().map(String::as_str));
    let result = match (input.kind.as_str(), input.certificate_id, input.client_id) {
        ("grant", Some(certificate_id), None) => {
            zt_clients::request_grant(
                &state.pool,
                scope,
                user.id,
                certificate_id,
                mask().map_err(zt_error)?,
            )
            .await
        }
        ("scope", None, Some(client_id)) => {
            zt_clients::request_scope_change(
                &state.pool,
                scope,
                user.id,
                client_id,
                mask().map_err(zt_error)?,
            )
            .await
        }
        ("revoke", None, Some(client_id)) if input.scopes.is_empty() => {
            zt_clients::request_revoke(&state.pool, scope, user.id, client_id).await
        }
        _ => Err(zt_clients::ZtError::InvalidInput),
    };
    result.map_err(zt_error)
}

async fn zt_request_form(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let Some(input) = ZtRequestInput::from_pairs(pairs) else {
        return zt_error(zt_clients::ZtError::InvalidInput);
    };
    match zt_file(&state, &user, &headers, tenant_id, input).await {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/zt-clients")).into_response(),
        Err(response) => response,
    }
}

async fn zt_request_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant_id): Path<Uuid>,
    headers: HeaderMap,
    Json(input): Json<ZtRequestInput>,
) -> Response {
    match zt_file(&state, &user, &headers, tenant_id, input).await {
        Ok(request_id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "zt_request_id": request_id, "status": "pending" })),
        )
            .into_response(),
        Err(response) => response,
    }
}

async fn zt_decision(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    tenant_id: Uuid,
    request_id: Uuid,
    decision: &str,
    form: RefuseForm,
) -> Result<&'static str, Response> {
    let decision = zt_clients::ZtDecision::parse(decision).ok_or_else(not_found)?;
    let required = if decision == zt_clients::ZtDecision::Withdraw {
        Role::HospitalAdmin
    } else {
        Role::HospitalApprover
    };
    let scope = rbac::require_tenant_role(user, tenant_id, required).map_err(rbac_error)?;
    check_csrf(state, user, headers, &form.csrf_token).await?;
    zt_clients::decide(
        &state.pool,
        scope,
        user.id,
        request_id,
        decision,
        Some(&form.reason),
    )
    .await
    .map_err(zt_error)
}

async fn zt_decide_form(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id, decision)): Path<(Uuid, Uuid, String)>,
    headers: HeaderMap,
    Form(form): Form<RefuseForm>,
) -> Response {
    match zt_decision(
        &state, &user, &headers, tenant_id, request_id, &decision, form,
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("/portal/tenants/{tenant_id}/zt-clients")).into_response(),
        Err(response) => response,
    }
}

async fn zt_decide_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant_id, request_id, decision)): Path<(Uuid, Uuid, String)>,
    headers: HeaderMap,
    Json(form): Json<RefuseForm>,
) -> Response {
    match zt_decision(
        &state, &user, &headers, tenant_id, request_id, &decision, form,
    )
    .await
    {
        Ok(status) => Json(serde_json::json!({
            "zt_request_id": request_id,
            "status": status,
        }))
        .into_response(),
        Err(response) => response,
    }
}
