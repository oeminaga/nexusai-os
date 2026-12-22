//! Zero-trust client grants (migration 0022, src/zt_clients.rs): two-person
//! grant / scope change / revoke, renewal carry-over, tenant isolation, and
//! the client section the bundle builder reads.  Runs against the Compose
//! PostgreSQL + OpenBao dev containers (scripts/test.sh), through the
//! serving login.  SOC 2 CC6.1 / CC6.3 / CC8.1, HIPAA 164.308(a)(4).

mod common;

use std::{env, future::Future, sync::OnceLock};

use certsvc::{
    auth,
    config::Environment,
    issuance::{self, Actor, IssueInput, RequestOutcome},
    model::{CertificateKind, TenantScope},
    openbao::{self, OpenBaoClient},
    zt_clients::{self, ZtDecision, ZtError},
};
use common::{Migrate, TestDb, TestResult};
use rcgen::{
    CertificateParams, DistinguishedName, DnType, KeyPair, SanType, PKCS_ECDSA_P256_SHA256,
};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

const PASSWORD: &str = "disposable-zt-password";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
const HEALTH: u64 = 0x1;
const FHIR_READ: u64 = 0x1_0000;

async fn with_scratch<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(16, Migrate::All)
        .await?
        .run(|pool, _owner| test(pool))
        .await
}

fn client() -> OpenBaoClient {
    let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
        .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
    let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
        .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
    OpenBaoClient::new(&address, &token, Environment::Test).expect("OpenBao test client")
}

fn p256_csr(name: &str) -> Vec<u8> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let san = format!("{name}.invalid");
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, name);
    let mut params = CertificateParams::new(vec![san.clone()]).unwrap();
    params.distinguished_name = distinguished;
    params.subject_alt_names = vec![SanType::DnsName(san.as_str().try_into().unwrap())];
    params.serialize_request(&key).unwrap().der().to_vec()
}

fn password_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| auth::hash_password(PASSWORD).unwrap())
}

async fn insert_user(pool: &PgPool, tenant: Uuid, role: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tenant)
    .bind(format!("{role}-{id}@example.invalid"))
    .bind(role)
    .bind(password_hash())
    .bind(TOTP_SECRET)
    .execute(pool)
    .await
    .unwrap();
    id
}

struct World {
    tenant: Uuid,
    group: Uuid,
    admin: Uuid,
    second_admin: Uuid,
    approver: Uuid,
}

impl World {
    fn scope(&self) -> TenantScope {
        TenantScope::new(self.tenant)
    }

    /// Issues a workstation certificate (approval mode "off": at once).
    async fn workstation(&self, pool: &PgPool, name: &str) -> Uuid {
        let outcome = issuance::submit_issue(
            pool,
            &client(),
            Actor::new(self.admin, self.tenant),
            IssueInput {
                certificate_kind: CertificateKind::Workstation,
                group_id: self.group,
                board_id: None,
                csr: p256_csr(name),
            },
        )
        .await
        .unwrap();
        issued(outcome)
    }
}

fn issued(outcome: RequestOutcome) -> Uuid {
    assert_eq!(outcome.status, "issued", "{outcome:?}");
    outcome.certificate_id.unwrap()
}

async fn make_world(pool: &PgPool) -> World {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("zt-{}", tenant.simple()))
        .bind("ZT Test Hospital")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO policies (tenant_id, board_quota, workstation_quota, approval_mode) \
         VALUES ($1, 32, 32, 'off')",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    let admin = insert_user(pool, tenant, "hospital_admin").await;
    let second_admin = insert_user(pool, tenant, "hospital_admin").await;
    let approver = insert_user(pool, tenant, "hospital_approver").await;
    {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        let _guard = LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        openbao::provision_dev_issuer(
            pool,
            &client(),
            TenantScope::new(tenant),
            "shared",
            Environment::Test,
        )
        .await
        .unwrap();
    }
    // A workstation group must be a known group of the tenant (M10).
    let group = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name, enrolled_by) \
         VALUES ($1, $2, $3, $4, 'ZT board', $5)",
    )
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(group)
    .bind(Uuid::new_v4().simple().to_string())
    .bind(admin)
    .execute(pool)
    .await
    .unwrap();
    World {
        tenant,
        group,
        admin,
        second_admin,
        approver,
    }
}

