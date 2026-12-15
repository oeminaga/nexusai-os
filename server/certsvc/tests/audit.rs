//! Task 5 audit chain: append-only, hash-chained, per-tenant, exportable.
//! SOC 2 CC7.2 / ISO 27001 A.8.15: the database refuses mutation, the chain
//! detects what a database owner could still do behind the triggers, and the
//! CSV export is safe to open in a spreadsheet.

mod common;

use std::{
    collections::BTreeMap,
    future::Future,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use certsvc::{audit, config::Environment, model::TenantScope};
use common::{Migrate, TestDb, TestResult};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;
use uuid::Uuid;

const PASSWORD: &str = "disposable-audit-password";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

/// Serving-login pool (`certsvc_serve`, tests/common).
async fn with_scratch<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    with_owner(|pool, _owner| test(pool)).await
}

/// Serving pool plus the owner pool, for tests that model what a database
/// owner can do behind the triggers.
async fn with_owner<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool, PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(24, Migrate::All).await?.run(test).await
}

/// Migration history: the OWNER pool on a database migrated only up to
/// `version`; the test migrates the rest itself.
async fn with_owner_at<F, Fut>(version: i64, test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(24, Migrate::UpTo(version))
        .await?
        .run(|_pool, owner| test(owner))
        .await
}

fn assert_database_code<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, expected: &str) {
    let error = result.expect_err("the database must refuse this mutation");
    let code = error
        .as_database_error()
        .and_then(|database_error| database_error.code());
    assert_eq!(code.as_deref(), Some(expected), "{error:?}");
}

async fn insert_tenant(pool: &PgPool, slug: &str) -> Result<TenantScope, sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(slug)
        .bind("Audit Test Hospital")
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(TenantScope::new(id))
}

async fn record_n(pool: &PgPool, scope: TenantScope, count: usize) -> TestResult {
    for index in 0..count {
        let serial = format!("{:x}", 0x1000 + index);
        audit::record(
            pool,
            scope,
            &format!("user:{}", Uuid::new_v4()),
            "certificate_issued",
            Some(&serial),
            "issued",
        )
        .await?;
    }
    Ok(())
}

