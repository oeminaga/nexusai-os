//! Production gate I6, part 3 (SOC 2 CC6.1/CC6.2/CC6.3, ISO 27001
//! A.5.3/A.5.16/A.5.18, HIPAA 164.308(a)(3)(ii)(C), 164.308(a)(4)): the users
//! portal (`certsvc::users_portal`) and the console commands
//! (`certsvc::cli`).  The router is driven with `tower::ServiceExt::oneshot`
//! as in tests/auth_rbac.rs; every test runs as the serving login.

mod common;

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use certsvc::{
    auth::{self, AuthenticatedUser, LoginRateLimiter},
    cli::{self, AuditCommand, Command, UserCommand},
    config::Environment,
    model::{Role, TenantScope},
    users::{self, ActOutcome, Actor, Decision, UserAction, UserError, SYSTEM_TENANT},
    users_portal::{Method, RouteId, ROUTES},
};
use common::{TestDb, TestResult};
use sqlx::PgPool;
use time::OffsetDateTime;
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;
use uuid::Uuid;

const PASSWORD: &str = "test-only-portal-password";
const NOT_INDEPENDENT: &str = "You cannot approve this request: your account was enrolled by \
     the requester or by the same person. Ask an independent approver or an operator.";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn code(secret: &str, timestamp: u64) -> String {
    let bytes = Secret::Encoded(secret.to_owned()).to_bytes().unwrap();
    TOTP::new(Algorithm::SHA1, 6, 1, 30, bytes)
        .unwrap()
        .generate(timestamp)
}

fn at(timestamp: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(i64::try_from(timestamp).unwrap()).unwrap()
}

fn email(label: &str) -> String {
    format!("{label}-{}@test-only.example", Uuid::new_v4().simple())
}