async fn der_of(pool: &PgPool, tenant: Uuid, certificate: Uuid) -> Vec<u8> {
    sqlx::query_scalar("SELECT certificate_der FROM certificates WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(certificate)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn fp(der: &[u8]) -> [u8; 32] {
    Sha256::digest(der).into()
}

async fn policy_of(pool: &PgPool, world: &World) -> zt_clients::BundlePolicy {
    policy_at(pool, world, OffsetDateTime::now_utc()).await
}

/// Tenant policy default bundle lifetime (migration 0001).
const LIFETIME_DAYS: i32 = 90;

async fn policy_at(pool: &PgPool, world: &World, now: OffsetDateTime) -> zt_clients::BundlePolicy {
    let mut connection = pool.acquire().await.unwrap();
    zt_clients::bundle_policy(
        &mut connection,
        world.tenant,
        world.group,
        now,
        LIFETIME_DAYS,
    )
    .await
    .unwrap()
}

async fn not_after_of(pool: &PgPool, tenant: Uuid, certificate: Uuid) -> OffsetDateTime {
    sqlx::query_scalar("SELECT not_after FROM certificates WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(certificate)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn actions(pool: &PgPool, tenant: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM audit WHERE tenant_id = $1 ORDER BY chain_seq")
        .bind(tenant)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Files and approves a grant; returns the client id.
async fn granted(pool: &PgPool, world: &World, certificate: Uuid, mask: u64) -> u32 {
    let request = zt_clients::request_grant(pool, world.scope(), world.admin, certificate, mask)
        .await
        .unwrap();
    zt_clients::decide(
        pool,
        world.scope(),
        world.approver,
        request,
        ZtDecision::Approve,
        None,
    )
    .await
    .unwrap();
    let id: i64 = sqlx::query_scalar(
        "SELECT id FROM zt_clients WHERE tenant_id = $1 AND certificate_id = $2",
    )
    .bind(world.tenant)
    .bind(certificate)
    .fetch_one(pool)
    .await
    .unwrap();
    u32::try_from(id).unwrap()
}

#[tokio::test]
async fn grant_requires_second_approver() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-grant").await;
        // Unknown scope bits are refused at request time, nothing stored.
        assert!(matches!(
            zt_clients::request_grant(&pool, world.scope(), world.admin, certificate, 1 << 40)
                .await,
            Err(ZtError::UnknownScope(_))
        ));
        let request =
            zt_clients::request_grant(&pool, world.scope(), world.admin, certificate, HEALTH)
                .await?;
        // Nothing active until approved.
        assert!(policy_of(&pool, &world).await.clients.is_empty());
        // A second request for the same certificate while one is pending.
        assert!(matches!(
            zt_clients::request_grant(&pool, world.scope(), world.admin, certificate, HEALTH).await,
            Err(ZtError::Conflict)
        ));
        // The requester cannot approve; another admin is not an approver.
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.admin,
                request,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::Forbidden)
        ));
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.second_admin,
                request,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::Forbidden)
        ));
        assert_eq!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.approver,
                request,
                ZtDecision::Approve,
                None
            )
            .await?,
            "applied"
        );
        let policy = policy_of(&pool, &world).await;
        assert_eq!(policy.clients.len(), 1);
        let entry = policy.clients[0];
        assert_eq!(
            entry.fp,
            fp(&der_of(&pool, world.tenant, certificate).await)
        );
        assert_eq!(entry.scope_mask, HEALTH);
        assert!(entry.client_id >= 1);
        let log = actions(&pool, world.tenant).await;
        assert!(log.contains(&"zt_client.grant_requested".to_owned()));
        assert!(log.contains(&"zt_client.grant".to_owned()));
        // The group is queued for a new bundle.
        let dirty: bool = sqlx::query_scalar(
            "SELECT dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
        )
        .bind(world.tenant)
        .bind(world.group)
        .fetch_one(&pool)
        .await?;
        assert!(dirty);
        // A request without any independent approver is refused up front.
        sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
            .bind(world.approver)
            .execute(&pool)
            .await?;
        let other = world.workstation(&pool, "ws-grant-2").await;
        assert!(matches!(
            zt_clients::request_grant(&pool, world.scope(), world.admin, other, HEALTH).await,
            Err(ZtError::NoEligibleApprover)
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scope_change_requires_second_approver() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-scope").await;
        let client_id = granted(&pool, &world, certificate, HEALTH).await;
        assert!(matches!(
            zt_clients::request_scope_change(&pool, world.scope(), world.admin, client_id, 1 << 62)
                .await,
            Err(ZtError::UnknownScope(_))
        ));
        let request = zt_clients::request_scope_change(
            &pool,
            world.scope(),
            world.admin,
            client_id,
            HEALTH | FHIR_READ,
        )
        .await?;
        assert_eq!(policy_of(&pool, &world).await.clients[0].scope_mask, HEALTH);
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.admin,
                request,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::Forbidden)
        ));
        // Refusal needs a reason and leaves the scope as it was.
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.approver,
                request,
                ZtDecision::Refuse,
                None
            )
            .await,
            Err(ZtError::InvalidInput)
        ));
        zt_clients::decide(
            &pool,
            world.scope(),
            world.approver,
            request,
            ZtDecision::Refuse,
            Some("not needed"),
        )
        .await?;
        assert_eq!(policy_of(&pool, &world).await.clients[0].scope_mask, HEALTH);
        let request = zt_clients::request_scope_change(
            &pool,
            world.scope(),
            world.admin,
            client_id,
            HEALTH | FHIR_READ,
        )
        .await?;
        zt_clients::decide(
            &pool,
            world.scope(),
            world.approver,
            request,
            ZtDecision::Approve,
            None,
        )
        .await?;
        assert_eq!(
            policy_of(&pool, &world).await.clients[0].scope_mask,
            HEALTH | FHIR_READ
        );
        assert!(actions(&pool, world.tenant)
            .await
            .contains(&"zt_client.scope".to_owned()));
        // History is write-once, even for the serving role's own rows.
        assert!(sqlx::query("UPDATE zt_client_history SET actor = 'x'")
            .execute(&pool)
            .await
            .is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revoke_requires_second_approver() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-revoke").await;
        let client_id = granted(&pool, &world, certificate, HEALTH).await;
        let request =
            zt_clients::request_revoke(&pool, world.scope(), world.admin, client_id).await?;
        assert_eq!(policy_of(&pool, &world).await.clients.len(), 1);
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.admin,
                request,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::Forbidden)
        ));
        zt_clients::decide(
            &pool,
            world.scope(),
            world.approver,
            request,
            ZtDecision::Approve,
            None,
        )
        .await?;
        let policy = policy_of(&pool, &world).await;
        assert!(policy.clients.is_empty());
        assert_eq!(
            policy.revoked_fp,
            vec![fp(&der_of(&pool, world.tenant, certificate).await)]
        );
        assert!(actions(&pool, world.tenant)
            .await
            .contains(&"zt_client.revoke".to_owned()));
        // Final: no further change, and the certificate cannot be re-granted.
        assert!(matches!(
            zt_clients::request_revoke(&pool, world.scope(), world.admin, client_id).await,
            Err(ZtError::Conflict)
        ));
        let regrant =
            zt_clients::request_grant(&pool, world.scope(), world.admin, certificate, HEALTH)
                .await?;
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                world.approver,
                regrant,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::FingerprintRevoked)
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn renewal_same_scope_moves_fp_without_approval() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let original = world.workstation(&pool, "ws-renew").await;
        let client_id = granted(&pool, &world, original, HEALTH | FHIR_READ).await;
        let old_fp = fp(&der_of(&pool, world.tenant, original).await);
        let renewed = issued(
            issuance::request_renewal(
                &pool,
                &client(),
                Actor::new(world.admin, world.tenant),
                original,
            )
            .await?,
        );
        let new_fp = fp(&der_of(&pool, world.tenant, renewed).await);
        assert_ne!(old_fp, new_fp);
        let policy = policy_of(&pool, &world).await;
        assert_eq!(policy.clients.len(), 1);
        assert_eq!(policy.clients[0].fp, new_fp);
        assert_eq!(policy.clients[0].client_id, client_id);
        assert_eq!(policy.clients[0].scope_mask, HEALTH | FHIR_READ);
        assert_eq!(policy.revoked_fp, vec![old_fp]);
        // No approval request was filed for the carry.
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM zt_client_requests WHERE tenant_id = $1 AND status = 'pending'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        assert_eq!(pending, 0);
        let row = sqlx::query(
            "SELECT details FROM audit WHERE tenant_id = $1 AND action = 'zt_client.renew_carry'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        let details = row.get::<serde_json::Value, _>("details");
        assert_eq!(details["client_id"], i64::from(client_id));
        assert_eq!(details["to_certificate_id"], renewed.to_string());
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tenant_isolation_zt_clients() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let other = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-iso").await;
        let client_id = granted(&pool, &world, certificate, HEALTH).await;
        // Another tenant's admin cannot name this tenant's certificate or
        // client, and a request filed in one tenant is invisible to the other.
        assert!(matches!(
            zt_clients::request_grant(&pool, other.scope(), other.admin, certificate, HEALTH).await,
            Err(ZtError::NotFound)
        ));
        assert!(matches!(
            zt_clients::request_revoke(&pool, other.scope(), other.admin, client_id).await,
            Err(ZtError::NotFound)
        ));
        let request =
            zt_clients::request_revoke(&pool, world.scope(), world.admin, client_id).await?;
        assert!(matches!(
            zt_clients::decide(
                &pool,
                other.scope(),
                other.approver,
                request,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::NotFound)
        ));
        // An approver of another tenant acting on this scope is not a user here.
        assert!(matches!(
            zt_clients::decide(
                &pool,
                world.scope(),
                other.approver,
                request,
                ZtDecision::Approve,
                None
            )
            .await,
            Err(ZtError::Forbidden)
        ));
        assert!(zt_clients::list_clients(&pool, other.scope())
            .await?
            .is_empty());
        assert!(zt_clients::list_requests(&pool, other.scope())
            .await?
            .is_empty());
        assert_eq!(
            zt_clients::list_clients(&pool, world.scope()).await?.len(),
            1
        );
        Ok(())
    })
    .await
}

