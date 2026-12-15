mod common;

use std::future::Future;

use common::{Migrate, TestDb, TestResult};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool, Row,
};
use uuid::Uuid;

fn assert_database_code<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, expected: &str) {
    let error = result.expect_err("database invariant must refuse the mutation");
    let code = error
        .as_database_error()
        .and_then(|database_error| database_error.code());
    assert_eq!(code.as_deref(), Some(expected), "{error:?}");
}

/// Serving-login pool (`certsvc_serve`, tests/common) on a migrated database.
async fn with_scratch<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(2, Migrate::All)
        .await?
        .run(|pool, _owner| test(pool))
        .await
}

/// Serving pool plus the owner pool, for fault-injection fixtures that only
/// a schema owner can set up (renaming a table, a refusing test trigger,
/// dropping a constraint, replaying a migration).
async fn with_owner<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool, PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(2, Migrate::All).await?.run(test).await
}

async fn insert_tenant(pool: &PgPool, tenant_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant_id)
        .bind(format!("tenant-{tenant_id}"))
        .bind("Schema Test Hospital")
        .execute(pool)
        .await?;
    Ok(())
}

async fn insert_board(
    pool: &PgPool,
    tenant_id: Uuid,
    board_id: Uuid,
    group_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(board_id)
    .bind(tenant_id)
    .bind(group_id)
    .bind(board_id.simple().to_string())
    .bind("Schema Test Board")
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_certificate(
    pool: &PgPool,
    tenant_id: Uuid,
    board_id: Uuid,
    group_id: Uuid,
    serial: &str,
) -> Result<(), sqlx::Error> {
    insert_certificate_with_kind(pool, tenant_id, group_id, Some(board_id), serial, "board").await
}

async fn insert_certificate_with_kind(
    pool: &PgPool,
    tenant_id: Uuid,
    group_id: Uuid,
    board_id: Option<Uuid>,
    serial: &str,
    kind: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO certificates \
         (tenant_id, group_id, board_id, serial, kind, certificate_der, public_key_der, \
          not_before, not_after) \
         VALUES ($1, $2, $3, $4, $5, $6, $6, now(), now() + interval '1 day')",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(board_id)
    .bind(serial)
    .bind(kind)
    .bind([0x30_u8, 0x00])
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_bundle(
    pool: &PgPool,
    tenant_id: Uuid,
    group_id: Uuid,
    seq: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO bundles \
         (tenant_id, group_id, seq, issued_at, not_after, signer_key_id, artifact) \
         VALUES ($1, $2, $3, now(), now() + interval '90 days', 1, $4)",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(seq)
    .bind([0x00_u8])
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn migrations_apply_cleanly_on_scratch_database() -> TestResult {
    with_owner(|_pool, pool| async move {
        certsvc::db::migrate(&pool).await?;
        for table in [
            "tenants",
            "users",
            "policies",
            "boards",
            "certificates",
            "requests",
            "bundles",
            "audit",
        ] {
            let present: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
                .bind(format!("public.{table}"))
                .fetch_one(&pool)
                .await?;
            assert_eq!(present.as_deref(), Some(table));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn certificate_serial_is_unique_per_tenant() -> TestResult {
    with_scratch(|pool| async move {
        let tenant_a = Uuid::new_v4();
        let tenant_b = Uuid::new_v4();
        let group = Uuid::new_v4();
        insert_tenant(&pool, tenant_a).await?;
        insert_tenant(&pool, tenant_b).await?;
        insert_board(&pool, tenant_a, Uuid::new_v4(), group).await?;
        let board_a = sqlx::query("SELECT id FROM boards WHERE tenant_id = $1")
            .bind(tenant_a)
            .fetch_one(&pool)
            .await?
            .get::<Uuid, _>("id");
        insert_certificate(&pool, tenant_a, board_a, group, "1aa").await?;
        let duplicate = insert_certificate(&pool, tenant_a, board_a, group, "1aa").await;
        assert_database_code(duplicate, "23505");
        let other_group = Uuid::new_v4();
        let cross_kind_and_group =
            insert_certificate_with_kind(&pool, tenant_a, other_group, None, "1aa", "workstation")
                .await;
        assert_database_code(cross_kind_and_group, "23505");

        insert_board(&pool, tenant_b, Uuid::new_v4(), group).await?;
        let board_b = sqlx::query("SELECT id FROM boards WHERE tenant_id = $1")
            .bind(tenant_b)
            .fetch_one(&pool)
            .await?
            .get::<Uuid, _>("id");
        insert_certificate(&pool, tenant_b, board_b, group, "1aa").await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cross_tenant_certificate_board_reference_is_refused() -> TestResult {
    with_scratch(|pool| async move {
        let tenant_a = Uuid::new_v4();
        let tenant_b = Uuid::new_v4();
        let group = Uuid::new_v4();
        let board_a = Uuid::new_v4();
        insert_tenant(&pool, tenant_a).await?;
        insert_tenant(&pool, tenant_b).await?;
        insert_board(&pool, tenant_a, board_a, group).await?;
        let result = insert_certificate(&pool, tenant_b, board_a, group, "1bb").await;
        assert_database_code(result, "23503");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn bundles_uniqueness_holds() -> TestResult {
    with_scratch(|pool| async move {
        let tenant_a = Uuid::new_v4();
        let tenant_b = Uuid::new_v4();
        let group_a = Uuid::new_v4();
        let group_b = Uuid::new_v4();
        insert_tenant(&pool, tenant_a).await?;
        insert_tenant(&pool, tenant_b).await?;
        insert_bundle(&pool, tenant_a, group_a, 1).await?;
        let duplicate = insert_bundle(&pool, tenant_a, group_a, 1).await;
        assert_database_code(duplicate, "23505");
        insert_bundle(&pool, tenant_a, group_b, 1).await?;
        insert_bundle(&pool, tenant_b, group_a, 1).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audit_update_delete_truncate_triggers_refuse() -> TestResult {
    with_owner(|_pool, pool| async move {
        let tenant_id = Uuid::new_v4();
        insert_tenant(&pool, tenant_id).await?;
        sqlx::query(
            "INSERT INTO audit \
             (tenant_id, actor, action, outcome, prev_hash, hash) \
             VALUES ($1, 'schema-test', 'test', 'ok', $2, $3)",
        )
        .bind(tenant_id)
        .bind([0_u8; 32])
        .bind([1_u8; 32])
        .execute(&pool)
        .await?;

        let update = sqlx::query("UPDATE audit SET outcome = 'tampered' WHERE tenant_id = $1")
            .bind(tenant_id)
            .execute(&pool)
            .await;
        assert_database_code(update, "P0001");
        let delete = sqlx::query("DELETE FROM audit WHERE tenant_id = $1")
            .bind(tenant_id)
            .execute(&pool)
            .await;
        assert_database_code(delete, "P0001");
        let truncate = sqlx::query("TRUNCATE audit").execute(&pool).await;
        assert_database_code(truncate, "P0001");
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit WHERE tenant_id = $1")
            .bind(tenant_id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(rows, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_operator_users_may_have_a_null_tenant() -> TestResult {
    with_scratch(|pool| async move {
        let operator = sqlx::query(
            "INSERT INTO users (tenant_id, email, role, password_hash, totp_secret) \
             VALUES (NULL, 'operator@example.invalid', 'operator', 'unused', 'unused')",
        )
        .execute(&pool)
        .await;
        operator.unwrap();
        let admin = sqlx::query(
            "INSERT INTO users (tenant_id, email, role, password_hash, totp_secret) \
             VALUES (NULL, 'admin@example.invalid', 'hospital_admin', 'unused', 'unused')",
        )
        .execute(&pool)
        .await;
        assert_database_code(admin, "23514");

        let tenant_id = Uuid::new_v4();
        insert_tenant(&pool, tenant_id).await?;
        let scoped_operator = sqlx::query(
            "INSERT INTO users (tenant_id, email, role, password_hash, totp_secret) \
             VALUES ($1, 'other-operator@example.invalid', 'operator', 'unused', 'unused')",
        )
        .bind(tenant_id)
        .execute(&pool)
        .await;
        assert_database_code(scoped_operator, "23514");
        Ok(())
    })
    .await
}

const NONCANONICAL_SERIALS: &[&str] = &[
    "1AA",
    "1Aa",
    "01:AA",
    "01:aa",
    "1a:a",
    "0x1aa",
    "01aa",
    "0001aa",
    "01",
    "0",
    "00",
    "",
    " 1aa",
    "1aa ",
    "1aa\n",
    "+1aa",
    "-1aa",
    "1gg",
    "not-a-serial",
];

async fn insert_audit_serial(
    pool: &PgPool,
    tenant_id: Uuid,
    serial: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO audit \
         (tenant_id, actor, action, certificate_serial, outcome, prev_hash, hash) \
         VALUES ($1, 'schema-test', 'test', $2, 'ok', $3, $4)",
    )
    .bind(tenant_id)
    .bind(serial)
    .bind([2_u8; 32])
    .bind([3_u8; 32])
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
async fn certificate_serial_requires_lowercase_minimal_hex() -> TestResult {
    with_scratch(|pool| async move {
        let tenant_id = Uuid::new_v4();
        let group_id = Uuid::new_v4();
        let board_id = Uuid::new_v4();
        insert_tenant(&pool, tenant_id).await?;
        insert_board(&pool, tenant_id, board_id, group_id).await?;
        for canonical in ["1aa", "1", "a", "deadbeef"] {
            insert_certificate(&pool, tenant_id, board_id, group_id, canonical).await?;
        }
        for serial in NONCANONICAL_SERIALS {
            let result = insert_certificate(&pool, tenant_id, board_id, group_id, serial).await;
            assert_database_code(result, "23514");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audit_certificate_serial_requires_lowercase_minimal_hex() -> TestResult {
    with_scratch(|pool| async move {
        let tenant_id = Uuid::new_v4();
        insert_tenant(&pool, tenant_id).await?;
        insert_audit_serial(&pool, tenant_id, None).await?;
        insert_audit_serial(&pool, tenant_id, Some("1aa")).await?;
        for serial in NONCANONICAL_SERIALS {
            let result = insert_audit_serial(&pool, tenant_id, Some(serial)).await;
            assert_database_code(result, "23514");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scratch_database_is_dropped_after_migration_failure() -> TestResult {
    let scratch = TestDb::create(2, Migrate::None).await?;
    let name = scratch.name.clone();
    sqlx::query("CREATE TABLE tenants (id uuid PRIMARY KEY)")
        .execute(&scratch.owner)
        .await?;
    let outcome = scratch
        .run(|_pool, owner| async move {
            common::migrator(None).run(&owner).await?;
            Ok(())
        })
        .await;
    assert!(outcome.is_err(), "conflicting schema must fail migration");

    let options: PgConnectOptions = common::owner_url().parse()?;
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(name)
            .fetch_one(&admin)
            .await?;
    admin.close().await;
    assert!(!exists, "failed migration leaked database");
    Ok(())
}

/// Security review of 53c317e9, finding 1: migration 0013 backfills the
/// retry-needed state of revocations that failed part-way BEFORE it (a
/// `certificate_revocation_failed` row naming a still-pending request), on
/// a populated database migrated to 0012 first.
#[tokio::test]
async fn migration_0013_backfills_retry_needed_from_failure_rows() -> TestResult {
    // Migration history: the owner migrates and seeds the pre-0013 rows.
    let scratch = TestDb::create(2, Migrate::None).await?;
    let pool = scratch.owner.clone();
    let result = async {
        let full = sqlx::migrate!("./migrations");
        let mut upto_12 = sqlx::migrate!("./migrations");
        upto_12.migrations = std::borrow::Cow::Owned(
            full.migrations
                .iter()
                .filter(|migration| migration.version <= 12)
                .cloned()
                .collect(),
        );
        upto_12.run(&pool).await?;
        let tenant = Uuid::new_v4();
        insert_tenant(&pool, tenant).await?;
        let admin = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
             VALUES ($1, $2, 'admin-0013@example.invalid', 'hospital_admin', 'x', 'x')",
        )
        .bind(admin)
        .bind(tenant)
        .execute(&pool)
        .await?;
        let certificate = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO certificates (id, tenant_id, group_id, serial, kind, certificate_der, \
             public_key_der, not_before, not_after) \
             VALUES ($1, $2, $2, 'abc1', 'workstation', '\\x01', '\\x02', now(), \
                     now() + interval '1 day')",
        )
        .bind(certificate)
        .bind(tenant)
        .execute(&pool)
        .await?;
        // (status, failure details or none) -> expected (retry_needed, serials)
        let cases: Vec<(&str, Option<serde_json::Value>, bool, Vec<String>)> = vec![
            (
                "pending",
                Some(serde_json::json!({ "revoked_in_openbao": ["b2", "a1"] })),
                true,
                vec!["a1".to_owned(), "b2".to_owned()],
            ),
            (
                "pending",
                Some(serde_json::json!({ "revoked_in_openbao": "garbage" })),
                true,
                Vec::new(),
            ),
            (
                "pending",
                Some(serde_json::json!({ "revoked_in_openbao": [] })),
                false,
                Vec::new(),
            ),
            // Final-fix3 review m-7: a missing list and a non-string element
            // are unreadable, so the request is marked conservatively.
            ("pending", Some(serde_json::json!({})), true, Vec::new()),
            (
                "pending",
                Some(serde_json::json!({ "revoked_in_openbao": [1] })),
                true,
                Vec::new(),
            ),
            ("pending", None, false, Vec::new()),
            (
                "issued",
                Some(serde_json::json!({ "revoked_in_openbao": ["c3"] })),
                false,
                Vec::new(),
            ),
        ];
        let mut ids = Vec::new();
        for (status, details, _, _) in &cases {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO requests (id, tenant_id, certificate_id, requested_by, request_kind, \
                 certificate_kind, status, revocation_reason, revocation_scope) \
                 VALUES ($1, $2, $3, $4, 'revocation', 'workstation', $5, 'test', 'certificate')",
            )
            .bind(id)
            .bind(tenant)
            .bind(certificate)
            .bind(admin)
            .bind(status)
            .execute(&pool)
            .await?;
            if let Some(details) = details {
                let mut details = details.clone();
                details["request_id"] = serde_json::Value::from(id.to_string());
                certsvc::audit::record_with_details(
                    &pool,
                    certsvc::model::TenantScope::new(tenant),
                    "user:test",
                    "certificate_revocation_failed",
                    None,
                    "openbao_failed",
                    &details,
                )
                .await?;
            }
            ids.push(id);
        }
        full.run(&pool).await?;
        for (id, (_, _, retry_needed, serials)) in ids.iter().zip(&cases) {
            let row = sqlx::query_as::<_, (bool, Vec<String>)>(
                "SELECT retry_needed, openbao_revoked_serials FROM requests WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(row, (*retry_needed, serials.clone()), "request {id}");
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    let cleanup = scratch.close().await;
    result?;
    cleanup?;
    Ok(())
}

/// Migration 0016 on a populated database (gate I6): `is_active` becomes
/// `state` (true → active, false → disabled) and a generated column, and the
/// credential shape is a CHECK.  0017 adds the hidden system row.
#[tokio::test]
async fn migration_0016_backfills_state_and_0017_adds_system_row() -> TestResult {
    let scratch = TestDb::create(2, Migrate::UpTo(15)).await?;
    let owner = scratch.owner.clone();
    let result = async {
        let tenant = Uuid::new_v4();
        insert_tenant(&owner, tenant).await?;
        let (active, inactive) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, email, is_active) in [
            (active, "active-0016@example.invalid", true),
            (inactive, "inactive-0016@example.invalid", false),
        ] {
            sqlx::query(
                "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret, \
                     is_active) VALUES ($1, $2, $3, 'hospital_admin', 'x', 'x', $4)",
            )
            .bind(id)
            .bind(tenant)
            .bind(email)
            .bind(is_active)
            .execute(&owner)
            .await?;
        }
        scratch.migrate(None).await?;
        for (id, state, is_active) in [(active, "active", true), (inactive, "disabled", false)] {
            let row = sqlx::query("SELECT state, is_active FROM users WHERE id = $1")
                .bind(id)
                .fetch_one(&owner)
                .await?;
            assert_eq!(row.get::<String, _>("state"), state);
            assert_eq!(row.get::<bool, _>("is_active"), is_active);
        }
        let pool = &scratch.pool;
        assert_database_code(
            sqlx::query("UPDATE users SET is_active = true WHERE id = $1")
                .bind(inactive)
                .execute(pool)
                .await,
            "428C9",
        );
        // Active needs both factors; invited and removed hold neither;
        // disabled holds both or neither.
        for (state, password, secret, removed) in [
            ("active", None, Some("x"), false),
            ("invited", Some("x"), None, false),
            ("invited", Some("x"), Some("x"), false),
            ("removed", Some("x"), Some("x"), true),
            ("removed", None, None, false),
            ("disabled", Some("x"), None, false),
            ("unknown", None, None, false),
        ] {
            assert_database_code(
                sqlx::query(
                    "INSERT INTO users (tenant_id, email, role, state, password_hash, \
                         totp_secret, removed_at) \
                     VALUES ($1, $2, 'hospital_approver', $3, $4, $5, \
                             CASE WHEN $6 THEN now() END)",
                )
                .bind(tenant)
                .bind(format!("{}@example.invalid", Uuid::new_v4().simple()))
                .bind(state)
                .bind(password)
                .bind(secret)
                .bind(removed)
                .execute(pool)
                .await,
                "23514",
            );
        }
        for (state, credentials, removed) in [
            ("invited", false, false),
            ("disabled", false, false),
            ("disabled", true, false),
            ("removed", false, true),
        ] {
            let value = credentials.then_some("x");
            sqlx::query(
                "INSERT INTO users (tenant_id, email, role, state, password_hash, totp_secret, \
                     removed_at) \
                 VALUES ($1, $2, 'hospital_approver', $3, $4, $4, CASE WHEN $5 THEN now() END)",
            )
            .bind(tenant)
            .bind(format!("{}@example.invalid", Uuid::new_v4().simple()))
            .bind(state)
            .bind(value)
            .bind(removed)
            .execute(pool)
            .await?;
        }
        let system: (String, bool) =
            sqlx::query_as("SELECT slug, is_system FROM tenants WHERE id = $1")
                .bind(Uuid::nil())
                .fetch_one(pool)
                .await?;
        assert_eq!(system, ("system".to_owned(), true));
        let visible: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tenants_visible")
            .fetch_all(pool)
            .await?;
        assert_eq!(visible, [tenant]);
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    let cleanup = scratch.close().await;
    result?;
    cleanup?;
    Ok(())
}

/// Migration 0021 (final review I-2) on a database at 0020 with data:
/// the invite each account is currently enrolled with becomes accepted (at
/// its used_at), a voided one stays unaccepted, and invite rows are
/// write-once for the serving login (raw SQL, SQLSTATE 42501).
#[tokio::test]
async fn migration_0021_backfills_accepted_and_invites_are_write_once() -> TestResult {
    let scratch = TestDb::create(2, Migrate::UpTo(20)).await?;
    let owner = scratch.owner.clone();
    let result = async {
        let tenant = Uuid::new_v4();
        insert_tenant(&owner, tenant).await?;
        let (admin, approver) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, role) in [(admin, "hospital_admin"), (approver, "hospital_approver")] {
            sqlx::query(
                "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
                 VALUES ($1, $2, $3, $4, 'x', 'x')",
            )
            .bind(id)
            .bind(tenant)
            .bind(format!("{}@example.invalid", id.simple()))
            .bind(role)
            .execute(&owner)
            .await?;
        }
        let invite = |user: Uuid, used: bool| {
            let owner = owner.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO user_invites (user_id, token_hash, purpose, created_by, \
                         expires_at, used_at) \
                     VALUES ($1, sha256(gen_random_uuid()::text::bytea), 'invite', $2, \
                             now() + interval '1 day', CASE WHEN $3 THEN now() END) \
                     RETURNING id",
                )
                .bind(user)
                .bind(admin)
                .bind(used)
                .fetch_one(&owner)
                .await
            }
        };
        let enrolled = invite(approver, true).await?;
        let voided = invite(approver, true).await?;
        let open = invite(approver, false).await?;
        sqlx::query("UPDATE users SET enrolled_invite_id = $2 WHERE id = $1")
            .bind(approver)
            .bind(enrolled)
            .execute(&owner)
            .await?;
        scratch.migrate(None).await?;
        let accepted: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT id, accepted_at IS NOT DISTINCT FROM used_at AND accepted_at IS NOT NULL \
             FROM user_invites ORDER BY created_at, id",
        )
        .fetch_all(&owner)
        .await?;
        let accepted_of = |id: Uuid| accepted.iter().find(|row| row.0 == id).map(|row| row.1);
        assert_eq!(accepted_of(enrolled), Some(true));
        assert_eq!(accepted_of(voided), Some(false));
        assert_eq!(accepted_of(open), Some(false));

        let pool = &scratch.pool;
        let other = Uuid::new_v4();
        for (statement, id) in [
            (
                "UPDATE user_invites SET created_by = NULL WHERE id = $1",
                enrolled,
            ),
            (
                "UPDATE user_invites SET user_id = $2 WHERE id = $1",
                enrolled,
            ),
            (
                "UPDATE user_invites SET token_hash = sha256('x') WHERE id = $1",
                open,
            ),
            (
                "UPDATE user_invites SET purpose = 'reset' WHERE id = $1",
                open,
            ),
            (
                "UPDATE user_invites SET expires_at = now() + interval '30 days' WHERE id = $1",
                open,
            ),
            (
                "UPDATE user_invites SET accepted_at = NULL WHERE id = $1",
                enrolled,
            ),
            (
                "UPDATE user_invites SET accepted_at = now() WHERE id = $1",
                enrolled,
            ),
            (
                "UPDATE user_invites SET used_at = NULL WHERE id = $1",
                voided,
            ),
            (
                "UPDATE user_invites SET used_at = now() WHERE id = $1",
                enrolled,
            ),
            // Spent without acceptance: never accepted later.
            (
                "UPDATE user_invites SET accepted_at = now() WHERE id = $1",
                voided,
            ),
        ] {
            let query = sqlx::query(statement).bind(id);
            let query = if statement.contains("$2") {
                query.bind(other)
            } else {
                query
            };
            let result = query.execute(pool).await;
            assert!(result.is_err(), "{statement}");
            let code = result
                .unwrap_err()
                .as_database_error()
                .and_then(|error| error.code().map(|code| code.into_owned()));
            // user_id = $2 fails the trigger before the foreign key.
            assert_eq!(code.as_deref(), Some("42501"), "{statement}");
        }
        // Accepted without being spent: refused by the CHECK.
        assert_database_code(
            sqlx::query("UPDATE user_invites SET accepted_at = now() WHERE id = $1")
                .bind(open)
                .execute(pool)
                .await,
            "23514",
        );
        // Spending (and accepting in the same write) stays allowed, once.
        sqlx::query("UPDATE user_invites SET used_at = now(), accepted_at = now() WHERE id = $1")
            .bind(open)
            .execute(pool)
            .await?;
        // No DELETE for the serving login.
        assert_database_code(
            sqlx::query("DELETE FROM user_invites WHERE id = $1")
                .bind(open)
                .execute(pool)
                .await,
            "42501",
        );
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    let cleanup = scratch.close().await;
    result?;
    cleanup?;
    Ok(())
}