async fn tenant(pool: &PgPool, slug: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(format!("{slug}-{}", &id.simple().to_string()[..8]))
        .bind(format!("Hospital {slug}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// An enrolled account with a library session (for library-side fixtures).
struct Account {
    id: Uuid,
    email: String,
    secret: String,
    user: AuthenticatedUser,
}

impl Account {
    fn actor(&self) -> Actor {
        Actor::User(self.user.clone())
    }
}

/// Enrols `token` (TOTP confirmed at `when`, a past step) and opens a
/// library session one step later.  HTTP sign-ins use the real clock, a
/// later step, so they are never replays.
async fn enrol(pool: &PgPool, address: &str, token: &str, when: u64) -> Account {
    let secret = users::new_totp_secret();
    let id = users::accept_invite(pool, token, PASSWORD, &secret, &code(&secret, when), when)
        .await
        .expect("invite accepted");
    let session = auth::login(
        pool,
        &LoginRateLimiter::default(),
        address,
        PASSWORD,
        &code(&secret, when + 30),
        at(when + 30),
    )
    .await
    .expect("enrolled user signs in");
    Account {
        id,
        email: address.to_owned(),
        secret,
        user: session.user,
    }
}

async fn console_operator(pool: &PgPool, when: u64) -> Account {
    let address = email("operator");
    let (_, token) = users::create_user(pool, &Actor::Console, None, &address, Role::Operator)
        .await
        .unwrap();
    enrol(pool, &address, token.as_str(), when).await
}

async fn create(pool: &PgPool, by: &Account, tenant_id: Uuid, role: Role, when: u64) -> Account {
    let address = email(role.as_str());
    let (_, token) = users::create_user(
        pool,
        &by.actor(),
        Some(TenantScope::new(tenant_id)),
        &address,
        role,
    )
    .await
    .unwrap();
    enrol(pool, &address, token.as_str(), when).await
}

fn requested(outcome: ActOutcome) -> Uuid {
    match outcome {
        ActOutcome::Requested(id) => id,
        other => panic!("expected a request, got {other:?}"),
    }
}

fn done_invite(outcome: ActOutcome) -> users::InviteToken {
    match outcome {
        ActOutcome::Done {
            invite: Some(token),
        } => token,
        other => panic!("expected an invite, got {other:?}"),
    }
}

/// A further admin of `tenant_id`, requested by `admin` and approved by
/// `operator` (who then holds the invite: ruling 3 and the onboarding
/// recipe).
async fn second_admin(
    pool: &PgPool,
    admin: &Account,
    operator: &Account,
    tenant_id: Uuid,
    when: u64,
) -> Account {
    let address = email("admin2");
    let request = requested(
        users::act(
            pool,
            &admin.actor(),
            Some(TenantScope::new(tenant_id)),
            None,
            UserAction::Create {
                email: address.clone(),
                role: Role::HospitalAdmin,
            },
        )
        .await
        .unwrap(),
    );
    let token = done_invite(
        users::decide_request(pool, &operator.actor(), request, Decision::Approve)
            .await
            .unwrap(),
    );
    enrol(pool, &address, token.as_str(), when).await
}

fn app(pool: &PgPool) -> Router {
    certsvc::app_with_environment(pool.clone(), Environment::Test)
}

#[derive(Clone)]
struct Cookies {
    header: String,
    csrf: String,
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    cookies: Option<&Cookies>,
    body: Option<(&str, String)>,
    peer: Option<&str>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookies) = cookies {
        builder = builder.header(header::COOKIE, &cookies.header);
    }
    let body = match body {
        Some((content_type, body)) => {
            builder = builder.header(header::CONTENT_TYPE, content_type);
            Body::from(body)
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    if let Some(peer) = peer {
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            format!("{peer}:4711")
                .parse::<std::net::SocketAddr>()
                .unwrap(),
        ));
    }
    app.clone().oneshot(request).await.unwrap()
}

fn form(fields: &[(&str, &str)]) -> Option<(&'static str, String)> {
    let map = fields.iter().copied().collect::<BTreeMap<_, _>>();
    Some((
        "application/x-www-form-urlencoded",
        serde_urlencoded::to_string(map).unwrap(),
    ))
}

fn json(fields: &[(&str, &str)]) -> Option<(&'static str, String)> {
    let map = fields
        .iter()
        .map(|(k, v)| ((*k).to_owned(), serde_json::Value::from(*v)))
        .collect::<serde_json::Map<_, _>>();
    Some((
        "application/json",
        serde_json::Value::Object(map).to_string(),
    ))
}

async fn get(app: &Router, path: &str, cookies: Option<&Cookies>) -> Response {
    send(app, "GET", path, cookies, None, None).await
}

async fn post(app: &Router, path: &str, cookies: &Cookies, fields: &[(&str, &str)]) -> Response {
    let mut all = vec![("csrf_token", cookies.csrf.as_str())];
    all.extend_from_slice(fields);
    send(app, "POST", path, Some(cookies), form(&all), None).await
}

async fn text(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

fn location(response: &Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default()
}

/// Signs `account` in over HTTP with the code of `timestamp`.
async fn http_login(app: &Router, address: &str, secret: &str, timestamp: u64) -> Cookies {
    let response = send(
        app,
        "POST",
        "/portal/login",
        None,
        form(&[
            ("email", address),
            ("password", PASSWORD),
            ("totp", &code(secret, timestamp)),
        ]),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "sign-in");
    let mut pairs = Vec::new();
    let mut csrf = String::new();
    for value in response.headers().get_all(header::SET_COOKIE) {
        let pair = value
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        if let Some(token) = pair.strip_prefix("certsvc_csrf=") {
            csrf = token.to_owned();
        }
        pairs.push(pair);
    }
    Cookies {
        header: pairs.join("; "),
        csrf,
    }
}

async fn login_now(app: &Router, account: &Account) -> Cookies {
    http_login(app, &account.email, &account.secret, now_secs()).await
}

/// The text between `start` and the next `<` (a marker in the templates).
fn marked(body: &str, start: &str) -> Option<String> {
    let at = body.find(start)? + start.len();
    let rest = &body[at..];
    Some(rest[..rest.find('<')?].to_owned())
}

fn hidden(body: &str, name: &str) -> Option<String> {
    let start = format!("name=\"{name}\" value=\"");
    let at = body.find(&start)? + start.len();
    let rest = &body[at..];
    Some(rest[..rest.find('"')?].to_owned())
}

// ---------------------------------------------------------------------------
// The RBAC matrix (every route x every role).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Operator,
    Admin,
    Approver,
    OtherAdmin,
    Anonymous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// This status (a 303 that is not the sign-in redirect is `Redirect`).
    Status(u16),
    /// 303 somewhere other than the sign-in page.
    Redirect,
    /// The session guard: 303 to /portal/login, 401 on /portal/api/.
    SignIn,
    /// Refused by the route's RBAC check (403 with the body `Forbidden`),
    /// told apart from a 403 the library answers after the check passed.
    Refused,
}

/// The expected answer of every route for every role, over the matrix
/// fixtures: a removed account as the target of account actions (so an
/// admitted action answers 409 `WrongState` without changing anything), an
/// invalid address for creations (422), a withdrawn request for decisions
/// (409; withdrawing it is refused 403 for anyone but its requester), a
/// wrong invite token (400) and a wrong current password (400).  The match
/// has no wildcard: a new `RouteId` without a row does not compile.
fn expect(route: RouteId, who: Who) -> Expect {
    use Expect::{Redirect, Refused, SignIn, Status};
    use RouteId as R;
    let tenant = |admitted: Expect, approver: Expect| match who {
        Who::Operator | Who::Admin => admitted,
        Who::Approver => approver,
        Who::OtherAdmin => Status(404),
        Who::Anonymous => SignIn,
    };
    let operators = |admitted: Expect| match who {
        Who::Operator => admitted,
        Who::Admin | Who::Approver | Who::OtherAdmin => Refused,
        Who::Anonymous => SignIn,
    };
    let public = |status: u16| Status(status);
    let signed_in = |status: u16| match who {
        Who::Anonymous => SignIn,
        _ => Status(status),
    };
    match route {
        R::Users | R::UserRequests | R::ApiUsers | R::ApiUserRequests => {
            tenant(Status(200), Status(200))
        }
        R::UsersCreate | R::ApiUsersCreate => tenant(Status(422), Refused),
        R::UserDisable
        | R::UserEnable
        | R::UserRemove
        | R::UserRole
        | R::UserReset
        | R::ApiUserDisable
        | R::ApiUserEnable
        | R::ApiUserRemove
        | R::ApiUserRole
        | R::ApiUserReset => tenant(Status(409), Refused),
        R::UserRequestApprove
        | R::UserRequestRefuse
        | R::ApiUserRequestApprove
        | R::ApiUserRequestRefuse => tenant(Status(409), Status(409)),
        // The admin filed it: 409 (no longer pending); the operator did
        // not: the library refuses (403); approvers never request (RBAC).
        R::UserRequestWithdraw | R::ApiUserRequestWithdraw => match who {
            Who::Admin => Status(409),
            Who::Operator => Status(403),
            Who::Approver => Refused,
            Who::OtherAdmin => Status(404),
            Who::Anonymous => SignIn,
        },
        R::BreakGlassAcknowledge => tenant(Redirect, Redirect),
        R::ApiBreakGlassAcknowledge => tenant(Status(200), Status(200)),
        R::Operators | R::ApiOperators => operators(Status(200)),
        R::OperatorsCreate | R::ApiOperatorsCreate => operators(Status(422)),
        R::OperatorDisable
        | R::OperatorEnable
        | R::OperatorRemove
        | R::OperatorReset
        | R::ApiOperatorDisable
        | R::ApiOperatorEnable
        | R::ApiOperatorRemove
        | R::ApiOperatorReset => operators(Status(409)),
        R::OperatorRequestApprove
        | R::OperatorRequestRefuse
        | R::OperatorRequestWithdraw
        | R::ApiOperatorRequestApprove
        | R::ApiOperatorRequestRefuse
        | R::ApiOperatorRequestWithdraw => operators(Status(409)),
        R::OperatorsBreakGlassAcknowledge => operators(Redirect),
        R::ApiOperatorsBreakGlassAcknowledge => operators(Status(200)),
        R::OperatorsAudit | R::OperatorsAuditCsv => operators(Status(200)),
        R::Invite => public(200),
        R::InviteSubmit => public(400),
        R::Account => signed_in(200),
        R::AccountSubmit => signed_in(400),
    }
}

/// Extra body fields of a route in the matrix.
fn matrix_fields(route: RouteId) -> Vec<(&'static str, &'static str)> {
    use RouteId as R;
    match route {
        R::UsersCreate | R::ApiUsersCreate => {
            vec![("email", "not-an-address"), ("role", "hospital_admin")]
        }
        R::OperatorsCreate | R::ApiOperatorsCreate => vec![("email", "not-an-address")],
        R::UserRole | R::ApiUserRole => vec![("role", "hospital_approver")],
        R::UserRequestRefuse
        | R::ApiUserRequestRefuse
        | R::OperatorRequestRefuse
        | R::ApiOperatorRequestRefuse => vec![("reason", "test-only matrix reason")],
        R::InviteSubmit => vec![("token", "not-a-token-test-only")],
        R::AccountSubmit => vec![
            ("action", "password"),
            ("current_password", "wrong-test-only-password"),
            ("totp", "000000"),
            ("new_password", "test-only-portal-password-2"),
        ],
        _ => Vec::new(),
    }
}

struct MatrixWorld {
    tenant: Uuid,
    tenant_target: Uuid,
    tenant_request: Uuid,
    operator_target: Uuid,
    system_request: Uuid,
    cookies: Vec<(Who, Option<Cookies>)>,
}

async fn matrix_world(pool: &PgPool, app: &Router) -> MatrixWorld {
    let base = now_secs() - 1500;
    let o1 = console_operator(pool, base).await;
    // A removed operator (invited, removed while one operator is active).
    let (operator_target, _) = users::create_user(
        pool,
        &Actor::Console,
        None,
        &email("gone-operator"),
        Role::Operator,
    )
    .await
    .unwrap();
    users::act(
        pool,
        &o1.actor(),
        None,
        Some(operator_target),
        UserAction::Remove,
    )
    .await
    .unwrap();
    let _o2 = console_operator(pool, base + 60).await;
    let system_request = requested(
        users::act(
            pool,
            &o1.actor(),
            None,
            None,
            UserAction::Create {
                email: email("operator3"),
                role: Role::Operator,
            },
        )
        .await
        .unwrap(),
    );
    users::withdraw_request(pool, &o1.actor(), system_request)
        .await
        .unwrap();

    let tenant_a = tenant(pool, "matrix-a").await;
    let scope = Some(TenantScope::new(tenant_a));
    let a1 = create(pool, &o1, tenant_a, Role::HospitalAdmin, base + 120).await;
    let p1 = create(pool, &a1, tenant_a, Role::HospitalApprover, base + 180).await;
    let (tenant_target, _) = users::create_user(
        pool,
        &a1.actor(),
        scope,
        &email("gone"),
        Role::HospitalApprover,
    )
    .await
    .unwrap();
    users::act(
        pool,
        &a1.actor(),
        scope,
        Some(tenant_target),
        UserAction::Remove,
    )
    .await
    .unwrap();
    let tenant_request = requested(
        users::act(
            pool,
            &a1.actor(),
            scope,
            Some(p1.id),
            UserAction::ChangeRole(Role::HospitalAdmin),
        )
        .await
        .unwrap(),
    );
    users::withdraw_request(pool, &a1.actor(), tenant_request)
        .await
        .unwrap();
    let tenant_b = tenant(pool, "matrix-b").await;
    let b1 = create(pool, &o1, tenant_b, Role::HospitalAdmin, base + 240).await;

    let cookies = vec![
        (Who::Operator, Some(login_now(app, &o1).await)),
        (Who::Admin, Some(login_now(app, &a1).await)),
        (Who::Approver, Some(login_now(app, &p1).await)),
        (Who::OtherAdmin, Some(login_now(app, &b1).await)),
        (Who::Anonymous, None),
    ];
    MatrixWorld {
        tenant: tenant_a,
        tenant_target,
        tenant_request,
        operator_target,
        system_request,
        cookies,
    }
}

fn concrete_path(world: &MatrixWorld, path: &str) -> String {
    let user = if path.starts_with("/portal/operators") || path.starts_with("/portal/api/operators")
    {
        world.operator_target
    } else {
        world.tenant_target
    };
    let request = if path.contains("/operators/") {
        world.system_request
    } else {
        world.tenant_request
    };
    path.replace("{tenant_id}", &world.tenant.to_string())
        .replace("{user_id}", &user.to_string())
        .replace("{request_id}", &request.to_string())
}

#[tokio::test]
async fn rbac_matrix() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let world = matrix_world(&pool, &app).await;
            let mut mismatches = Vec::new();
            for route in ROUTES {
                let path = concrete_path(&world, route.path);
                let api = route.path.starts_with("/portal/api/");
                for (who, cookies) in &world.cookies {
                    let response = match route.method {
                        Method::Get => get(&app, &path, cookies.as_ref()).await,
                        Method::Post => {
                            let mut fields = matrix_fields(route.id);
                            if let Some(cookies) = cookies {
                                fields.push(("csrf_token", cookies.csrf.as_str()));
                            }
                            let body = if api { json(&fields) } else { form(&fields) };
                            send(&app, "POST", &path, cookies.as_ref(), body, None).await
                        }
                    };
                    let status = response.status().as_u16();
                    let target = location(&response);
                    let body = text(response).await;
                    let actual = match status {
                        303 if target == "/portal/login" => Expect::SignIn,
                        401 if api => Expect::SignIn,
                        303 => Expect::Redirect,
                        403 if body == "Forbidden" => Expect::Refused,
                        other => Expect::Status(other),
                    };
                    let expected = expect(route.id, *who);
                    if actual != expected {
                        mismatches.push(format!(
                            "{:?} {} as {who:?}: expected {expected:?}, got {actual:?} ({}) {}",
                            route.method,
                            route.path,
                            target,
                            body.chars().take(160).collect::<String>()
                        ));
                    }
                }
            }
            assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
            Ok(())
        })
        .await
}