/// Fix round 1: a revoked fingerprint is carried while its certificate's
/// not_after > now - (bundle lifetime + 7 days), then leaves revoked_fp.
#[tokio::test]
async fn revoked_fp_leaves_bundle_after_certificate_long_expired() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-prune").await;
        let client_id = granted(&pool, &world, certificate, HEALTH).await;
        let request =
            zt_clients::request_revoke(&pool, world.scope(), world.admin, client_id).await?;
        zt_clients::decide(
            &pool,
            world.scope(),
            world.approver,
            request,
            ZtDecision::Approve,
            None,
        )
        .await?;
        let fp = fp(&der_of(&pool, world.tenant, certificate).await);
        let not_after = not_after_of(&pool, world.tenant, certificate).await;
        let carried = i64::from(LIFETIME_DAYS + zt_clients::REVOKED_FP_GRACE_DAYS);
        assert_eq!(policy_of(&pool, &world).await.revoked_fp, vec![fp]);
        let still = policy_at(&pool, &world, not_after + time::Duration::days(carried - 1)).await;
        assert_eq!(still.revoked_fp, vec![fp], "unexpired window keeps it");
        let gone = policy_at(&pool, &world, not_after + time::Duration::days(carried + 1)).await;
        assert!(gone.revoked_fp.is_empty(), "long expired leaves revoked_fp");
        // The write-once row itself stays.
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM zt_revoked_fps WHERE tenant_id = $1")
                .bind(world.tenant)
                .fetch_one(&pool)
                .await?;
        assert_eq!(rows, 1);
        Ok(())
    })
    .await
}

