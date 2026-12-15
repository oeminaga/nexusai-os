//! Production gate "graceful shutdown" (CR-008; SOC 2 CC7.4, ISO 27001
//! A.8.14, IEC 62304 §5.5): SIGTERM drains approvals and revocations that
//! are already running instead of cutting them like a process death, new
//! work is refused while draining, and a multi-target revocation stops only
//! BETWEEN OpenBao calls (design ruling 4), on the abandoned-revocation path
//! of migration 0013 that converges on retry.
//!
//! OpenBao's revoke endpoint is a local slow stub here (`SlowBao`): issuance
//! still uses the real test OpenBao (`CERTSVC_TEST_OPENBAO_ADDR`), the
//! revocations go to the stub, which reports every request it receives and
//! every answer it sends, so the tests synchronise on those events rather
//! than on sleeps.

mod common;

use std::{
    collections::BTreeMap,
    env,
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use certsvc::{
    auth,
    config::Environment,
    issuance::{self, Actor, IssueInput, OpenBaoLimits, RevocationScope},
    model::{CertificateKind, TenantScope},
    openbao::{self, OpenBaoClient},
    portal::AppState,
    shutdown::Shutdown,
};
use common::{Migrate, TestDb, TestResult};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
    task::JoinHandle,
};
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;
use uuid::Uuid;

const PASSWORD: &str = "disposable-shutdown-test-only-password";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
/// Upper bound on any single wait in these tests (never a synchronisation
/// sleep: every wait is for an event and fails the test when it expires).
const BOUND: Duration = Duration::from_secs(40);

fn real_openbao() -> OpenBaoClient {
    let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
        .unwrap_or_else(|_| "http://127.0.0.1:58202".to_owned());
    let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
        .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
    OpenBaoClient::new(&address, &token, Environment::Test).expect("OpenBao test client")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BaoEvent {
    Received,
    Answered,
}

/// A local OpenBao stand-in that answers every request with `200 {}` after
/// a delay (the PKI revoke endpoint's success shape; certsvc ignores the
/// body).  Call `n` (0-based, in accept order) waits `delays[n]`, the last
/// entry for every later call.  One request per connection
/// (`Connection: close`).  `received` counts the requests it read.
struct SlowBao {
    address: SocketAddr,
    delays: Arc<Mutex<Vec<Duration>>>,
    received: Arc<AtomicUsize>,
    events: mpsc::UnboundedReceiver<BaoEvent>,
    server: JoinHandle<()>,
}

impl SlowBao {
    async fn start(delay: Duration) -> Self {
        Self::start_with_delays(vec![delay]).await
    }

    async fn start_with_delays(delays: Vec<Duration>) -> Self {
        assert!(!delays.is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let delays = Arc::new(Mutex::new(delays));
        let received = Arc::new(AtomicUsize::new(0));
        let (sender, events) = mpsc::unbounded_channel();
        let (shared_delays, shared_received) = (delays.clone(), received.clone());
        let server = tokio::spawn(async move {
            let mut call = 0_usize;
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let sender = sender.clone();
                let delay = {
                    let delays = shared_delays.lock().unwrap();
                    delays[call.min(delays.len() - 1)]
                };
                call += 1;
                let received = shared_received.clone();
                tokio::spawn(async move {
                    if read_request(&mut stream).await.is_none() {
                        return;
                    }
                    received.fetch_add(1, Ordering::SeqCst);
                    let _ = sender.send(BaoEvent::Received);
                    tokio::time::sleep(delay).await;
                    let answered = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                              Content-Length: 2\r\nConnection: close\r\n\r\n{}",
                        )
                        .await;
                    let _ = stream.shutdown().await;
                    if answered.is_ok() {
                        let _ = sender.send(BaoEvent::Answered);
                    }
                });
            }
        });
        Self {
            address,
            delays,
            received,
            events,
            server,
        }
    }

    fn received(&self) -> usize {
        self.received.load(Ordering::SeqCst)
    }

    fn client(&self) -> OpenBaoClient {
        OpenBaoClient::new(
            &format!("http://{}", self.address),
            "slow-bao-test-only-token",
            Environment::Test,
        )
        .unwrap()
    }

    /// Every call accepted from now on waits `delay`.
    fn set_delay(&self, delay: Duration) {
        *self.delays.lock().unwrap() = vec![delay];
    }

    async fn next(&mut self, expected: BaoEvent) {
        loop {
            let event = tokio::time::timeout(BOUND, self.events.recv())
                .await
                .expect("stub event within the bound")
                .expect("stub alive");
            if event == expected {
                return;
            }
        }
    }
}