/// Every route of the module is in ROUTES exactly once (the router is built
/// from the same table, so a route outside it does not exist).
#[test]
fn route_table_is_unique_and_has_no_break_glass_reset() {
    let mut seen = std::collections::BTreeSet::new();
    for route in ROUTES {
        assert!(
            seen.insert((format!("{:?}", route.method), route.path)),
            "duplicate {:?} {}",
            route.method,
            route.path
        );
        assert!(
            !route.path.contains("reset") || route.path.ends_with("/reset"),
            "{}",
            route.path
        );
        assert!(
            !route.path.contains("break-glass") || route.path.ends_with("/acknowledge"),
            "break-glass is console-only: {}",
            route.path
        );
    }
}

/// The console's powers (Actor::Console, break-glass) are not reachable from
/// any HTTP handler: only src/cli.rs constructs them.
#[test]
fn console_powers_stay_in_the_cli() {
    let root = env!("CARGO_MANIFEST_DIR");
    for file in [
        "src/users_portal.rs",
        "src/portal.rs",
        "src/board_api.rs",
        "src/lib.rs",
    ] {
        let source = std::fs::read_to_string(format!("{root}/{file}")).unwrap();
        for forbidden in ["Actor::Console", "break_glass_reset"] {
            assert!(!source.contains(forbidden), "{file} mentions {forbidden}");
        }
    }
    let cli = std::fs::read_to_string(format!("{root}/src/cli.rs")).unwrap();
    assert!(cli.contains("Actor::Console") && cli.contains("break_glass_reset"));
}

#[tokio::test]
async fn posts_without_csrf_are_refused() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let world = matrix_world(&pool, &app).await;
            let cookies_of = |who: Who| {
                world
                    .cookies
                    .iter()
                    .find(|(w, _)| *w == who)
                    .and_then(|(_, c)| c.clone())
                    .unwrap()
            };
            let mut refused = 0;
            for route in ROUTES.iter().filter(|r| r.method == Method::Post) {
                // The public invite form is like the sign-in form: no session,
                // nothing a forged request could do for the victim.
                if route.id == RouteId::InviteSubmit {
                    continue;
                }
                let who = if route.path.contains("operators") {
                    Who::Operator
                } else {
                    Who::Admin
                };
                let cookies = cookies_of(who);
                let path = concrete_path(&world, route.path);
                let fields = matrix_fields(route.id);
                let api = route.path.starts_with("/portal/api/");
                for csrf in [None, Some("forged-test-only")] {
                    let mut fields = fields.clone();
                    if let Some(csrf) = csrf {
                        fields.push(("csrf_token", csrf));
                    }
                    let body = if api { json(&fields) } else { form(&fields) };
                    let response = send(&app, "POST", &path, Some(&cookies), body, None).await;
                    assert_eq!(
                        response.status(),
                        StatusCode::FORBIDDEN,
                        "{} without a valid CSRF token",
                        route.path
                    );
                    assert_eq!(
                        text(response).await,
                        "CSRF validation failed",
                        "{}",
                        route.path
                    );
                    refused += 1;
                }
            }
            assert!(refused >= 2 * 20, "{refused}");
            Ok(())
        })
        .await
}