/// Fix round 1: revoking the CERTIFICATE of a granted client revokes the
/// grant too (record, zt_revoked_fps, history, audit row).
#[tokio::test]
async fn certificate_revocation_revokes_the_grant() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-certrev").await;
        let client_id = granted(&pool, &world, certificate, HEALTH).await;
        let fp = fp(&der_of(&pool, world.tenant, certificate).await);
        let outcome = issuance::request_revocation(
            &pool,
            &client(),
            Actor::new(world.admin, world.tenant),
            certificate,
            "lost laptop",
            None,
        )
        .await?;
        if outcome.status == "pending" {
            issuance::approve(
                &pool,
                &client(),
                Actor::new(world.approver, world.tenant),
                outcome.request_id,
            )
            .await?;
        }
        let state: String = sqlx::query_scalar("SELECT state FROM zt_clients WHERE id = $1")
            .bind(i64::from(client_id))
            .fetch_one(&pool)
            .await?;
        assert_eq!(state, "revoked");
        let reason: String = sqlx::query_scalar(
            "SELECT reason FROM zt_revoked_fps WHERE tenant_id = $1 AND fingerprint = $2",
        )
        .bind(world.tenant)
        .bind(fp.as_slice())
        .fetch_one(&pool)
        .await?;
        assert_eq!(reason, "certificate_revoked");
        let history: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM zt_client_history \
             WHERE client_id = $1 AND event = 'certificate_revoked'",
        )
        .bind(i64::from(client_id))
        .fetch_one(&pool)
        .await?;
        assert_eq!(history, 1);
        let audit: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = 'zt_client.revoke' \
               AND details->>'cause' = 'certificate_revoked'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        assert_eq!(audit, 1);
        let policy = policy_of(&pool, &world).await;
        assert!(policy.clients.is_empty());
        assert_eq!(policy.revoked_fp, vec![fp]);
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

