//! Production gate "serving login" (SOC 2 CC6.1/CC6.3, ISO 27001
//! A.8.2/A.8.15, HIPAA 164.312(b)): certsvc serves as a member of
//! `certsvc_app`, which cannot switch off or rewrite the append-only audit
//! chain; the startup self-check (`certsvc::privilege`) recognises a login
//! that could, and every table's application grant is deliberate.

mod common;

use std::{collections::BTreeMap, process::Command};

use certsvc::{
    db,
    privilege::{self, Violation},
};
use common::{Migrate, TestDb, TestResult};
use sqlx::PgPool;
use uuid::Uuid;

/// Every public table → the sorted privileges `certsvc_app` holds on it.
/// Derived from migrations 0005 (blanket SIUD on 0001-0004 tables, then the
/// audit carve-out), 0007, 0011, 0012, 0014, 0016 (user_invites), 0017
/// (the tenants_visible view), 0019 (user_requests, break_glass_events)
/// 0020 (no DELETE on users), 0022 (zero-trust clients; history and
/// revoked fingerprints insert-only; zt_clients UPDATE is column-level only,
/// `zt_clients_identity_columns_are_not_updatable`) and 0023 (device
/// management; report history insert-only, an uploaded profile's content is
/// not updatable).  A new table without a row
/// here, or a grant that changes, fails `grants_match_expected_table`: grants
/// are reviewed, never inherited (design ruling 5).
const EXPECTED: &[(&str, &str)] = &[
    ("_sqlx_migrations", "SELECT"),
    ("audit", "INSERT,SELECT"),
    ("audit_heads", "SELECT"),
    ("board_checkin_state", "DELETE,INSERT,SELECT,UPDATE"),
    ("break_glass_events", "INSERT,SELECT,UPDATE"),
    ("boards", "DELETE,INSERT,SELECT,UPDATE"),
    ("bundle_groups", "DELETE,INSERT,SELECT,UPDATE"),
    ("bundles", "DELETE,INSERT,SELECT,UPDATE"),
    ("certificates", "DELETE,INSERT,SELECT,UPDATE"),
    ("issuing_cas", "DELETE,INSERT,SELECT,UPDATE"),
    ("login_throttle", "DELETE,INSERT,SELECT,UPDATE"),
    ("mdm_boards", "DELETE,INSERT,SELECT,UPDATE"),
    ("mdm_keys", "INSERT,SELECT"),     // + column-level UPDATE
    ("mdm_profiles", "INSERT,SELECT"), // + column-level UPDATE, see below
    ("mdm_report_history", "INSERT,SELECT"),
    ("mdm_reports", "INSERT,SELECT,UPDATE"),
    ("policies", "DELETE,INSERT,SELECT,UPDATE"),
    ("policy_requests", "INSERT,SELECT,UPDATE"),
    ("renewal_reminders", "DELETE,INSERT,SELECT,UPDATE"),
    ("requests", "DELETE,INSERT,SELECT,UPDATE"),
    ("revoked_keys", "INSERT,SELECT"),
    ("sessions", "DELETE,INSERT,SELECT,UPDATE"),
    ("tenants", "DELETE,INSERT,SELECT,UPDATE"),
    ("tenants_visible", "SELECT"),
    ("user_invites", "INSERT,SELECT,UPDATE"),
    ("user_requests", "INSERT,SELECT,UPDATE"),
    ("users", "INSERT,SELECT,UPDATE"),
    ("zt_client_history", "INSERT,SELECT"),
    ("zt_client_requests", "INSERT,SELECT,UPDATE"),
    ("zt_clients", "INSERT,SELECT"), // + column-level UPDATE, see below
    ("zt_revoked_fps", "INSERT,SELECT"),
];

fn assert_database_code<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, expected: &str) {
    let error = result.expect_err("the database must refuse this statement");
    let code = error
        .as_database_error()
        .and_then(|database_error| database_error.code());
    assert_eq!(code.as_deref(), Some(expected), "{error:?}");
}