// ---------------------------------------------------------------------------
// Flows.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_invite_flow_over_http() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let o1 = console_operator(&pool, now_secs() - 900).await;
            let operator = login_now(&app, &o1).await;
            let tenant_id = tenant(&pool, "invite-flow").await;
            let address = email("first-admin");
            let response = post(
                &app,
                &format!("/portal/tenants/{tenant_id}/users"),
                &operator,
                &[("email", &address), ("role", "hospital_admin")],
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let token = marked(&text(response).await, "<code id=\"invite-token\">").unwrap();
            assert_eq!(token.len(), 43);

            // GET with a token in the query string: ignored, never echoed.
            let page = get(&app, &format!("/portal/invite?token={token}"), None).await;
            assert_eq!(page.status(), StatusCode::OK);
            assert!(!text(page).await.contains(&token));

            let peer = Some("198.51.100.20");
            let step1 = send(
                &app,
                "POST",
                "/portal/invite",
                None,
                form(&[("token", &token)]),
                peer,
            )
            .await;
            assert_eq!(step1.status(), StatusCode::OK);
            assert_eq!(step1.headers()["cache-control"], "no-store");
            assert_eq!(step1.headers()["pragma"], "no-cache");
            let body = text(step1).await;
            let secret = marked(&body, "<code id=\"totp-secret\">").unwrap();
            assert!(auth::valid_totp_secret(&secret));
            assert!(body.contains("otpauth://totp/"));
            let handle = hidden(&body, "enrolment").unwrap();
            // The secret itself is never a form field: the server holds it.
            assert!(hidden(&body, "totp_secret").is_none());

            // A wrong code keeps the token usable and the same secret.
            let wrong = send(
                &app,
                "POST",
                "/portal/invite",
                None,
                form(&[
                    ("token", &token),
                    ("enrolment", &handle),
                    ("password", PASSWORD),
                    ("totp", "000000"),
                ]),
                peer,
            )
            .await;
            assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
            let body = text(wrong).await;
            assert_eq!(marked(&body, "<code id=\"totp-secret\">").unwrap(), secret);
            let handle_again = hidden(&body, "enrolment").unwrap();
            assert_ne!(handle_again, handle, "a handle is single-use");

            let now = now_secs();
            let done = send(
                &app,
                "POST",
                "/portal/invite",
                None,
                form(&[
                    ("token", &token),
                    ("enrolment", &handle_again),
                    ("password", PASSWORD),
                    ("totp", &code(&secret, now)),
                ]),
                peer,
            )
            .await;
            assert_eq!(done.status(), StatusCode::OK);
            assert!(text(done).await.contains("id=\"enrolled\""));
            // Sign-in works (the confirmation step is spent: next step).
            let admin = http_login(&app, &address, &secret, now + 30).await;
            let dashboard = get(
                &app,
                &format!("/portal/tenants/{tenant_id}/dashboard"),
                Some(&admin),
            )
            .await;
            assert_eq!(dashboard.status(), StatusCode::OK);
            // The token is spent.
            let again = send(
                &app,
                "POST",
                "/portal/invite",
                None,
                form(&[("token", &token)]),
                peer,
            )
            .await;
            assert_eq!(again.status(), StatusCode::BAD_REQUEST);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn token_response_is_no_store_and_shown_once() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "token-once").await;
            let a1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let admin = login_now(&app, &a1).await;
            let users_page = format!("/portal/tenants/{tenant_id}/users");
            let address = email("approver");
            let response = post(
                &app,
                &users_page,
                &admin,
                &[("email", &address), ("role", "hospital_approver")],
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "rendered from the POST");
            assert_eq!(response.headers()["cache-control"], "no-store");
            assert_eq!(response.headers()["pragma"], "no-cache");
            assert!(response.headers().get(header::LOCATION).is_none());
            let set_cookies = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .count();
            assert_eq!(set_cookies, 0, "no flash cookie");
            let token = marked(&text(response).await, "<code id=\"invite-token\">").unwrap();
            let reload = text(get(&app, &users_page, Some(&admin)).await).await;
            assert!(reload.contains(&address), "the new account is listed");
            assert!(!reload.contains(&token), "the token is shown once");
            assert!(!reload.contains("id=\"invite-token\""));

            // The JSON twin returns it once in the body too.
            let api = send(
                &app,
                "POST",
                &format!("/portal/api/tenants/{tenant_id}/users"),
                Some(&admin),
                json(&[
                    ("csrf_token", &admin.csrf),
                    ("email", &email("approver2")),
                    ("role", "hospital_approver"),
                ]),
                None,
            )
            .await;
            assert_eq!(api.status(), StatusCode::OK);
            assert_eq!(api.headers()["pragma"], "no-cache");
            let value: serde_json::Value = serde_json::from_str(&text(api).await)?;
            let api_token = value["invite_token"].as_str().unwrap().to_owned();
            assert_eq!(api_token.len(), 43);
            let listed = text(
                get(
                    &app,
                    &format!("/portal/api/tenants/{tenant_id}/users"),
                    Some(&admin),
                )
                .await,
            )
            .await;
            assert!(!listed.contains(&api_token));
            // Neither token reaches the audit.
            let details: Vec<String> = sqlx::query_scalar("SELECT details::text FROM audit")
                .fetch_all(&pool)
                .await?;
            for row in details {
                assert!(!row.contains(&token) && !row.contains(&api_token));
                assert!(!row.contains(&address), "ids only");
            }
            // EmailTaken answers generically.
            let taken = post(
                &app,
                &users_page,
                &admin,
                &[("email", &o1.email), ("role", "hospital_approver")],
            )
            .await;
            assert_eq!(taken.status(), StatusCode::CONFLICT);
            let body = text(taken).await;
            assert!(body.contains("This address cannot be used."), "{body}");
            assert!(!body.contains(&o1.email));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn invite_page_is_throttled() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let attacker = Some("203.0.113.9");
            let mut limited_after = None;
            for attempt in 0..40 {
                let response = send(
                    &app,
                    "POST",
                    "/portal/invite",
                    None,
                    form(&[("token", &format!("wrong-token-test-only-{attempt}"))]),
                    attacker,
                )
                .await;
                match response.status() {
                    StatusCode::BAD_REQUEST => {}
                    StatusCode::TOO_MANY_REQUESTS => {
                        limited_after = Some(attempt);
                        break;
                    }
                    other => panic!("attempt {attempt}: {other}"),
                }
            }
            assert_eq!(limited_after, Some(30), "the sign-in source limit (30)");
            let page = send(&app, "GET", "/portal/invite", None, None, attacker).await;
            assert_eq!(page.status(), StatusCode::TOO_MANY_REQUESTS);
            // The same source budget as sign-in: that source cannot sign in.
            let login = send(
                &app,
                "POST",
                "/portal/login",
                None,
                form(&[
                    ("email", "x@test-only.example"),
                    ("password", "x"),
                    ("totp", "000000"),
                ]),
                attacker,
            )
            .await;
            assert_eq!(login.status(), StatusCode::TOO_MANY_REQUESTS);
            // Another source is not affected.
            let other = send(
                &app,
                "POST",
                "/portal/invite",
                None,
                form(&[("token", "wrong-token-test-only")]),
                Some("203.0.113.10"),
            )
            .await;
            assert_eq!(other.status(), StatusCode::BAD_REQUEST);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn account_self_service_is_throttled_and_works() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let cookies = login_now(&app, &o1).await;
            let peer = Some("192.0.2.44");
            // TOTP re-enrolment: start (the server makes and holds the secret).
            let start = send(
                &app,
                "POST",
                "/portal/account",
                Some(&cookies),
                form(&[("csrf_token", &cookies.csrf), ("action", "totp_start")]),
                peer,
            )
            .await;
            assert_eq!(start.status(), StatusCode::OK);
            assert_eq!(start.headers()["pragma"], "no-cache");
            let body = text(start).await;
            let secret = marked(&body, "<code id=\"totp-secret\">").unwrap();
            let handle = hidden(&body, "enrolment").unwrap();
            // A handle bound to this session is useless from another one
            // (signing in again replaces the first session).
            let other_session = http_login(&app, &o1.email, &o1.secret, now_secs() + 30).await;
            let stolen = send(
                &app,
                "POST",
                "/portal/account",
                Some(&other_session),
                form(&[
                    ("csrf_token", &other_session.csrf),
                    ("action", "totp_confirm"),
                    ("enrolment", &handle),
                    ("current_password", PASSWORD),
                    ("totp", "000000"),
                    ("new_totp", &code(&secret, now_secs())),
                ]),
                peer,
            )
            .await;
            assert_eq!(stolen.status(), StatusCode::BAD_REQUEST);
            let stored: String = sqlx::query_scalar("SELECT totp_secret FROM users WHERE id = $1")
                .bind(o1.id)
                .fetch_one(&pool)
                .await?;
            assert_eq!(stored, o1.secret, "unchanged");

            // Wrong current passwords count against the source limit.
            let cookies = other_session;
            let mut limited = None;
            for attempt in 0..40 {
                let response = send(
                    &app,
                    "POST",
                    "/portal/account",
                    Some(&cookies),
                    form(&[
                        ("csrf_token", &cookies.csrf),
                        ("action", "password"),
                        ("current_password", "wrong-test-only-password"),
                        ("totp", "000000"),
                        ("new_password", "test-only-portal-password-2"),
                    ]),
                    peer,
                )
                .await;
                if response.status() == StatusCode::TOO_MANY_REQUESTS {
                    limited = Some(attempt);
                    break;
                }
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            }
            // One failure (the stolen handle) came first.
            assert_eq!(limited, Some(29));
            Ok(())
        })
        .await
}

