mod common;

use std::{
    collections::BTreeMap,
    env,
    process::Command,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use certsvc::config::Environment;
use common::{Migrate, TestDb, TestResult};
use sha2::{Digest, Sha256};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool, Row,
};
use time::OffsetDateTime;
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;
use uuid::Uuid;

const PASSWORD: &str = "disposable-integration-password";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
const GENERIC_LOGIN_ERROR: &str = "Invalid email, password, or authentication code.";

/// Serving-login pool (`certsvc_serve`, tests/common) on a migrated database.
async fn with_scratch<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: std::future::Future<Output = TestResult>,
{
    with_scratch_and_url(|pool, _| test(pool)).await
}

/// As [`with_scratch`], plus the serving-login URL of the database (for
/// spawned `certsvc` processes and extra pools).
async fn with_scratch_and_url<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool, String) -> Fut,
    Fut: std::future::Future<Output = TestResult>,
{
    let scratch = TestDb::create(8, Migrate::All).await?;
    let url = scratch.serve_url();
    scratch.run(|pool, _owner| test(pool, url)).await
}

/// Serving pool plus the owner pool, for fault-injection fixtures that only
/// a schema owner can set up (renaming a table, a refusing test trigger,
/// dropping a constraint, replaying a migration).
async fn with_owner<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool, PgPool) -> Fut,
    Fut: std::future::Future<Output = TestResult>,
{
    TestDb::create(8, Migrate::All).await?.run(test).await
}

fn password_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| certsvc::auth::hash_password(PASSWORD).unwrap())
}

fn totp_at(timestamp: u64) -> String {
    let secret = Secret::Encoded(TOTP_SECRET.to_owned()).to_bytes().unwrap();
    TOTP::new(Algorithm::SHA1, 6, 1, 30, secret)
        .unwrap()
        .generate(timestamp)
}

fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A code the server has not accepted for this user yet.  Sign-in refuses a
/// TOTP step at or below the last accepted one (replay protection), so a test
/// that signs the same user in again uses the next step (+1 skew) and, for a
/// third sign-in inside one step, waits for the clock like a real user would.
async fn fresh_totp(user: &TestUser) -> String {
    use std::{collections::HashMap, sync::Mutex};

    static LAST_STEP: OnceLock<Mutex<HashMap<Uuid, u64>>> = OnceLock::new();
    loop {
        let current = current_timestamp() / 30;
        {
            let mut used = LAST_STEP
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
                .unwrap();
            let step = used
                .get(&user.id)
                .map_or(current, |last| (last + 1).max(current));
            if step <= current + 1 {
                used.insert(user.id, step);
                return totp_at(step * 30);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

#[derive(Clone)]
struct TestUser {
    id: Uuid,
    email: String,
}

#[derive(Clone)]
struct ResourceIds {
    board: Uuid,
    certificate: Uuid,
    request: Uuid,
    audit: i64,
}

#[derive(Clone)]
struct TenantWorld {
    id: Uuid,
    admin: TestUser,
    approver: TestUser,
    resources: ResourceIds,
}

struct World {
    operator: TestUser,
    a: TenantWorld,
    b: TenantWorld,
}

async fn insert_tenant(pool: &PgPool, id: Uuid, slug: &str, display_name: &str) {
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(slug)
        .bind(display_name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

async fn insert_user(pool: &PgPool, tenant_id: Option<Uuid>, role: &str, email: &str) -> TestUser {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(email)
    .bind(role)
    .bind(password_hash())
    .bind(TOTP_SECRET)
    .execute(pool)
    .await
    .unwrap();
    TestUser {
        id,
        email: email.to_owned(),
    }
}

async fn insert_resources(pool: &PgPool, tenant: &TenantWorld) -> ResourceIds {
    let board = Uuid::new_v4();
    let group = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(board)
    .bind(tenant.id)
    .bind(group)
    .bind(board.simple().to_string())
    .bind("<script>board-name</script>")
    .execute(pool)
    .await
    .unwrap();
    let certificate = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO certificates \
         (id, tenant_id, group_id, board_id, serial, kind, certificate_der, public_key_der, \
          not_before, not_after) \
         VALUES ($1, $2, $3, $4, $5, 'board', $6, $6, now(), now() + interval '30 days')",
    )
    .bind(certificate)
    .bind(tenant.id)
    .bind(group)
    .bind(board)
    .bind(format!("1{}", tenant.id.simple()))
    .bind([0x30_u8, 0x00])
    .execute(pool)
    .await
    .unwrap();
    let request = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO requests \
         (id, tenant_id, requested_by, request_kind, certificate_kind, csr_der) \
         VALUES ($1, $2, $3, 'issue', 'workstation', $4)",
    )
    .bind(request)
    .bind(tenant.id)
    .bind(tenant.admin.id)
    .bind([0x30_u8, 0x00])
    .execute(pool)
    .await
    .unwrap();
    let audit = sqlx::query(
        "INSERT INTO audit \
         (tenant_id, actor, action, outcome, details, prev_hash, hash) \
         VALUES ($1, $2, $3, 'ok', $4, $5, $6) RETURNING id",
    )
    .bind(tenant.id)
    .bind("<img src=x onerror=alert(1)>")
    .bind("<script>audit-action</script>")
    .bind(serde_json::json!({"private_key": "synthetic-private-key-sentinel"}))
    .bind([2_u8; 32])
    .bind([3_u8; 32])
    .fetch_one(pool)
    .await
    .unwrap()
    .get::<i64, _>("id");
    ResourceIds {
        board,
        certificate,
        request,
        audit,
    }
}

async fn insert_tenant_world(pool: &PgPool, slug: &str) -> TenantWorld {
    let id = Uuid::new_v4();
    insert_tenant(pool, id, slug, "<script>tenant-name</script>").await;
    let admin = insert_user(
        pool,
        Some(id),
        "hospital_admin",
        &format!("admin-{slug}@example.invalid"),
    )
    .await;
    let approver = insert_user(
        pool,
        Some(id),
        "hospital_approver",
        &format!("approver-{slug}@example.invalid"),
    )
    .await;
    let mut tenant = TenantWorld {
        id,
        admin,
        approver,
        resources: ResourceIds {
            board: Uuid::nil(),
            certificate: Uuid::nil(),
            request: Uuid::nil(),
            audit: 0,
        },
    };
    tenant.resources = insert_resources(pool, &tenant).await;
    tenant
}

async fn insert_world(pool: &PgPool) -> World {
    let a = insert_tenant_world(pool, "alpha").await;
    let b = insert_tenant_world(pool, "beta").await;
    let operator = insert_user(pool, None, "operator", "operator@example.invalid").await;
    World { operator, a, b }
}

fn app(pool: &PgPool) -> Router {
    certsvc::app_with_environment(pool.clone(), Environment::Test)
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    cookies: Option<&LoginCookies>,
    form: Option<String>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(cookies) = cookies {
        builder = builder.header(header::COOKIE, cookies.header());
    }
    if form.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let request = builder.body(Body::from(form.unwrap_or_default())).unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn get(app: &Router, path: &str, cookies: Option<&LoginCookies>) -> Response {
    request(app, "GET", path, cookies, None).await
}

async fn body_text(response: Response) -> String {
    String::from_utf8(
        to_bytes(response.into_body(), 2 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[derive(Clone)]
struct LoginCookies {
    session: String,
    csrf: String,
    session_token: String,
    csrf_token: String,
}

impl LoginCookies {
    fn header(&self) -> String {
        format!("{}; {}", self.session, self.csrf)
    }
}

fn cookie_pair(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().trim().to_owned()
}

async fn login(app: &Router, user: &TestUser) -> LoginCookies {
    login_with_security(app, user, false).await
}

async fn login_with_security(app: &Router, user: &TestUser, expected_secure: bool) -> LoginCookies {
    let form = serde_urlencoded::to_string(BTreeMap::from([
        ("email", user.email.as_str()),
        ("password", PASSWORD),
        ("totp", &fresh_totp(user).await),
    ]))
    .unwrap();
    let response = request(app, "POST", "/portal/login", None, Some(form)).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let mut session = None;
    let mut csrf = None;
    for value in response.headers().get_all(header::SET_COOKIE) {
        let value = value.to_str().unwrap();
        assert!(value.contains("HttpOnly"));
        assert!(value.contains("SameSite=Strict"));
        assert!(value.contains("Path=/portal"));
        assert_eq!(value.contains("Secure"), expected_secure);
        if value.starts_with("certsvc_session=") {
            session = Some(value.to_owned());
        }
        if value.starts_with("certsvc_csrf=") {
            csrf = Some(value.to_owned());
        }
    }
    let session = session.expect("session cookie");
    let csrf = csrf.expect("CSRF cookie");
    LoginCookies {
        session_token: session
            .split_once('=')
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned(),
        csrf_token: csrf
            .split_once('=')
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned(),
        session: cookie_pair(&session),
        csrf: cookie_pair(&csrf),
    }
}

fn form_with_csrf(cookies: &LoginCookies, provided: &[(&str, &str)]) -> String {
    let mut fields = BTreeMap::from([("csrf_token", cookies.csrf_token.as_str())]);
    for (key, value) in provided {
        fields.insert(key, value);
    }
    serde_urlencoded::to_string(fields).unwrap()
}

fn valid_policy_form(cookies: &LoginCookies) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("csrf_token", cookies.csrf_token.clone()),
        ("issuing_ca", "shared".to_owned()),
        ("delivery_mode", "both".to_owned()),
        ("board_validity_days", "90".to_owned()),
        ("workstation_validity_days", "365".to_owned()),
        ("recovery_validity_days", "730".to_owned()),
        ("allowed_key_types", "rsa,p256".to_owned()),
        ("rsa_key_sizes", "2048,3072,4096".to_owned()),
        ("board_quota", "10".to_owned()),
        ("workstation_quota", "20".to_owned()),
        ("approval_mode", "all".to_owned()),
        ("renewal_reminder_days", "30".to_owned()),
        ("bundle_lifetime_days", "90".to_owned()),
    ])
}

#[tokio::test]
async fn login_ok_bad_password_bad_totp() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let login_page = body_text(get(&app, "/portal/login", None).await).await;
        assert!(login_page.contains("autocomplete=\"current-password\""));
        assert!(login_page.contains("autocomplete=\"one-time-code\""));
        assert!(login_page.contains("<label for=\"email\""));
        assert!(login_page.contains("<label for=\"password\""));
        assert!(login_page.contains("<label for=\"totp\""));

        for (email, password, code) in [
            (
                "missing@example.invalid",
                PASSWORD,
                totp_at(current_timestamp()),
            ),
            (
                world.a.admin.email.as_str(),
                "wrong-password",
                totp_at(current_timestamp()),
            ),
            (world.a.admin.email.as_str(), PASSWORD, "000000".to_owned()),
        ] {
            let form = serde_urlencoded::to_string(BTreeMap::from([
                ("email", email),
                ("password", password),
                ("totp", code.as_str()),
            ]))
            .unwrap();
            let response = request(&app, "POST", "/portal/login", None, Some(form)).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(response.headers().get(header::SET_COOKIE).is_none());
            assert!(body_text(response).await.contains(GENERIC_LOGIN_ERROR));
        }

        let timestamp = current_timestamp();
        assert!(certsvc::auth::verify_totp(
            TOTP_SECRET,
            &totp_at(timestamp - 30),
            timestamp
        ));
        assert!(certsvc::auth::verify_totp(
            TOTP_SECRET,
            &totp_at(timestamp + 30),
            timestamp
        ));
        assert!(!certsvc::auth::verify_totp(
            TOTP_SECRET,
            &totp_at(timestamp + 60),
            timestamp
        ));
        assert!(!certsvc::auth::verify_totp(
            TOTP_SECRET,
            "not-a-code",
            timestamp
        ));
        assert!(certsvc::auth::verify_totp(TOTP_SECRET, &totp_at(0), 0));
        assert!(certsvc::auth::verify_totp(TOTP_SECRET, &totp_at(30), 0));
        assert!(!certsvc::auth::verify_totp(TOTP_SECRET, &totp_at(60), 0));

        let cookies = login(&app, &world.a.admin).await;
        let digest = Sha256::digest(cookies.session_token.as_bytes());
        let stored_hash: Vec<u8> =
            sqlx::query_scalar("SELECT token_hash FROM sessions WHERE user_id = $1")
                .bind(world.a.admin.id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(stored_hash, digest.as_slice());
        let dashboard_path = format!("/portal/tenants/{}/dashboard", world.a.id);
        let dashboard = get(&app, &dashboard_path, Some(&cookies)).await;
        assert_eq!(dashboard.status(), StatusCode::OK);
        let dashboard = body_text(dashboard).await;
        assert!(!dashboard.contains(&cookies.session_token));
        assert!(!dashboard.contains(PASSWORD));
        assert!(!dashboard.contains(TOTP_SECRET));

        let rotated = login(&app, &world.a.admin).await;
        assert_ne!(cookies.session_token, rotated.session_token);
        let old_session = get(&app, &dashboard_path, Some(&cookies)).await;
        assert_eq!(old_session.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            old_session.headers().get(header::LOCATION).unwrap(),
            "/portal/login"
        );
        assert_eq!(
            get(&app, &dashboard_path, Some(&rotated)).await.status(),
            StatusCode::OK
        );
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(world.a.admin.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(sessions, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn operator_cannot_approve() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let operator = login(&app, &world.operator).await;
        let path = format!(
            "/portal/tenants/{}/requests/{}/approve",
            world.a.id, world.a.resources.request
        );
        let response = request(
            &app,
            "POST",
            &path,
            Some(&operator),
            Some(form_with_csrf(&operator, &[])),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let approved_by: Option<Uuid> =
            sqlx::query_scalar("SELECT approved_by FROM requests WHERE id = $1 AND tenant_id = $2")
                .bind(world.a.resources.request)
                .bind(world.a.id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(approved_by, None);
        let tenant_resource = format!(
            "/portal/tenants/{}/certificates/{}",
            world.a.id, world.a.resources.certificate
        );
        assert_eq!(
            get(&app, &tenant_resource, Some(&operator)).await.status(),
            StatusCode::FORBIDDEN
        );

        let approver = login(&app, &world.a.approver).await;
        let own = request(
            &app,
            "POST",
            &path,
            Some(&approver),
            Some(form_with_csrf(&approver, &[])),
        )
        .await;
        assert_eq!(own.status(), StatusCode::NOT_IMPLEMENTED);
        let cross_path = format!(
            "/portal/tenants/{}/requests/{}/approve",
            world.b.id, world.b.resources.request
        );
        let cross = request(
            &app,
            "POST",
            &cross_path,
            Some(&approver),
            Some(form_with_csrf(&approver, &[])),
        )
        .await;
        assert_eq!(cross.status(), StatusCode::NOT_FOUND);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hospital_admin_cannot_create_tenants() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let admin = login(&app, &world.a.admin).await;
        let create = form_with_csrf(
            &admin,
            &[
                ("slug", "refused"),
                ("display_name", "Refused Hospital"),
                ("plan", "standard"),
                ("board_quota", "1"),
                ("workstation_quota", "1"),
            ],
        );
        assert_eq!(
            get(&app, "/portal/tenants", Some(&admin)).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&app, "POST", "/portal/tenants", Some(&admin), Some(create))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tenants_visible")
                .fetch_one(&pool)
                .await?,
            2
        );

        let operator = login(&app, &world.operator).await;
        let create = form_with_csrf(
            &operator,
            &[
                ("slug", "created"),
                ("display_name", "<script>created-tenant</script>"),
                ("plan", "standard"),
                ("board_quota", "3"),
                ("workstation_quota", "4"),
            ],
        );
        let created = request(
            &app,
            "POST",
            "/portal/tenants",
            Some(&operator),
            Some(create),
        )
        .await;
        assert_eq!(created.status(), StatusCode::SEE_OTHER);
        let created_id: Uuid = sqlx::query_scalar("SELECT id FROM tenants WHERE slug = 'created'")
            .fetch_one(&pool)
            .await?;
        let policy = sqlx::query(
            "SELECT approval_mode, bundle_lifetime_days, board_quota, workstation_quota \
             FROM policies WHERE tenant_id = $1",
        )
        .bind(created_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(policy.get::<String, _>("approval_mode"), "all");
        assert_eq!(policy.get::<i32, _>("bundle_lifetime_days"), 90);
        assert_eq!(policy.get::<i32, _>("board_quota"), 3);
        assert_eq!(policy.get::<i32, _>("workstation_quota"), 4);
        let tenant_page = body_text(get(&app, "/portal/tenants", Some(&operator)).await).await;
        assert!(tenant_page.contains("&#60;script&#62;created-tenant&#60;/script&#62;"));
        assert!(!tenant_page.contains("<script>created-tenant</script>"));

        let quota = form_with_csrf(
            &operator,
            &[
                ("plan", "enterprise"),
                ("board_quota", "7"),
                ("workstation_quota", "8"),
            ],
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/portal/tenants/{created_id}/quota"),
                Some(&operator),
                Some(quota),
            )
            .await
            .status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT plan FROM tenants WHERE id = $1")
                .bind(created_id)
                .fetch_one(&pool)
                .await?,
            "enterprise"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cross_tenant_read_is_404() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let admin = login(&app, &world.a.admin).await;
        let b = world.b.id;
        let r = &world.b.resources;
        let portal_paths = vec![
            format!("/portal/tenants/{b}/dashboard"),
            format!("/portal/tenants/{b}/certificates"),
            format!("/portal/tenants/{b}/certificates/{}", r.certificate),
            format!("/portal/tenants/{b}/requests"),
            format!("/portal/tenants/{b}/requests/{}", r.request),
            format!("/portal/tenants/{b}/boards"),
            format!("/portal/tenants/{b}/boards/{}", r.board),
            format!("/portal/tenants/{b}/policy"),
            format!("/portal/tenants/{b}/audit"),
            format!("/portal/tenants/{b}/audit/{}", r.audit),
        ];
        let api_paths = vec![
            format!("/portal/api/tenants/{b}/certificates"),
            format!("/portal/api/tenants/{b}/certificates/{}", r.certificate),
            format!("/portal/api/tenants/{b}/requests"),
            format!("/portal/api/tenants/{b}/requests/{}", r.request),
            format!("/portal/api/tenants/{b}/boards"),
            format!("/portal/api/tenants/{b}/boards/{}", r.board),
            format!("/portal/api/tenants/{b}/policy"),
            format!("/portal/api/tenants/{b}/audit"),
            format!("/portal/api/tenants/{b}/audit/{}", r.audit),
        ];
        for path in portal_paths.iter().chain(&api_paths) {
            let response = get(&app, path, Some(&admin)).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert!(!body_text(response).await.contains("beta"));
        }

        let a = world.a.id;
        for path in [
            format!("/portal/tenants/{a}/certificates/{}", r.certificate),
            format!("/portal/tenants/{a}/requests/{}", r.request),
            format!("/portal/tenants/{a}/boards/{}", r.board),
            format!("/portal/tenants/{a}/audit/{}", r.audit),
            format!("/portal/api/tenants/{a}/certificates/{}", r.certificate),
            format!("/portal/api/tenants/{a}/requests/{}", r.request),
            format!("/portal/api/tenants/{a}/boards/{}", r.board),
            format!("/portal/api/tenants/{a}/audit/{}", r.audit),
        ] {
            assert_eq!(
                get(&app, &path, Some(&admin)).await.status(),
                StatusCode::NOT_FOUND,
                "guessed ID must remain tenant scoped: {path}"
            );
        }

        let operator = login(&app, &world.operator).await;
        for path in portal_paths.iter().chain(&api_paths) {
            let response = get(&app, path, Some(&operator)).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
            assert!(!body_text(response).await.contains("beta"));
        }

        let approver = login(&app, &world.a.approver).await;
        assert_eq!(
            get(
                &app,
                &format!("/portal/tenants/{b}/requests"),
                Some(&approver)
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(
                &app,
                &format!("/portal/tenants/{a}/requests"),
                Some(&approver)
            )
            .await
            .status(),
            StatusCode::OK
        );
        assert_eq!(
            get(
                &app,
                &format!("/portal/tenants/{a}/certificates"),
                Some(&approver),
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );

        let policy_form = serde_urlencoded::to_string(valid_policy_form(&admin)).unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/portal/tenants/{b}/policy"),
                Some(&admin),
                Some(policy_form),
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
        let approve = form_with_csrf(&approver, &[]);
        assert_eq!(
            request(
                &app,
                "POST",
                &format!(
                    "/portal/tenants/{b}/requests/{}/approve",
                    world.b.resources.request
                ),
                Some(&approver),
                Some(approve),
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );

        for path in [
            format!("/portal/tenants/{a}/dashboard"),
            format!("/portal/tenants/{a}/certificates"),
            format!("/portal/tenants/{a}/requests"),
            format!("/portal/tenants/{a}/boards"),
            format!("/portal/tenants/{a}/policy"),
            format!("/portal/tenants/{a}/audit"),
        ] {
            assert_eq!(
                get(&app, &path, Some(&admin)).await.status(),
                StatusCode::OK
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn policy_validation_rejects_bad_values() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let cookies = login(&app, &world.a.admin).await;
        let path = format!("/portal/tenants/{}/policy", world.a.id);
        let invalid = [
            ("board_validity_days", "0"),
            ("board_validity_days", "3651"),
            ("workstation_validity_days", "-1"),
            ("recovery_validity_days", "999999999999999999999"),
            ("bundle_lifetime_days", "0"),
            ("bundle_lifetime_days", "366"),
            ("renewal_reminder_days", "90"),
            ("renewal_reminder_days", "-1"),
            ("allowed_key_types", "rsa,ed25519"),
            ("allowed_key_types", ""),
            ("rsa_key_sizes", "1024"),
            ("rsa_key_sizes", "8192"),
            ("delivery_mode", "carrier"),
            ("approval_mode", "none"),
            ("issuing_ca", "private"),
        ];
        for (field, value) in invalid {
            let mut form = valid_policy_form(&cookies);
            form.insert(field, value.to_owned());
            let response = request(
                &app,
                "POST",
                &path,
                Some(&cookies),
                Some(serde_urlencoded::to_string(form).unwrap()),
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::UNPROCESSABLE_ENTITY,
                "{field}"
            );
            let body = body_text(response).await;
            assert!(body.contains("role=\"alert\""), "{field}");
            assert!(body.contains(field), "{field}");
            let validity: i32 =
                sqlx::query_scalar("SELECT board_validity_days FROM policies WHERE tenant_id = $1")
                    .bind(world.a.id)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(validity, 90, "invalid update changed {field}");
        }

        let mut valid = valid_policy_form(&cookies);
        valid.insert("delivery_mode", "offline".to_owned());
        valid.insert("bundle_lifetime_days", "45".to_owned());
        valid.insert("renewal_reminder_days", "14".to_owned());
        let response = request(
            &app,
            "POST",
            &path,
            Some(&cookies),
            Some(serde_urlencoded::to_string(valid).unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let policy = sqlx::query(
            "SELECT delivery_mode, bundle_lifetime_days, renewal_reminder_days \
             FROM policies WHERE tenant_id = $1",
        )
        .bind(world.a.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(policy.get::<String, _>("delivery_mode"), "offline");
        assert_eq!(policy.get::<i32, _>("bundle_lifetime_days"), 45);
        assert_eq!(policy.get::<i32, _>("renewal_reminder_days"), 14);
        let json = body_text(
            get(
                &app,
                &format!("/portal/api/tenants/{}/policy", world.a.id),
                Some(&cookies),
            )
            .await,
        )
        .await;
        assert!(json.contains("\"bundle_lifetime_days\":45"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn session_expires() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let path = format!("/portal/tenants/{}/dashboard", world.a.id);
        let idle = login(&app, &world.a.admin).await;
        sqlx::query(
            "UPDATE sessions SET idle_expires_at = now() - interval '1 second' \
             WHERE user_id = $1 AND tenant_id = $2",
        )
        .bind(world.a.admin.id)
        .bind(world.a.id)
        .execute(&pool)
        .await?;
        let response = get(&app, &path, Some(&idle)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers().get(header::LOCATION).unwrap(),
            "/portal/login"
        );
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(world.a.admin.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(remaining, 0);

        let absolute = login(&app, &world.a.admin).await;
        sqlx::query(
            "UPDATE sessions SET created_at = now() - interval '9 hours', \
                 last_seen_at = now() - interval '9 hours', \
                 idle_expires_at = now() - interval '1 second', \
                 absolute_expires_at = now() - interval '1 second' \
             WHERE user_id = $1 AND tenant_id = $2",
        )
        .bind(world.a.admin.id)
        .bind(world.a.id)
        .execute(&pool)
        .await?;
        let response = get(&app, &path, Some(&absolute)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let api = get(
            &app,
            &format!("/portal/api/tenants/{}/policy", world.a.id),
            Some(&absolute),
        )
        .await;
        assert_eq!(api.status(), StatusCode::UNAUTHORIZED);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn production_cookies_are_secure_and_logout_revokes() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = certsvc::app_with_environment(pool.clone(), Environment::Prod);
        let cookies = login_with_security(&app, &world.a.admin, true).await;
        let dashboard = format!("/portal/tenants/{}/dashboard", world.a.id);
        assert_eq!(
            get(&app, &dashboard, Some(&cookies)).await.status(),
            StatusCode::OK
        );
        let response = request(
            &app,
            "POST",
            "/portal/logout",
            Some(&cookies),
            Some(form_with_csrf(&cookies, &[])),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        for value in response.headers().get_all(header::SET_COOKIE) {
            let value = value.to_str().unwrap();
            assert!(value.contains("Max-Age=0"));
            assert!(value.contains("Secure"));
            assert!(value.contains("HttpOnly"));
            assert!(value.contains("SameSite=Strict"));
        }
        assert_eq!(
            get(&app, &dashboard, Some(&cookies)).await.status(),
            StatusCode::SEE_OTHER
        );
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(world.a.admin.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(sessions, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn email_uniqueness_prevents_cross_tenant_login_ambiguity() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let duplicate = sqlx::query(
            "INSERT INTO users (tenant_id, email, role, password_hash, totp_secret) \
             VALUES ($1, $2, 'hospital_admin', $3, $4)",
        )
        .bind(world.b.id)
        .bind(&world.a.admin.email)
        .bind(password_hash())
        .bind(TOTP_SECRET)
        .execute(&pool)
        .await;
        let error = duplicate.expect_err("the same login email must not span tenants");
        assert_eq!(
            error
                .as_database_error()
                .and_then(|error| error.code())
                .as_deref(),
            Some("23505")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn csrf_and_html_escaping_are_enforced() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let cookies = login(&app, &world.a.admin).await;
        let policy_path = format!("/portal/tenants/{}/policy", world.a.id);
        let valid = valid_policy_form(&cookies);
        let without_csrf = serde_urlencoded::to_string(
            valid.iter()
                .filter(|(key, _)| **key != "csrf_token")
                .map(|(key, value)| (*key, value.clone()))
                .collect::<BTreeMap<_, _>>(),
        )
        .unwrap();
        let mut wrong_csrf = valid.clone();
        wrong_csrf.insert("csrf_token", "wrong".to_owned());
        for form in [
            without_csrf,
            serde_urlencoded::to_string(wrong_csrf).unwrap(),
        ] {
            let response = request(
                &app,
                "POST",
                &policy_path,
                Some(&cookies),
                Some(form),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        assert_eq!(
            request(&app, "GET", "/portal/logout", Some(&cookies), None)
                .await
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );

        for path in [
            format!("/portal/tenants/{}/dashboard", world.a.id),
            format!("/portal/tenants/{}/boards", world.a.id),
            format!("/portal/tenants/{}/audit", world.a.id),
            policy_path.clone(),
        ] {
            let response = get(&app, &path, Some(&cookies)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get("content-security-policy").unwrap(),
                "default-src 'self'; script-src 'none'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
            );
            let body = body_text(response).await;
            assert!(!body.contains("<script>tenant-name</script>"));
            assert!(!body.contains("<script>board-name</script>"));
            assert!(!body.contains("<script>audit-action</script>"));
            assert!(!body.contains("<img src=x onerror=alert(1)>"));
            assert!(!body.contains("private_key"));
            assert!(!body.contains("synthetic-private-key-sentinel"));
            assert!(!body.contains(&cookies.session_token));
            assert!(!body.contains(PASSWORD));
            assert!(!body.contains(TOTP_SECRET));
        }
        let board_page = body_text(
            get(
                &app,
                &format!("/portal/tenants/{}/boards", world.a.id),
                Some(&cookies),
            )
            .await,
        )
        .await;
        assert!(board_page.contains("&#60;script&#62;board-name&#60;/script&#62;"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn login_rate_limit_is_bounded_and_generic() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        for attempt in 0..6 {
            let form = serde_urlencoded::to_string(BTreeMap::from([
                ("email", world.a.admin.email.as_str()),
                ("password", "wrong-password"),
                ("totp", "000000"),
            ]))
            .unwrap();
            let response = request(&app, "POST", "/portal/login", None, Some(form)).await;
            // The durable account limit (migration 0014) answers a locked
            // account exactly like a wrong password: known, unknown and
            // locked accounts are indistinguishable.
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt}"
            );
            assert!(!body_text(response).await.contains("approver"));
        }
        let valid = serde_urlencoded::to_string(BTreeMap::from([
            ("email", world.a.admin.email.as_str()),
            ("password", PASSWORD),
            ("totp", &totp_at(current_timestamp())),
        ]))
        .unwrap();
        let response = request(&app, "POST", "/portal/login", None, Some(valid)).await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "locked: correct credentials refused"
        );
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        let (failed, locked_until) = sqlx::query_as::<_, (i32, Option<OffsetDateTime>)>(
            "SELECT failures, lockout_until FROM login_throttle WHERE email_key = $1",
        )
        .bind(throttle_key(&world.a.admin.email))
        .fetch_one(&pool)
        .await?;
        assert_eq!(failed, 5);
        assert!(locked_until.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bootstrap_is_dev_only_and_has_no_public_signup() -> TestResult {
    with_scratch_and_url(|pool, database_url| async move {
        let app = app(&pool);
        for path in ["/portal/register", "/portal/users", "/portal/api/users"] {
            assert_eq!(get(&app, path, None).await.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                request(&app, "POST", path, None, Some(String::new()))
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }

        let binary = env!("CARGO_BIN_EXE_certsvc");
        let bootstrap_environment = [
            ("CERTSVC_DATABASE_URL", database_url.as_str()),
            ("CERTSVC_OPENBAO_ADDR", "http://127.0.0.1:58200"),
            ("CERTSVC_OPENBAO_TOKEN", "disposable-openbao-token"),
            ("CERTSVC_BUNDLE_SIGNER", "openbao"),
            ("CERTSVC_LISTEN_ADDR", "127.0.0.1:0"),
            ("CERTSVC_BOOTSTRAP_EMAIL", "bootstrap@example.invalid"),
            ("CERTSVC_BOOTSTRAP_PASSWORD", PASSWORD),
            ("CERTSVC_BOOTSTRAP_TOTP_SECRET", TOTP_SECRET),
            ("CERTSVC_BOOTSTRAP_ROLE", "operator"),
        ];
        let missing_flag = Command::new(binary)
            .arg("bootstrap")
            .envs(bootstrap_environment.clone())
            .env("CERTSVC_ENV", "dev")
            .output()
            .unwrap();
        assert!(!missing_flag.status.success());
        let outside_dev = Command::new(binary)
            .args(["bootstrap", "--dev"])
            .envs(bootstrap_environment.clone())
            .env("CERTSVC_ENV", "prod")
            .output()
            .unwrap();
        assert!(!outside_dev.status.success());
        let outside_output = format!(
            "{}{}",
            String::from_utf8_lossy(&outside_dev.stdout),
            String::from_utf8_lossy(&outside_dev.stderr)
        );
        assert!(!outside_output.contains(PASSWORD));
        assert!(!outside_output.contains(TOTP_SECRET));
        assert!(!outside_output.contains(&database_url));

        let bootstrapped = Command::new(binary)
            .args(["bootstrap", "--dev"])
            .envs(bootstrap_environment)
            .env("CERTSVC_ENV", "dev")
            .output()
            .unwrap();
        assert!(
            bootstrapped.status.success(),
            "{}",
            String::from_utf8_lossy(&bootstrapped.stderr)
        );
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&bootstrapped.stdout),
            String::from_utf8_lossy(&bootstrapped.stderr)
        );
        assert!(!output.contains(PASSWORD));
        assert!(!output.contains(TOTP_SECRET));
        assert!(!output.contains(&database_url));
        let row =
            sqlx::query("SELECT password_hash, totp_secret, role FROM users WHERE email = $1")
                .bind("bootstrap@example.invalid")
                .fetch_one(&pool)
                .await?;
        assert_ne!(row.get::<String, _>("password_hash"), PASSWORD);
        assert_eq!(row.get::<String, _>("role"), "operator");
        Ok(())
    })
    .await
}

async fn plan_and_quotas(pool: &PgPool, tenant_id: Uuid) -> (String, i32, i32) {
    let row = sqlx::query(
        "SELECT t.plan, p.board_quota, p.workstation_quota \
         FROM tenants t JOIN policies p ON p.tenant_id = t.id WHERE t.id = $1",
    )
    .bind(tenant_id)
    .fetch_one(pool)
    .await
    .unwrap();
    (
        row.get("plan"),
        row.get("board_quota"),
        row.get("workstation_quota"),
    )
}

#[tokio::test]
async fn hospital_policy_cannot_mutate_operator_plan_or_quotas() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let operator = login(&app, &world.operator).await;
        let admin = login(&app, &world.a.admin).await;
        let approver = login(&app, &world.a.approver).await;
        let quota_path = format!("/portal/tenants/{}/quota", world.a.id);
        let initial_quota = form_with_csrf(
            &operator,
            &[
                ("plan", "standard"),
                ("board_quota", "11"),
                ("workstation_quota", "12"),
            ],
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &quota_path,
                Some(&operator),
                Some(initial_quota),
            )
            .await
            .status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            plan_and_quotas(&pool, world.a.id).await,
            ("standard".to_owned(), 11, 12)
        );

        let policy_path = format!("/portal/tenants/{}/policy", world.a.id);
        let mut forged = valid_policy_form(&admin);
        forged.insert("board_quota", "100000".to_owned());
        forged.insert("workstation_quota", "100000".to_owned());
        forged.insert("plan", "enterprise".to_owned());
        forged.insert("delivery_mode", "offline".to_owned());
        let response = request(
            &app,
            "POST",
            &policy_path,
            Some(&admin),
            Some(serde_urlencoded::to_string(forged.clone()).unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            plan_and_quotas(&pool, world.a.id).await,
            ("standard".to_owned(), 11, 12),
            "hospital policy route changed operator-owned state"
        );

        let forged_policy: certsvc::policy::PolicyForm =
            serde_urlencoded::from_str(&serde_urlencoded::to_string(forged.clone()).unwrap())
                .unwrap();
        let validated = forged_policy.validate().unwrap();
        assert_eq!(
            certsvc::policy::update(
                &pool,
                certsvc::model::TenantScope::new(world.a.id),
                &validated,
                world.a.admin.id,
            )
            .await?,
            certsvc::policy::PolicyUpdate::Applied
        );
        assert_eq!(
            plan_and_quotas(&pool, world.a.id).await,
            ("standard".to_owned(), 11, 12),
            "direct hospital policy data access changed operator-owned state"
        );
        let policy_html = body_text(get(&app, &policy_path, Some(&admin)).await).await;
        assert!(!policy_html.contains("name=\"board_quota\""));
        assert!(!policy_html.contains("name=\"workstation_quota\""));

        for (cookies, expected) in [
            (&approver, StatusCode::FORBIDDEN),
            (&operator, StatusCode::FORBIDDEN),
        ] {
            let mut form = valid_policy_form(cookies);
            form.insert("board_quota", "99999".to_owned());
            form.insert("workstation_quota", "99999".to_owned());
            assert_eq!(
                request(
                    &app,
                    "POST",
                    &policy_path,
                    Some(cookies),
                    Some(serde_urlencoded::to_string(form).unwrap()),
                )
                .await
                .status(),
                expected
            );
        }
        let mut cross = valid_policy_form(&admin);
        cross.insert("board_quota", "99999".to_owned());
        cross.insert("workstation_quota", "99999".to_owned());
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/portal/tenants/{}/policy", world.b.id),
                Some(&admin),
                Some(serde_urlencoded::to_string(cross).unwrap()),
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            plan_and_quotas(&pool, world.b.id).await,
            ("standard".to_owned(), 0, 0)
        );

        for cookies in [&admin, &approver] {
            let direct = form_with_csrf(
                cookies,
                &[
                    ("plan", "enterprise"),
                    ("board_quota", "99999"),
                    ("workstation_quota", "99999"),
                ],
            );
            assert_eq!(
                request(&app, "POST", &quota_path, Some(cookies), Some(direct),)
                    .await
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            plan_and_quotas(&pool, world.a.id).await,
            ("standard".to_owned(), 11, 12)
        );

        let operator_update = form_with_csrf(
            &operator,
            &[
                ("plan", "enterprise"),
                ("board_quota", "21"),
                ("workstation_quota", "22"),
            ],
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &quota_path,
                Some(&operator),
                Some(operator_update),
            )
            .await
            .status(),
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            plan_and_quotas(&pool, world.a.id).await,
            ("enterprise".to_owned(), 21, 22)
        );
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_login_burst_uses_atomic_reservations() -> TestResult {
    with_scratch(|pool| async move {
        use std::sync::Arc;

        use tokio::{sync::Barrier, task::JoinSet};

        let world = insert_world(&pool).await;
        let app = app(&pool);
        let start = Arc::new(Barrier::new(24));
        let mut tasks = JoinSet::new();
        for _ in 0..23_usize {
            let app = app.clone();
            let start = start.clone();
            let email = world.a.admin.email.clone();
            tasks.spawn(async move {
                start.wait().await;
                let form = serde_urlencoded::to_string(BTreeMap::from([
                    ("email", email.as_str()),
                    ("password", "wrong-password"),
                    ("totp", "000000"),
                ]))
                .unwrap();
                let response = request(&app, "POST", "/portal/login", None, Some(form)).await;
                (response.status(), body_text(response).await)
            });
        }
        start.wait().await;
        let mut bad_unauthorized = 0;
        let mut bad_throttled = 0;
        while let Some(result) = tasks.join_next().await {
            let (status, body) = result.unwrap();
            match status {
                StatusCode::UNAUTHORIZED => {
                    bad_unauthorized += 1;
                    assert!(body.contains(GENERIC_LOGIN_ERROR));
                }
                StatusCode::TOO_MANY_REQUESTS => bad_throttled += 1,
                other => panic!("unexpected bad-login status {other}"),
            }
        }
        let valid_form = serde_urlencoded::to_string(BTreeMap::from([
            ("email", world.a.admin.email.as_str()),
            ("password", PASSWORD),
            ("totp", &totp_at(current_timestamp())),
        ]))
        .unwrap();
        let valid = request(&app, "POST", "/portal/login", None, Some(valid_form)).await;
        let valid_status = valid.status();
        let valid_set_cookie = valid.headers().get(header::SET_COOKIE).is_some();
        let summary = format!(
            "bad_401={bad_unauthorized}, bad_429={bad_throttled}, valid={valid_status}, valid_set_cookie={valid_set_cookie}"
        );
        println!("REGRESSION concurrent_login {summary}");
        // Every refusal looks the same (401); the database admitted exactly
        // five attempts (one atomic conditional UPDATE each).
        assert_eq!(bad_unauthorized, 23, "{summary}");
        assert_eq!(bad_throttled, 0, "{summary}");
        assert_eq!(valid_status, StatusCode::UNAUTHORIZED, "{summary}");
        assert!(!valid_set_cookie, "{summary}");
        let failed: i32 =
            sqlx::query_scalar("SELECT failures FROM login_throttle WHERE email_key = $1")
                .bind(throttle_key(&world.a.admin.email))
                .fetch_one(&pool)
                .await?;
        assert_eq!(failed, 5, "{summary}");
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(world.a.admin.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(sessions, 0);
        Ok(())
    })
    .await
}

fn missing_no_store(response: &Response, path: &str, missing: &mut Vec<String>) {
    let cache_control = response
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok());
    if cache_control != Some("no-store") {
        missing.push(format!("{path}: {cache_control:?}"));
    }
}

#[tokio::test]
async fn protected_html_json_and_logout_are_no_store() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let mut missing = Vec::new();
        let login_get = get(&app, "/portal/login", None).await;
        missing_no_store(&login_get, "GET /portal/login", &mut missing);
        let login_form = serde_urlencoded::to_string(BTreeMap::from([
            ("email", world.a.admin.email.as_str()),
            ("password", PASSWORD),
            ("totp", &fresh_totp(&world.a.admin).await),
        ]))
        .unwrap();
        let login_post = request(&app, "POST", "/portal/login", None, Some(login_form)).await;
        assert_eq!(login_post.status(), StatusCode::SEE_OTHER);
        missing_no_store(&login_post, "POST /portal/login", &mut missing);
        let cookies = login(&app, &world.a.admin).await;
        let tenant = world.a.id;
        let resources = &world.a.resources;
        let paths = vec![
            format!("/portal/tenants/{tenant}/dashboard"),
            format!("/portal/tenants/{tenant}/certificates"),
            format!(
                "/portal/tenants/{tenant}/certificates/{}",
                resources.certificate
            ),
            format!("/portal/tenants/{tenant}/requests"),
            format!("/portal/tenants/{tenant}/requests/{}", resources.request),
            format!("/portal/tenants/{tenant}/boards"),
            format!("/portal/tenants/{tenant}/boards/{}", resources.board),
            format!("/portal/tenants/{tenant}/policy"),
            format!("/portal/tenants/{tenant}/audit"),
            format!("/portal/tenants/{tenant}/audit/{}", resources.audit),
            format!("/portal/api/tenants/{tenant}/certificates"),
            format!(
                "/portal/api/tenants/{tenant}/certificates/{}",
                resources.certificate
            ),
            format!("/portal/api/tenants/{tenant}/requests"),
            format!(
                "/portal/api/tenants/{tenant}/requests/{}",
                resources.request
            ),
            format!("/portal/api/tenants/{tenant}/boards"),
            format!("/portal/api/tenants/{tenant}/boards/{}", resources.board),
            format!("/portal/api/tenants/{tenant}/policy"),
            format!("/portal/api/tenants/{tenant}/audit"),
            format!("/portal/api/tenants/{tenant}/audit/{}", resources.audit),
        ];
        for path in paths {
            let response = get(&app, &path, Some(&cookies)).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            missing_no_store(&response, &path, &mut missing);
        }
        let dashboard_path = format!("/portal/tenants/{tenant}/dashboard");
        let logout = request(
            &app,
            "POST",
            "/portal/logout",
            Some(&cookies),
            Some(form_with_csrf(&cookies, &[])),
        )
        .await;
        assert_eq!(logout.status(), StatusCode::SEE_OTHER);
        missing_no_store(&logout, "POST /portal/logout", &mut missing);
        let after_logout = get(&app, &dashboard_path, Some(&cookies)).await;
        assert_eq!(after_logout.status(), StatusCode::SEE_OTHER);
        missing_no_store(
            &after_logout,
            "protected response after logout",
            &mut missing,
        );
        assert!(!body_text(after_logout).await.contains("tenant-name"));
        assert!(missing.is_empty(), "missing no-store: {missing:?}");
        Ok(())
    })
    .await
}

fn assert_pending<F>(future: std::pin::Pin<&mut F>)
where
    F: std::future::Future + ?Sized,
{
    use std::task::Context;

    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(future.poll(&mut context).is_pending());
}

async fn single_connection_pool(database_url: &str) -> PgPool {
    let options = database_url.parse::<PgConnectOptions>().unwrap();
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

async fn drop_blocked_logins(
    pool: &PgPool,
    limiter: &certsvc::auth::LoginRateLimiter,
    emails: &[String],
    now: OffsetDateTime,
) {
    let held_connection = pool.acquire().await.unwrap();
    for email in emails {
        let mut login = Box::pin(certsvc::auth::login(
            pool,
            limiter,
            email,
            "wrong-password",
            "000000",
            now,
        ));
        assert_pending(login.as_mut());
        drop(login);
    }
    drop(held_connection);
}

async fn valid_direct_login(
    pool: &PgPool,
    limiter: &certsvc::auth::LoginRateLimiter,
    user: &TestUser,
    now: OffsetDateTime,
) -> Result<certsvc::auth::IssuedSession, certsvc::auth::LoginError> {
    certsvc::auth::login(
        pool,
        limiter,
        &user.email,
        PASSWORD,
        &totp_at(now.unix_timestamp() as u64),
        now,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_login_futures_release_same_email_reservations() -> TestResult {
    with_scratch_and_url(|pool, database_url| async move {
        let world = insert_world(&pool).await;
        let now = OffsetDateTime::now_utc();
        let limited = single_connection_pool(&database_url).await;

        let immediate_limiter = certsvc::auth::LoginRateLimiter::default();
        let emails = vec![world.a.admin.email.clone(); 5];
        drop_blocked_logins(&limited, &immediate_limiter, &emails, now).await;
        let immediate = valid_direct_login(&limited, &immediate_limiter, &world.a.admin, now).await;

        let expiry_limiter = certsvc::auth::LoginRateLimiter::default();
        for _ in 0..4 {
            let failure = certsvc::auth::login(
                &limited,
                &expiry_limiter,
                &world.a.admin.email,
                "wrong-password",
                "000000",
                now,
            )
            .await;
            assert!(matches!(failure, Err(certsvc::auth::LoginError::Invalid)));
        }
        drop_blocked_logins(&limited, &expiry_limiter, &emails[..1], now).await;
        let expired = valid_direct_login(
            &limited,
            &expiry_limiter,
            &world.a.admin,
            now + time::Duration::days(1),
        )
        .await;
        println!(
            "REGRESSION cancellation same-email immediate_ok={} expired_ok={}",
            immediate.is_ok(),
            expired.is_ok()
        );
        assert!(
            immediate.is_ok(),
            "five dropped futures kept the account throttled immediately"
        );
        assert!(
            expired.is_ok(),
            "dropped reservation resurrected an expired account window"
        );
        limited.close().await;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_login_futures_release_global_reservations_after_expiry() -> TestResult {
    with_scratch_and_url(|pool, database_url| async move {
        let world = insert_world(&pool).await;
        let now = OffsetDateTime::now_utc();
        let limited = single_connection_pool(&database_url).await;
        let limiter = certsvc::auth::LoginRateLimiter::default();
        let emails = (0..32)
            .map(|index| format!("cancel-{index}@example.invalid"))
            .collect::<Vec<_>>();
        drop_blocked_logins(&limited, &limiter, &emails, now).await;
        let valid = valid_direct_login(
            &limited,
            &limiter,
            &world.a.admin,
            now + time::Duration::days(1),
        )
        .await;
        println!(
            "REGRESSION cancellation global expired_ok={}",
            valid.is_ok()
        );
        assert!(
            valid.is_ok(),
            "32 dropped futures retained the global in-flight cap after window expiry"
        );
        limited.close().await;
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aborted_axum_login_handlers_release_reservations() -> TestResult {
    with_scratch_and_url(|pool, database_url| async move {
        let world = insert_world(&pool).await;
        let limited = single_connection_pool(&database_url).await;
        let app = certsvc::app_with_environment(limited.clone(), Environment::Test);
        let held_connection = limited.acquire().await?;
        for _ in 0..5 {
            let form = serde_urlencoded::to_string(BTreeMap::from([
                ("email", world.a.admin.email.as_str()),
                ("password", "wrong-password"),
                ("totp", "000000"),
            ]))
            .unwrap();
            let request = Request::builder()
                .method("POST")
                .uri("/portal/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap();
            let mut handler = Box::pin(app.clone().oneshot(request));
            assert_pending(handler.as_mut());
            drop(handler);
        }
        drop(held_connection);

        let form = serde_urlencoded::to_string(BTreeMap::from([
            ("email", world.a.admin.email.as_str()),
            ("password", PASSWORD),
            ("totp", &totp_at(current_timestamp())),
        ]))
        .unwrap();
        let response = request(&app, "POST", "/portal/login", None, Some(form)).await;
        let status = response.status();
        let set_cookie = response.headers().get(header::SET_COOKIE).is_some();
        println!("REGRESSION cancellation actual-Axum status={status} set_cookie={set_cookie}");
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(set_cookie);
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(world.a.admin.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(sessions, 1);
        limited.close().await;
        Ok(())
    })
    .await
}

// TOTP replay (2026-11-26): a code is valid for its own 30 s step plus one
// step of skew either side, so without a record of the accepted step a
// captured code opened a second session for ~90 s.  The rule now is: a
// sign-in succeeds only for a matched step strictly greater than the last
// accepted one, claimed by one conditional UPDATE.

fn step_start(timestamp: u64) -> u64 {
    timestamp - timestamp % 30
}

fn at(timestamp: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(i64::try_from(timestamp).unwrap()).unwrap()
}

async fn direct_login_with_code(
    pool: &PgPool,
    user: &TestUser,
    code: &str,
    now: OffsetDateTime,
) -> Result<certsvc::auth::IssuedSession, certsvc::auth::LoginError> {
    certsvc::auth::login(
        pool,
        &certsvc::auth::LoginRateLimiter::default(),
        &user.email,
        PASSWORD,
        code,
        now,
    )
    .await
}

#[tokio::test]
async fn totp_code_cannot_be_replayed() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let form = serde_urlencoded::to_string(BTreeMap::from([
            ("email", world.a.admin.email.as_str()),
            ("password", PASSWORD),
            ("totp", &totp_at(current_timestamp())),
        ]))
        .unwrap();
        let first = request(&app, "POST", "/portal/login", None, Some(form.clone())).await;
        assert_eq!(first.status(), StatusCode::SEE_OTHER);
        let replay = request(&app, "POST", "/portal/login", None, Some(form)).await;
        let status = replay.status();
        let set_cookie = replay.headers().get(header::SET_COOKIE).is_some();
        let body = body_text(replay).await;
        println!("REGRESSION totp replay status={status} set_cookie={set_cookie}");
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "replayed code was accepted"
        );
        assert!(!set_cookie);
        assert!(body.contains(GENERIC_LOGIN_ERROR));

        let start = step_start(current_timestamp());
        let code = totp_at(start);
        assert!(
            direct_login_with_code(&pool, &world.b.admin, &code, at(start))
                .await
                .is_ok()
        );
        assert!(matches!(
            direct_login_with_code(&pool, &world.b.admin, &code, at(start + 1)).await,
            Err(certsvc::auth::LoginError::Invalid)
        ));
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn totp_concurrent_same_code_single_success() -> TestResult {
    with_scratch(|pool| async move {
        use std::sync::Arc;

        use tokio::{sync::Barrier, task::JoinSet};

        let world = insert_world(&pool).await;
        let start = step_start(current_timestamp());
        let code = totp_at(start);
        let now = at(start);
        let attempts = 8_usize;
        let barrier = Arc::new(Barrier::new(attempts));
        let mut tasks = JoinSet::new();
        for _ in 0..attempts {
            let pool = pool.clone();
            let user = world.a.admin.clone();
            let code = code.clone();
            let barrier = barrier.clone();
            // One limiter per task models several portal replicas, so only
            // the database can serialise the claim.
            tasks.spawn(async move {
                barrier.wait().await;
                direct_login_with_code(&pool, &user, &code, now).await
            });
        }
        let mut ok = 0;
        let mut invalid = 0;
        while let Some(result) = tasks.join_next().await {
            match result.unwrap() {
                Ok(_) => ok += 1,
                Err(certsvc::auth::LoginError::Invalid) => invalid += 1,
                Err(other) => panic!("unexpected login result {other:?}"),
            }
        }
        println!("REGRESSION totp concurrent ok={ok} invalid={invalid}");
        assert_eq!((ok, invalid), (1, attempts - 1));
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(world.a.admin.id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(sessions, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn totp_next_step_accepted_after_use() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let start = step_start(current_timestamp());
        assert!(
            direct_login_with_code(&pool, &world.a.admin, &totp_at(start), at(start))
                .await
                .is_ok()
        );
        let next =
            direct_login_with_code(&pool, &world.a.admin, &totp_at(start + 30), at(start + 30))
                .await;
        assert!(next.is_ok(), "the next step's code must still sign in");
        // A code from the step after that, entered early (+1 skew), is fresh too.
        assert!(direct_login_with_code(
            &pool,
            &world.a.admin,
            &totp_at(start + 60),
            at(start + 31),
        )
        .await
        .is_ok());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn totp_earlier_step_refused_after_later_step() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let start = step_start(current_timestamp());
        // The +1 skew code first (an authenticator clock running ahead) ...
        assert!(
            direct_login_with_code(&pool, &world.a.admin, &totp_at(start + 30), at(start))
                .await
                .is_ok()
        );
        // ... then the current-step code, still inside its window: refused.
        let earlier =
            direct_login_with_code(&pool, &world.a.admin, &totp_at(start), at(start + 1)).await;
        println!("REGRESSION totp earlier-after-later ok={}", earlier.is_ok());
        assert!(matches!(earlier, Err(certsvc::auth::LoginError::Invalid)));
        // A wrong password with a fresh code never burns that code's step.
        let fresh = totp_at(start + 60);
        assert!(matches!(
            certsvc::auth::login(
                &pool,
                &certsvc::auth::LoginRateLimiter::default(),
                &world.a.admin.email,
                "wrong-password",
                &fresh,
                at(start + 31),
            )
            .await,
            Err(certsvc::auth::LoginError::Invalid)
        ));
        assert!(
            direct_login_with_code(&pool, &world.a.admin, &fresh, at(start + 31))
                .await
                .is_ok()
        );
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Plan D Task 4 (2026-11-26): board deactivation and certificate download.
// ---------------------------------------------------------------------------

async fn json_post(
    app: &Router,
    path: &str,
    cookies: &LoginCookies,
    body: serde_json::Value,
) -> Response {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::COOKIE, cookies.header())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn board_state(pool: &PgPool, tenant: Uuid, board: Uuid) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT is_active FROM boards WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(board)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn board_audit_actions(
    pool: &PgPool,
    tenant: Uuid,
) -> Vec<(String, String, serde_json::Value)> {
    sqlx::query_as::<_, (String, String, serde_json::Value)>(
        "SELECT action, actor, details FROM audit \
         WHERE tenant_id = $1 AND action IN ('board_deactivated', 'board_reactivated') \
         ORDER BY chain_seq",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn board_deactivation_is_admin_only_tenant_scoped_csrf_checked_and_audited() -> TestResult {
    with_owner(|pool, owner| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let (a, b) = (world.a.id, world.b.id);
        let (board_a, board_b) = (world.a.resources.board, world.b.resources.board);
        let group_a = sqlx::query_scalar::<_, Uuid>(
            "SELECT group_id FROM boards WHERE tenant_id = $1 AND id = $2",
        )
        .bind(a)
        .bind(board_a)
        .fetch_one(&pool)
        .await?;
        let admin = login(&app, &world.a.admin).await;
        let approver = login(&app, &world.a.approver).await;
        let operator = login(&app, &world.operator).await;
        let deactivate = format!("/portal/tenants/{a}/boards/{board_a}/deactivate");

        for (who, cookies) in [("approver", &approver), ("operator", &operator)] {
            let response = request(
                &app,
                "POST",
                &deactivate,
                Some(cookies),
                Some(form_with_csrf(cookies, &[])),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{who}");
        }
        for path in [
            format!("/portal/tenants/{b}/boards/{board_b}/deactivate"),
            format!("/portal/tenants/{a}/boards/{board_b}/deactivate"),
        ] {
            let response = request(
                &app,
                "POST",
                &path,
                Some(&admin),
                Some(form_with_csrf(&admin, &[])),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let no_csrf = request(&app, "POST", &deactivate, Some(&admin), Some(String::new())).await;
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
        let wrong_csrf = request(
            &app,
            "POST",
            &deactivate,
            Some(&admin),
            Some("csrf_token=wrong".to_owned()),
        )
        .await;
        assert_eq!(wrong_csrf.status(), StatusCode::FORBIDDEN);
        assert!(board_state(&pool, a, board_a).await);
        assert!(board_state(&pool, b, board_b).await);
        assert!(board_audit_actions(&pool, a).await.is_empty());

        sqlx::query("UPDATE bundle_groups SET dirty = false WHERE tenant_id = $1")
            .bind(a)
            .execute(&pool)
            .await?;
        let response = request(
            &app,
            "POST",
            &deactivate,
            Some(&admin),
            Some(form_with_csrf(&admin, &[])),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(!board_state(&pool, a, board_a).await);
        assert!(board_state(&pool, b, board_b).await);
        let dirty = sqlx::query_scalar::<_, bool>(
            "SELECT dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
        )
        .bind(a)
        .bind(group_a)
        .fetch_one(&pool)
        .await?;
        assert!(
            dirty,
            "the bundle must be rebuilt without the board identity"
        );
        let rows = board_audit_actions(&pool, a).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "board_deactivated");
        assert_eq!(rows[0].1, format!("user:{}", world.a.admin.id));
        assert_eq!(rows[0].2["board_id"], board_a.to_string());

        let again = request(
            &app,
            "POST",
            &deactivate,
            Some(&admin),
            Some(form_with_csrf(&admin, &[])),
        )
        .await;
        assert_eq!(again.status(), StatusCode::CONFLICT);
        assert_eq!(board_audit_actions(&pool, a).await.len(), 1);

        // JSON API mirror.
        let reactivated = json_post(
            &app,
            &format!("/portal/api/tenants/{a}/boards/{board_a}/reactivate"),
            &admin,
            serde_json::json!({ "csrf_token": admin.csrf_token }),
        )
        .await;
        assert_eq!(reactivated.status(), StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&body_text(reactivated).await)?;
        assert_eq!(body["is_active"], true);
        assert!(board_state(&pool, a, board_a).await);
        let rows = board_audit_actions(&pool, a).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].0, "board_reactivated");
        let api_approver = json_post(
            &app,
            &format!("/portal/api/tenants/{a}/boards/{board_a}/deactivate"),
            &approver,
            serde_json::json!({ "csrf_token": approver.csrf_token }),
        )
        .await;
        assert_eq!(api_approver.status(), StatusCode::FORBIDDEN);
        assert!(board_state(&pool, b, board_b).await);
        assert!(board_audit_actions(&pool, b).await.is_empty());

        // A board quarantined by migration 0004 (serial NXCB cannot encode)
        // can never be reactivated.
        sqlx::query("ALTER TABLE boards DROP CONSTRAINT boards_nxcb_serial_check")
            .execute(&owner)
            .await?;
        let legacy = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name, is_active) \
             VALUES ($1, $2, $3, $4, 'legacy', false)",
        )
        .bind(legacy)
        .bind(a)
        .bind(group_a)
        .bind("x".repeat(33))
        .execute(&pool)
        .await?;
        sqlx::query(
            "ALTER TABLE boards ADD CONSTRAINT boards_nxcb_serial_check CHECK (\
             octet_length(board_serial) BETWEEN 1 AND 32 AND board_serial ~ '^[ -~]+$') NOT VALID",
        )
        .execute(&owner)
        .await?;
        let legacy_response = request(
            &app,
            "POST",
            &format!("/portal/tenants/{a}/boards/{legacy}/reactivate"),
            Some(&admin),
            Some(form_with_csrf(&admin, &[])),
        )
        .await;
        assert_eq!(legacy_response.status(), StatusCode::CONFLICT);
        assert!(!board_state(&pool, a, legacy).await);
        assert_eq!(board_audit_actions(&pool, a).await.len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn certificate_pem_download_is_tenant_scoped_and_role_checked() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let (a, b) = (world.a.id, world.b.id);
        let (cert_a, cert_b) = (world.a.resources.certificate, world.b.resources.certificate);
        let admin = login(&app, &world.a.admin).await;
        let approver = login(&app, &world.a.approver).await;
        let operator = login(&app, &world.operator).await;
        for base in ["/portal/tenants", "/portal/api/tenants"] {
            let path = format!("{base}/{a}/certificates/{cert_a}/certificate.pem");
            for (who, cookies) in [("admin", &admin), ("approver", &approver)] {
                let response = get(&app, &path, Some(cookies)).await;
                assert_eq!(response.status(), StatusCode::OK, "{who} {path}");
                assert_eq!(
                    response.headers().get(header::CONTENT_TYPE).unwrap(),
                    "application/x-pem-file",
                    "{path}"
                );
                assert_eq!(
                    response.headers().get(header::CACHE_CONTROL).unwrap(),
                    "no-store"
                );
                let body = body_text(response).await;
                // insert_resources stores the DER `30 00`.
                assert_eq!(
                    body,
                    "-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n"
                );
                assert!(!body.contains("PRIVATE"));
            }
            assert_eq!(
                get(&app, &path, Some(&operator)).await.status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
            for other in [
                format!("{base}/{b}/certificates/{cert_b}/certificate.pem"),
                format!("{base}/{a}/certificates/{cert_b}/certificate.pem"),
                format!("{base}/{a}/certificates/{}/certificate.pem", Uuid::new_v4()),
            ] {
                assert_eq!(
                    get(&app, &other, Some(&admin)).await.status(),
                    StatusCode::NOT_FOUND,
                    "{other}"
                );
            }
        }
        Ok(())
    })
    .await
}

fn throttle_key(email: &str) -> Vec<u8> {
    certsvc::auth::account_key(&certsvc::auth::DEV_ACCOUNT_KEY, email).to_vec()
}

/// One sign-in POST through the real route, from TCP peer `peer`.
async fn login_from_peer(
    app: &Router,
    email: &str,
    password: &str,
    totp: &str,
    peer: &str,
) -> Response {
    let form = serde_urlencoded::to_string(BTreeMap::from([
        ("email", email),
        ("password", password),
        ("totp", totp),
    ]))
    .unwrap();
    let mut request = Request::builder()
        .method("POST")
        .uri("/portal/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form))
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        format!("{peer}:4711")
            .parse::<std::net::SocketAddr>()
            .unwrap(),
    ));
    app.clone().oneshot(request).await.unwrap()
}

/// Final-fix2 review N-1 and final-fix3 review F-2, through the real route
/// with client addresses: guesses against the victim interleaved with a
/// flood of other addresses keep the victim limited; the counter survives a
/// restart (a new app on the same database); a locked known address and a
/// locked unknown address answer identically; the window's end releases
/// the victim and a successful sign-in clears its counter.
#[tokio::test]
async fn account_limit_is_durable_and_cannot_be_flooded_away() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let victim = &world.a.approver;
        let first = app(&pool);
        for round in 0..4 {
            let response =
                login_from_peer(&first, &victim.email, "wrong", "000000", "198.51.100.50").await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            for index in 0..5 {
                login_from_peer(
                    &first,
                    &format!("flood-{round}-{index}@example.invalid"),
                    "wrong",
                    "000000",
                    &format!("203.0.113.{}", round * 5 + index),
                )
                .await;
            }
        }
        // Restart: a new app (new in-memory limiter), the same database.
        let restarted = app(&pool);
        let fifth =
            login_from_peer(&restarted, &victim.email, "wrong", "000000", "198.51.100.51").await;
        assert_eq!(fifth.status(), StatusCode::UNAUTHORIZED);
        // Locked: correct credentials are refused too, as a plain 401.
        let locked = login_from_peer(
            &restarted,
            &victim.email,
            PASSWORD,
            &totp_at(current_timestamp()),
            "198.51.100.52",
        )
        .await;
        assert_eq!(locked.status(), StatusCode::UNAUTHORIZED);
        assert!(locked.headers().get(header::SET_COOKIE).is_none());
        let locked_headers = locked
            .headers()
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect::<Vec<_>>();
        let locked_body = body_text(locked).await;
        // An unknown address locks exactly like a known one (no oracle).
        for _ in 0..5 {
            login_from_peer(&restarted, "nobody@example.invalid", "x", "000000", "198.51.100.53")
                .await;
        }
        let unknown =
            login_from_peer(&restarted, "nobody@example.invalid", "x", "000000", "198.51.100.54")
                .await;
        assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);
        let unknown_headers = unknown
            .headers()
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(unknown_headers, locked_headers);
        assert_eq!(
            body_text(unknown).await.replace("nobody@example.invalid", ""),
            locked_body.replace(&victim.email, "")
        );
        for email in [victim.email.as_str(), "nobody@example.invalid"] {
            let failures: i32 =
                sqlx::query_scalar("SELECT failures FROM login_throttle WHERE email_key = $1")
                    .bind(throttle_key(email))
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(failures, 5, "{email}");
        }
        // The window runs on the database clock: move it back to let it end.
        sqlx::query(
            "UPDATE login_throttle SET window_started_at = window_started_at - interval '6 minutes'",
        )
        .execute(&pool)
        .await?;
        let released = login_from_peer(
            &restarted,
            &victim.email,
            PASSWORD,
            &totp_at(current_timestamp()),
            "198.51.100.55",
        )
        .await;
        assert_eq!(released.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM login_throttle WHERE email_key = $1")
                .bind(throttle_key(&victim.email))
                .fetch_one(&pool)
                .await?,
            0,
            "a successful sign-in clears the counter"
        );
        assert!(certsvc::auth::prune_login_throttle(&pool, 100).await? >= 1);
        Ok(())
    })
    .await
}

/// The source limiter through the real route: one client address gets 30
/// failed sign-ins per window (spread over fresh addresses), then 429; a
/// different client address is unaffected.
#[tokio::test]
async fn source_limit_applies_to_the_client_address() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        for index in 0..30 {
            let response = login_from_peer(
                &app,
                &format!("spray-{index}@example.invalid"),
                "wrong",
                "000000",
                "192.0.2.77",
            )
            .await;
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {index}"
            );
        }
        let throttled = login_from_peer(
            &app,
            "spray-last@example.invalid",
            "wrong",
            "000000",
            "192.0.2.77",
        )
        .await;
        assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
        let other = login_from_peer(
            &app,
            &world.a.admin.email,
            PASSWORD,
            &totp_at(current_timestamp()),
            "192.0.2.78",
        )
        .await;
        assert_eq!(other.status(), StatusCode::SEE_OTHER);
        Ok(())
    })
    .await
}

/// Merge-gate M-9: case and whitespace variants of one address share one
/// counter, and an unknown address locks after the limit (identically).
#[tokio::test]
async fn address_variants_share_a_counter_and_unknown_addresses_lock() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let email = world.a.admin.email.clone();
        let variants = [
            email.clone(),
            email.to_uppercase(),
            format!("  {email}"),
            format!("{}\t", email.to_uppercase()),
            format!(" {email} "),
        ];
        for (index, variant) in variants.iter().enumerate() {
            let response = login_from_peer(
                &app,
                variant,
                "wrong",
                "000000",
                &format!("198.51.100.{index}"),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let failures: i32 =
            sqlx::query_scalar("SELECT failures FROM login_throttle WHERE email_key = $1")
                .bind(throttle_key(&email))
                .fetch_one(&pool)
                .await?;
        assert_eq!(failures, 5, "one counter for every variant");
        let locked = login_from_peer(
            &app,
            &email,
            PASSWORD,
            &totp_at(current_timestamp()),
            "198.51.100.9",
        )
        .await;
        assert_eq!(locked.status(), StatusCode::UNAUTHORIZED);
        for index in 0..6 {
            let response = login_from_peer(
                &app,
                "Ghost@Example.Invalid",
                "wrong",
                "000000",
                &format!("198.51.100.{}", 20 + index),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let ghost: i32 =
            sqlx::query_scalar("SELECT failures FROM login_throttle WHERE email_key = $1")
                .bind(throttle_key("ghost@example.invalid"))
                .fetch_one(&pool)
                .await?;
        assert_eq!(ghost, 5, "an unknown address locks after the limit");
        Ok(())
    })
    .await
}

/// Zero-trust plan Task 7 fix round 1: the six zero-trust client routes
/// (page, list API, request form + API, decision form + API) under the RBAC
/// matrix: another tenant's user gets 404, an operator and the wrong
/// hospital role get 403, a missing or wrong CSRF token gets 403, and
/// nothing changes.
#[tokio::test]
async fn zt_client_routes_rbac_matrix() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let a = world.a.id;
        let zt_request = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO zt_client_requests \
             (id, tenant_id, request_kind, requested_by, certificate_id, scope_mask) \
             VALUES ($1, $2, 'grant', $3, $4, 1)",
        )
        .bind(zt_request)
        .bind(a)
        .bind(world.a.admin.id)
        .bind(world.a.resources.certificate)
        .execute(&pool)
        .await?;
        let admin = login(&app, &world.a.admin).await;
        let approver = login(&app, &world.a.approver).await;
        let other_admin = login(&app, &world.b.admin).await;
        let other_approver = login(&app, &world.b.approver).await;
        let operator = login(&app, &world.operator).await;

        // Reads: admin and approver of the tenant only.
        for path in [
            format!("/portal/tenants/{a}/zt-clients"),
            format!("/portal/api/tenants/{a}/zt-clients"),
        ] {
            for (who, cookies, status) in [
                ("admin", &admin, StatusCode::OK),
                ("approver", &approver, StatusCode::OK),
                ("other admin", &other_admin, StatusCode::NOT_FOUND),
                ("operator", &operator, StatusCode::FORBIDDEN),
            ] {
                let response = get(&app, &path, Some(cookies)).await;
                assert_eq!(response.status(), status, "{who} GET {path}");
            }
        }

        // Filing a request: admins of the tenant only, CSRF required.
        let form_path = format!("/portal/tenants/{a}/zt-clients/requests");
        let api_path = format!("/portal/api/tenants/{a}/zt-clients/requests");
        let fields = [("kind", "revoke"), ("client_id", "1")];
        for (who, cookies, status) in [
            ("approver", &approver, StatusCode::FORBIDDEN),
            ("operator", &operator, StatusCode::FORBIDDEN),
            ("other admin", &other_admin, StatusCode::NOT_FOUND),
        ] {
            let response = request(
                &app,
                "POST",
                &form_path,
                Some(cookies),
                Some(form_with_csrf(cookies, &fields)),
            )
            .await;
            assert_eq!(response.status(), status, "{who} form");
            let response = json_post(
                &app,
                &api_path,
                cookies,
                serde_json::json!({
                    "csrf_token": cookies.csrf_token, "kind": "revoke", "client_id": 1
                }),
            )
            .await;
            assert_eq!(response.status(), status, "{who} api");
        }
        let no_csrf = request(
            &app,
            "POST",
            &form_path,
            Some(&admin),
            Some("kind=revoke&client_id=1".to_owned()),
        )
        .await;
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
        let wrong_csrf = json_post(
            &app,
            &api_path,
            &admin,
            serde_json::json!({ "csrf_token": "wrong", "kind": "revoke", "client_id": 1 }),
        )
        .await;
        assert_eq!(wrong_csrf.status(), StatusCode::FORBIDDEN);

        // Deciding: an approver of the tenant only (withdraw: the requester).
        let decide_form = format!("/portal/tenants/{a}/zt-clients/requests/{zt_request}/approve");
        let decide_api =
            format!("/portal/api/tenants/{a}/zt-clients/requests/{zt_request}/approve");
        for (who, cookies, status) in [
            ("admin", &admin, StatusCode::FORBIDDEN),
            ("operator", &operator, StatusCode::FORBIDDEN),
            ("other approver", &other_approver, StatusCode::NOT_FOUND),
        ] {
            let response = request(
                &app,
                "POST",
                &decide_form,
                Some(cookies),
                Some(form_with_csrf(cookies, &[])),
            )
            .await;
            assert_eq!(response.status(), status, "{who} decide form");
            let response = json_post(
                &app,
                &decide_api,
                cookies,
                serde_json::json!({ "csrf_token": cookies.csrf_token }),
            )
            .await;
            assert_eq!(response.status(), status, "{who} decide api");
        }
        let no_csrf = request(
            &app,
            "POST",
            &decide_form,
            Some(&approver),
            Some(String::new()),
        )
        .await;
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
        let wrong_csrf = json_post(
            &app,
            &decide_api,
            &approver,
            serde_json::json!({ "csrf_token": "wrong" }),
        )
        .await;
        assert_eq!(wrong_csrf.status(), StatusCode::FORBIDDEN);

        let status: String =
            sqlx::query_scalar("SELECT status FROM zt_client_requests WHERE id = $1")
                .bind(zt_request)
                .fetch_one(&pool)
                .await?;
        assert_eq!(status, "pending");
        let requests: i64 = sqlx::query_scalar("SELECT count(*) FROM zt_client_requests")
            .fetch_one(&pool)
            .await?;
        assert_eq!(requests, 1);
        let clients: i64 = sqlx::query_scalar("SELECT count(*) FROM zt_clients")
            .fetch_one(&pool)
            .await?;
        assert_eq!(clients, 0);
        Ok(())
    })
    .await
}

/// Device management (`nxmdm 2`, migration 0023): admins and approvers of
/// the tenant read; an admin sets the device id, uploads and withdraws; an
/// approver decides; every change needs the CSRF token.  What an upload must
/// hold is `tests/mdm_admin.rs`.
#[tokio::test]
async fn device_routes_rbac_matrix() -> TestResult {
    with_scratch(|pool| async move {
        let world = insert_world(&pool).await;
        let app = app(&pool);
        let (a, board) = (world.a.id, world.a.resources.board);
        let profile = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO mdm_profiles \
             (id, tenant_id, board_id, device_id, seq, body, signature, uploaded_by) \
             VALUES ($1, $2, $3, 'bed', 1, $4, 'test-only', $5)",
        )
        .bind(profile)
        .bind(a)
        .bind(board)
        .bind(
            "nxmdm 2\ndevice bed\nseq 1\nexpires 2099-01-01T00:00Z\nlock on # <b>x</b>\nend\n"
                .as_bytes(),
        )
        .bind(world.a.admin.id)
        .execute(&pool)
        .await?;
        let admin = login(&app, &world.a.admin).await;
        let approver = login(&app, &world.a.approver).await;
        let other_admin = login(&app, &world.b.admin).await;
        let other_approver = login(&app, &world.b.approver).await;
        let operator = login(&app, &world.operator).await;

        let list = format!("tenants/{a}/devices");
        let one = format!("{list}/{board}");
        for path in [&list, &one] {
            for path in [format!("/portal/{path}"), format!("/portal/api/{path}")] {
                for (who, cookies, status) in [
                    ("admin", &admin, StatusCode::OK),
                    ("approver", &approver, StatusCode::OK),
                    ("other admin", &other_admin, StatusCode::NOT_FOUND),
                    ("operator", &operator, StatusCode::FORBIDDEN),
                ] {
                    let response = get(&app, &path, Some(cookies)).await;
                    assert_eq!(response.status(), status, "{who} GET {path}");
                }
            }
        }
        // A board of another tenant is not found under one's own.
        let foreign = format!("/portal/tenants/{}/devices/{board}", world.b.id);
        let response = get(&app, &foreign, Some(&other_admin)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // The approver sees the content in words and the button; the admin
        // the upload form; names are escaped, comments never shown.
        let page = format!("/portal/{one}");
        let seen = body_text(get(&app, &page, Some(&approver)).await).await;
        assert!(seen.contains("LOCKS the device&#39;s console"), "{seen}");
        assert!(seen.contains(&format!("/profiles/{profile}/approve")));
        assert!(!seen.contains("<script>board-name") && !seen.contains("x&lt;"));
        assert!(!seen.contains("name=\"device_id\""));
        let seen = body_text(get(&app, &page, Some(&admin)).await).await;
        assert!(seen.contains("name=\"device_id\""));
        assert!(!seen.contains(&format!("/profiles/{profile}/approve")));
        assert!(seen.contains(&format!("/profiles/{profile}/withdraw")));

        // Changes: role, tenant, then CSRF.
        let admins = [
            ("approver", &approver, StatusCode::FORBIDDEN),
            ("operator", &operator, StatusCode::FORBIDDEN),
            ("other admin", &other_admin, StatusCode::NOT_FOUND),
        ];
        let approvers = [
            ("admin", &admin, StatusCode::FORBIDDEN),
            ("operator", &operator, StatusCode::FORBIDDEN),
            ("other approver", &other_approver, StatusCode::NOT_FOUND),
        ];
        let decision = |word| format!("{one}/profiles/{profile}/{word}");
        for (path, right, others) in [
            (format!("{one}/device-id"), &admin, &admins),
            (format!("{one}/profiles"), &admin, &admins),
            (decision("withdraw"), &admin, &admins),
            (decision("approve"), &approver, &approvers),
            (decision("refuse"), &approver, &approvers),
        ] {
            let fields = [("device_id", "bed"), ("profile", "x"), ("reason", "x")];
            let form = format!("/portal/{path}");
            let api = format!("/portal/api/{path}");
            for (who, cookies, status) in others {
                let fields = Some(form_with_csrf(cookies, &fields));
                let response = request(&app, "POST", &form, Some(cookies), fields).await;
                assert_eq!(response.status(), *status, "{who} POST {form}");
                let body = serde_json::json!({
                    "csrf_token": cookies.csrf_token,
                    "device_id": "bed", "profile": "x", "reason": "x"
                });
                let response = json_post(&app, &api, cookies, body).await;
                assert_eq!(response.status(), *status, "{who} POST {api}");
            }
            let fields = Some("device_id=bed&profile=x&reason=x".to_owned());
            let response = request(&app, "POST", &form, Some(right), fields).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "no CSRF {form}");
            let body = serde_json::json!({
                "csrf_token": "wrong", "device_id": "bed", "profile": "x", "reason": "x"
            });
            let response = json_post(&app, &api, right, body).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "wrong CSRF {api}");
        }
        let left: (String, i64) = sqlx::query_as(
            "SELECT status, (SELECT count(*) FROM mdm_boards) FROM mdm_profiles WHERE id = $1",
        )
        .bind(profile)
        .fetch_one(&pool)
        .await?;
        assert_eq!(left, ("pending".to_owned(), 0), "nothing changed");

        // The right people, through the pages.
        let fields = form_with_csrf(&admin, &[("device_id", "bed")]);
        let path = format!("/portal/{one}/device-id");
        let response = request(&app, "POST", &path, Some(&admin), Some(fields)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let fields = form_with_csrf(&admin, &[("profile", &"A+/".repeat(16_000))]);
        let path = format!("/portal/{one}/profiles");
        let response = request(&app, "POST", &path, Some(&admin), Some(fields)).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let fields = form_with_csrf(&approver, &[("reason", "not now")]);
        let path = format!("/portal/{}", decision("refuse"));
        let response = request(&app, "POST", &path, Some(&approver), Some(fields)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let seen = body_text(get(&app, &page, Some(&admin)).await).await;
        assert!(seen.contains("Refused: not now"), "{seen}");
        Ok(())
    })
    .await
}