async fn tamper(pool: &PgPool, statement: &str, scope: TenantScope) -> TestResult {
    // Simulates a database owner working around the append-only trigger.
    let mut transaction = pool.begin().await?;
    sqlx::query("ALTER TABLE audit DISABLE TRIGGER audit_reject_update_or_delete")
        .execute(&mut *transaction)
        .await?;
    let changed = sqlx::query(statement)
        .bind(scope.tenant_id())
        .execute(&mut *transaction)
        .await?;
    assert_eq!(changed.rows_affected(), 1, "{statement}");
    sqlx::query("ALTER TABLE audit ENABLE TRIGGER audit_reject_update_or_delete")
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn append_only_chain_verifies() -> TestResult {
    with_scratch(|pool| async move {
        let scope = insert_tenant(&pool, "chain-alpha").await?;
        assert!(audit::verify_chain(&pool, scope).await?, "empty chain");
        record_n(&pool, scope, 5).await?;
        let concurrent = (0..20).map(|index| {
            let pool = pool.clone();
            tokio::spawn(async move {
                audit::record(
                    &pool,
                    scope,
                    &format!("user:concurrent-{index}"),
                    "board_enrolled",
                    None,
                    "ok",
                )
                .await
            })
        });
        for handle in concurrent.collect::<Vec<_>>() {
            handle.await??;
        }

        let rows = sqlx::query(
            "SELECT chain_seq, prev_hash, hash FROM audit WHERE tenant_id = $1 ORDER BY chain_seq",
        )
        .bind(scope.tenant_id())
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows.len(), 25);
        let mut previous = audit::GENESIS_HASH.to_vec();
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row.get::<i64, _>("chain_seq"), index as i64 + 1);
            assert_eq!(row.get::<Vec<u8>, _>("prev_hash"), previous);
            previous = row.get::<Vec<u8>, _>("hash");
        }
        match audit::verify(&pool, scope).await? {
            audit::ChainStatus::Valid(head) => {
                assert_eq!(head.seq, 25);
                assert_eq!(head.hash.to_vec(), previous);
            }
            broken => panic!("chain must verify: {broken:?}"),
        }

        // Callers cannot choose their place in the chain or its hashes.
        sqlx::query(
            "INSERT INTO audit (tenant_id, actor, action, outcome, chain_seq, prev_hash, hash) \
             VALUES ($1, 'forger', 'forged', 'ok', 1, $2, $2)",
        )
        .bind(scope.tenant_id())
        .bind([7_u8; 32])
        .execute(&pool)
        .await?;
        assert!(audit::verify_chain(&pool, scope).await?);
        let forged = sqlx::query("SELECT chain_seq, prev_hash FROM audit WHERE actor = 'forger'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(forged.get::<i64, _>("chain_seq"), 26);
        assert_eq!(forged.get::<Vec<u8>, _>("prev_hash"), previous);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn modified_row_breaks_chain() -> TestResult {
    with_owner(|pool, owner| async move {
        let edits = [
            "UPDATE audit SET outcome = 'denied' WHERE tenant_id = $1 AND chain_seq = 2",
            "UPDATE audit SET actor = 'user:someone-else' WHERE tenant_id = $1 AND chain_seq = 1",
            "UPDATE audit SET certificate_serial = 'dead' WHERE tenant_id = $1 AND chain_seq = 3",
            "UPDATE audit SET details = '{\"note\":\"x\"}' WHERE tenant_id = $1 AND chain_seq = 2",
            "UPDATE audit SET created_at = created_at - interval '1 day' \
             WHERE tenant_id = $1 AND chain_seq = 2",
            "DELETE FROM audit WHERE tenant_id = $1 AND chain_seq = 2",
            // Tail truncation is caught by the per-tenant head.
            "DELETE FROM audit WHERE tenant_id = $1 AND chain_seq = 3",
        ];
        let untouched = insert_tenant(&pool, "chain-untouched").await?;
        record_n(&pool, untouched, 3).await?;
        for (index, edit) in edits.iter().enumerate() {
            let scope = insert_tenant(&pool, &format!("chain-edit-{index}")).await?;
            record_n(&pool, scope, 3).await?;
            assert!(audit::verify_chain(&pool, scope).await?);
            tamper(&owner, edit, scope).await?;
            assert!(
                !audit::verify_chain(&pool, scope).await?,
                "tampering not detected: {edit}"
            );
            assert!(matches!(
                audit::verify(&pool, scope).await?,
                audit::ChainStatus::Broken { .. }
            ));
            // Another tenant's chain is independent of this tampering.
            assert!(audit::verify_chain(&pool, untouched).await?);
        }

        // Rewriting a row together with its own hash still breaks the link
        // to the next row (an attacker must rewrite the rest and the head).
        let scope = insert_tenant(&pool, "chain-rehash").await?;
        record_n(&pool, scope, 3).await?;
        tamper(
            &owner,
            "UPDATE audit SET outcome = 'denied', hash = audit_entry_hash(tenant_id, chain_seq, \
             created_at, actor, action, certificate_serial, 'denied', details, prev_hash) \
             WHERE tenant_id = $1 AND chain_seq = 2",
            scope,
        )
        .await?;
        assert!(!audit::verify_chain(&pool, scope).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn update_delete_refused() -> TestResult {
    with_owner(|pool, owner| async move {
        let scope = insert_tenant(&pool, "refuse-alpha").await?;
        record_n(&pool, scope, 2).await?;

        // The owner (who runs migrations) is stopped by the triggers.
        for statement in [
            "UPDATE audit SET outcome = 'tampered' WHERE tenant_id = $1",
            "DELETE FROM audit WHERE tenant_id = $1",
            "UPDATE audit_heads SET seq = 0 WHERE tenant_id = $1",
            "DELETE FROM audit_heads WHERE tenant_id = $1",
        ] {
            let result = sqlx::query(statement)
                .bind(scope.tenant_id())
                .execute(&owner)
                .await;
            assert_database_code(result, "P0001");
        }
        assert_database_code(sqlx::query("TRUNCATE audit").execute(&owner).await, "P0001");
        assert_database_code(
            sqlx::query("TRUNCATE audit_heads").execute(&owner).await,
            "P0001",
        );

        // The serving login (certsvc_serve, a member of the least-privilege
        // application role certsvc_app) has no UPDATE/DELETE/TRUNCATE
        // privilege, cannot write the head directly and cannot disable the
        // triggers, but can still append through the chain trigger.
        for statement in [
            "UPDATE audit SET outcome = 'tampered' WHERE tenant_id = $1",
            "DELETE FROM audit WHERE tenant_id = $1",
            "TRUNCATE audit",
            "UPDATE audit_heads SET seq = seq + 1 WHERE tenant_id = $1",
            "INSERT INTO audit_heads (tenant_id, seq, head) VALUES ($1, 0, $2)",
            "DELETE FROM audit_heads WHERE tenant_id = $1",
            "ALTER TABLE audit DISABLE TRIGGER audit_reject_update_or_delete",
            "ALTER TABLE audit DISABLE TRIGGER audit_chain_append",
            "DROP TRIGGER audit_reject_update_or_delete ON audit",
        ] {
            let mut query = sqlx::query(statement);
            if statement.contains("$1") {
                query = query.bind(scope.tenant_id());
            }
            if statement.contains("$2") {
                query = query.bind([9_u8; 32]);
            }
            assert_database_code(query.execute(&pool).await, "42501");
        }
        let appended =
            audit::record(&pool, scope, "user:app-role", "policy_updated", None, "ok").await?;
        assert_eq!(appended.chain_seq, 3);

        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit WHERE tenant_id = $1")
            .bind(scope.tenant_id())
            .fetch_one(&pool)
            .await?;
        assert_eq!(rows, 3);
        assert!(audit::verify_chain(&pool, scope).await?);
        Ok(())
    })
    .await
}

/// Minimal RFC 4180 reader for the test (quoted fields, doubled quotes).
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if quoted {
            match character {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                other => cell.push(other),
            }
            continue;
        }
        match character {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut cell)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            other => cell.push(other),
        }
    }
    assert!(!quoted, "unterminated quoted field");
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

fn unescape(cell: &str) -> &str {
    cell.strip_prefix('\'').unwrap_or(cell)
}

fn length_prefixed(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&u32::try_from(value.len()).unwrap().to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

/// Independent re-implementation of the documented row hash (README), used
/// to prove the export alone lets an outside auditor recompute every row.
fn recompute(tenant: Uuid, row: &BTreeMap<&str, &str>) -> String {
    let mut message = b"certsvc-audit-v1".to_vec();
    message.extend_from_slice(tenant.as_bytes());
    message.extend_from_slice(&row["chain_seq"].parse::<i64>().unwrap().to_be_bytes());
    message.extend_from_slice(&row["created_at_us"].parse::<i64>().unwrap().to_be_bytes());
    length_prefixed(&mut message, unescape(row["actor"]));
    length_prefixed(&mut message, unescape(row["action"]));
    match unescape(row["certificate_serial"]) {
        "" => message.push(0),
        serial => {
            message.push(1);
            length_prefixed(&mut message, serial);
        }
    }
    length_prefixed(&mut message, unescape(row["outcome"]));
    message.extend_from_slice(&hex(row["details_sha256"]));
    message.extend_from_slice(&hex(row["prev_hash"]));
    Sha256::digest(&message)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
        .collect()
}

#[tokio::test]
async fn csv_escapes_formula_cells() -> TestResult {
    with_scratch(|pool| async move {
        let scope = insert_tenant(&pool, "csv-alpha").await?;
        let hostile = [
            "=HYPERLINK(\"http://attacker.invalid\",\"x\")",
            "+1+1",
            "-2+3",
            "@SUM(A1:A2)",
            "\u{ff1d}1+1",
            "  =1+1",
            "'already quoted",
            "a,\"b\" c",
        ];
        for (index, value) in hostile.iter().enumerate() {
            audit::record(&pool, scope, value, &format!("action-{index}"), None, value).await?;
        }
        audit::record(
            &pool,
            scope,
            "user:plain",
            "certificate_revoked",
            Some("1aa"),
            "ok",
        )
        .await?;
        // Line breaks and tabs are refused at record time, so no cell can
        // split a row or start with a tab/CR.
        for bad in ["\tcmd", "\rcmd", "a\nb"] {
            assert!(audit::record(&pool, scope, bad, "x", None, "ok")
                .await
                .is_err());
        }

        let csv = audit::export_csv(&pool, scope).await?;
        for line in csv.lines() {
            assert!(
                !matches!(
                    line.chars().next(),
                    Some('=' | '+' | '-' | '@' | '\t' | '\r')
                ),
                "{line}"
            );
        }
        let rows = parse_csv(&csv);
        let header = &rows[0];
        assert_eq!(
            header,
            &[
                "record_type",
                "tenant_id",
                "chain_seq",
                "created_at",
                "created_at_us",
                "actor",
                "action",
                "certificate_serial",
                "outcome",
                "details_sha256",
                "prev_hash",
                "hash",
            ]
        );
        let records = rows[1..]
            .iter()
            .map(|row| {
                assert_eq!(row.len(), header.len(), "{row:?}");
                header
                    .iter()
                    .map(String::as_str)
                    .zip(row.iter().map(String::as_str))
                    .collect::<BTreeMap<_, _>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(records.len(), hostile.len() + 2);
        for (record, value) in records.iter().zip(hostile) {
            assert_eq!(record["record_type"], "entry");
            for field in ["actor", "outcome"] {
                let cell = record[field];
                assert!(
                    !matches!(
                        cell.trim_start().chars().next(),
                        Some('=' | '+' | '-' | '@' | '\u{ff1d}')
                    ),
                    "{cell:?}"
                );
                assert_eq!(unescape(cell), value, "escaping must be reversible");
            }
        }
        let mut previous = "0".repeat(64);
        for record in &records[..records.len() - 1] {
            assert_eq!(record["tenant_id"], scope.tenant_id().to_string());
            assert_eq!(record["prev_hash"], previous);
            assert_eq!(recompute(scope.tenant_id(), record), record["hash"]);
            previous = record["hash"].to_owned();
        }
        let plain = &records[records.len() - 2];
        assert_eq!(plain["certificate_serial"], "1aa");
        let head = records.last().unwrap();
        assert_eq!(head["record_type"], "chain_head");
        assert_eq!(head["outcome"], "verified");
        assert_eq!(head["chain_seq"], (hostile.len() + 1).to_string());
        assert_eq!(head["hash"], previous);
        Ok(())
    })
    .await
}

fn password_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| certsvc::auth::hash_password(PASSWORD).unwrap())
}

async fn insert_user(
    pool: &PgPool,
    tenant: Option<Uuid>,
    role: &str,
) -> Result<String, sqlx::Error> {
    let email = format!("{role}-{}@example.invalid", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO users (tenant_id, email, role, password_hash, totp_secret) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(tenant)
    .bind(&email)
    .bind(role)
    .bind(password_hash())
    .bind(TOTP_SECRET)
    .execute(pool)
    .await?;
    Ok(email)
}

async fn login(app: &Router, email: &str) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let secret = Secret::Encoded(TOTP_SECRET.to_owned()).to_bytes().unwrap();
    let code = TOTP::new(Algorithm::SHA1, 6, 1, 30, secret)
        .unwrap()
        .generate(timestamp);
    let form = serde_urlencoded::to_string([
        ("email", email),
        ("password", PASSWORD),
        ("totp", code.as_str()),
    ])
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
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| {
            value
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("; ")
}

async fn get(app: &Router, path: &str, cookies: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(path)
                .header(header::COOKIE, cookies)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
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

#[tokio::test]
async fn cross_tenant_audit_refused() -> TestResult {
    with_scratch(|pool| async move {
        let a = insert_tenant(&pool, "cross-alpha").await?;
        let b = insert_tenant(&pool, "cross-beta").await?;
        audit::record(
            &pool,
            a,
            "user:alpha-only",
            "board_enrolled",
            Some("a1"),
            "ok",
        )
        .await?;
        audit::record(
            &pool,
            b,
            "user:beta-only",
            "board_enrolled",
            Some("b1"),
            "ok",
        )
        .await?;
        audit::record(
            &pool,
            b,
            "user:beta-only",
            "board_enrolled",
            Some("b2"),
            "ok",
        )
        .await?;

        // Chains are per tenant: B's rows do not advance A's sequence.
        let a_csv = audit::export_csv(&pool, a).await?;
        assert!(a_csv.contains("user:alpha-only"));
        assert!(!a_csv.contains("beta-only"));
        assert!(!a_csv.contains(&b.tenant_id().to_string()));
        let head = parse_csv(&a_csv).pop().unwrap();
        assert_eq!(head[0], "chain_head");
        assert_eq!(head[2], "1");

        // A row cannot be planted in another tenant's chain by naming an
        // unknown tenant (foreign key), and the portal export is scoped.
        assert!(audit::record(
            &pool,
            TenantScope::new(Uuid::new_v4()),
            "x",
            "x",
            None,
            "ok"
        )
        .await
        .is_err());

        let app = certsvc::app_with_environment(pool.clone(), Environment::Test);
        let a_admin = login(
            &app,
            &insert_user(&pool, Some(a.tenant_id()), "hospital_admin").await?,
        )
        .await;
        let a_approver = login(
            &app,
            &insert_user(&pool, Some(a.tenant_id()), "hospital_approver").await?,
        )
        .await;
        let b_admin = login(
            &app,
            &insert_user(&pool, Some(b.tenant_id()), "hospital_admin").await?,
        )
        .await;
        let operator = login(&app, &insert_user(&pool, None, "operator").await?).await;
        let a_path = format!("/portal/tenants/{}/audit/export.csv", a.tenant_id());

        let response = get(&app, &a_path, &a_admin).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/csv; charset=utf-8"
        );
        assert!(response.headers()[header::CONTENT_DISPOSITION]
            .to_str()?
            .starts_with("attachment"));
        let body = text(response).await;
        assert!(body.contains("user:alpha-only"));
        assert!(!body.contains("beta-only"));
        // The export itself is audited in A's chain, then verified.
        assert!(body.contains("audit_exported"));
        assert!(audit::verify_chain(&pool, a).await?);

        for (cookies, expected) in [
            (&b_admin, StatusCode::NOT_FOUND),
            (&operator, StatusCode::FORBIDDEN),
            (&a_approver, StatusCode::FORBIDDEN),
        ] {
            let response = get(&app, &a_path, cookies).await;
            assert_eq!(response.status(), expected);
            assert!(!text(response).await.contains("alpha-only"));
        }
        let unauthenticated = app
            .clone()
            .oneshot(Request::builder().uri(&a_path).body(Body::empty())?)
            .await?;
        assert_ne!(unauthenticated.status(), StatusCode::OK);
        // Refused exports wrote nothing to A's chain.
        let a_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit WHERE tenant_id = $1")
            .bind(a.tenant_id())
            .fetch_one(&pool)
            .await?;
        assert_eq!(a_rows, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn migration_0005_chains_legacy_rows_and_records_quarantine() -> TestResult {
    with_owner_at(3, |pool| async move {
        let scope = insert_tenant(&pool, "legacy-alpha").await?;
        for (actor, serial) in [("legacy-1", Some("1aa")), ("legacy-2", None)] {
            sqlx::query(
                "INSERT INTO audit \
                 (tenant_id, actor, action, certificate_serial, outcome, prev_hash, hash) \
                 VALUES ($1, $2, 'legacy', $3, 'ok', $4, $4)",
            )
            .bind(scope.tenant_id())
            .bind(actor)
            .bind(serial)
            .bind([5_u8; 32])
            .execute(&pool)
            .await?;
        }
        let board = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
             VALUES ($1, $2, $3, $4, 'legacy board')",
        )
        .bind(board)
        .bind(scope.tenant_id())
        .bind(Uuid::new_v4())
        .bind("x".repeat(40))
        .execute(&pool)
        .await?;

        certsvc::db::migrate(&pool).await?;

        assert!(audit::verify_chain(&pool, scope).await?);
        let rows = sqlx::query(
            "SELECT chain_seq, actor, action, outcome, details->>'board_id' AS board \
             FROM audit WHERE tenant_id = $1 ORDER BY chain_seq",
        )
        .bind(scope.tenant_id())
        .fetch_all(&pool)
        .await?;
        let summary = rows
            .iter()
            .map(|row| {
                (
                    row.get::<i64, _>("chain_seq"),
                    row.get::<String, _>("actor"),
                    row.get::<String, _>("action"),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            [
                (1, "legacy-1".to_owned(), "legacy".to_owned()),
                (2, "legacy-2".to_owned(), "legacy".to_owned()),
                (
                    3,
                    "migration:0004".to_owned(),
                    "board_quarantined".to_owned()
                ),
            ]
        );
        assert_eq!(
            rows[2].get::<Option<String>, _>("board"),
            Some(board.to_string())
        );
        Ok(())
    })
    .await
}