/// Self-service through the pages: a password change and an authenticator
/// replacement (server-made secret, confirmed by a code of each app).
#[tokio::test]
async fn account_changes_password_and_authenticator() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let o2 = console_operator(&pool, base + 60).await;
            let now = now_secs();

            let before: String =
                sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
                    .bind(o1.id)
                    .fetch_one(&pool)
                    .await?;
            let first = http_login(&app, &o1.email, &o1.secret, now).await;
            let changed = post(
                &app,
                "/portal/account",
                &first,
                &[
                    ("action", "password"),
                    ("current_password", PASSWORD),
                    ("totp", &code(&o1.secret, now + 30)),
                    ("new_password", "test-only-portal-password-2"),
                ],
            )
            .await;
            assert_eq!(changed.status(), StatusCode::OK);
            assert!(text(changed).await.contains("Password changed"));
            let stored: String =
                sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
                    .bind(o1.id)
                    .fetch_one(&pool)
                    .await?;
            assert_ne!(stored, before, "the password hash changed");

            let second = http_login(&app, &o2.email, &o2.secret, now).await;
            let start = post(
                &app,
                "/portal/account",
                &second,
                &[("action", "totp_start")],
            )
            .await;
            let body = text(start).await;
            let secret = marked(&body, "<code id=\"totp-secret\">").unwrap();
            let handle = hidden(&body, "enrolment").unwrap();
            let replaced = post(
                &app,
                "/portal/account",
                &second,
                &[
                    ("action", "totp_confirm"),
                    ("enrolment", &handle),
                    ("current_password", PASSWORD),
                    ("totp", &code(&o2.secret, now + 30)),
                    ("new_totp", &code(&secret, now)),
                ],
            )
            .await;
            assert_eq!(replaced.status(), StatusCode::OK);
            assert!(text(replaced).await.contains("Authenticator changed"));
            let stored: String = sqlx::query_scalar("SELECT totp_secret FROM users WHERE id = $1")
                .bind(o2.id)
                .fetch_one(&pool)
                .await?;
            assert_eq!(stored, secret);
            // The handle is spent.
            let again = post(
                &app,
                "/portal/account",
                &second,
                &[("action", "totp_confirm"), ("enrolment", &handle)],
            )
            .await;
            assert_eq!(again.status(), StatusCode::BAD_REQUEST);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn disabled_user_session_dies_mid_session() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "disable").await;
            let a1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let p1 = create(&pool, &a1, tenant_id, Role::HospitalApprover, base + 120).await;
            let admin = login_now(&app, &a1).await;
            let approver = login_now(&app, &p1).await;
            let queue = format!("/portal/tenants/{tenant_id}/user-requests");
            assert_eq!(get(&app, &queue, Some(&approver)).await.status(), 200);
            let response = post(
                &app,
                &format!("/portal/tenants/{tenant_id}/users/{}/disable", p1.id),
                &admin,
                &[],
            )
            .await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            let next = get(&app, &queue, Some(&approver)).await;
            assert_eq!(next.status(), StatusCode::SEE_OTHER);
            assert_eq!(location(&next), "/portal/login");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn banner_shows_until_acknowledged() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let app = app(&pool);
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "banner").await;
            let a1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let p1 = create(&pool, &a1, tenant_id, Role::HospitalApprover, base + 120).await;
            let admin = login_now(&app, &a1).await;
            let operator = login_now(&app, &o1).await;
            let dashboard = format!("/portal/tenants/{tenant_id}/dashboard");
            let banner = "id=\"break-glass-banner\"";
            assert!(!text(get(&app, &dashboard, Some(&admin)).await)
                .await
                .contains(banner));

            // The console resets the approver (break-glass).
            users::break_glass_reset(&pool, &p1.email).await?;
            assert!(text(get(&app, &dashboard, Some(&admin)).await)
                .await
                .contains(banner));
            let users_page = format!("/portal/tenants/{tenant_id}/users");
            assert!(text(get(&app, &users_page, Some(&admin)).await)
                .await
                .contains(banner));
            // The operator page sums markers across tenants.
            let operators = text(get(&app, "/portal/operators", Some(&operator)).await).await;
            assert!(operators.contains(banner), "{operators}");
            assert!(operators.contains("id=\"break-glass-total\">1<"));

            let ack = post(
                &app,
                &format!("/portal/tenants/{tenant_id}/break-glass/acknowledge"),
                &admin,
                &[],
            )
            .await;
            assert_eq!(ack.status(), StatusCode::SEE_OTHER);
            assert!(!text(get(&app, &dashboard, Some(&admin)).await)
                .await
                .contains(banner));
            let operators = text(get(&app, "/portal/operators", Some(&operator)).await).await;
            assert!(!operators.contains(banner));
            assert_eq!(users::pending_break_glass(&pool, tenant_id).await?, 0);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn approver_can_approve_reset_but_not_request_one() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 1200;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "reset").await;
            let a1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let p1 = create(&pool, &a1, tenant_id, Role::HospitalApprover, base + 120).await;
            let app = app(&pool);
            let users_page = format!("/portal/tenants/{tenant_id}/users");
            let queue = format!("/portal/tenants/{tenant_id}/user-requests");

            // Only H1 and the approvers H1 created: no independent pair yet.
            let admin = login_now(&app, &a1).await;
            let notice = "id=\"onboarding-notice\"";
            assert!(text(get(&app, &users_page, Some(&admin)).await)
                .await
                .contains(notice));
            assert!(!users::tenant_has_independent_pair(&pool, TenantScope::new(tenant_id)).await?);

            // The recipe: H1 requests a second admin, an operator approves.
            let a2 = second_admin(&pool, &a1, &o1, tenant_id, base + 180).await;
            assert!(users::tenant_has_independent_pair(&pool, TenantScope::new(tenant_id)).await?);
            assert!(!text(get(&app, &users_page, Some(&admin)).await)
                .await
                .contains(notice));
            let q1 = create(&pool, &a2, tenant_id, Role::HospitalApprover, base + 240).await;

            // A1 requests a reset of P1 (enrolled: two-person).
            let reset = post(&app, &format!("{users_page}/{}/reset", p1.id), &admin, &[]).await;
            assert_eq!(reset.status(), StatusCode::SEE_OTHER);
            let request_id: Uuid = sqlx::query_scalar(
                "SELECT id FROM user_requests WHERE target_user = $1 AND status = 'pending'",
            )
            .bind(p1.id)
            .fetch_one(&pool)
            .await?;

            // A2's own request (a reset of Q1) is listed for P1 as not
            // approvable?  No: P1 is independent of A2.  A1's next request is
            // not P1's to approve (A1 enrolled P1): marked, and refused with
            // the specific message.
            let other = requested(
                users::act(
                    &pool,
                    &a1.actor(),
                    Some(TenantScope::new(tenant_id)),
                    None,
                    UserAction::Create {
                        email: email("admin3"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let p1_cookies = login_now(&app, &p1).await;
            let p1_queue = text(get(&app, &queue, Some(&p1_cookies)).await).await;
            assert!(
                !p1_queue.contains(&format!("{queue}/{other}/approve")),
                "no approve button that will fail"
            );
            assert!(p1_queue.contains("class=\"not-approvable\""));
            let refused = post(&app, &format!("{queue}/{other}/approve"), &p1_cookies, &[]).await;
            assert_eq!(refused.status(), StatusCode::FORBIDDEN);
            assert_eq!(text(refused).await, NOT_INDEPENDENT);

            // Q1 (enrolled by A2) approves A1's reset and receives the token.
            let q1_cookies = login_now(&app, &q1).await;
            let q1_queue = text(get(&app, &queue, Some(&q1_cookies)).await).await;
            assert!(q1_queue.contains(&format!("{queue}/{request_id}/approve")));
            let approved = post(
                &app,
                &format!("{queue}/{request_id}/approve"),
                &q1_cookies,
                &[],
            )
            .await;
            assert_eq!(approved.status(), StatusCode::OK);
            assert_eq!(approved.headers()["pragma"], "no-cache");
            let token = marked(&text(approved).await, "<code id=\"invite-token\">").unwrap();
            assert_eq!(token.len(), 43);
            let state: String = sqlx::query_scalar("SELECT state FROM users WHERE id = $1")
                .bind(p1.id)
                .fetch_one(&owner)
                .await?;
            assert_eq!(state, "invited");

            // But an approver cannot request a reset.
            let own = post(
                &app,
                &format!("{users_page}/{}/reset", a2.id),
                &q1_cookies,
                &[],
            )
            .await;
            assert_eq!(own.status(), StatusCode::FORBIDDEN);
            let pending: i64 =
                sqlx::query_scalar("SELECT count(*) FROM user_requests WHERE target_user = $1")
                    .bind(a2.id)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(pending, 0);
            Ok(())
        })
        .await
}

/// The specific refusal on the existing certificate and policy approve
/// routes (inviter relationship): before any OpenBao call.
#[tokio::test]
async fn existing_approve_routes_name_the_independence_rule() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "routes").await;
            let a1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let p1 = create(&pool, &a1, tenant_id, Role::HospitalApprover, base + 120).await;
            let client = certsvc::openbao::OpenBaoClient::new(
                "http://127.0.0.1:9",
                "certsvc-unused-test-only",
                Environment::Test,
            )?;
            let app = certsvc::app_with_openbao(pool.clone(), Environment::Test, client);
            let certificate_request = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO requests (id, tenant_id, requested_by, request_kind, \
                     certificate_kind, csr_der) \
                 VALUES ($1, $2, $3, 'issue', 'workstation', $4)",
            )
            .bind(certificate_request)
            .bind(tenant_id)
            .bind(a1.id)
            .bind([0x30_u8, 0x00])
            .execute(&owner)
            .await?;
            let policy_request: Uuid = sqlx::query_scalar(
                "INSERT INTO policy_requests (tenant_id, requested_by, base_policy, \
                     proposed_policy, weakened_fields) \
                 VALUES ($1, $2, '{}', '{}', ARRAY['approval_mode']) RETURNING id",
            )
            .bind(tenant_id)
            .bind(a1.id)
            .fetch_one(&owner)
            .await?;
            let approver = login_now(&app, &p1).await;
            let requests = text(
                get(
                    &app,
                    &format!("/portal/tenants/{tenant_id}/requests"),
                    Some(&approver),
                )
                .await,
            )
            .await;
            assert!(
                !requests.contains(&format!("requests/{certificate_request}/approve")),
                "marked instead of an approve button"
            );
            assert!(requests.contains("class=\"not-approvable\""));
            let policy = text(
                get(
                    &app,
                    &format!("/portal/tenants/{tenant_id}/policy"),
                    Some(&approver),
                )
                .await,
            )
            .await;
            assert!(!policy.contains(&format!("requests/{policy_request}/approve")));
            assert!(policy.contains("class=\"not-approvable\""));
            for path in [
                format!("/portal/tenants/{tenant_id}/requests/{certificate_request}/approve"),
                format!("/portal/tenants/{tenant_id}/policy/requests/{policy_request}/approve"),
            ] {
                let response = post(&app, &path, &approver, &[]).await;
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
                assert_eq!(text(response).await, NOT_INDEPENDENT, "{path}");
            }
            let json = send(
                &app,
                "POST",
                &format!("/portal/api/tenants/{tenant_id}/requests/{certificate_request}/approve"),
                Some(&approver),
                json(&[("csrf_token", &approver.csrf)]),
                None,
            )
            .await;
            assert_eq!(json.status(), StatusCode::FORBIDDEN);
            assert_eq!(text(json).await, NOT_INDEPENDENT);
            // The library variants are distinct from a plain Forbidden.
            let request = requested(
                users::act(
                    &pool,
                    &a1.actor(),
                    Some(TenantScope::new(tenant_id)),
                    None,
                    UserAction::Create {
                        email: email("admin2"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let by_p1 = users::decide_request(&pool, &p1.actor(), request, Decision::Approve).await;
            assert_eq!(by_p1.err(), Some(UserError::NotIndependent));
            Ok(())
        })
        .await
}

/// Operator sessions act as operators, never as the console: creating an
/// operator from the portal with two active operators files a request.
#[tokio::test]
async fn operator_portal_is_not_the_console() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 900;
            let o1 = console_operator(&pool, base).await;
            let o2 = console_operator(&pool, base + 60).await;
            let app = app(&pool);
            let operator = login_now(&app, &o1).await;
            let response = post(
                &app,
                "/portal/operators",
                &operator,
                &[("email", &email("operator3"))],
            )
            .await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert_eq!(location(&response), "/portal/operators");
            let pending: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM user_requests WHERE tenant_id = $1 AND status = 'pending'",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            assert_eq!(pending, 1);
            let overrides: i64 = sqlx::query_scalar("SELECT count(*) FROM break_glass_events")
                .fetch_one(&pool)
                .await?;
            assert_eq!(overrides, 0, "no console override from the portal");
            // O2 approves on the operators page and receives the token.
            let second = login_now(&app, &o2).await;
            let page = text(get(&app, "/portal/operators", Some(&second)).await).await;
            let request: Uuid = sqlx::query_scalar(
                "SELECT id FROM user_requests WHERE tenant_id = $1 AND status = 'pending'",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            let approve = format!("/portal/operators/user-requests/{request}/approve");
            assert!(page.contains(&approve));
            let approved = post(&app, &approve, &second, &[]).await;
            assert_eq!(approved.status(), StatusCode::OK);
            assert!(marked(&text(approved).await, "<code id=\"invite-token\">").is_some());
            // The system tenant is not a tenant route.
            let system = get(
                &app,
                &format!("/portal/tenants/{SYSTEM_TENANT}/users"),
                Some(&operator),
            )
            .await;
            assert_eq!(system.status(), StatusCode::NOT_FOUND);
            Ok(())
        })
        .await
}