impl Drop for SlowBao {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<()> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if bytes.len() >= end + 4 + length {
                return Some(());
            }
        }
        if bytes.len() > 64 * 1024 {
            return None;
        }
    }
}

#[derive(Clone)]
struct User {
    id: Uuid,
    email: String,
}

struct World {
    tenant: Uuid,
    group: Uuid,
    board: Uuid,
    admin: User,
    approver: User,
}

impl World {
    fn admin_actor(&self) -> Actor {
        Actor::new(self.admin.id, self.tenant)
    }

    fn approver_actor(&self) -> Actor {
        Actor::new(self.approver.id, self.tenant)
    }
}

fn password_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| auth::hash_password(PASSWORD).unwrap())
}

async fn insert_user(pool: &PgPool, tenant: Uuid, role: &str) -> User {
    let id = Uuid::new_v4();
    let email = format!("{role}-{id}@example.invalid");
    sqlx::query(
        "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tenant)
    .bind(&email)
    .bind(role)
    .bind(password_hash())
    .bind(TOTP_SECRET)
    .execute(pool)
    .await
    .unwrap();
    User { id, email }
}

async fn make_world(pool: &PgPool, approval_mode: &str) -> World {
    let tenant = Uuid::new_v4();
    let group = Uuid::new_v4();
    let board = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("hospital-{}", tenant.simple()))
        .bind("Shutdown Test Hospital")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO policies \
         (tenant_id, board_quota, workstation_quota, approval_mode) VALUES ($1, 32, 32, $2)",
    )
    .bind(tenant)
    .bind(approval_mode)
    .execute(pool)
    .await
    .unwrap();
    let admin = insert_user(pool, tenant, "hospital_admin").await;
    let approver = insert_user(pool, tenant, "hospital_approver").await;
    sqlx::query(
        "INSERT INTO boards \
         (id, tenant_id, group_id, board_serial, display_name, enrolled_by) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(board)
    .bind(tenant)
    .bind(group)
    .bind(Uuid::new_v4().simple().to_string())
    .bind("Shutdown Test Board")
    .bind(admin.id)
    .execute(pool)
    .await
    .unwrap();
    {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        let _guard = LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        openbao::provision_dev_issuer(
            pool,
            &real_openbao(),
            TenantScope::new(tenant),
            "shared",
            Environment::Test,
        )
        .await
        .unwrap();
    }
    World {
        tenant,
        group,
        board,
        admin,
        approver,
    }
}

fn board_csr() -> Vec<u8> {
    let key = KeyPair::generate().unwrap();
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, "shutdown-board");
    let mut params = CertificateParams::new(vec!["shutdown.invalid".to_owned()]).unwrap();
    params.distinguished_name = distinguished;
    params.subject_alt_names = vec![SanType::DnsName("shutdown.invalid".try_into().unwrap())];
    params.serialize_request(&key).unwrap().der().to_vec()
}