#[tokio::test]
async fn owner_login_is_refused() -> TestResult {
    TestDb::new()
        .await
        .run(|_pool, owner| async move {
            let report = privilege::check(&owner).await?;
            assert!(
                report.violations.contains(&Violation::OwnsAuditTable),
                "{:?}",
                report.violations
            );
            assert!(
                report.violations.contains(&Violation::CanAlterTriggers),
                "{:?}",
                report.violations
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn serve_login_is_clean() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let report = privilege::check(&pool).await?;
            assert_eq!(report.login, common::SERVE_ROLE);
            assert!(report.violations.is_empty(), "{:?}", report.violations);
            Ok(())
        })
        .await
}

/// Review focus 1: ownership through role membership counts as ownership
/// (a member of the owner role can `SET ROLE` to it and disable triggers).
#[tokio::test]
async fn indirect_owner_is_refused() -> TestResult {
    let db = TestDb::new().await;
    let role = format!("x_{}", Uuid::new_v4().simple());
    let password = "certsvc-indirect-test-only";
    let outcome = async {
        let owner_role: String = sqlx::query_scalar(
            "SELECT tableowner::text FROM pg_tables \
             WHERE schemaname = 'public' AND tablename = 'audit'",
        )
        .fetch_one(&db.owner)
        .await?;
        sqlx::query(&format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"))
            .execute(db.cluster_admin())
            .await?;
        sqlx::query(&format!("GRANT \"{owner_role}\" TO {role}"))
            .execute(db.cluster_admin())
            .await?;
        let indirect = db.connect_as(&role, password).await?;
        let report = privilege::check(&indirect).await;
        indirect.close().await;
        let report = report?;
        assert!(
            report.violations.contains(&Violation::OwnsAuditTable),
            "{:?}",
            report.violations
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    let dropped = sqlx::query(&format!("DROP ROLE IF EXISTS {role}"))
        .execute(db.cluster_admin())
        .await;
    db.close().await?;
    outcome?;
    dropped?;
    Ok(())
}

/// Runs the self-check as a fresh LOGIN role after the owner ran `setup`
/// (`{role}` is replaced by the role name) in a scratch database.  The
/// database is dropped before the role, which may own objects in it.
async fn violations_of_role_after(
    setup: &[&str],
) -> Result<Vec<Violation>, Box<dyn std::error::Error>> {
    let db = TestDb::new().await;
    let role = format!("x_{}", Uuid::new_v4().simple());
    let password = "certsvc-owned-test-only";
    let outcome = async {
        sqlx::query(&format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"))
            .execute(db.cluster_admin())
            .await?;
        for statement in setup {
            let statement = statement.replace("{role}", &role);
            if statement.starts_with("ALTER DATABASE") {
                sqlx::query(&statement.replace("{db}", &db.name))
                    .execute(db.cluster_admin())
                    .await?;
            } else {
                sqlx::query(&statement).execute(&db.owner).await?;
            }
        }
        let login = db.connect_as(&role, password).await?;
        let report = privilege::check(&login).await;
        login.close().await;
        Ok::<_, Box<dyn std::error::Error>>(report?.violations)
    }
    .await;
    let closed = db.close().await;
    let dropped = sqlx::query(&format!("DROP ROLE IF EXISTS {role}"))
        .execute(&PgPool::connect(&common::owner_url()).await?)
        .await;
    let violations = outcome?;
    closed?;
    dropped?;
    Ok(violations)
}

/// Review round 1: the schema owner (on PostgreSQL 15+ `public` belongs to
/// pg_database_owner, i.e. the database owner) may DROP the audit tables.
#[tokio::test]
async fn schema_owner_is_refused() -> TestResult {
    let violations = violations_of_role_after(&["ALTER SCHEMA public OWNER TO {role}"]).await?;
    assert!(
        violations.contains(&Violation::OwnsSchemaOrDatabase),
        "{violations:?}"
    );
    assert!(
        violations.contains(&Violation::CanCreateInSchema),
        "{violations:?}"
    );
    Ok(())
}

#[tokio::test]
async fn database_owner_is_refused() -> TestResult {
    let violations = violations_of_role_after(&["ALTER DATABASE \"{db}\" OWNER TO {role}"]).await?;
    assert!(
        violations.contains(&Violation::OwnsSchemaOrDatabase),
        "{violations:?}"
    );
    Ok(())
}

/// Review round 1: the owner of a chain trigger function may replace it with
/// a no-op.
#[tokio::test]
async fn audit_function_owner_is_refused() -> TestResult {
    let violations =
        violations_of_role_after(&["ALTER FUNCTION audit_chain_append() OWNER TO {role}"]).await?;
    assert!(
        violations.contains(&Violation::OwnsAuditFunction),
        "{violations:?}"
    );
    Ok(())
}

/// A role with CREATE on `public` could add objects outside every grant.
#[tokio::test]
async fn schema_create_is_refused() -> TestResult {
    let violations = violations_of_role_after(&["GRANT CREATE ON SCHEMA public TO {role}"]).await?;
    assert_eq!(
        violations,
        [Violation::CanCreateInSchema, Violation::NotMemberOfApp]
    );
    Ok(())
}

#[tokio::test]
async fn serve_login_cannot_touch_audit() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            for statement in [
                "ALTER TABLE audit DISABLE TRIGGER ALL",
                "UPDATE audit SET action = 'x'",
                "DELETE FROM audit",
                "TRUNCATE audit",
                "DROP TRIGGER audit_reject_update_or_delete ON audit",
                "UPDATE audit_heads SET seq = seq + 1",
                "TRUNCATE audit_heads",
                "ALTER TABLE audit_heads DISABLE TRIGGER ALL",
                "DROP TABLE audit",
                "DROP TABLE audit CASCADE",
                "DROP TABLE audit_heads",
                "CREATE OR REPLACE FUNCTION audit_chain_append() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
                // Migration 0019: the last-admin / last-operator triggers
                // belong to the migrator.
                "ALTER TABLE users DISABLE TRIGGER ALL",
                "ALTER TABLE users DISABLE TRIGGER users_keep_one_admin",
                "DROP TRIGGER users_keep_one_admin ON users",
                "DROP TRIGGER users_keep_one_operator ON users",
                "CREATE OR REPLACE FUNCTION users_keep_one_admin() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$",
            ] {
                assert_database_code(sqlx::query(statement).execute(&pool).await, "42501");
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn grants_match_expected_table() -> TestResult {
    TestDb::new()
        .await
        .run(|_pool, owner| async move {
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT c.relname::text, COALESCE((
                     SELECT string_agg(a.privilege_type, ',' ORDER BY a.privilege_type)
                     FROM aclexplode(c.relacl) a
                     WHERE a.grantee = 'certsvc_app'::regrole
                 ), '')
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
                 ORDER BY 1",
            )
            .fetch_all(&owner)
            .await?;
            let actual = rows.into_iter().collect::<BTreeMap<_, _>>();
            let expected = EXPECTED
                .iter()
                .map(|(table, privileges)| ((*table).to_owned(), (*privileges).to_owned()))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(actual, expected);
            // Final review S-1: every grant goes to certsvc_app.  Nothing to
            // PUBLIC (grantee 0) and nothing directly to the serving login,
            // where it would bypass this table.
            let stray: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT c.relname::text, \
                        CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE a.grantee::regrole::text END, \
                        a.privilege_type \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 CROSS JOIN LATERAL aclexplode(c.relacl) a \
                 WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') \
                   AND (a.grantee = 0 OR a.grantee = $1::regrole) \
                 ORDER BY 1, 2, 3",
            )
            .bind(common::SERVE_ROLE)
            .fetch_all(&owner)
            .await?;
            assert!(stray.is_empty(), "grants outside certsvc_app: {stray:?}");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn new_table_gets_no_default_grant() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            sqlx::query("CREATE TABLE zz_probe (id int)")
                .execute(&owner)
                .await?;
            for privilege in [
                "SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "TRIGGER",
            ] {
                let granted: bool = sqlx::query_scalar(
                    "SELECT has_table_privilege('certsvc_app', 'public.zz_probe', $1)",
                )
                .bind(privilege)
                .fetch_one(&owner)
                .await?;
                assert!(
                    !granted,
                    "certsvc_app got {privilege} on a new table by default"
                );
            }
            assert_database_code(
                sqlx::query("SELECT * FROM zz_probe").fetch_all(&pool).await,
                "42501",
            );
            assert_database_code(
                sqlx::query("CREATE TABLE zz_probe_serve (id int)")
                    .execute(&pool)
                    .await,
                "42501",
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn stale_schema_is_detected() -> TestResult {
    let stale = TestDb::create(4, Migrate::UpTo(14)).await?;
    let stale_version = db::schema_version(&stale.pool).await;
    stale.close().await?;
    assert_eq!(stale_version?, 14);
    assert_ne!(14, db::EXPECTED_SCHEMA_VERSION);

    let empty = TestDb::create(4, Migrate::None).await?;
    let empty_version = db::schema_version(&empty.pool).await;
    empty.close().await?;
    assert_eq!(empty_version?, 0);

    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            assert_eq!(
                db::schema_version(&pool).await?,
                db::EXPECTED_SCHEMA_VERSION
            );
            Ok(())
        })
        .await
}

fn certsvc(arguments: &[&str], environment: &[(&str, &str)]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_certsvc"))
        .args(arguments)
        .env_clear()
        .envs([
            ("CERTSVC_OPENBAO_ADDR", "http://127.0.0.1:9"),
            ("CERTSVC_OPENBAO_TOKEN", "certsvc-unused-test-only"),
            ("CERTSVC_BUNDLE_SIGNER", "openbao"),
            ("CERTSVC_LISTEN_ADDR", "127.0.0.1:0"),
        ])
        .envs(environment.iter().copied())
        .output()
        .expect("spawn certsvc");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

/// The prod serve path refuses the owner login before anything else, and a
/// clean login on a stale schema with the migrate hint; neither message
/// echoes the database URL (it carries a password).
#[tokio::test]
async fn prod_serve_refuses_owner_and_stale_schema() -> TestResult {
    let db = TestDb::new().await;
    let owner_url = db.owner_database_url();
    let (ok, output) = certsvc(
        &[],
        &[
            ("CERTSVC_ENV", "prod"),
            ("CERTSVC_DATABASE_URL", &owner_url),
        ],
    );
    let stale = TestDb::create(4, Migrate::UpTo(14)).await?;
    let stale_url = stale.serve_url();
    let (stale_ok, stale_output) = certsvc(
        &[],
        &[
            ("CERTSVC_ENV", "prod"),
            ("CERTSVC_DATABASE_URL", &stale_url),
        ],
    );
    stale.close().await?;
    db.close().await?;
    assert!(!ok, "{output}");
    assert!(
        output.contains("serving login is over-privileged"),
        "{output}"
    );
    assert!(output.contains("owns_audit_table"), "{output}");
    assert!(!output.contains(&owner_url), "{output}");
    assert!(!stale_ok, "{stale_output}");
    assert!(
        stale_output.contains(&format!(
            "schema version 14, expected {}: run certsvc migrate",
            db::EXPECTED_SCHEMA_VERSION
        )),
        "{stale_output}"
    );
    assert!(!stale_output.contains(&stale_url), "{stale_output}");
    Ok(())
}

/// `certsvc migrate`: prod requires CERTSVC_MIGRATE_DATABASE_URL (no silent
/// fallback to the serving URL); with it the schema reaches the embedded
/// version and the command says so.
#[tokio::test]
async fn migrate_command_brings_schema_to_expected_version() -> TestResult {
    let stale = TestDb::create(4, Migrate::UpTo(14)).await?;
    let owner_url = stale.owner_database_url();
    let (missing_ok, missing_output) = certsvc(
        &["migrate"],
        &[
            ("CERTSVC_ENV", "prod"),
            ("CERTSVC_DATABASE_URL", &owner_url),
        ],
    );
    let (ok, output) = certsvc(
        &["migrate"],
        &[
            ("CERTSVC_ENV", "prod"),
            ("CERTSVC_MIGRATE_DATABASE_URL", &owner_url),
        ],
    );
    let version = db::schema_version(&stale.pool).await;
    stale.close().await?;
    assert!(!missing_ok, "{missing_output}");
    assert!(
        missing_output.contains("CERTSVC_MIGRATE_DATABASE_URL"),
        "{missing_output}"
    );
    assert!(ok, "{output}");
    assert!(
        output.contains(&format!(
            "migrate: schema at version {}",
            db::EXPECTED_SCHEMA_VERSION
        )),
        "{output}"
    );
    assert!(!output.contains(&owner_url), "{output}");
    assert_eq!(version?, db::EXPECTED_SCHEMA_VERSION);
    Ok(())
}

/// Final review S-1: the serving login cannot `SET session_replication_role`
/// (`replica` would skip every ordinary trigger: the audit chain, the
/// last-admin and write-once guards), and the self-check names it when a
/// login can.
#[tokio::test]
async fn serve_login_cannot_set_replication_role() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            for statement in [
                "SET session_replication_role = replica",
                "SET LOCAL session_replication_role = replica",
                "SELECT set_config('session_replication_role', 'replica', false)",
            ] {
                assert_database_code(sqlx::query(statement).execute(&pool).await, "42501");
            }
            let report = privilege::check(&pool).await?;
            assert!(!report
                .violations
                .contains(&Violation::CanSetReplicationRole));
            Ok(())
        })
        .await?;
    // A login granted the parameter (cluster-level: revoked again before
    // the role is dropped, or DROP ROLE refuses).
    let db = TestDb::new().await;
    let role = format!("x_{}", Uuid::new_v4().simple());
    let password = "certsvc-replication-test-only";
    let outcome = async {
        sqlx::query(&format!("CREATE ROLE {role} LOGIN PASSWORD '{password}'"))
            .execute(db.cluster_admin())
            .await?;
        sqlx::query(&format!(
            "GRANT SET ON PARAMETER session_replication_role TO {role}"
        ))
        .execute(db.cluster_admin())
        .await?;
        let login = db.connect_as(&role, password).await?;
        let report = privilege::check(&login).await;
        login.close().await;
        Ok::<_, Box<dyn std::error::Error>>(report?.violations)
    }
    .await;
    let revoked = sqlx::query(&format!(
        "REVOKE SET ON PARAMETER session_replication_role FROM {role}"
    ))
    .execute(db.cluster_admin())
    .await;
    let dropped = sqlx::query(&format!("DROP ROLE IF EXISTS {role}"))
        .execute(db.cluster_admin())
        .await;
    db.close().await?;
    let violations = outcome?;
    let _ = revoked;
    dropped?;
    assert!(
        violations.contains(&Violation::CanSetReplicationRole),
        "{violations:?}"
    );
    Ok(())
}

/// SECURITY DEFINER functions in schema `public` that PUBLIC or
/// `certsvc_app` (so the serving login) may EXECUTE.  Today: none
/// (`audit_chain_append` is SECURITY DEFINER, trigger-only and revoked from
/// PUBLIC in 0005).  A new one needs a reviewed entry here.
const SECURITY_DEFINER_EXECUTABLE: &[&str] = &[];

/// Final review S-1: a SECURITY DEFINER function runs with its owner's
/// rights (the migrator), so one that the serving login may call is a
/// privilege escalation.  Fails on any such function outside the allow-list
/// (PUBLIC's default EXECUTE included: a NULL `proacl` means PUBLIC may).
#[tokio::test]
async fn security_definer_functions_are_not_executable_by_the_service() -> TestResult {
    TestDb::new()
        .await
        .run(|_pool, owner| async move {
            let definers: Vec<(String, bool, bool, bool)> = sqlx::query_as(
                "SELECT p.oid::regprocedure::text, \
                        p.proacl IS NULL OR EXISTS (SELECT 1 FROM aclexplode(p.proacl) a \
                            WHERE a.grantee = 0 AND a.privilege_type = 'EXECUTE'), \
                        has_function_privilege('certsvc_app', p.oid, 'EXECUTE'), \
                        has_function_privilege($1, p.oid, 'EXECUTE') \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = 'public' AND p.prosecdef \
                 ORDER BY 1",
            )
            .bind(common::SERVE_ROLE)
            .fetch_all(&owner)
            .await?;
            assert!(
                definers
                    .iter()
                    .any(|(name, ..)| name == "audit_chain_append()"),
                "the known definer is found: {definers:?}"
            );
            let executable = definers
                .iter()
                .filter(|(_, public, app, serve)| *public || *app || *serve)
                .map(|(name, ..)| name.as_str())
                .filter(|name| !SECURITY_DEFINER_EXECUTABLE.contains(name))
                .collect::<Vec<_>>();
            assert!(
                executable.is_empty(),
                "SECURITY DEFINER callable by the service: {executable:?}"
            );
            // The fixture proves the check: a definer left to PUBLIC.
            sqlx::query(
                "CREATE FUNCTION zz_definer_probe() RETURNS int LANGUAGE sql \
                 SECURITY DEFINER AS 'SELECT 1'",
            )
            .execute(&owner)
            .await?;
            let probe: bool = sqlx::query_scalar(
                "SELECT has_function_privilege('certsvc_app', 'zz_definer_probe()', 'EXECUTE')",
            )
            .fetch_one(&owner)
            .await?;
            assert!(probe, "PUBLIC's default EXECUTE reaches certsvc_app");
            Ok(())
        })
        .await
}

/// Migration 0022 fix round 1: the serving role may not rewrite a client's
/// id, tenant or creation time (column-level UPDATE grant).  The same holds
/// for a management profile and a signing key (0023).
#[tokio::test]
async fn zt_clients_identity_columns_are_not_updatable() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            for statement in [
                "UPDATE zt_clients SET tenant_id = gen_random_uuid()",
                "UPDATE zt_clients SET created_at = now()",
                "UPDATE mdm_profiles SET body = 'x'",
                "UPDATE mdm_profiles SET uploaded_by = gen_random_uuid()",
                "UPDATE mdm_keys SET ed25519 = 'x'",
            ] {
                assert_database_code(sqlx::query(statement).execute(&pool).await, "42501");
            }
            sqlx::query("UPDATE zt_clients SET updated_at = now() WHERE false")
                .execute(&pool)
                .await?;
            Ok(())
        })
        .await
}