// ---------------------------------------------------------------------------
// CLI.
// ---------------------------------------------------------------------------

fn arguments(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn cli_parses_user_commands() {
    let address = "op@test-only.example";
    let table: [(&[&str], Result<Command, ()>); 9] = [
        (
            &["user", "create-operator", address],
            Ok(Command::User(UserCommand::CreateOperator(
                address.to_owned(),
            ))),
        ),
        (
            &["user", "reset", address, "--break-glass"],
            Ok(Command::User(UserCommand::BreakGlassReset(
                address.to_owned(),
            ))),
        ),
        (&["user", "list"], Ok(Command::User(UserCommand::List))),
        (&["user", "reset", address], Err(())),
        (&["user", "reset", "--break-glass", address], Err(())),
        (&["user", "create-operator"], Err(())),
        (&["user", "list", "--all"], Err(())),
        (&["user"], Err(())),
        (&["user", "delete", address], Err(())),
    ];
    for (input, expected) in table {
        let parsed = cli::parse(&arguments(input));
        match expected {
            Ok(command) => assert_eq!(parsed, Ok(command), "{input:?}"),
            Err(()) => {
                let error = parsed.expect_err("refused");
                assert_eq!(error, cli::USAGE, "{input:?}");
                assert!(!error.contains(address), "never echoes arguments");
            }
        }
    }
    assert!(cli::USAGE.contains("user create-operator <email>"));
    assert!(cli::USAGE.contains("user reset <email> --break-glass"));
    assert!(cli::USAGE.contains("user list"));
    // Debug never prints the address.
    let debug = format!("{:?}", UserCommand::CreateOperator(address.to_owned()));
    assert!(!debug.contains(address), "{debug}");
}

#[tokio::test]
async fn cli_user_commands() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let first = email("cli-op1");
            let mut out = Vec::new();
            cli::run_user(&pool, &UserCommand::CreateOperator(first.clone()), &mut out).await?;
            let printed = String::from_utf8(out)?;
            let token = printed
                .lines()
                .find_map(|line| line.strip_prefix("invite token: "))
                .expect("token printed once")
                .to_owned();
            assert_eq!(printed.matches(&token).count(), 1);
            assert!(!printed.contains("override"), "{printed}");
            let base = now_secs() - 900;
            enrol(&pool, &first, &token, base).await;
            // A second operator, still single (one active).
            let second = email("cli-op2");
            let mut out = Vec::new();
            cli::run_user(&pool, &UserCommand::CreateOperator(second.clone()), &mut out).await?;
            let printed = String::from_utf8(out)?;
            let token2 = printed
                .lines()
                .find_map(|line| line.strip_prefix("invite token: "))
                .unwrap()
                .to_owned();
            enrol(&pool, &second, &token2, base + 60).await;
            // A third with two active operators: the audited console override.
            let mut out = Vec::new();
            cli::run_user(&pool, &UserCommand::CreateOperator(email("cli-op3")), &mut out)
                .await?;
            let printed = String::from_utf8(out)?;
            assert!(
                printed.lines().any(|line| line.starts_with("notice: ") && line.contains("override")),
                "{printed}"
            );
            let overrides: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = 'user_console_override'",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            assert_eq!(overrides, 1);

            // Break-glass reset prints a token and records the marker.
            let mut out = Vec::new();
            cli::run_user(&pool, &UserCommand::BreakGlassReset(first.clone()), &mut out).await?;
            let printed = String::from_utf8(out)?;
            assert!(printed.lines().any(|line| line.starts_with("invite token: ")));
            assert!(printed.contains("break-glass"));
            assert_eq!(users::pending_break_glass(&pool, SYSTEM_TENANT).await?, 2);

            // The list: ids, roles, states, tenant ids, addresses.
            let tenant_id = tenant(&pool, "cli").await;
            let mut out = Vec::new();
            cli::run_user(&pool, &UserCommand::List, &mut out).await?;
            let printed = String::from_utf8(out)?;
            assert!(printed.contains(&first) && printed.contains(&second));
            assert!(printed.contains("operator") && printed.contains("invited"));
            assert!(!printed.contains(&token));
            let _ = tenant_id;
            Ok(())
        })
        .await
}