/// A board certificate issued by the REAL test OpenBao (approval off for
/// issuance under both modes used here).
async fn issued_board(pool: &PgPool, world: &World) -> Uuid {
    let outcome = issuance::submit_issue(
        pool,
        &real_openbao(),
        world.admin_actor(),
        IssueInput {
            certificate_kind: CertificateKind::Board,
            group_id: world.group,
            board_id: Some(world.board),
            csr: board_csr(),
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome.status, "issued", "{outcome:?}");
    outcome.certificate_id.unwrap()
}

/// `count` workstation certificates on the same key as `named` (copies of
/// its DER under fresh serials, as tests/issuance.rs does for phantoms), so
/// a key-scope revocation of `named` has `count + 1` OpenBao targets.  The
/// stub answers 200 for any serial.
async fn key_siblings(pool: &PgPool, world: &World, named: Uuid, count: usize) -> Vec<String> {
    let row = sqlx::query(
        "SELECT certificate_der, public_key_der, issuing_ca_id FROM certificates \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(world.tenant)
    .bind(named)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut serials = Vec::new();
    for _ in 0..count {
        let serial = format!("7f{}", Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO certificates \
             (id, tenant_id, group_id, serial, kind, certificate_der, public_key_der, \
              not_before, not_after, issuing_ca_id) \
             VALUES ($1, $2, $3, $4, 'workstation', $5, $6, now() - interval '1 hour', \
                     now() + interval '30 days', $7)",
        )
        .bind(Uuid::new_v4())
        .bind(world.tenant)
        .bind(world.group)
        .bind(&serial)
        .bind(row.get::<Vec<u8>, _>("certificate_der"))
        .bind(row.get::<Vec<u8>, _>("public_key_der"))
        .bind(row.get::<Uuid, _>("issuing_ca_id"))
        .execute(pool)
        .await
        .unwrap();
        serials.push(serial);
    }
    serials
}

fn portal(pool: &PgPool, client: OpenBaoClient, shutdown: &Shutdown) -> Router {
    certsvc::app_with_state(
        AppState::with_openbao(pool.clone(), Environment::Test, client)
            .with_shutdown(shutdown.clone()),
    )
}

struct Cookies {
    session: String,
    csrf: String,
    csrf_token: String,
}

fn totp() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    TOTP::new(
        Algorithm::SHA1,
        6,
        1,
        30,
        Secret::Encoded(TOTP_SECRET.to_owned()).to_bytes().unwrap(),
    )
    .unwrap()
    .generate(timestamp)
}

async fn login(app: &Router, user: &User) -> Cookies {
    let form = serde_urlencoded::to_string(BTreeMap::from([
        ("email", user.email.as_str()),
        ("password", PASSWORD),
        ("totp", &totp()),
    ]))
    .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/portal/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let mut session = None;
    let mut csrf = None;
    for value in response.headers().get_all(header::SET_COOKIE) {
        let value = value.to_str().unwrap();
        if value.starts_with("certsvc_session=") {
            session = Some(value.split(';').next().unwrap().to_owned());
        } else if value.starts_with("certsvc_csrf=") {
            csrf = Some(value.split(';').next().unwrap().to_owned());
        }
    }
    let csrf = csrf.unwrap();
    Cookies {
        session: session.unwrap(),
        csrf_token: csrf.split_once('=').unwrap().1.to_owned(),
        csrf,
    }
}

/// A JSON POST through the router, in its own task (a request the test
/// keeps running while it begins the drain).
fn post_json(app: &Router, path: String, cookies: &Cookies, body: Value) -> JoinHandle<Response> {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(
            header::COOKIE,
            format!("{}; {}", cookies.session, cookies.csrf),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let app = app.clone();
    tokio::spawn(async move { app.oneshot(request).await.unwrap() })
}

fn post_form(app: &Router, path: String, cookies: &Cookies) -> JoinHandle<Response> {
    let body = serde_urlencoded::to_string([("csrf_token", cookies.csrf_token.as_str())]).unwrap();
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(
            header::COOKIE,
            format!("{}; {}", cookies.session, cookies.csrf),
        )
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    let app = app.clone();
    tokio::spawn(async move { app.oneshot(request).await.unwrap() })
}

async fn finished(request: JoinHandle<Response>) -> Response {
    tokio::time::timeout(BOUND, request)
        .await
        .expect("request ends within the bound")
        .unwrap()
}

async fn json_body(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn revoke_path(world: &World, certificate: Uuid) -> String {
    format!(
        "/portal/api/tenants/{}/certificates/{certificate}/revoke",
        world.tenant
    )
}

fn approve_path(world: &World, request: Uuid) -> String {
    format!(
        "/portal/api/tenants/{}/requests/{request}/approve",
        world.tenant
    )
}

async fn certificate_status(pool: &PgPool, world: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM certificates WHERE tenant_id = $1 AND id = $2")
        .bind(world.tenant)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn audit_count(pool: &PgPool, world: &World, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = $2")
        .bind(world.tenant)
        .bind(action)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// `(status, retry_needed, openbao_revoked_serials)` of a request.
async fn request_state(pool: &PgPool, world: &World, id: Uuid) -> (String, bool, Vec<String>) {
    sqlx::query_as(
        "SELECT status, retry_needed, openbao_revoked_serials FROM requests \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(world.tenant)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn revocation_failure_details(pool: &PgPool, world: &World) -> Value {
    sqlx::query_scalar(
        "SELECT details FROM audit WHERE tenant_id = $1 \
         AND action = 'certificate_revocation_failed' ORDER BY id DESC LIMIT 1",
    )
    .bind(world.tenant)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A pending key-scope revocation of `named` (approval mode
/// `revoke+recovery`; filing it calls no OpenBao).
async fn pending_key_revocation(
    pool: &PgPool,
    world: &World,
    named: Uuid,
    client: &OpenBaoClient,
) -> Uuid {
    let pending = issuance::request_revocation(
        pool,
        client,
        world.admin_actor(),
        named,
        "key compromised",
        Some(RevocationScope::Key),
    )
    .await
    .unwrap();
    assert_eq!(pending.status, "pending");
    pending.request_id
}

fn assert_retry_after(response: &Response) {
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()),
        Some("5")
    );
}

#[tokio::test]
async fn revocation_in_flight_completes_after_drain_begins() -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            let world = make_world(&pool, "off").await;
            let certificate = issued_board(&pool, &world).await;
            let mut bao = SlowBao::start(Duration::from_secs(2)).await;
            let shutdown = Shutdown::new();
            let app = portal(&pool, bao.client(), &shutdown);
            let admin = login(&app, &world.admin).await;
            let request = post_json(
                &app,
                revoke_path(&world, certificate),
                &admin,
                json!({"csrf_token": admin.csrf_token, "reason": "decommissioned"}),
            );
            // The OpenBao call is in flight when the drain begins.
            bao.next(BaoEvent::Received).await;
            shutdown.begin();
            let response = finished(request).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(json_body(response).await["status"], "issued");
            assert_eq!(
                certificate_status(&pool, &world, certificate).await,
                "revoked"
            );
            assert_eq!(shutdown.wait(Duration::from_secs(10)).await, 0);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn new_work_is_refused_while_draining() -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            let world = make_world(&pool, "revoke+recovery").await;
            let named = issued_board(&pool, &world).await;
            let bao = SlowBao::start(Duration::ZERO).await;
            let request = pending_key_revocation(&pool, &world, named, &bao.client()).await;
            let shutdown = Shutdown::new();
            let app = portal(&pool, bao.client(), &shutdown);
            let approver = login(&app, &world.approver).await;
            shutdown.begin();
            // JSON and HTML routes alike: 503 + Retry-After.
            let api = finished(post_json(
                &app,
                approve_path(&world, request),
                &approver,
                json!({"csrf_token": approver.csrf_token}),
            ))
            .await;
            assert_retry_after(&api);
            let html = finished(post_form(
                &app,
                format!(
                    "/portal/tenants/{}/requests/{request}/approve",
                    world.tenant
                ),
                &approver,
            ))
            .await;
            assert_retry_after(&html);
            assert_eq!(
                audit_count(&pool, &world, "certificate_revocation_started").await,
                0
            );
            assert_eq!(request_state(&pool, &world, request).await.0, "pending");
            assert_eq!(certificate_status(&pool, &world, named).await, "issued");
            assert_eq!(shutdown.wait(Duration::from_secs(1)).await, 0);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn healthz_is_503_while_draining() -> TestResult {
    TestDb::create(4, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            let shutdown = Shutdown::new();
            let app = certsvc::app_with_state(
                AppState::new(pool.clone(), Environment::Test).with_shutdown(shutdown.clone()),
            );
            let health = || async {
                app.clone()
                    .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
                    .await
                    .unwrap()
            };
            assert_eq!(health().await.status(), StatusCode::OK);
            shutdown.begin();
            let draining = health().await;
            assert_eq!(draining.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(json_body(draining).await, json!({"status": "draining"}));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn grace_expiry_reports_abandoned_count() -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            let world = make_world(&pool, "off").await;
            let certificate = issued_board(&pool, &world).await;
            let mut bao = SlowBao::start(Duration::from_secs(5)).await;
            let shutdown = Shutdown::new();
            let app = portal(&pool, bao.client(), &shutdown);
            let admin = login(&app, &world.admin).await;
            let request = post_json(
                &app,
                revoke_path(&world, certificate),
                &admin,
                json!({"csrf_token": admin.csrf_token, "reason": "decommissioned"}),
            );
            bao.next(BaoEvent::Received).await;
            shutdown.begin();
            let started = Instant::now();
            assert_eq!(shutdown.wait(Duration::from_millis(500)).await, 1);
            assert!(started.elapsed() < Duration::from_secs(3));
            // What an abandoned task leaves behind: the started row.
            assert_eq!(
                audit_count(&pool, &world, "certificate_revocation_started").await,
                1
            );
            // The task itself still runs to completion in this process
            // (only process exit would cut it); let it finish before the
            // scratch database is dropped.
            assert_eq!(finished(request).await.status(), StatusCode::OK);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn multi_target_revocation_stops_between_targets() -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            let world = make_world(&pool, "revoke+recovery").await;
            let named = issued_board(&pool, &world).await;
            let siblings = key_siblings(&pool, &world, named, 2).await;
            let mut bao = SlowBao::start(Duration::from_secs(1)).await;
            let request = pending_key_revocation(&pool, &world, named, &bao.client()).await;
            let shutdown = Shutdown::new();
            let app = portal(&pool, bao.client(), &shutdown);
            let approver = login(&app, &world.approver).await;
            let approval = post_json(
                &app,
                approve_path(&world, request),
                &approver,
                json!({"csrf_token": approver.csrf_token}),
            );
            bao.next(BaoEvent::Answered).await;
            shutdown.begin();
            let response = finished(approval).await;
            assert_retry_after(&response);
            assert_eq!(shutdown.wait(Duration::from_secs(10)).await, 0);
            // Migration 0013's abandoned-revocation state: pending,
            // retry-needed, with the serials OpenBao revoked.  The named
            // certificate goes last, so it is never among one or two.
            let (status, retry_needed, revoked) = request_state(&pool, &world, request).await;
            assert_eq!(status, "pending");
            assert!(retry_needed);
            assert!(
                (1..=2).contains(&revoked.len()),
                "one or two serials revoked before the stop: {revoked:?}"
            );
            assert!(revoked.iter().all(|serial| siblings.contains(serial)));
            assert_eq!(certificate_status(&pool, &world, named).await, "issued");
            let details = revocation_failure_details(&pool, &world).await;
            assert_eq!(details["reason"], "interrupted");
            assert_eq!(details["interrupted_by"], "shutdown");
            assert_eq!(details["target_count"], 3);
            assert_eq!(details["revoked_count"], json!(revoked.len()));
            assert_eq!(details["retry_needed"], true);
            assert!(certsvc::audit::verify_chain(&pool, TenantScope::new(world.tenant)).await?);

            // "Restart": a new state, no drain.  The retry converges.
            bao.set_delay(Duration::ZERO);
            let restarted = Shutdown::new();
            let app = portal(&pool, bao.client(), &restarted);
            // Sessions live in the database: the approver's survives the
            // "restart" (a second sign-in in the same TOTP step would be a
            // refused replay).
            let retry = finished(post_json(
                &app,
                approve_path(&world, request),
                &approver,
                json!({"csrf_token": approver.csrf_token}),
            ))
            .await;
            assert_eq!(retry.status(), StatusCode::OK);
            let outcome = json_body(retry).await;
            assert_eq!(outcome["status"], "issued");
            assert_eq!(outcome["revoked_serials"].as_array().unwrap().len(), 3);
            assert_eq!(certificate_status(&pool, &world, named).await, "revoked");
            assert_eq!(request_state(&pool, &world, request).await.0, "issued");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn revocation_loop_deadline_stops_before_next_call() -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            assert_eq!(issuance::REVOCATION_LOOP_DEADLINE, Duration::from_secs(40));
            let world = make_world(&pool, "revoke+recovery").await;
            let named = issued_board(&pool, &world).await;
            let siblings = key_siblings(&pool, &world, named, 2).await;
            // Call 1 answers at once (call 2 starts well inside the 2 s
            // deadline even on a loaded host), call 2 takes 3 s (it ends a
            // full second past the deadline: call 3 never starts).
            let bao =
                SlowBao::start_with_delays(vec![Duration::ZERO, Duration::from_secs(3)]).await;
            let client = bao.client();
            let request = pending_key_revocation(&pool, &world, named, &client).await;
            let limits =
                OpenBaoLimits::new(Shutdown::new()).with_loop_deadline(Duration::from_secs(2));
            let failed =
                issuance::approve_with(&pool, &client, world.approver_actor(), request, &limits)
                    .await;
            assert!(
                matches!(
                    failed,
                    Err(issuance::IssuanceError::OpenBao(
                        openbao::OpenBaoError::Timeout
                    ))
                ),
                "{failed:?}"
            );
            assert_eq!(bao.received(), 2, "the third call never started");
            let (status, retry_needed, revoked) = request_state(&pool, &world, request).await;
            assert_eq!(status, "pending");
            assert!(retry_needed);
            let mut expected = siblings.clone();
            expected.sort();
            assert_eq!(
                revoked, expected,
                "both siblings, not the named certificate"
            );
            let details = revocation_failure_details(&pool, &world).await;
            assert_eq!(details["reason"], "interrupted");
            assert_eq!(details["interrupted_by"], "deadline");
            assert_eq!(details["target_count"], 3);
            assert_eq!(details["revoked_count"], 2);
            Ok(())
        })
        .await
}

/// A pending board issuance (approval mode `all`; filing it calls no
/// OpenBao).
async fn pending_issue(pool: &PgPool, world: &World) -> Uuid {
    let pending = issuance::submit_issue(
        pool,
        &real_openbao(),
        world.admin_actor(),
        IssueInput {
            certificate_kind: CertificateKind::Board,
            group_id: world.group,
            board_id: Some(world.board),
            csr: board_csr(),
        },
    )
    .await
    .unwrap();
    assert_eq!(pending.status, "pending");
    pending.request_id
}

/// Review Focus 4: an approval ADMITTED before the drain (its detached task
/// runs) but blocked before OpenBao, here on the tenant policy row lock that
/// an owner connection holds (as another same-tenant approval or a slow pool
/// would).  The drain begins, the lock is released: the task must not START
/// an OpenBao call; it answers 503 + Retry-After, the request stays pending,
/// nothing is left for the grace.
async fn admitted_then_drained(approval_mode: &str, revocation: bool) -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, owner| async move {
            let world = make_world(&pool, approval_mode).await;
            let bao = SlowBao::start(Duration::ZERO).await;
            let request = if revocation {
                let named = issued_board(&pool, &world).await;
                pending_key_revocation(&pool, &world, named, &bao.client()).await
            } else {
                pending_issue(&pool, &world).await
            };
            let shutdown = Shutdown::new();
            let app = portal(&pool, bao.client(), &shutdown);
            let approver = login(&app, &world.approver).await;

            let mut held = owner.begin().await?;
            sqlx::query("SELECT 1 FROM policies WHERE tenant_id = $1 FOR UPDATE")
                .bind(world.tenant)
                .execute(&mut *held)
                .await?;
            let approval = post_json(
                &app,
                approve_path(&world, request),
                &approver,
                json!({"csrf_token": approver.csrf_token}),
            );
            // Bounded poll: the approval's own transaction waits on the lock.
            let blocked = Instant::now();
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock' \
                       AND query ILIKE '%policies%'",
                )
                .fetch_one(&owner)
                .await?;
                if waiting > 0 {
                    break;
                }
                assert!(blocked.elapsed() < BOUND, "approval never blocked");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!approval.is_finished());
            shutdown.begin();
            held.commit().await?;

            let response = finished(approval).await;
            assert_retry_after(&response);
            let grace = Duration::from_secs(5);
            let started = Instant::now();
            assert_eq!(shutdown.wait(grace).await, 0);
            assert!(started.elapsed() < grace);
            assert_eq!(bao.received(), 0, "no OpenBao call started after the drain");
            assert_eq!(
                audit_count(&pool, &world, "certificate_revocation_started").await,
                0
            );
            assert_eq!(request_state(&pool, &world, request).await.0, "pending");
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admitted_revocation_blocked_before_openbao_is_refused_after_drain() -> TestResult {
    admitted_then_drained("revoke+recovery", true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admitted_issuance_blocked_before_openbao_is_refused_after_drain() -> TestResult {
    admitted_then_drained("all", false).await
}

#[tokio::test]
async fn interrupted_direct_revocation_is_stored_retry_needed() -> TestResult {
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| async move {
            let world = make_world(&pool, "off").await;
            let named = issued_board(&pool, &world).await;
            let siblings = key_siblings(&pool, &world, named, 2).await;
            let mut bao = SlowBao::start(Duration::from_secs(1)).await;
            let shutdown = Shutdown::new();
            let app = portal(&pool, bao.client(), &shutdown);
            let admin = login(&app, &world.admin).await;
            let revocation = post_json(
                &app,
                revoke_path(&world, named),
                &admin,
                json!({"csrf_token": admin.csrf_token, "reason": "key compromised", "scope": "key"}),
            );
            bao.next(BaoEvent::Answered).await;
            shutdown.begin();
            assert_retry_after(&finished(revocation).await);
            assert_eq!(shutdown.wait(Duration::from_secs(10)).await, 0);

            // The never-approved direct request is now durable: pending,
            // retry-needed, with what OpenBao revoked (migration 0013).
            let request: Uuid = sqlx::query_scalar(
                "SELECT id FROM requests WHERE tenant_id = $1 AND certificate_id = $2 \
                   AND request_kind = 'revocation'",
            )
            .bind(world.tenant)
            .bind(named)
            .fetch_one(&pool)
            .await?;
            let (status, retry_needed, revoked) = request_state(&pool, &world, request).await;
            assert_eq!(status, "pending");
            assert!(retry_needed);
            assert!((1..=2).contains(&revoked.len()), "{revoked:?}");
            assert!(revoked.iter().all(|serial| siblings.contains(serial)));
            let details = revocation_failure_details(&pool, &world).await;
            assert_eq!(details["reason"], "interrupted");
            assert_eq!(details["request_id"], json!(request));
            assert_eq!(details["retry_needed"], true);
            assert_eq!(
                audit_count(&pool, &world, "certificate_revocation_requested").await,
                1
            );
            assert!(certsvc::audit::verify_chain(&pool, TenantScope::new(world.tenant)).await?);

            // The existing retry: a second person approves it again.
            bao.set_delay(Duration::ZERO);
            let restarted = Shutdown::new();
            let app = portal(&pool, bao.client(), &restarted);
            let approver = login(&app, &world.approver).await;
            let retry = finished(post_json(
                &app,
                approve_path(&world, request),
                &approver,
                json!({"csrf_token": approver.csrf_token}),
            ))
            .await;
            assert_eq!(retry.status(), StatusCode::OK);
            let outcome = json_body(retry).await;
            assert_eq!(outcome["status"], "issued");
            let mut done = outcome["revoked_serials"]
                .as_array()
                .unwrap()
                .iter()
                .map(|serial| serial.as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            done.sort();
            let named_serial: String = sqlx::query_scalar(
                "SELECT serial FROM certificates WHERE tenant_id = $1 AND id = $2",
            )
            .bind(world.tenant)
            .bind(named)
            .fetch_one(&pool)
            .await?;
            let mut expected = siblings.clone();
            expected.push(named_serial);
            expected.sort();
            assert_eq!(done, expected, "the same three targets, no other set");
            assert_eq!(certificate_status(&pool, &world, named).await, "revoked");
            assert_eq!(request_state(&pool, &world, request).await.0, "issued");
            Ok(())
        })
        .await
}