/// Fix round 1: once a granted client's certificate expires after the
/// latest bundle was built, the scheduler sweep marks the group dirty.
#[tokio::test]
async fn expired_client_requeues_its_group() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool).await;
        let certificate = world.workstation(&pool, "ws-expiry").await;
        granted(&pool, &world, certificate, HEALTH).await;
        let not_after = not_after_of(&pool, world.tenant, certificate).await;
        // A bundle built before the expiry; the group is clean.
        sqlx::query(
            "INSERT INTO bundles \
             (tenant_id, group_id, seq, issued_at, not_after, signer_key_id, artifact) \
             VALUES ($1, $2, 1, now(), now() + interval '1 day', 7, '\\x00'::bytea)",
        )
        .bind(world.tenant)
        .bind(world.group)
        .execute(&pool)
        .await?;
        sqlx::query("UPDATE bundle_groups SET dirty = false WHERE tenant_id = $1")
            .bind(world.tenant)
            .execute(&pool)
            .await?;
        let dirty = || async {
            sqlx::query_scalar::<_, bool>(
                "SELECT dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
            )
            .bind(world.tenant)
            .bind(world.group)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        zt_clients::enqueue_expired_clients(&pool, OffsetDateTime::now_utc()).await?;
        assert!(!dirty().await, "still valid: nothing to do");
        zt_clients::enqueue_expired_clients(&pool, not_after + time::Duration::seconds(1)).await?;
        assert!(dirty().await, "expired client: group queued");
        Ok(())
    })
    .await
}