/// Final review I-1 on the portal: a request about an account the viewer
/// is related to offers neither approve nor refuse, and both POSTs (HTML
/// and JSON) answer the not-independent message; the request stays pending.
#[tokio::test]
async fn related_to_the_target_cannot_decide_over_http() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "veto").await;
            let h1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let h2 = second_admin(&pool, &h1, &o1, tenant_id, base + 120).await;
            let p = create(&pool, &h1, tenant_id, Role::HospitalApprover, base + 180).await;
            let disable = requested(
                users::act(
                    &pool,
                    &h2.actor(),
                    Some(TenantScope::new(tenant_id)),
                    Some(h1.id),
                    UserAction::Disable,
                )
                .await?,
            );
            let app = app(&pool);
            let queue = format!("/portal/tenants/{tenant_id}/user-requests");
            let cookies = login_now(&app, &p).await;
            let page = text(get(&app, &queue, Some(&cookies)).await).await;
            assert!(
                !page.contains(&format!("{queue}/{disable}/approve")),
                "no approve"
            );
            assert!(
                !page.contains(&format!("{queue}/{disable}/refuse")),
                "no refuse"
            );
            assert!(page.contains("Not yours to decide"));
            for verdict in ["approve", "refuse"] {
                let html = post(
                    &app,
                    &format!("{queue}/{disable}/{verdict}"),
                    &cookies,
                    &[("reason", "test-only veto")],
                )
                .await;
                assert_eq!(html.status(), StatusCode::FORBIDDEN, "{verdict}");
                assert_eq!(text(html).await, NOT_INDEPENDENT, "{verdict}");
                let api = send(
                    &app,
                    "POST",
                    &format!("/portal/api/tenants/{tenant_id}/user-requests/{disable}/{verdict}"),
                    Some(&cookies),
                    json(&[("csrf_token", &cookies.csrf), ("reason", "test-only veto")]),
                    None,
                )
                .await;
                assert_eq!(api.status(), StatusCode::FORBIDDEN, "{verdict}");
                assert_eq!(text(api).await, NOT_INDEPENDENT, "{verdict}");
            }
            let status: String =
                sqlx::query_scalar("SELECT status FROM user_requests WHERE id = $1")
                    .bind(disable)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(status, "pending");
            // The operator's view of the same request offers both.
            let operator = login_now(&app, &o1).await;
            let page = text(get(&app, &queue, Some(&operator)).await).await;
            assert!(page.contains(&format!("{queue}/{disable}/approve")));
            assert!(page.contains(&format!("{queue}/{disable}/refuse")));
            Ok(())
        })
        .await
}

/// Final review I-3: operators read and export the system chain on the
/// portal (verified on view, CSV with chain head, the export audited);
/// hospital roles are refused (RBAC matrix) and the console verbs print one
/// line.
#[tokio::test]
async fn system_audit_chain_is_readable_by_operators_and_the_console() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let o1 = console_operator(&pool, base).await;
            let tenant_id = tenant(&pool, "sysaudit").await;
            let h1 = create(&pool, &o1, tenant_id, Role::HospitalAdmin, base + 60).await;
            let app = app(&pool);
            let operator = login_now(&app, &o1).await;
            let page = text(get(&app, "/portal/operators/audit", Some(&operator)).await).await;
            assert!(
                page.contains("id=\"system-chain-verdict\">Verified"),
                "{page}"
            );
            assert!(page.contains("user_invited"), "operator creation is listed");
            let table = &page[page.find("<table>").unwrap()..];
            assert!(!table.contains(&o1.email), "ids only, as stored");
            assert!(table.contains(&format!("user:{}", o1.id)) || table.contains("console"));
            let csv = get(&app, "/portal/operators/audit.csv", Some(&operator)).await;
            assert_eq!(csv.status(), StatusCode::OK);
            assert_eq!(
                csv.headers()[header::CONTENT_TYPE],
                "text/csv; charset=utf-8"
            );
            let csv = text(csv).await;
            assert!(
                csv.lines().last().unwrap().contains("\"verified\""),
                "{csv}"
            );
            assert!(
                csv.contains("\"audit_exported\""),
                "the export is in the export"
            );
            let admin = login_now(&app, &h1).await;
            for path in ["/portal/operators/audit", "/portal/operators/audit.csv"] {
                let refused = get(&app, path, Some(&admin)).await;
                assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{path}");
            }

            // The console.
            let mut out = Vec::new();
            cli::run_audit(&pool, &AuditCommand::VerifySystem, &mut out).await?;
            let printed = String::from_utf8(out)?;
            let line = printed.trim_end();
            assert_eq!(printed.lines().count(), 1, "{printed}");
            let rest = line
                .strip_prefix("audit: system chain ok rows=")
                .expect("ok line");
            let (rows, head) = rest.split_once(" head=").unwrap();
            assert!(rows.parse::<i64>()? >= 2, "{line}");
            assert_eq!(head.len(), 64);
            let directory =
                std::env::temp_dir().join(format!("certsvc-{}", Uuid::new_v4().simple()));
            std::fs::create_dir(&directory)?;
            let file = directory.join("system.csv");
            let path = file.to_string_lossy().into_owned();
            let mut out = Vec::new();
            cli::run_audit(&pool, &AuditCommand::ExportSystem(path.clone()), &mut out).await?;
            let exported = std::fs::read_to_string(&file)?;
            assert!(exported.starts_with("\"record_type\""), "{exported}");
            assert!(exported.lines().last().unwrap().contains("\"verified\""));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&file)?.permissions().mode() & 0o777,
                    0o600
                );
            }
            assert!(String::from_utf8(out)?.starts_with("audit: system chain ok rows="));
            // Never overwrites.
            let again =
                cli::run_audit(&pool, &AuditCommand::ExportSystem(path), &mut Vec::new()).await;
            assert!(again.is_err());
            std::fs::remove_dir_all(&directory)?;
            let exports: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = 'audit_exported'",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                exports, 2,
                "portal once, console once (the refused one is not)"
            );
            Ok(())
        })
        .await
}

#[test]
fn cli_parses_audit_commands() {
    assert_eq!(
        cli::parse(&arguments(&["audit", "verify", "--system"])),
        Ok(Command::Audit(AuditCommand::VerifySystem))
    );
    assert_eq!(
        cli::parse(&arguments(&["audit", "export", "--system", "x.csv"])),
        Ok(Command::Audit(AuditCommand::ExportSystem(
            "x.csv".to_owned()
        )))
    );
    assert_eq!(
        cli::parse(&arguments(&["audit", "export", "x.csv"])),
        Err(cli::USAGE.to_owned())
    );
}
