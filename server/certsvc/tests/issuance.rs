mod common;

use std::{
    collections::BTreeMap,
    env,
    future::Future,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

use ::time::OffsetDateTime;
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use certsvc::{
    auth,
    config::Environment,
    csr::{self, KeyType},
    issuance::{self, Actor, IssueInput, RequestOutcome, RevocationScope},
    model::{CertificateKind, TenantScope},
    openbao::{self, OpenBaoClient},
};
use common::{Migrate, TestDb, TestResult};
use p256::pkcs8::LineEnding;
use rcgen::{
    CertificateParams, DistinguishedName, DnType, KeyPair, SanType, PKCS_ECDSA_P256_SHA256,
    PKCS_ECDSA_P384_SHA384, PKCS_ED25519, PKCS_RSA_SHA256,
};
use rsa::{
    pkcs8::{EncodePrivateKey, EncodePublicKey},
    signature::{SignatureEncoding, Signer},
    RsaPrivateKey,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;
use uuid::Uuid;
use x509_parser::prelude::*;

const PASSWORD: &str = "disposable-issuance-password";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

/// Serving-login pool (`certsvc_serve`, tests/common) on a migrated database.
async fn with_scratch<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(24, Migrate::All)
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
    TestDb::create(24, Migrate::All).await?.run(test).await
}

fn client() -> OpenBaoClient {
    let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
        .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
    let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
        .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
    OpenBaoClient::new(&address, &token, Environment::Test).expect("OpenBao test client")
}

fn params(cn: &str, san: &str) -> CertificateParams {
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, cn);
    distinguished.push(DnType::OrganizationName, "attacker-controlled-o");
    distinguished.push(DnType::OrganizationalUnitName, "attacker-controlled-ou");
    let mut params = CertificateParams::new(vec![san.to_owned()]).unwrap();
    params.distinguished_name = distinguished;
    params.subject_alt_names = vec![SanType::DnsName(san.try_into().unwrap())];
    params
}

fn rsa_csr(bits: usize, cn: &str, san: &str) -> Vec<u8> {
    let private = RsaPrivateKey::new(&mut rand::rngs::OsRng, bits).unwrap();
    if bits < 2048 {
        return weak_rsa_csr(&private);
    }
    let pkcs8 = private.to_pkcs8_pem(LineEnding::LF).unwrap();
    let key = KeyPair::from_pkcs8_pem_and_sign_algo(pkcs8.as_str(), &PKCS_RSA_SHA256).unwrap();
    params(cn, san)
        .serialize_request(&key)
        .unwrap()
        .der()
        .to_vec()
}

fn weak_rsa_csr(private: &RsaPrivateKey) -> Vec<u8> {
    let public = private
        .to_public_key()
        .to_public_key_der()
        .unwrap()
        .into_vec();
    let empty_name = yasna::construct_der(|writer| {
        writer.write_sequence(|_| {});
    });
    let tbs = yasna::construct_der(|writer| {
        writer.write_sequence(|writer| {
            writer.next().write_u32(0);
            writer.next().write_der(&empty_name);
            writer.next().write_der(&public);
            writer.next().write_tagged(yasna::Tag::context(0), |_| {});
        });
    });
    let signature = rsa::pkcs1v15::SigningKey::<Sha256>::new(private.clone())
        .sign(&tbs)
        .to_bytes();
    yasna::construct_der(|writer| {
        writer.write_sequence(|writer| {
            writer.next().write_der(&tbs);
            writer.next().write_sequence(|writer| {
                writer
                    .next()
                    .write_oid(&yasna::models::ObjectIdentifier::from_slice(&[
                        1, 2, 840, 113549, 1, 1, 11,
                    ]));
                writer.next().write_null();
            });
            writer
                .next()
                .write_bitvec_bytes(&signature, signature.len() * 8);
        });
    })
}

fn generated_csr(algorithm: &'static rcgen::SignatureAlgorithm, cn: &str, san: &str) -> Vec<u8> {
    let key = KeyPair::generate_for(algorithm).unwrap();
    params(cn, san)
        .serialize_request(&key)
        .unwrap()
        .der()
        .to_vec()
}

fn p256_csr(cn: &str, san: &str) -> Vec<u8> {
    generated_csr(&PKCS_ECDSA_P256_SHA256, cn, san)
}

fn csr_pem(der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let lines = encoded
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    format!("-----BEGIN CERTIFICATE REQUEST-----\n{lines}\n-----END CERTIFICATE REQUEST-----\n")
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
    second_approver: User,
    operator: User,
}

impl World {
    fn admin_actor(&self) -> Actor {
        Actor::new(self.admin.id, self.tenant)
    }

    fn approver_actor(&self) -> Actor {
        Actor::new(self.approver.id, self.tenant)
    }

    fn scope(&self) -> TenantScope {
        TenantScope::new(self.tenant)
    }
}

fn password_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| auth::hash_password(PASSWORD).unwrap())
}

async fn insert_user(pool: &PgPool, tenant: Option<Uuid>, role: &str) -> User {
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

async fn provision(pool: &PgPool, client: &OpenBaoClient, tenant: Uuid, selection: &str) -> Uuid {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    let _guard = LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    openbao::provision_dev_issuer(
        pool,
        client,
        TenantScope::new(tenant),
        selection,
        Environment::Test,
    )
    .await
    .unwrap()
}

async fn make_world(pool: &PgPool, approval_mode: &str) -> World {
    let tenant = Uuid::new_v4();
    let group = Uuid::new_v4();
    let board = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("hospital-{}", tenant.simple()))
        .bind("Issuance Test Hospital")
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
    let admin = insert_user(pool, Some(tenant), "hospital_admin").await;
    let approver = insert_user(pool, Some(tenant), "hospital_approver").await;
    let second_approver = insert_user(pool, Some(tenant), "hospital_approver").await;
    let operator = insert_user(pool, None, "operator").await;
    sqlx::query(
        "INSERT INTO boards \
         (id, tenant_id, group_id, board_serial, display_name, enrolled_by) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(board)
    .bind(tenant)
    .bind(group)
    .bind(Uuid::new_v4().simple().to_string())
    .bind("Issuance Test Board")
    .bind(admin.id)
    .execute(pool)
    .await
    .unwrap();
    provision(pool, &client(), tenant, "shared").await;
    World {
        tenant,
        group,
        board,
        admin,
        approver,
        second_approver,
        operator,
    }
}

fn issue(world: &World, kind: CertificateKind, csr: Vec<u8>) -> IssueInput {
    IssueInput {
        certificate_kind: kind,
        group_id: world.group,
        board_id: (kind == CertificateKind::Board).then_some(world.board),
        csr,
    }
}

fn issued(outcome: RequestOutcome) -> Uuid {
    assert_eq!(outcome.status, "issued", "{outcome:?}");
    outcome.certificate_id.expect("issued certificate id")
}

async fn submit(
    pool: &PgPool,
    client: &OpenBaoClient,
    world: &World,
    input: IssueInput,
) -> Result<RequestOutcome, issuance::IssuanceError> {
    issuance::submit_issue(pool, client, world.admin_actor(), input).await
}

async fn certificate_row(pool: &PgPool, tenant: Uuid, id: Uuid) -> sqlx::postgres::PgRow {
    sqlx::query(
        "SELECT c.*, b.board_serial FROM certificates c \
         LEFT JOIN boards b ON b.tenant_id = c.tenant_id AND b.id = c.board_id \
         WHERE c.tenant_id = $1 AND c.id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn certificate_der(row: &sqlx::postgres::PgRow) -> &[u8] {
    row.get::<&[u8], _>("certificate_der")
}

fn parse_certificate(row: &sqlx::postgres::PgRow) -> X509Certificate<'_> {
    let (_, certificate) = X509Certificate::from_der(certificate_der(row)).unwrap();
    certificate
}

fn assert_canonical_serial(row: &sqlx::postgres::PgRow) {
    let serial = row.get::<String, _>("serial");
    let certificate = parse_certificate(row);
    assert_eq!(serial, certificate.tbs_certificate.serial.to_str_radix(16));
    assert!(!serial.starts_with('0'));
    assert!(!serial.contains(':'));
    assert!(serial
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
}

#[tokio::test]
async fn rsa_and_p256_csr_issue() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let rsa = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    rsa_csr(2048, "ignored-rsa", "evil-rsa.invalid"),
                ),
            )
            .await?,
        );
        let rsa_row = certificate_row(&pool, world.tenant, rsa).await;
        assert_canonical_serial(&rsa_row);
        assert_eq!(rsa_row.get::<String, _>("kind"), "workstation");
        assert_eq!(rsa_row.get::<String, _>("status"), "issued");

        provision(&pool, &client, world.tenant, "sub-ca").await;
        sqlx::query("UPDATE policies SET issuing_ca = 'sub-ca' WHERE tenant_id = $1")
            .bind(world.tenant)
            .execute(&pool)
            .await?;
        let p256 = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr("ignored-p256", "evil-p256.invalid"),
                ),
            )
            .await?,
        );
        let p256_row = certificate_row(&pool, world.tenant, p256).await;
        assert_canonical_serial(&p256_row);
        let shared_issuer = rsa_row.get::<Uuid, _>("issuing_ca_id");
        let sub_issuer = p256_row.get::<Uuid, _>("issuing_ca_id");
        assert_ne!(shared_issuer, sub_issuer);
        let mounts: Vec<String> = sqlx::query_scalar(
            "SELECT mount FROM issuing_cas WHERE tenant_id = $1 ORDER BY selection",
        )
        .bind(world.tenant)
        .fetch_all(&pool)
        .await?;
        assert_eq!(mounts.len(), 2);
        assert!(mounts.iter().any(|mount| mount == "pki-shared"));
        assert!(mounts.iter().any(|mount| mount.starts_with("pki-tenant/")));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pop_tampered_csr_refused() -> TestResult {
    let original = p256_csr("proof-of-possession", "pop.invalid");
    assert!(csr::parse_and_verify(&original).is_ok());

    let mut signature_tampered = original.clone();
    let last = signature_tampered.last_mut().unwrap();
    *last ^= 1;
    assert!(csr::parse_and_verify(&signature_tampered).is_err());

    let mut tbs_tampered = original.clone();
    let needle = b"proof-of-possession";
    let offset = tbs_tampered
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("CN occurs in exact certification request info");
    tbs_tampered[offset] ^= 1;
    assert!(csr::parse_and_verify(&tbs_tampered).is_err());

    let pem = csr_pem(&original);
    assert!(csr::parse_and_verify(pem.as_bytes()).is_ok());
    assert!(csr::parse_and_verify(format!("{pem}\ntrailing").as_bytes()).is_err());
    assert!(csr::parse_and_verify(format!("{pem}{pem}").as_bytes()).is_err());
    assert!(csr::parse_and_verify(&vec![0_u8; csr::MAX_CSR_BYTES + 1]).is_err());

    let rsa_original = rsa_csr(2048, "rsa-pop", "rsa-pop.invalid");
    assert!(csr::parse_and_verify(&rsa_original).is_ok());
    let mut rsa_tampered = rsa_original;
    let last = rsa_tampered.last_mut().unwrap();
    *last ^= 1;
    assert!(csr::parse_and_verify(&rsa_tampered).is_err());

    let private = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)?;
    let private_container = private.to_pkcs8_pem(LineEnding::LF)?;
    assert!(csr::parse_and_verify(private_container.as_bytes()).is_err());
    Ok(())
}

#[tokio::test]
async fn wrong_key_type_or_size_refused() -> TestResult {
    for invalid in [
        rsa_csr(1024, "small-rsa", "small-rsa.invalid"),
        generated_csr(&PKCS_ECDSA_P384_SHA384, "p384", "p384.invalid"),
        generated_csr(&PKCS_ED25519, "ed25519", "ed25519.invalid"),
    ] {
        assert!(csr::parse_and_verify(&invalid).is_err());
    }

    let rsa = csr::parse_and_verify(&rsa_csr(2048, "rsa-policy", "rsa-policy.invalid"))?;
    assert_eq!(rsa.key_type(), KeyType::Rsa { bits: 2048 });
    assert!(rsa.check_policy(&["p256".to_owned()], &[]).is_err());
    assert!(rsa
        .check_policy(&["rsa".to_owned()], &[3072, 4096])
        .is_err());
    assert!(rsa.check_policy(&["rsa".to_owned()], &[2048]).is_ok());
    Ok(())
}

#[tokio::test]
async fn csr_subject_cannot_escape_policy() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let id = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr(
                        "attacker.other-hospital.invalid",
                        "san.other-hospital.invalid",
                    ),
                ),
            )
            .await?,
        );
        let row = certificate_row(&pool, world.tenant, id).await;
        let certificate = parse_certificate(&row);
        let assigned = row.get::<String, _>("assigned_name");
        assert_eq!(
            assigned,
            format!("workstation-{}", row.get::<Uuid, _>("request_id").simple())
        );
        assert_eq!(certificate.subject().iter_common_name().count(), 1);
        assert_eq!(
            certificate
                .subject()
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap(),
            assigned
        );
        assert_eq!(
            certificate
                .subject()
                .iter_organization()
                .next()
                .unwrap()
                .as_str()
                .unwrap(),
            world.tenant.to_string()
        );
        assert_eq!(
            certificate
                .subject()
                .iter_organizational_unit()
                .next()
                .unwrap()
                .as_str()
                .unwrap(),
            "workstation"
        );
        let der = certificate_der(&row);
        assert!(!der
            .windows(b"attacker".len())
            .any(|window| window == b"attacker"));
        assert!(certificate.subject_alternative_name().unwrap().is_none());
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn quota_enforced_under_concurrency() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        sqlx::query(
            "UPDATE policies SET workstation_quota = 2, board_quota = 1 WHERE tenant_id = $1",
        )
        .bind(world.tenant)
        .execute(&pool)
        .await?;
        let mut tasks = Vec::new();
        for _ in 0..6 {
            let pool = pool.clone();
            let client = client.clone();
            let actor = world.admin_actor();
            let input = issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("quota", "quota.invalid"),
            );
            tasks.push(tokio::spawn(async move {
                issuance::submit_issue(&pool, &client, actor, input).await
            }));
        }
        let mut successes = 0;
        let mut quota_refusals = 0;
        for task in tasks {
            match task.await? {
                Ok(_) => successes += 1,
                Err(issuance::IssuanceError::QuotaExceeded) => quota_refusals += 1,
                Err(error) => return Err(error.into()),
            }
        }
        assert_eq!((successes, quota_refusals), (2, 4));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM certificates WHERE tenant_id = $1 AND status = 'issued'",
            )
            .bind(world.tenant)
            .fetch_one(&pool)
            .await?,
            2
        );

        let mut board_tasks = Vec::new();
        for _ in 0..3 {
            let board_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO boards \
                 (id, tenant_id, group_id, board_serial, display_name, enrolled_by) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(board_id)
            .bind(world.tenant)
            .bind(world.group)
            .bind(Uuid::new_v4().simple().to_string())
            .bind("Quota Race Board")
            .bind(world.admin.id)
            .execute(&pool)
            .await?;
            let task_pool = pool.clone();
            let client = client.clone();
            let actor = world.admin_actor();
            let tenant = world.tenant;
            let group = world.group;
            let input = IssueInput {
                certificate_kind: CertificateKind::Board,
                group_id: group,
                board_id: Some(board_id),
                csr: p256_csr("board-quota", "board-quota.invalid"),
            };
            board_tasks.push(tokio::spawn(async move {
                let result = issuance::submit_issue(&task_pool, &client, actor, input).await;
                (tenant, result)
            }));
        }
        let mut board_success = 0;
        let mut board_refused = 0;
        for task in board_tasks {
            let (_, result) = task.await?;
            match result {
                Ok(_) => board_success += 1,
                Err(issuance::IssuanceError::QuotaExceeded) => board_refused += 1,
                Err(error) => return Err(error.into()),
            }
        }
        assert_eq!((board_success, board_refused), (1, 2));
        Ok(())
    })
    .await
}

async fn pending_request(pool: &PgPool, tenant: Uuid, kind: &str) -> Uuid {
    sqlx::query_scalar(
        "SELECT id FROM requests WHERE tenant_id = $1 AND request_kind = $2 \
         AND status = 'pending' ORDER BY requested_at DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(kind)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_person_approval_matrix() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let off = make_world(&pool, "off").await;
        assert_eq!(
            submit(
                &pool,
                &client,
                &off,
                issue(&off, CertificateKind::Workstation, p256_csr("off", "off.invalid")),
            )
            .await?
            .status,
            "issued"
        );
        let off_recovery = submit(
            &pool,
            &client,
            &off,
            issue(&off, CertificateKind::Recovery, p256_csr("off-recovery", "off-recovery.invalid")),
        )
        .await?;
        // C1(b): recovery always needs a second person, even with approval
        // mode "off"; the admin cannot approve it.
        assert_eq!(off_recovery.status, "pending");
        assert!(matches!(
            issuance::approve(&pool, &client, off.admin_actor(), off_recovery.request_id).await,
            Err(issuance::IssuanceError::Forbidden)
        ));
        let off_recovery =
            issuance::approve(&pool, &client, off.approver_actor(), off_recovery.request_id)
                .await?;
        assert_eq!(off_recovery.status, "issued");
        let off_revocation = issuance::request_revocation(
            &pool,
            &client,
            off.admin_actor(),
            off_recovery.certificate_id.unwrap(),
            "off revocation",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(off_revocation.status, "pending", "recovery revocation needs approval too");
        assert_eq!(
            issuance::approve(&pool, &client, off.approver_actor(), off_revocation.request_id)
                .await?
                .status,
            "issued"
        );

        let selective = make_world(&pool, "revoke+recovery").await;
        let ordinary = issued(submit(
            &pool,
            &client,
            &selective,
            issue(&selective, CertificateKind::Workstation, p256_csr("selective", "selective.invalid")),
        )
        .await?);
        let renewal = issuance::request_renewal(&pool, &client, selective.admin_actor(), ordinary).await?;
        assert_eq!(renewal.status, "issued");
        let recovery = submit(
            &pool,
            &client,
            &selective,
            issue(&selective, CertificateKind::Recovery, p256_csr("selective-recovery", "selective-recovery.invalid")),
        )
        .await?;
        assert_eq!(recovery.status, "pending");
        assert!(matches!(
            issuance::approve(&pool, &client, selective.admin_actor(), recovery.request_id).await,
            Err(issuance::IssuanceError::Forbidden)
        ));
        assert!(matches!(
            issuance::approve(
                &pool,
                &client,
                Actor::new(selective.operator.id, selective.tenant),
                recovery.request_id,
            )
            .await,
            Err(issuance::IssuanceError::Forbidden)
        ));
        let self_request = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO requests \
             (id, tenant_id, requested_by, request_kind, certificate_kind, csr_der, approval_required) \
             VALUES ($1, $2, $3, 'issue', 'workstation', $4, true)",
        )
        .bind(self_request)
        .bind(selective.tenant)
        .bind(selective.approver.id)
        .bind(p256_csr("self-approval", "self-approval.invalid"))
        .execute(&pool)
        .await?;
        assert!(matches!(
            issuance::approve(&pool, &client, selective.approver_actor(), self_request).await,
            Err(issuance::IssuanceError::Forbidden)
        ));
        let second = Actor::new(selective.second_approver.id, selective.tenant);
        assert_eq!(
            issuance::approve(&pool, &client, second, recovery.request_id).await?.status,
            "issued"
        );
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            selective.admin_actor(),
            renewal.certificate_id.unwrap(),
            "selective revocation",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(revocation.status, "pending");
        assert_eq!(
            issuance::approve(&pool, &client, second, revocation.request_id).await?.status,
            "issued"
        );

        let all = make_world(&pool, "all").await;
        let pending = submit(
            &pool,
            &client,
            &all,
            issue(&all, CertificateKind::Workstation, p256_csr("all", "all.invalid")),
        )
        .await?;
        assert_eq!(pending.status, "pending");
        assert!(matches!(
            issuance::approve(&pool, &client, all.admin_actor(), pending.request_id).await,
            Err(issuance::IssuanceError::Forbidden)
        ));
        let approver = all.approver_actor();
        let other = Actor::new(all.second_approver.id, all.tenant);
        let first_pool = pool.clone();
        let first_client = client.clone();
        let first_id = pending.request_id;
        let first = tokio::spawn(async move {
            issuance::approve(&first_pool, &first_client, approver, first_id).await
        });
        let second_pool = pool.clone();
        let second_client = client.clone();
        let second_id = pending.request_id;
        let second = tokio::spawn(async move {
            issuance::approve(&second_pool, &second_client, other, second_id).await
        });
        let results = vec![first.await?, second.await?];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);
        let original = sqlx::query_scalar::<_, Uuid>(
            "SELECT result_certificate_id FROM requests WHERE tenant_id = $1 AND id = $2",
        )
        .bind(all.tenant)
        .bind(pending.request_id)
        .fetch_one(&pool)
        .await?;
        let renewal = issuance::request_renewal(&pool, &client, all.admin_actor(), original).await?;
        assert_eq!(renewal.status, "pending");
        let renewed = issuance::approve(&pool, &client, other, renewal.request_id).await?;
        assert_eq!(renewed.status, "issued");
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            all.admin_actor(),
            renewed.certificate_id.unwrap(),
            "all revocation",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(revocation.status, "pending");
        assert_eq!(
            issuance::approve(&pool, &client, other, revocation.request_id)
                .await?
                .status,
            "issued"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn renewal_resigns_same_key() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let original = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Board,
                    p256_csr("original-board", "original-board.invalid"),
                ),
            )
            .await?,
        );
        let original_row = certificate_row(&pool, world.tenant, original).await;
        let original_serial = original_row.get::<String, _>("serial");
        let original_spki = original_row.get::<Vec<u8>, _>("public_key_der");
        let board_serial = original_row.get::<String, _>("board_serial");
        let outcome =
            issuance::request_renewal(&pool, &client, world.admin_actor(), original).await?;
        let renewed = issued(outcome);
        assert_ne!(renewed, original);
        let renewed_row = certificate_row(&pool, world.tenant, renewed).await;
        assert_ne!(renewed_row.get::<String, _>("serial"), original_serial);
        assert_eq!(
            renewed_row.get::<Vec<u8>, _>("public_key_der"),
            original_spki
        );
        assert_eq!(renewed_row.get::<String, _>("board_serial"), board_serial);
        assert_eq!(renewed_row.get::<Uuid, _>("board_id"), world.board);
        assert_eq!(renewed_row.get::<Uuid, _>("renewed_from_id"), original);
        assert_eq!(
            certificate_row(&pool, world.tenant, original)
                .await
                .get::<String, _>("status"),
            "retired"
        );

        let other = make_world(&pool, "off").await;
        assert!(matches!(
            issuance::request_renewal(&pool, &client, other.admin_actor(), original).await,
            Err(issuance::IssuanceError::NotFound)
        ));
        Ok(())
    })
    .await
}

/// Plan D Task 4 review (2026-11-26): a board renewal bounds the
/// predecessor's hand-off (`handoff_expires_at`, migration 0009); any other
/// renewal opens none.  A RETIRED certificate can be revoked through the
/// normal revocation path — same two-person approval and audit rows — which
/// ends a hand-off at once; revoking it twice conflicts.  Revoking it
/// certificate-only leaves the successor (same key) live, and the outcome
/// and audit row say so (second review I1).
#[tokio::test]
async fn renewal_bounds_handoff_and_retired_predecessor_is_revocable() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        // Revocations need a second person here; issuance and renewal do not.
        let world = make_world(&pool, "revoke+recovery").await;
        let original = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Board,
                    p256_csr("handoff-board", "handoff-board.invalid"),
                ),
            )
            .await?,
        );
        let renewed =
            issued(issuance::request_renewal(&pool, &client, world.admin_actor(), original).await?);
        let remaining = sqlx::query_scalar::<_, f64>(
            "SELECT extract(epoch FROM handoff_expires_at - now())::float8 \
             FROM certificates WHERE tenant_id = $1 AND id = $2 AND status = 'retired'",
        )
        .bind(world.tenant)
        .bind(original)
        .fetch_one(&pool)
        .await?;
        let bound = f64::from(issuance::RENEWAL_HANDOFF_DAYS) * 86_400.0;
        assert!(
            remaining > bound - 300.0 && remaining <= bound,
            "hand-off bound {remaining}s, expected about {bound}s"
        );
        assert!(certificate_row(&pool, world.tenant, renewed)
            .await
            .get::<Option<OffsetDateTime>, _>("handoff_expires_at")
            .is_none());

        // A workstation renewal retires its predecessor without a hand-off.
        let workstation = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr("handoff-workstation", "handoff-workstation.invalid"),
                ),
            )
            .await?,
        );
        issued(issuance::request_renewal(&pool, &client, world.admin_actor(), workstation).await?);
        let retired_workstation = certificate_row(&pool, world.tenant, workstation).await;
        assert_eq!(retired_workstation.get::<String, _>("status"), "retired");
        assert!(retired_workstation
            .get::<Option<OffsetDateTime>, _>("handoff_expires_at")
            .is_none());

        // Revoking the retired board predecessor: pending, then approved by a
        // second person, then revoked — the ordinary path.
        let serial = certificate_row(&pool, world.tenant, original)
            .await
            .get::<String, _>("serial");
        let pending = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            original,
            "end the hand-off only",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert_eq!(pending.status, "pending");
        assert_eq!(
            certificate_row(&pool, world.tenant, original)
                .await
                .get::<String, _>("status"),
            "retired",
            "nothing changes before approval"
        );
        let renewed_serial = certificate_row(&pool, world.tenant, renewed)
            .await
            .get::<String, _>("serial");
        // The request already says what shares the key.
        assert_eq!(pending.live_key_siblings, vec![renewed_serial.clone()]);
        let approved =
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?;
        assert_eq!(approved.status, "issued");
        // Certificate-only: the outcome never says a bare "revoked" while the
        // same key is live in the successor (second review I1).
        assert_eq!(approved.revocation_scope, Some("certificate"));
        assert_eq!(approved.live_key_siblings, vec![renewed_serial]);
        let revoked = certificate_row(&pool, world.tenant, original).await;
        assert_eq!(revoked.get::<String, _>("status"), "revoked");
        assert!(revoked
            .get::<Option<OffsetDateTime>, _>("revoked_at")
            .is_some());
        assert_eq!(
            issuance::revoked_serials_for_bundle(&pool, world.scope(), world.group).await?,
            vec![serial.clone()]
        );
        // The successor is untouched.
        assert_eq!(
            certificate_row(&pool, world.tenant, renewed)
                .await
                .get::<String, _>("status"),
            "issued"
        );
        // Already revoked: conflict.
        assert!(matches!(
            issuance::request_revocation(
                &pool,
                &client,
                world.admin_actor(),
                original,
                "again",
                Some(RevocationScope::Key),
            )
            .await,
            Err(issuance::IssuanceError::Conflict)
        ));
        let audited = sqlx::query_as::<_, (String, Option<String>, String)>(
            "SELECT action, certificate_serial, outcome FROM audit \
             WHERE tenant_id = $1 AND action IN \
                   ('certificate_revocation_requested', 'request_approved') \
             ORDER BY chain_seq",
        )
        .bind(world.tenant)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            audited,
            [
                (
                    "certificate_revocation_requested".to_owned(),
                    Some(serial.clone()),
                    "pending".to_owned()
                ),
                (
                    "request_approved".to_owned(),
                    Some(serial),
                    "revoked_key_still_live".to_owned()
                ),
            ]
        );
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pending_issuance_uses_request_time_validity_and_issuer_policy() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("policy-snapshot", "policy-snapshot.invalid"),
            ),
        )
        .await?;
        assert_eq!(pending.status, "pending");
        sqlx::query(
            "UPDATE policies SET workstation_validity_days = 30, renewal_reminder_days = 1 \
             WHERE tenant_id = $1",
        )
        .bind(world.tenant)
        .execute(&pool)
        .await?;
        let id = issued(
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?,
        );
        let row = certificate_row(&pool, world.tenant, id).await;
        let certificate = parse_certificate(&row);
        let validity = certificate.validity().not_after.to_datetime()
            - certificate.validity().not_before.to_datetime();
        assert!(validity >= ::time::Duration::days(365));
        assert!(validity <= ::time::Duration::days(365) + ::time::Duration::minutes(5));
        assert_eq!(
            sqlx::query_scalar::<_, i32>(
                "SELECT validity_days FROM requests WHERE tenant_id = $1 AND id = $2",
            )
            .bind(world.tenant)
            .bind(pending.request_id)
            .fetch_one(&pool)
            .await?,
            365
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revocation_lands_in_later_bundles() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let id = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr("revoke", "revoke.invalid"),
                ),
            )
            .await?,
        );
        let before = certificate_row(&pool, world.tenant, id).await;
        let serial = before.get::<String, _>("serial");
        let outcome = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            id,
            "key custody retired",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert_eq!(outcome.status, "issued");
        let after = certificate_row(&pool, world.tenant, id).await;
        assert_eq!(after.get::<String, _>("status"), "revoked");
        assert!(after
            .get::<Option<OffsetDateTime>, _>("revoked_at")
            .is_some());
        assert_eq!(
            after.get::<String, _>("revocation_reason"),
            "key custody retired"
        );
        assert_eq!(
            issuance::revoked_serials_for_bundle(&pool, world.scope(), world.group).await?,
            vec![serial.clone()]
        );

        let mount = before.get::<Uuid, _>("issuing_ca_id");
        let mount = sqlx::query_scalar::<_, String>(
            "SELECT mount FROM issuing_cas WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(mount)
        .fetch_one(&pool)
        .await?;
        let display = if serial.len() % 2 == 1 {
            format!("0{serial}")
        } else {
            serial.clone()
        };
        let display = display
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
            .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
        let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
            .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
        certsvc::tls::install_default();
        let response: Value = reqwest::Client::new()
            .get(format!("{address}/v1/{mount}/cert/{display}"))
            .header("X-Vault-Token", token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(response["data"]["revocation_time"].as_i64().unwrap_or(0) > 0);

        // Task 5: both transitions are chained audit rows (who, what,
        // serial, outcome) committed with the change itself.
        let audited = sqlx::query_as::<_, (String, String, Option<String>, String)>(
            "SELECT actor, action, certificate_serial, outcome FROM audit \
             WHERE tenant_id = $1 AND action LIKE 'certificate_%' ORDER BY chain_seq",
        )
        .bind(world.tenant)
        .fetch_all(&pool)
        .await?;
        let actor = format!("user:{}", world.admin.id);
        assert_eq!(
            audited,
            [
                (
                    actor.clone(),
                    "certificate_requested".to_owned(),
                    Some(serial.clone()),
                    "issued".to_owned()
                ),
                // Final-fix3 review F-1: the pre-OpenBao trace row.
                (
                    actor.clone(),
                    "certificate_revocation_started".to_owned(),
                    Some(serial.clone()),
                    "started".to_owned()
                ),
                (
                    actor,
                    "certificate_revocation_requested".to_owned(),
                    Some(serial),
                    "revoked".to_owned()
                ),
            ]
        );
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn recovery_replaced_single_active() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        // Recovery always needs approval (C1(b)), so each replacement is a
        // pending request; the two approvals race.
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Recovery,
                p256_csr("recovery-initial", "recovery-initial.invalid"),
            ),
        )
        .await?;
        let initial = issued(
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?,
        );
        let mut tasks = Vec::new();
        for index in 0..2 {
            let pending = submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Recovery,
                    p256_csr(
                        &format!("replacement-{index}"),
                        &format!("replacement-{index}.invalid"),
                    ),
                ),
            )
            .await?;
            assert_eq!(pending.status, "pending");
            let pool = pool.clone();
            let client = client.clone();
            let approver = if index == 0 {
                world.approver_actor()
            } else {
                Actor::new(world.second_approver.id, world.tenant)
            };
            tasks.push(tokio::spawn(async move {
                issuance::approve(&pool, &client, approver, pending.request_id).await
            }));
        }
        let first = issued(tasks.remove(0).await??);
        let second = issued(tasks.remove(0).await??);
        assert_ne!(first, second);
        let rows = sqlx::query(
            "SELECT status, count(*) AS count FROM certificates \
             WHERE tenant_id = $1 AND group_id = $2 AND kind = 'recovery' GROUP BY status",
        )
        .bind(world.tenant)
        .bind(world.group)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            rows.iter()
                .find(|row| row.get::<String, _>("status") == "issued")
                .unwrap()
                .get::<i64, _>("count"),
            1
        );
        assert_eq!(
            rows.iter()
                .find(|row| row.get::<String, _>("status") == "retired")
                .unwrap()
                .get::<i64, _>("count"),
            2
        );
        let retired = certificate_row(&pool, world.tenant, initial).await;
        assert_eq!(retired.get::<String, _>("status"), "retired");
        assert!(retired
            .get::<Option<OffsetDateTime>, _>("revoked_at")
            .is_none());
        assert!(retired
            .get::<Option<String>, _>("revocation_reason")
            .is_none());
        let active = issuance::active_recovery_for_bundle(&pool, world.scope(), world.group)
            .await?
            .expect("one active recovery");
        assert!(active == first || active == second);
        sqlx::query(
            "UPDATE certificates SET not_after = now() - interval '1 second' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(active)
        .execute(&pool)
        .await?;
        assert!(
            issuance::active_recovery_for_bundle(&pool, world.scope(), world.group)
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn openbao_failure_rolls_back_request_and_quota() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool, "off").await;
        sqlx::query("UPDATE policies SET workstation_quota = 1 WHERE tenant_id = $1")
            .bind(world.tenant)
            .execute(&pool)
            .await?;
        let unavailable = OpenBaoClient::new(
            "http://127.0.0.1:1",
            "disposable-unavailable-token",
            Environment::Test,
        )?;
        assert!(matches!(
            submit(
                &pool,
                &unavailable,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr("outage", "outage.invalid")
                ),
            )
            .await,
            Err(issuance::IssuanceError::OpenBao(_))
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM requests WHERE tenant_id = $1")
                .bind(world.tenant)
                .fetch_one(&pool)
                .await?,
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM certificates WHERE tenant_id = $1")
                .bind(world.tenant)
                .fetch_one(&pool)
                .await?,
            0
        );
        let client = client();
        assert_eq!(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr("after-outage", "after-outage.invalid")
                ),
            )
            .await?
            .status,
            "issued"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn misconfigured_role_and_cross_tenant_board_mapping_fail_closed() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let other = make_world(&pool, "off").await;
        let cross_tenant = IssueInput {
            certificate_kind: CertificateKind::Board,
            group_id: other.group,
            board_id: Some(other.board),
            csr: p256_csr("cross-tenant", "cross-tenant.invalid"),
        };
        assert!(matches!(
            submit(&pool, &client, &world, cross_tenant).await,
            Err(issuance::IssuanceError::NotFound)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM certificates WHERE tenant_id = $1")
                .bind(world.tenant)
                .fetch_one(&pool)
                .await?,
            0
        );

        let role = sqlx::query_scalar::<_, String>(
            "SELECT role_workstation FROM issuing_cas WHERE tenant_id = $1 AND selection = 'shared'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
            .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
        let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
            .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
        certsvc::tls::install_default();
        let http = reqwest::Client::new();
        let mut role_configuration: Value = http
            .get(format!("{address}/v1/pki-shared/roles/{role}"))
            .header("X-Vault-Token", token.clone())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let configuration = role_configuration["data"].as_object_mut().unwrap();
        configuration.insert(
            "organization".to_owned(),
            json!([other.tenant.to_string()]),
        );
        configuration.insert("ou".to_owned(), json!(["workstation"]));
        http.post(format!("{address}/v1/pki-shared/roles/{role}"))
            .header("X-Vault-Token", token)
            .json(configuration)
            .send()
            .await?
            .error_for_status()?;
        let outcome = submit(
            &pool,
            &client,
            &world,
            issue(&world, CertificateKind::Workstation, rsa_csr(2048, "wrong-role", "wrong-role.invalid")),
        )
        .await;
        assert!(matches!(
            outcome,
            Err(issuance::IssuanceError::OpenBao(
                openbao::OpenBaoError::InvalidResponse
            ))
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM requests WHERE tenant_id = $1")
                .bind(world.tenant)
                .fetch_one(&pool)
                .await?,
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM certificates WHERE tenant_id = $1")
                .bind(world.tenant)
                .fetch_one(&pool)
                .await?,
            0
        );
        Ok(())
    })
    .await
}

#[derive(Clone)]
struct Cookies {
    session: String,
    csrf: String,
    csrf_token: String,
}

impl Cookies {
    fn header(&self) -> String {
        format!("{}; {}", self.session, self.csrf)
    }
}

async fn route(
    app: &Router,
    method: &str,
    path: &str,
    cookies: &Cookies,
    body: Body,
    content_type: &str,
) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::COOKIE, cookies.header())
                .header(header::CONTENT_TYPE, content_type)
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap()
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
            csrf = Some(value.to_owned());
        }
    }
    let csrf = csrf.unwrap();
    Cookies {
        session: session.unwrap(),
        csrf_token: csrf
            .split_once('=')
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned(),
        csrf: csrf.split(';').next().unwrap().to_owned(),
    }
}

fn form(cookies: &Cookies, fields: &[(&str, &str)]) -> String {
    let mut values = BTreeMap::from([("csrf_token".to_owned(), cookies.csrf_token.clone())]);
    for (key, value) in fields {
        values.insert((*key).to_owned(), (*value).to_owned());
    }
    serde_urlencoded::to_string(values).unwrap()
}

async fn json_body(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn portal_and_api_execute_lifecycle_with_post_csrf_rbac() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let app = certsvc::app_with_openbao(pool.clone(), Environment::Test, client);
        let admin = login(&app, &world.admin).await;
        let approver = login(&app, &world.approver).await;
        let tenant_root = format!("/portal/tenants/{}", world.tenant);
        let api_root = format!("/portal/api/tenants/{}", world.tenant);

        let csr = csr_pem(&p256_csr("portal-board", "portal-board.invalid"));
        let missing_csrf = json!({
            "certificate_kind": "board",
            "group_id": world.group,
            "board_id": world.board,
            "csr": csr,
        });
        let refused = route(
            &app,
            "POST",
            &format!("{api_root}/requests/issue"),
            &admin,
            Body::from(missing_csrf.to_string()),
            "application/json",
        )
        .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);

        let response = route(
            &app,
            "POST",
            &format!("{tenant_root}/requests/issue"),
            &admin,
            Body::from(form(
                &admin,
                &[
                    ("certificate_kind", "board"),
                    ("group_id", &world.group.to_string()),
                    ("board_id", &world.board.to_string()),
                    (
                        "csr",
                        &csr_pem(&p256_csr("portal-board", "portal-board.invalid")),
                    ),
                ],
            )),
            "application/x-www-form-urlencoded",
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let request_id = pending_request(&pool, world.tenant, "issue").await;
        let operator = login(&app, &world.operator).await;
        let operator_refused = route(
            &app,
            "POST",
            &format!("{tenant_root}/requests/{request_id}/approve"),
            &operator,
            Body::from(form(&operator, &[])),
            "application/x-www-form-urlencoded",
        )
        .await;
        assert_eq!(operator_refused.status(), StatusCode::FORBIDDEN);
        let response = route(
            &app,
            "POST",
            &format!("{tenant_root}/requests/{request_id}/approve"),
            &approver,
            Body::from(form(&approver, &[])),
            "application/x-www-form-urlencoded",
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let original = sqlx::query_scalar::<_, Uuid>(
            "SELECT result_certificate_id FROM requests WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(request_id)
        .fetch_one(&pool)
        .await?;

        let response = route(
            &app,
            "POST",
            &format!("{api_root}/certificates/{original}/renew"),
            &admin,
            Body::from(json!({"csrf_token": admin.csrf_token}).to_string()),
            "application/json",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let renewal = json_body(response).await;
        assert_eq!(renewal["status"], "pending");
        let renewal_id: Uuid = renewal["request_id"].as_str().unwrap().parse()?;
        let response = route(
            &app,
            "POST",
            &format!("{api_root}/requests/{renewal_id}/approve"),
            &approver,
            Body::from(json!({"csrf_token": approver.csrf_token}).to_string()),
            "application/json",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let renewed = json_body(response).await;
        assert_eq!(renewed["status"], "issued");
        let renewed_id = renewed["certificate_id"].as_str().unwrap();

        // Second review I1: the certificates page shows the other
        // certificate on the same key (the retired predecessor) and the
        // scope choice before a revocation is submitted.
        let original_serial = certificate_row(&pool, world.tenant, original)
            .await
            .get::<String, _>("serial");
        let response = route(
            &app,
            "GET",
            &format!("{tenant_root}/certificates"),
            &admin,
            Body::empty(),
            "text/html",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let page = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await?.to_vec())?;
        assert!(page.contains("The same public key is also on:"), "{page}");
        assert!(page.contains(&format!("{original_serial} (board, retired)")));
        assert!(page.contains(r#"name="scope" value="key" checked"#));
        assert!(page.contains(r#"name="scope" value="certificate""#));
        // Review M3: the retired predecessor's open hand-off is shown next to
        // its revoke form (the board has not checked in with the successor).
        assert!(page.contains("Hand-off open until"), "{page}");

        // Third review N1: with a live sibling (the predecessor's hand-off is
        // open) a revocation must name its scope; the JSON API says which
        // values exist.  The HTML form always sends one.
        let response = route(
            &app,
            "POST",
            &format!("{api_root}/certificates/{renewed_id}/revoke"),
            &admin,
            Body::from(json!({"csrf_token": admin.csrf_token, "reason": "no scope"}).to_string()),
            "application/json",
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let refusal = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await?.to_vec())?;
        assert!(
            refusal.contains(r#""key""#) && refusal.contains(r#""certificate""#),
            "{refusal}"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM requests WHERE tenant_id = $1 AND request_kind = 'revocation'",
            )
            .bind(world.tenant)
            .fetch_one(&pool)
            .await?,
            0,
            "a refused request is not recorded"
        );

        // Once the board checked in with the successor, the retired
        // predecessor's hand-off is closed: its form preselects "this
        // certificate only" (routine cleanup); the issued successor's form
        // preselects key scope, and both labels say what happens.
        sqlx::query("UPDATE certificates SET first_checkin_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(world.tenant)
            .bind(renewed_id.parse::<Uuid>()?)
            .execute(&pool)
            .await?;
        let response = route(
            &app,
            "GET",
            &format!("{tenant_root}/certificates"),
            &admin,
            Body::empty(),
            "text/html",
        )
        .await;
        let page = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await?.to_vec())?;
        let form_of = |id: &str| {
            let start = page
                .find(&format!("certificates/{id}/revoke"))
                .unwrap_or_else(|| panic!("revoke form of {id}: {page}"));
            let end = start + page[start..].find("</form>").unwrap();
            page[start..end].to_owned()
        };
        let cleanup = form_of(&original.to_string());
        assert!(cleanup.contains(r#"value="certificate" checked"#), "{cleanup}");
        assert!(!cleanup.contains(r#"value="key" checked"#), "{cleanup}");
        let live = form_of(renewed_id);
        assert!(live.contains(r#"value="key" checked"#), "{live}");
        assert!(live.contains("the key can never be issued again in this tenant"));
        assert!(live.contains("re-enrolled with a new key"));
        assert!(live.contains("The public key is not banned"));
        assert!(!page.contains("the key stays trusted"), "the old label is gone");

        let response = route(
            &app,
            "POST",
            &format!("{tenant_root}/certificates/{renewed_id}/revoke"),
            &admin,
            Body::from(form(&admin, &[("reason", "portal revocation"), ("scope", "key")])),
            "application/x-www-form-urlencoded",
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let revocation = pending_request(&pool, world.tenant, "revocation").await;
        // Third review N4: the approver sees what the request would revoke
        // NOW, before approving, with the recomputation note.
        let renewed_serial = certificate_row(&pool, world.tenant, renewed_id.parse()?)
            .await
            .get::<String, _>("serial");
        let response = route(
            &app,
            "GET",
            &format!("{tenant_root}/requests"),
            &approver,
            Body::empty(),
            "text/html",
        )
        .await;
        let queue = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await?.to_vec())?;
        assert!(queue.contains("Revokes 2 certificate(s) if executed now"), "{queue}");
        assert!(queue.contains("bans their public key"), "{queue}");
        assert!(queue.contains(&format!("{renewed_serial} (board, issued, group {})", world.group)));
        assert!(queue.contains(&format!("{original_serial} (board, retired, group {})", world.group)));
        assert!(queue.contains("recomputed when the request executes"));
        let response = route(
            &app,
            "GET",
            &format!("{api_root}/requests/{revocation}"),
            &approver,
            Body::empty(),
            "application/json",
        )
        .await;
        let detail = json_body(response).await;
        assert_eq!(detail["revocation_scope"], "key");
        assert_eq!(
            detail["affected_now"].as_array().map(Vec::len),
            Some(2),
            "{detail}"
        );
        let response = route(
            &app,
            "POST",
            &format!("{tenant_root}/requests/{revocation}/approve"),
            &approver,
            Body::from(form(&approver, &[])),
            "application/x-www-form-urlencoded",
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            certificate_row(&pool, world.tenant, renewed_id.parse()?)
                .await
                .get::<String, _>("status"),
            "revoked"
        );
        // Key scope: the retired predecessor on the same key is revoked too
        // and the key is banned.
        assert_eq!(
            certificate_row(&pool, world.tenant, original)
                .await
                .get::<String, _>("status"),
            "revoked"
        );
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 1);
        // Executed: nothing is left to affect.
        let response = route(
            &app,
            "GET",
            &format!("{api_root}/requests/{revocation}"),
            &approver,
            Body::empty(),
            "application/json",
        )
        .await;
        assert_eq!(json_body(response).await["affected_now"], json!([]));

        let board_serial = Uuid::new_v4().simple().to_string();
        let response = route(
            &app,
            "POST",
            &format!("{api_root}/boards"),
            &admin,
            Body::from(
                json!({
                    "csrf_token": admin.csrf_token,
                    "group_id": world.group,
                    "board_serial": board_serial,
                    "display_name": "API enrolled board",
                })
                .to_string(),
            ),
            "application/json",
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT board_serial FROM boards WHERE tenant_id = $1 AND board_serial = $2",
            )
            .bind(world.tenant)
            .bind(board_serial)
            .fetch_one(&pool)
            .await?,
            response_json_string(json_body(response).await, "board_serial")
        );
        Ok(())
    })
    .await
}

fn response_json_string(value: Value, field: &str) -> String {
    value[field].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn production_consumes_external_ca_metadata_without_dev_generation() -> TestResult {
    with_scratch(|pool| async move {
        let world = make_world(&pool, "off").await;
        let ca = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT certificate_der FROM issuing_cas WHERE tenant_id = $1 AND selection = 'shared'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        let production = OpenBaoClient::new(
            "https://openbao.invalid",
            "disposable-production-token",
            Environment::Prod,
        )?;
        assert!(openbao::provision_dev_issuer(
            &pool,
            &production,
            world.scope(),
            "shared",
            Environment::Prod,
        )
        .await
        .is_err());
        let tenant = Uuid::new_v4();
        sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
            .bind(tenant)
            .bind(format!("external-{tenant}"))
            .bind("External CA Hospital")
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
            .bind(tenant)
            .execute(&pool)
            .await?;
        let roles = openbao::RoleNames::new(
            format!("t{}-board", tenant.simple()),
            format!("t{}-workstation", tenant.simple()),
            format!("t{}-recovery", tenant.simple()),
        );
        let id = openbao::register_external_issuer(
            &pool,
            &production,
            TenantScope::new(tenant),
            "shared",
            "pki-shared",
            roles,
            &ca,
        )
        .await?;
        let stored = sqlx::query(
            "SELECT mount, certificate_der, externally_provisioned FROM issuing_cas \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(stored.get::<String, _>("mount"), "pki-shared");
        assert_eq!(stored.get::<Vec<u8>, _>("certificate_der"), ca);
        assert!(stored.get::<bool, _>("externally_provisioned"));
        let metadata = format!("{stored:?}");
        assert!(!metadata.contains("PRIVATE KEY"));
        assert!(!metadata.contains("disposable-production-token"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn issuance_records_only_public_material_and_hashes_no_secrets() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let csr = p256_csr("public-only", "public-only.invalid");
        let id = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Workstation, csr.clone()),
            )
            .await?,
        );
        let row = certificate_row(&pool, world.tenant, id).await;
        assert_eq!(row.get::<Vec<u8>, _>("csr_der"), csr);
        let digest = Sha256::digest(&csr);
        assert_ne!(row.get::<Vec<u8>, _>("certificate_der"), digest.as_slice());
        let columns = sqlx::query_scalar::<_, String>(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_name IN ('certificates', 'requests', 'issuing_cas')",
        )
        .fetch_all(&pool)
        .await?;
        assert!(columns.iter().all(|column| !column.contains("private")));
        Ok(())
    })
    .await
}

/// Rows in `revoked_keys` (migration 0011) for `tenant`.
async fn revoked_key_count(pool: &PgPool, tenant: Uuid) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM revoked_keys WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// OpenBao's `revocation_time` for the stored certificate `id`, read back
/// from `<mount>/cert/<serial>` (0 = not revoked in OpenBao; third review N7).
async fn openbao_revocation_time(pool: &PgPool, tenant: Uuid, id: Uuid) -> i64 {
    let (serial, mount) = sqlx::query_as::<_, (String, String)>(
        "SELECT c.serial, ca.mount FROM certificates c \
         JOIN issuing_cas ca ON ca.tenant_id = c.tenant_id AND ca.id = c.issuing_ca_id \
         WHERE c.tenant_id = $1 AND c.id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    let padded = if serial.len() % 2 == 1 {
        format!("0{serial}")
    } else {
        serial
    };
    let display = padded
        .as_bytes()
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap())
        .collect::<Vec<_>>()
        .join(":");
    let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
        .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
    let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
        .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
    certsvc::tls::install_default();
    let response: Value = reqwest::Client::new()
        .get(format!("{address}/v1/{mount}/cert/{display}"))
        .header("X-Vault-Token", token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    response["data"]["revocation_time"].as_i64().unwrap_or(0)
}

fn status_of(row: &sqlx::postgres::PgRow) -> String {
    row.get::<String, _>("status")
}

/// Third review N1: the key ban follows ONLY a key-scope revocation.
///
/// - A certificate-scope revocation of a retired predecessor whose hand-off
///   is closed (routine cleanup) bans nothing: the board's live successor
///   stays renewable.  The successor is a live sibling, so the scope must
///   be named even then.
/// - Absent scope with no live sibling = this certificate only, no ban: the
///   same key can be issued again.
/// - Absent scope with a live sibling is refused (`ScopeRequired`) and
///   records nothing.
#[tokio::test]
async fn key_ban_follows_only_key_scope_and_scope_is_required_with_live_siblings() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let original = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Board, p256_csr("cleanup-board", "cleanup.invalid")),
            )
            .await?,
        );
        let renewed =
            issued(issuance::request_renewal(&pool, &client, world.admin_actor(), original).await?);
        // Hand-off open: the retired predecessor is a live sibling of the
        // successor, so a revocation of either must name its scope.
        for target in [original, renewed] {
            assert!(matches!(
                issuance::request_revocation(&pool, &client, world.admin_actor(), target, "x", None)
                    .await,
                Err(issuance::IssuanceError::ScopeRequired)
            ));
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM requests WHERE tenant_id = $1 AND request_kind = 'revocation'",
            )
            .bind(world.tenant)
            .fetch_one(&pool)
            .await?,
            0
        );
        // The board checks in with the successor: the hand-off closes.
        sqlx::query("UPDATE certificates SET first_checkin_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(world.tenant)
            .bind(renewed)
            .execute(&pool)
            .await?;
        // Cleanup of the closed predecessor: its successor is still a live
        // sibling, so the scope must be named; "this certificate only".
        assert!(matches!(
            issuance::request_revocation(&pool, &client, world.admin_actor(), original, "x", None)
                .await,
            Err(issuance::IssuanceError::ScopeRequired)
        ));
        let cleanup = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            original,
            "cleanup",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert_eq!(cleanup.status, "issued");
        assert_eq!(cleanup.revocation_scope, Some("certificate"));
        assert!(cleanup.revoked_serials.is_empty());
        assert_eq!(status_of(&certificate_row(&pool, world.tenant, original).await), "revoked");
        assert!(openbao_revocation_time(&pool, world.tenant, original).await > 0);
        assert_eq!(status_of(&certificate_row(&pool, world.tenant, renewed).await), "issued");
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 0);
        // The live successor stays renewable (0010 refused this).
        issued(issuance::request_renewal(&pool, &client, world.admin_actor(), renewed).await?);

        // A lone workstation, no scope: certificate only; the same key can be
        // issued again because nothing banned it.
        let csr = p256_csr("lone-workstation", "lone.invalid");
        let lone = issued(
            submit(&pool, &client, &world, issue(&world, CertificateKind::Workstation, csr.clone()))
                .await?,
        );
        let outcome =
            issuance::request_revocation(&pool, &client, world.admin_actor(), lone, "lost", None)
                .await?;
        assert_eq!(outcome.revocation_scope, Some("certificate"));
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 0);
        issued(
            submit(&pool, &client, &world, issue(&world, CertificateKind::Workstation, csr.clone()))
                .await?,
        );
        // Key scope bans it.
        let again = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM certificates WHERE tenant_id = $1 AND status = 'issued' \
             AND kind = 'workstation'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        let banned = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            again,
            "key suspect",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(banned.revocation_scope, Some("key"));
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 1);
        assert!(matches!(
            submit(&pool, &client, &world, issue(&world, CertificateKind::Workstation, csr)).await,
            Err(issuance::IssuanceError::KeyRevoked)
        ));
        Ok(())
    })
    .await
}

/// Third review N7: key scope spans certificate kinds and groups.  A board
/// certificate and a workstation certificate in another group carry one
/// key; one key-scope revocation revokes both IN OPENBAO (read back) and in
/// the database, marks both groups dirty and bans the key for every kind.
#[tokio::test]
async fn key_scope_revokes_across_kinds_and_groups_in_openbao() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let csr = p256_csr("shared-key", "shared-key.invalid");
        let board = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Board, csr.clone()),
            )
            .await?,
        );
        let other_group = Uuid::new_v4();
        // Minor M10: a workstation group must be a known group of the
        // tenant; a brand-new one is refused until a board is enrolled.
        assert!(matches!(
            submit(
                &pool,
                &client,
                &world,
                IssueInput {
                    certificate_kind: CertificateKind::Workstation,
                    group_id: other_group,
                    board_id: None,
                    csr: p256_csr("unknown-group", "unknown-group.invalid"),
                },
            )
            .await,
            Err(issuance::IssuanceError::UnknownGroup)
        ));
        sqlx::query(
            "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
             VALUES ($1, $2, $3, $4, 'Other group board')",
        )
        .bind(Uuid::new_v4())
        .bind(world.tenant)
        .bind(other_group)
        .bind(Uuid::new_v4().simple().to_string())
        .execute(&pool)
        .await?;
        let workstation = issued(
            submit(
                &pool,
                &client,
                &world,
                IssueInput {
                    certificate_kind: CertificateKind::Workstation,
                    group_id: other_group,
                    board_id: None,
                    csr: csr.clone(),
                },
            )
            .await?,
        );
        let board_serial = certificate_row(&pool, world.tenant, board)
            .await
            .get::<String, _>("serial");
        let workstation_serial = certificate_row(&pool, world.tenant, workstation)
            .await
            .get::<String, _>("serial");
        // The workstation is a live sibling: no scope, no revocation.
        assert!(matches!(
            issuance::request_revocation(&pool, &client, world.admin_actor(), board, "x", None)
                .await,
            Err(issuance::IssuanceError::ScopeRequired)
        ));
        sqlx::query("UPDATE bundle_groups SET dirty = false WHERE tenant_id = $1")
            .bind(world.tenant)
            .execute(&pool)
            .await?;
        let outcome = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            board,
            "board stolen with its card",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(
            outcome.revoked_serials,
            vec![board_serial, workstation_serial]
        );
        assert!(outcome.skipped_openbao_serials.is_empty());
        for id in [board, workstation] {
            assert_eq!(
                status_of(&certificate_row(&pool, world.tenant, id).await),
                "revoked"
            );
            assert!(
                openbao_revocation_time(&pool, world.tenant, id).await > 0,
                "{id} revoked in OpenBao"
            );
        }
        let mut dirty = sqlx::query_scalar::<_, Uuid>(
            "SELECT group_id FROM bundle_groups WHERE tenant_id = $1 AND dirty",
        )
        .bind(world.tenant)
        .fetch_all(&pool)
        .await?;
        dirty.sort();
        let mut expected = vec![world.group, other_group];
        expected.sort();
        assert_eq!(dirty, expected, "every affected group is marked dirty");
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 1);
        for kind in [
            CertificateKind::Workstation,
            CertificateKind::Recovery,
            CertificateKind::Board,
        ] {
            assert!(matches!(
                submit(&pool, &client, &world, issue(&world, kind, csr.clone())).await,
                Err(issuance::IssuanceError::KeyRevoked)
            ));
        }
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

/// Third review N2: a partial OpenBao failure leaves a trace and converges
/// on retry.
///
/// Failure injected with a REAL OpenBao condition, not a mock: a third
/// certificate row on the key whose serial OpenBao never issued (what a
/// `tidy_cert_store` or a restored database produces); OpenBao 2.4.0 answers
/// 400 "not found" for it.  Its id sorts last, so the OpenBao calls run:
/// predecessor (succeeds), phantom (fails), and the NAMED certificate would
/// have been last.  Then:
/// - the approval rolls back and the request is pending again;
/// - the named certificate is NOT revoked in OpenBao;
/// - a `certificate_revocation_failed` row names the serial OpenBao did
///   revoke and the one that failed.
///
/// Once the phantom expired past the one-day margin, the retry skips it in
/// OpenBao, re-revokes the predecessor (OpenBao answers 200 for an already
/// revoked serial) and completes.
#[tokio::test]
async fn partial_openbao_failure_is_audited_and_retry_converges() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "revoke+recovery").await;
        let csr = p256_csr("partial-board", "partial.invalid");
        let original = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Board, csr.clone()),
            )
            .await?,
        );
        let named =
            issued(issuance::request_renewal(&pool, &client, world.admin_actor(), original).await?);
        let original_serial = certificate_row(&pool, world.tenant, original)
            .await
            .get::<String, _>("serial");
        let named_row = certificate_row(&pool, world.tenant, named).await;
        let named_serial = named_row.get::<String, _>("serial");
        let phantom = Uuid::parse_str("ffffffff-ffff-4fff-bfff-ffffffffffff")?;
        let phantom_serial = "7f00112233445566778899aabbccddeeff0011";
        sqlx::query(
            "INSERT INTO certificates \
             (id, tenant_id, group_id, serial, kind, certificate_der, public_key_der, \
              not_before, not_after, issuing_ca_id) \
             VALUES ($1, $2, $3, $4, 'workstation', $5, $6, now() - interval '1 hour', \
                     now() + interval '30 days', $7)",
        )
        .bind(phantom)
        .bind(world.tenant)
        .bind(world.group)
        .bind(phantom_serial)
        .bind(named_row.get::<Vec<u8>, _>("certificate_der"))
        .bind(named_row.get::<Vec<u8>, _>("public_key_der"))
        .bind(named_row.get::<Uuid, _>("issuing_ca_id"))
        .execute(&pool)
        .await?;
        assert!(original < phantom);

        let pending = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            named,
            "key compromised",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(pending.status, "pending");
        let failed =
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await;
        assert!(
            matches!(
                failed,
                Err(issuance::IssuanceError::OpenBao(
                    openbao::OpenBaoError::HttpStatus(400)
                ))
            ),
            "{failed:?}"
        );
        // Rolled back and retryable.
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM requests WHERE tenant_id = $1 AND id = $2"
            )
            .bind(world.tenant)
            .bind(pending.request_id)
            .fetch_one(&pool)
            .await?,
            "pending"
        );
        assert_eq!(
            status_of(&certificate_row(&pool, world.tenant, named).await),
            "issued"
        );
        assert_eq!(
            status_of(&certificate_row(&pool, world.tenant, original).await),
            "retired"
        );
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 0);
        // The named certificate went last: OpenBao never revoked it.
        assert_eq!(openbao_revocation_time(&pool, world.tenant, named).await, 0);
        let first_revocation = openbao_revocation_time(&pool, world.tenant, original).await;
        assert!(
            first_revocation > 0,
            "the predecessor was revoked in OpenBao"
        );
        let (serial, outcome, details) = sqlx::query_as::<_, (Option<String>, String, Value)>(
            "SELECT certificate_serial, outcome, details FROM audit \
             WHERE tenant_id = $1 AND action = 'certificate_revocation_failed'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        assert_eq!(serial.as_deref(), Some(named_serial.as_str()));
        assert_eq!(outcome, "openbao_failed");
        assert_eq!(details["request_id"], json!(pending.request_id));
        assert_eq!(details["revocation_scope"], "key");
        assert_eq!(details["revoked_in_openbao"], json!([original_serial]));
        assert_eq!(details["failed_serial"], phantom_serial);
        assert_eq!(details["retryable"], true);
        // Final-fix review I-2: OpenBao revoked something, so the request is
        // retry-needed (a column, migration 0013) and lists the serial.
        assert_eq!(
            sqlx::query_as::<_, (bool, Vec<String>)>(
                "SELECT retry_needed, openbao_revoked_serials FROM requests WHERE id = $1"
            )
            .bind(pending.request_id)
            .fetch_one(&pool)
            .await?,
            (true, vec![original_serial.clone()])
        );
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);

        // The phantom expires past the margin: the retry converges.
        sqlx::query(
            "UPDATE certificates SET not_before = now() - interval '10 days', \
                    not_after = now() - interval '2 days' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(phantom)
        .execute(&pool)
        .await?;
        let done =
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?;
        assert_eq!(done.status, "issued");
        assert_eq!(
            done.revoked_serials,
            vec![
                named_serial.clone(),
                original_serial.clone(),
                phantom_serial.to_owned()
            ]
        );
        assert_eq!(
            done.skipped_openbao_serials,
            vec![phantom_serial.to_owned()]
        );
        for id in [named, original, phantom] {
            assert_eq!(
                status_of(&certificate_row(&pool, world.tenant, id).await),
                "revoked"
            );
        }
        assert!(openbao_revocation_time(&pool, world.tenant, named).await > 0);
        assert_eq!(
            openbao_revocation_time(&pool, world.tenant, original).await,
            first_revocation,
            "already revoked: OpenBao kept the first revocation"
        );
        let skipped = sqlx::query_scalar::<_, Value>(
            "SELECT details FROM audit WHERE tenant_id = $1 AND action = 'certificate_revoked' \
             AND certificate_serial = $2",
        )
        .bind(world.tenant)
        .bind(phantom_serial)
        .fetch_one(&pool)
        .await?;
        assert_eq!(skipped["openbao"], "skipped_expired");
        assert_eq!(revoked_key_count(&pool, world.tenant).await, 1);
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

fn weakened_policy(approval_mode: &str) -> certsvc::policy::ValidatedPolicy {
    let mut policy = certsvc::policy::ValidatedPolicy::defaults();
    policy.approval_mode = approval_mode.to_owned();
    policy
}

async fn audit_actions(pool: &PgPool, tenant: Uuid) -> Vec<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT action FROM audit WHERE tenant_id = $1 ORDER BY chain_seq",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Whole-service review C1: a single admin cannot weaken approval and then
/// act alone.  Weakening becomes a request a different approver decides;
/// strengthening applies at once; recovery always needs a second person;
/// a tenant without an approver can do neither.
#[tokio::test]
async fn weakening_policy_and_recovery_always_need_a_second_person() -> TestResult {
    use certsvc::policy::{self, PolicyDecision, PolicyRequestError, PolicyUpdate};
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let scope = world.scope();
        let mode = |pool: PgPool| async move {
            policy::load(&pool, scope).await.unwrap().unwrap().approval_mode
        };
        // approval_mode all -> off: filed, not applied.
        let PolicyUpdate::Pending { request_id, weakened } =
            policy::update(&pool, scope, &weakened_policy("off"), world.admin.id).await?
        else {
            panic!("weakening applied at once");
        };
        assert_eq!(weakened, vec!["approval_mode"]);
        assert_eq!(mode(pool.clone()).await, "all");
        // A second weakening change while one is pending is refused.
        let mut longer = weakened_policy("all");
        longer.recovery_validity_days = 1000;
        assert!(matches!(
            policy::update(&pool, scope, &longer, world.admin.id).await,
            Err(PolicyRequestError::PendingExists)
        ));
        // The admin cannot decide it, and the requester cannot approve.
        assert!(matches!(
            policy::decide_request(&pool, scope, world.admin.id, request_id, PolicyDecision::Approve, None).await,
            Err(PolicyRequestError::Forbidden)
        ));
        // Strengthening applies at once (shorter board validity) and makes
        // the pending request stale: the approver would not approve what
        // was shown.
        let mut stronger = weakened_policy("all");
        stronger.board_validity_days = 60;
        assert_eq!(
            policy::update(&pool, scope, &stronger, world.admin.id).await?,
            PolicyUpdate::Applied
        );
        assert!(matches!(
            policy::decide_request(&pool, scope, world.approver.id, request_id, PolicyDecision::Approve, None).await,
            Err(PolicyRequestError::Stale)
        ));
        assert!(matches!(
            policy::decide_request(&pool, scope, world.approver.id, request_id, PolicyDecision::Refuse, Some(" ")).await,
            Err(PolicyRequestError::InvalidInput)
        ));
        assert_eq!(
            policy::decide_request(&pool, scope, world.approver.id, request_id, PolicyDecision::Refuse, Some("stale")).await?,
            "refused"
        );
        // A fresh request, approved by the approver: applied.
        let mut off = weakened_policy("off");
        off.board_validity_days = 60;
        let PolicyUpdate::Pending { request_id, .. } =
            policy::update(&pool, scope, &off, world.admin.id).await?
        else {
            panic!("weakening applied at once");
        };
        assert_eq!(
            policy::decide_request(&pool, scope, world.approver.id, request_id, PolicyDecision::Approve, None).await?,
            "applied"
        );
        assert_eq!(mode(pool.clone()).await, "off");
        // Approval mode off still leaves recovery under two-person control.
        let recovery = submit(
            &pool,
            &client,
            &world,
            issue(&world, CertificateKind::Recovery, p256_csr("c1-recovery", "c1-recovery.invalid")),
        )
        .await?;
        assert_eq!(recovery.status, "pending");
        // The approver reads the policy, its requests and its history.
        let requests = policy::list_requests(&pool, scope).await?;
        assert_eq!(
            requests.iter().map(|request| request.status.as_str()).collect::<Vec<_>>(),
            ["applied", "refused"]
        );
        assert!(requests[0].changes.iter().any(|change| change.starts_with("approval_mode")));
        let history = policy::history(&pool, scope).await?;
        assert!(history.iter().any(|entry| entry.action == "policy_change_approved"));
        let actions = audit_actions(&pool, world.tenant).await;
        for action in [
            "policy_change_requested",
            "policy_updated",
            "policy_change_refused",
            "policy_change_approved",
        ] {
            assert!(actions.iter().any(|seen| seen == action), "{action} audited");
        }
        // Without an eligible approver: no weakening, no recovery.
        sqlx::query("UPDATE users SET state = 'disabled' WHERE tenant_id = $1 AND role = 'hospital_approver'")
            .bind(world.tenant)
            .execute(&pool)
            .await?;
        assert!(matches!(
            policy::update(&pool, scope, &weakened_policy("off"), world.admin.id).await,
            Err(PolicyRequestError::NoEligibleApprover)
        ));
        assert!(matches!(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Recovery, p256_csr("lonely", "lonely.invalid")),
            )
            .await,
            Err(issuance::IssuanceError::NoEligibleApprover)
        ));
        assert!(certsvc::audit::verify_chain(&pool, scope).await?);
        Ok(())
    })
    .await
}

/// Whole-service review I2: pending requests can be refused (approver) and
/// withdrawn (requester only), and expire; none of them ever executes.
#[tokio::test]
async fn requests_can_be_refused_withdrawn_and_expire() -> TestResult {
    use issuance::IssuanceError;
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let pending = |name: &'static str| {
            let pool = pool.clone();
            let client = client.clone();
            let input = issue(&world, CertificateKind::Workstation, p256_csr(name, "i2.invalid"));
            let actor = world.admin_actor();
            async move { issuance::submit_issue(&pool, &client, actor, input).await.unwrap().request_id }
        };
        let status = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT status FROM requests WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        // Refusal: approvers only, reason required, never executes.
        let refused = pending("refused").await;
        assert!(matches!(
            issuance::refuse(&pool, world.admin_actor(), refused, "no").await,
            Err(IssuanceError::Forbidden)
        ));
        assert!(matches!(
            issuance::refuse(&pool, world.approver_actor(), refused, "  ").await,
            Err(IssuanceError::InvalidInput)
        ));
        assert_eq!(
            issuance::refuse(&pool, world.approver_actor(), refused, "unknown key").await?.status,
            "refused"
        );
        assert_eq!(status(refused).await, "refused");
        assert!(matches!(
            issuance::approve(&pool, &client, world.approver_actor(), refused).await,
            Err(IssuanceError::Conflict)
        ));
        // Withdrawal: only the requester.
        let withdrawn = pending("withdrawn").await;
        let other_admin = insert_user(&pool, Some(world.tenant), "hospital_admin").await;
        assert!(matches!(
            issuance::withdraw(&pool, Actor::new(other_admin.id, world.tenant), withdrawn).await,
            Err(IssuanceError::Forbidden)
        ));
        assert!(matches!(
            issuance::withdraw(&pool, world.approver_actor(), withdrawn).await,
            Err(IssuanceError::Forbidden)
        ));
        issuance::withdraw(&pool, world.admin_actor(), withdrawn).await?;
        assert_eq!(status(withdrawn).await, "withdrawn");
        assert!(matches!(
            issuance::approve(&pool, &client, world.approver_actor(), withdrawn).await,
            Err(IssuanceError::Conflict)
        ));
        // Expiry at approval time and by the sweep.
        let stale = pending("stale").await;
        let swept = pending("swept").await;
        let backdate = format!(
            "UPDATE requests SET requested_at = now() - make_interval(days => {}) - interval '1 minute' \
             WHERE id = ANY($1)",
            issuance::PENDING_REQUEST_TTL_DAYS
        );
        sqlx::query(&backdate)
            .bind(vec![stale, swept])
            .execute(&pool)
            .await?;
        assert!(matches!(
            issuance::approve(&pool, &client, world.approver_actor(), stale).await,
            Err(IssuanceError::Expired)
        ));
        assert_eq!(status(stale).await, "expired");
        assert!(issuance::expire_stale_requests(&pool, 100).await? >= 1);
        assert_eq!(status(swept).await, "expired");
        assert!(matches!(
            issuance::approve(&pool, &client, world.approver_actor(), swept).await,
            Err(IssuanceError::Conflict)
        ));
        // Policy requests expire too.
        let certsvc::policy::PolicyUpdate::Pending { request_id, .. } =
            certsvc::policy::update(&pool, world.scope(), &weakened_policy("off"), world.admin.id)
                .await?
        else {
            panic!("weakening applied at once");
        };
        sqlx::query(&backdate.replace("UPDATE requests", "UPDATE policy_requests"))
            .bind(vec![request_id])
            .execute(&pool)
            .await?;
        assert_eq!(certsvc::policy::expire_stale_requests(&pool).await?, 1);
        // The database refuses a self-refusal outright.
        let own = pending("own").await;
        assert_eq!(
            sqlx::query(
                "UPDATE requests SET status = 'refused', decided_by = requested_by, \
                 refusal_reason = 'x' WHERE id = $1",
            )
            .bind(own)
            .execute(&pool)
            .await
            .unwrap_err()
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
            Some("23514")
        );
        // A request whose requester was deactivated is not executed.
        sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
            .bind(world.admin.id)
            .execute(&pool)
            .await?;
        assert!(matches!(
            issuance::approve(&pool, &client, world.approver_actor(), own).await,
            Err(IssuanceError::RequesterInactive)
        ));
        let actions = audit_actions(&pool, world.tenant).await;
        for action in ["request_refused", "request_withdrawn", "request_expired", "policy_change_expired"] {
            assert!(actions.iter().any(|seen| seen == action), "{action} audited");
        }
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

/// Whole-service review I1: the approver sees what they approve, in the
/// page and the JSON API: key fingerprint and algorithm, kind, group,
/// board, subject, and for recovery the certificate it replaces.
#[tokio::test]
async fn approver_sees_what_they_approve() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let first = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Recovery,
                p256_csr("i1-first", "i1.invalid"),
            ),
        )
        .await?;
        let first = issued(
            issuance::approve(&pool, &client, world.approver_actor(), first.request_id).await?,
        );
        let first_serial = certificate_row(&pool, world.tenant, first)
            .await
            .get::<String, _>("serial");
        let csr = p256_csr("i1-second", "i1.invalid");
        let spki = certsvc::csr::parse_and_verify(&csr)?
            .public_key_der()
            .to_vec();
        let fingerprint = Sha256::digest(&spki)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(&world, CertificateKind::Recovery, csr),
        )
        .await?;
        let board = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Board,
                rsa_csr(2048, "i1-board", "i1.invalid"),
            ),
        )
        .await?;
        let app = certsvc::app_with_openbao(pool.clone(), Environment::Test, client);
        let approver = login(&app, &world.approver).await;
        let api_root = format!("/portal/api/tenants/{}", world.tenant);
        let request = json_body(
            route(
                &app,
                "GET",
                &format!("{api_root}/requests/{}", pending.request_id),
                &approver,
                Body::empty(),
                "application/json",
            )
            .await,
        )
        .await;
        assert_eq!(request["public_key_sha256"], fingerprint.as_str());
        assert_eq!(request["key_algorithm"], "ECDSA P-256");
        assert_eq!(request["certificate_kind"], "recovery");
        assert_eq!(request["group_id"], world.group.to_string().as_str());
        assert!(request["subject"]
            .as_str()
            .unwrap()
            .starts_with("CN=recovery-"));
        assert!(request["replaces"]
            .as_str()
            .unwrap()
            .starts_with(&first_serial));
        let warning = request["warning"].as_str().unwrap();
        assert!(warning.contains("RECOVERY KEY CHANGE") && warning.contains(&first_serial));
        assert!(warning.contains(&fingerprint));
        assert!(request.get("public_key_der").is_none());
        let board_request = json_body(
            route(
                &app,
                "GET",
                &format!("{api_root}/requests/{}", board.request_id),
                &approver,
                Body::empty(),
                "application/json",
            )
            .await,
        )
        .await;
        assert_eq!(board_request["key_algorithm"], "RSA-2048");
        assert_eq!(board_request["board_id"], world.board.to_string().as_str());
        assert!(board_request["board_serial"].is_string());
        assert_eq!(board_request["warning"], "");
        let page = route(
            &app,
            "GET",
            &format!("/portal/tenants/{}/requests", world.tenant),
            &approver,
            Body::empty(),
            "text/html",
        )
        .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = String::from_utf8(to_bytes(page.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        assert!(html.contains(&fingerprint) && html.contains("RECOVERY KEY CHANGE"));
        assert!(html.contains("/refuse") && html.contains("age "));
        // The approver may read the policy page now (C1(c)).
        let policy = route(
            &app,
            "GET",
            &format!("/portal/tenants/{}/policy", world.tenant),
            &approver,
            Body::empty(),
            "text/html",
        )
        .await;
        assert_eq!(policy.status(), StatusCode::OK);
        Ok(())
    })
    .await
}

/// Security review of 57d3792f, finding 1: a revocation whose earlier
/// attempt failed part-way (a `certificate_revocation_failed` row names it;
/// OpenBao may already have revoked serials) is never refused, withdrawn or
/// expired: it stays pending, "retry needed", until a retry succeeds.
#[tokio::test]
async fn retry_needed_revocation_cannot_be_closed_without_executing() -> TestResult {
    use issuance::IssuanceError;
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("retry", "retry.invalid"),
            ),
        )
        .await?;
        let certificate = issued(
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?,
        );
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            certificate,
            "retired",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert_eq!(revocation.status, "pending");
        mark_diverged(&pool, revocation.request_id, &["abc123"]).await;
        assert!(matches!(
            issuance::refuse(
                &pool,
                world.approver_actor(),
                revocation.request_id,
                "give up"
            )
            .await,
            Err(IssuanceError::RetryNeeded)
        ));
        assert!(matches!(
            issuance::withdraw(&pool, world.admin_actor(), revocation.request_id).await,
            Err(IssuanceError::RetryNeeded)
        ));
        sqlx::query(&format!(
            "UPDATE requests SET requested_at = now() - make_interval(days => {}) \
             - interval '1 minute' WHERE id = $1",
            issuance::PENDING_REQUEST_TTL_DAYS
        ))
        .bind(revocation.request_id)
        .execute(&pool)
        .await?;
        issuance::expire_stale_requests(&pool, 100).await?;
        let status = sqlx::query_scalar::<_, String>("SELECT status FROM requests WHERE id = $1")
            .bind(revocation.request_id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            status, "pending",
            "a retry-needed revocation does not expire"
        );
        // Security review of 6d518694, finding 3: past its TTL it still
        // counts as pending, so it still blocks a renewal of its key (m3).
        assert!(matches!(
            issuance::request_renewal(&pool, &client, world.admin_actor(), certificate).await,
            Err(IssuanceError::RevocationPending)
        ));
        // The retry still executes.
        assert_eq!(
            issuance::approve(
                &pool,
                &client,
                world.approver_actor(),
                revocation.request_id
            )
            .await?
            .status,
            "issued"
        );
        Ok(())
    })
    .await
}

/// Security review of 57d3792f, finding 2: a KEY-scope revocation named on
/// a workstation also revokes a recovery certificate on the same key, so it
/// needs a second person even with approval mode "off".
#[tokio::test]
async fn key_scope_revocation_reaching_a_recovery_needs_approval() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "off").await;
        let csr = p256_csr("shared-recovery-key", "shared.invalid");
        let workstation = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Workstation, csr.clone()),
            )
            .await?,
        );
        let recovery = submit(
            &pool,
            &client,
            &world,
            issue(&world, CertificateKind::Recovery, csr),
        )
        .await?;
        let recovery = issued(
            issuance::approve(&pool, &client, world.approver_actor(), recovery.request_id).await?,
        );
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            workstation,
            "key compromised",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(
            revocation.status, "pending",
            "the recovery target needs approval"
        );
        assert_eq!(
            certificate_row(&pool, world.tenant, recovery)
                .await
                .get::<String, _>("status"),
            "issued"
        );
        // A key-scope revocation of a key that no recovery certificate
        // carries follows approval mode "off".
        let other = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Workstation,
                    p256_csr("plain", "plain.invalid"),
                ),
            )
            .await?,
        );
        assert_eq!(
            issuance::request_revocation(
                &pool,
                &client,
                world.admin_actor(),
                other,
                "retired",
                Some(RevocationScope::Key),
            )
            .await?
            .status,
            "issued"
        );
        let done = issuance::approve(
            &pool,
            &client,
            world.approver_actor(),
            revocation.request_id,
        )
        .await?;
        assert_eq!(done.revoked_serials.len(), 2);
        Ok(())
    })
    .await
}

/// Security review of 6d518694, finding 4: a retry-needed revocation whose
/// retry cannot succeed is closed by an approver other than the requester,
/// with a reason, as a distinct audited outcome naming what OpenBao revoked
/// and that certsvc was not reconciled.
#[tokio::test]
async fn retry_needed_revocation_can_be_abandoned_unreconciled() -> TestResult {
    use issuance::IssuanceError;
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("abandon", "abandon.invalid"),
            ),
        )
        .await?;
        let certificate = issued(
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?,
        );
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            certificate,
            "retired",
            Some(RevocationScope::Certificate),
        )
        .await?;
        // Not retry-needed yet: abandon is only for diverged requests.
        assert!(matches!(
            issuance::abandon(&pool, world.approver_actor(), revocation.request_id, "x").await,
            Err(IssuanceError::Conflict)
        ));
        mark_diverged(&pool, revocation.request_id, &["abc123"]).await;
        assert!(matches!(
            issuance::abandon(&pool, world.admin_actor(), revocation.request_id, "x").await,
            Err(IssuanceError::Forbidden)
        ));
        assert!(matches!(
            issuance::abandon(&pool, world.approver_actor(), revocation.request_id, " ").await,
            Err(IssuanceError::InvalidInput)
        ));
        assert_eq!(
            issuance::abandon(
                &pool,
                world.approver_actor(),
                revocation.request_id,
                "sibling unknown to OpenBao after restore"
            )
            .await?
            .status,
            "abandoned"
        );
        let (outcome, details) = sqlx::query_as::<_, (String, Value)>(
            "SELECT outcome, details FROM audit WHERE tenant_id = $1 \
             AND action = 'revocation_abandoned_unreconciled'",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        assert_eq!(outcome, "abandoned");
        assert_eq!(details["revoked_in_openbao"], json!(["abc123"]));
        assert_eq!(details["reconciled"], json!(false));
        assert!(matches!(
            issuance::approve(
                &pool,
                &client,
                world.approver_actor(),
                revocation.request_id
            )
            .await,
            Err(IssuanceError::Conflict)
        ));
        // No longer pending: the renewal gate is open again.
        assert_eq!(
            issuance::request_renewal(&pool, &client, world.admin_actor(), certificate)
                .await?
                .status,
            "pending"
        );
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

/// Marks a pending revocation as diverged the way
/// `RevocationFailure::finish` does (column, migration 0013).
async fn mark_diverged(pool: &PgPool, request_id: Uuid, serials: &[&str]) {
    sqlx::query(
        "UPDATE requests SET retry_needed = true, openbao_revoked_serials = $2 WHERE id = $1",
    )
    .bind(request_id)
    .bind(
        serials
            .iter()
            .map(|serial| (*serial).to_owned())
            .collect::<Vec<_>>(),
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Final-fix review I-2: a failure of the FIRST OpenBao call (nothing
/// revoked) leaves an ordinary pending request that can be refused; a
/// retry-needed revocation is not blocked by a deactivated requester and
/// converges when another request revoked its certificate meanwhile.
#[tokio::test]
async fn retry_needed_only_after_divergence_and_retry_converges() -> TestResult {
    use issuance::IssuanceError;
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let issue_one = |name: &'static str| {
            let pool = pool.clone();
            let client = client.clone();
            let input = issue(
                &world,
                CertificateKind::Workstation,
                p256_csr(name, "i2b.invalid"),
            );
            let admin = world.admin_actor();
            let approver = world.approver_actor();
            async move {
                let pending = issuance::submit_issue(&pool, &client, admin, input)
                    .await
                    .unwrap();
                issued(
                    issuance::approve(&pool, &client, approver, pending.request_id)
                        .await
                        .unwrap(),
                )
            }
        };
        // A certificate OpenBao does not know: the first (only) revoke call
        // fails with nothing revoked.
        let template = certificate_row(&pool, world.tenant, issue_one("template").await).await;
        let phantom = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO certificates \
             (id, tenant_id, group_id, serial, kind, certificate_der, public_key_der, \
              not_before, not_after, issuing_ca_id) \
             VALUES ($1, $2, $3, '7f0011223344556677', 'workstation', $4, $5, \
                     now() - interval '1 hour', now() + interval '30 days', $6)",
        )
        .bind(phantom)
        .bind(world.tenant)
        .bind(world.group)
        .bind(template.get::<Vec<u8>, _>("certificate_der"))
        .bind(p256_csr("phantom-key", "p.invalid"))
        .bind(template.get::<Uuid, _>("issuing_ca_id"))
        .execute(&pool)
        .await?;
        let first = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            phantom,
            "gone",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert!(
            issuance::approve(&pool, &client, world.approver_actor(), first.request_id)
                .await
                .is_err()
        );
        assert!(
            !sqlx::query_scalar::<_, bool>("SELECT retry_needed FROM requests WHERE id = $1")
                .bind(first.request_id)
                .fetch_one(&pool)
                .await?,
            "nothing diverged"
        );
        assert_eq!(
            issuance::refuse(
                &pool,
                world.approver_actor(),
                first.request_id,
                "OpenBao down"
            )
            .await?
            .status,
            "refused"
        );
        // A diverged revocation whose certificate another request revoked
        // meanwhile converges on retry, even after the requester left.
        let target = issue_one("converge").await;
        let diverged = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            target,
            "compromised",
            Some(RevocationScope::Certificate),
        )
        .await?;
        mark_diverged(&pool, diverged.request_id, &["0abc"]).await;
        let second_admin = insert_user(&pool, Some(world.tenant), "hospital_admin").await;
        let workaround = issuance::request_revocation(
            &pool,
            &client,
            Actor::new(second_admin.id, world.tenant),
            target,
            "workaround",
            Some(RevocationScope::Certificate),
        )
        .await?;
        issuance::approve(
            &pool,
            &client,
            world.approver_actor(),
            workaround.request_id,
        )
        .await?;
        sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
            .bind(world.admin.id)
            .execute(&pool)
            .await?;
        let done =
            issuance::approve(&pool, &client, world.approver_actor(), diverged.request_id).await?;
        assert_eq!(done.status, "issued", "the retry converged");
        // m5: a terminal row never changes status again.
        assert!(matches!(
            issuance::approve(&pool, &client, world.approver_actor(), diverged.request_id).await,
            Err(IssuanceError::Conflict)
        ));
        assert_eq!(
            sqlx::query("UPDATE requests SET status = 'pending' WHERE id = $1")
                .bind(diverged.request_id)
                .execute(&pool)
                .await
                .unwrap_err()
                .as_database_error()
                .and_then(|error| error.code())
                .as_deref(),
            Some("23514")
        );
        Ok(())
    })
    .await
}

/// Security review of the m2 fix: the board-activity check takes no row
/// lock, so deactivation serialises with issuance through the tenant policy
/// row.  (a) A deactivation waits while an issuance holds the policy row;
/// (b) racing an approval of a board issuance with a deactivation never
/// ends with a certificate issued AFTER the board was deactivated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn board_deactivation_serialises_with_issuance() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        // (a) Deterministic: hold the policy row like an issuance in flight.
        let mut holder = pool.begin().await?;
        sqlx::query("SELECT 1 FROM policies WHERE tenant_id = $1 FOR UPDATE")
            .bind(world.tenant)
            .execute(&mut *holder)
            .await?;
        let deactivate_pool = pool.clone();
        let admin = world.admin_actor();
        let board = world.board;
        let mut deactivation = tokio::spawn(async move {
            issuance::set_board_active(&deactivate_pool, admin, board, false).await
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(500), &mut deactivation)
                .await
                .is_err(),
            "deactivation must wait for the issuance holding the policy row"
        );
        holder.rollback().await?;
        deactivation.await??;
        issuance::set_board_active(&pool, world.admin_actor(), world.board, true).await?;

        // (b) The race itself, several rounds.
        for round in 0..4 {
            let pending = submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Board,
                    p256_csr("race", "race.invalid"),
                ),
            )
            .await?;
            let (approve_pool, approve_client) = (pool.clone(), client.clone());
            let approver = world.approver_actor();
            let approval = tokio::spawn(async move {
                issuance::approve(&approve_pool, &approve_client, approver, pending.request_id)
                    .await
            });
            let deactivate_pool = pool.clone();
            let deactivation = tokio::spawn(async move {
                issuance::set_board_active(&deactivate_pool, admin, board, false).await
            });
            let approved = approval.await?;
            deactivation.await??;
            if let Ok(outcome) = &approved {
                // Issued: it must precede the deactivation in the chain.
                let order = sqlx::query_as::<_, (String,)>(
                    "SELECT action FROM audit WHERE tenant_id = $1 \
                     AND action IN ('request_approved', 'board_deactivated') \
                     ORDER BY chain_seq DESC LIMIT 2",
                )
                .bind(world.tenant)
                .fetch_all(&pool)
                .await?;
                assert_eq!(
                    order.first().map(|row| row.0.as_str()),
                    Some("board_deactivated"),
                    "round {round}: issued after the deactivation"
                );
                // Retire it so the next round can issue again.
                sqlx::query("UPDATE certificates SET status = 'retired' WHERE id = $1")
                    .bind(outcome.certificate_id.unwrap())
                    .execute(&pool)
                    .await?;
            } else {
                assert!(
                    matches!(approved, Err(issuance::IssuanceError::BoardInactive)),
                    "round {round}: {approved:?}"
                );
            }
            issuance::set_board_active(&pool, world.admin_actor(), world.board, true).await?;
        }
        Ok(())
    })
    .await
}

/// Security review of 53c317e9, finding 2: a refusal racing the partial
/// failure path never ends with OpenBao having revoked a serial while the
/// request is refused or lost its retry-needed mark.  The approval rolls
/// back to a savepoint and marks the request while still holding the policy
/// and request rows, so the refusal either wins first (nothing executes)
/// or sees a retry-needed request and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuse_racing_a_partial_failure_never_loses_the_retry_mark() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        for round in 0..3 {
            let world = make_world(&pool, "revoke+recovery").await;
            let csr = p256_csr("race-board", "race.invalid");
            let original = issued(
                submit(
                    &pool,
                    &client,
                    &world,
                    issue(&world, CertificateKind::Board, csr),
                )
                .await?,
            );
            let named = issued(
                issuance::request_renewal(&pool, &client, world.admin_actor(), original).await?,
            );
            let original_serial = certificate_row(&pool, world.tenant, original)
                .await
                .get::<String, _>("serial");
            let named_row = certificate_row(&pool, world.tenant, named).await;
            // A sibling OpenBao does not know, ordered after the original
            // (largest uuid): the original is revoked, then the call fails.
            let phantom = Uuid::parse_str(&format!("ffffffff-ffff-4fff-bfff-fffffffffff{round}"))?;
            assert!(original < phantom);
            sqlx::query(
                "INSERT INTO certificates \
                 (id, tenant_id, group_id, serial, kind, certificate_der, public_key_der, \
                  not_before, not_after, issuing_ca_id) \
                 VALUES ($1, $2, $3, $4, 'workstation', $5, $6, now() - interval '1 hour', \
                         now() + interval '30 days', $7)",
            )
            .bind(phantom)
            .bind(world.tenant)
            .bind(world.group)
            .bind(format!("7f0011223344556677889{round}"))
            .bind(named_row.get::<Vec<u8>, _>("certificate_der"))
            .bind(named_row.get::<Vec<u8>, _>("public_key_der"))
            .bind(named_row.get::<Uuid, _>("issuing_ca_id"))
            .execute(&pool)
            .await?;
            let pending = issuance::request_revocation(
                &pool,
                &client,
                world.admin_actor(),
                named,
                "key compromised",
                Some(RevocationScope::Key),
            )
            .await?;
            let (approve_pool, approve_client) = (pool.clone(), client.clone());
            let approver = world.approver_actor();
            let approval = tokio::spawn(async move {
                issuance::approve(&approve_pool, &approve_client, approver, pending.request_id)
                    .await
            });
            let refuse_pool = pool.clone();
            let second = Actor::new(world.second_approver.id, world.tenant);
            let refusal = tokio::spawn(async move {
                issuance::refuse(&refuse_pool, second, pending.request_id, "racing").await
            });
            let (approved, refused) = (approval.await?, refusal.await?);
            assert!(
                approved.is_err(),
                "round {round}: the phantom makes it fail"
            );
            let (status, retry_needed, serials) = sqlx::query_as::<_, (String, bool, Vec<String>)>(
                "SELECT status, retry_needed, openbao_revoked_serials FROM requests WHERE id = $1",
            )
            .bind(pending.request_id)
            .fetch_one(&pool)
            .await?;
            if openbao_revocation_time(&pool, world.tenant, original).await > 0 {
                assert_eq!(status, "pending", "round {round}");
                assert!(retry_needed, "round {round}: the mark was lost");
                assert_eq!(serials, vec![original_serial.clone()], "round {round}");
                assert!(
                    matches!(refused, Err(issuance::IssuanceError::RetryNeeded)),
                    "round {round}: {refused:?}"
                );
            } else {
                assert_eq!(status, "refused", "round {round}");
                assert!(refused.is_ok(), "round {round}");
            }
        }
        Ok(())
    })
    .await
}

/// Review of the savepoint change: the retry-needed mark commits even when
/// the audit append fails (here a test trigger refuses every
/// `certificate_revocation_failed` row, in the held transaction and in the
/// pool fallback alike).
#[tokio::test]
async fn retry_mark_survives_a_failing_audit_append() -> TestResult {
    with_owner(|pool, owner| async move {
        let client = client();
        let world = make_world(&pool, "revoke+recovery").await;
        let csr = p256_csr("audit-fail-board", "audit-fail.invalid");
        let original = issued(
            submit(
                &pool,
                &client,
                &world,
                issue(&world, CertificateKind::Board, csr),
            )
            .await?,
        );
        let named =
            issued(issuance::request_renewal(&pool, &client, world.admin_actor(), original).await?);
        let original_serial = certificate_row(&pool, world.tenant, original)
            .await
            .get::<String, _>("serial");
        let named_row = certificate_row(&pool, world.tenant, named).await;
        let phantom = Uuid::parse_str("ffffffff-ffff-4fff-bfff-fffffffffffa")?;
        assert!(original < phantom);
        sqlx::query(
            "INSERT INTO certificates \
             (id, tenant_id, group_id, serial, kind, certificate_der, public_key_der, \
              not_before, not_after, issuing_ca_id) \
             VALUES ($1, $2, $3, '7f00112233445566778899', 'workstation', $4, $5, \
                     now() - interval '1 hour', now() + interval '30 days', $6)",
        )
        .bind(phantom)
        .bind(world.tenant)
        .bind(world.group)
        .bind(named_row.get::<Vec<u8>, _>("certificate_der"))
        .bind(named_row.get::<Vec<u8>, _>("public_key_der"))
        .bind(named_row.get::<Uuid, _>("issuing_ca_id"))
        .execute(&pool)
        .await?;
        let pending = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            named,
            "key compromised",
            Some(RevocationScope::Key),
        )
        .await?;
        sqlx::query(
            "CREATE FUNCTION test_refuse_failure_rows() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'audit append refused by test'; END $$",
        )
        .execute(&owner)
        .await?;
        sqlx::query(
            "CREATE TRIGGER test_refuse_failure_rows BEFORE INSERT ON audit FOR EACH ROW \
             WHEN (NEW.action = 'certificate_revocation_failed') \
             EXECUTE FUNCTION test_refuse_failure_rows()",
        )
        .execute(&owner)
        .await?;
        let failed =
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await;
        sqlx::query("DROP TRIGGER test_refuse_failure_rows ON audit")
            .execute(&owner)
            .await?;
        assert!(failed.is_err());
        assert!(openbao_revocation_time(&pool, world.tenant, original).await > 0);
        assert_eq!(
            sqlx::query_as::<_, (String, bool, Vec<String>)>(
                "SELECT status, retry_needed, openbao_revoked_serials FROM requests WHERE id = $1"
            )
            .bind(pending.request_id)
            .fetch_one(&pool)
            .await?,
            ("pending".to_owned(), true, vec![original_serial])
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit WHERE action = 'certificate_revocation_failed'"
            )
            .fetch_one(&pool)
            .await?,
            0,
            "the trigger refused the row: the mark committed without it"
        );
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

/// Final-fix3 review F-1: OpenBao revoked every serial and phase 2 applied,
/// then the `request_approved` append fails (a test trigger).  The request
/// must end pending and retry-needed with the serial, not silently back to
/// an ordinary pending request.  The pre-phase-1 `..._started` row exists.
#[tokio::test]
async fn failing_request_approved_append_is_a_divergence() -> TestResult {
    with_owner(|pool, owner| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("f1", "f1.invalid"),
            ),
        )
        .await?;
        let certificate = issued(
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?,
        );
        let serial = certificate_row(&pool, world.tenant, certificate)
            .await
            .get::<String, _>("serial");
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            certificate,
            "retired",
            Some(RevocationScope::Certificate),
        )
        .await?;
        sqlx::query(
            "CREATE FUNCTION test_refuse_approved_rows() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'audit append refused by test'; END $$",
        )
        .execute(&owner)
        .await?;
        sqlx::query(
            "CREATE TRIGGER test_refuse_approved_rows BEFORE INSERT ON audit FOR EACH ROW \
             WHEN (NEW.action = 'request_approved') EXECUTE FUNCTION test_refuse_approved_rows()",
        )
        .execute(&owner)
        .await?;
        let failed = issuance::approve(
            &pool,
            &client,
            world.approver_actor(),
            revocation.request_id,
        )
        .await;
        sqlx::query("DROP TRIGGER test_refuse_approved_rows ON audit")
            .execute(&owner)
            .await?;
        assert!(failed.is_err(), "{failed:?}");
        assert!(openbao_revocation_time(&pool, world.tenant, certificate).await > 0);
        assert_eq!(
            sqlx::query_as::<_, (String, bool, Vec<String>)>(
                "SELECT status, retry_needed, openbao_revoked_serials FROM requests WHERE id = $1"
            )
            .bind(revocation.request_id)
            .fetch_one(&pool)
            .await?,
            ("pending".to_owned(), true, vec![serial.clone()])
        );
        assert_eq!(
            status_of(&certificate_row(&pool, world.tenant, certificate).await),
            "issued"
        );
        for action in [
            "certificate_revocation_started",
            "certificate_revocation_failed",
        ] {
            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = $2"
                )
                .bind(world.tenant)
                .bind(action)
                .fetch_one(&pool)
                .await?,
                1,
                "{action}"
            );
        }
        // The retry converges once the append works again.
        assert_eq!(
            issuance::approve(
                &pool,
                &client,
                world.approver_actor(),
                revocation.request_id
            )
            .await?
            .status,
            "issued"
        );
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        Ok(())
    })
    .await
}

/// Merge-gate review I-1: the approval runs detached from the HTTP
/// connection.  The client drops the request (a disconnect) while the
/// revocation, after OpenBao revoked, waits for a bundle-group row the test
/// holds; once the row is released the revocation still completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_disconnect_does_not_cancel_a_revocation() -> TestResult {
    with_scratch(|pool| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let pending = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("i1", "i1.invalid"),
            ),
        )
        .await?;
        let certificate = issued(
            issuance::approve(&pool, &client, world.approver_actor(), pending.request_id).await?,
        );
        let revocation = issuance::request_revocation(
            &pool,
            &client,
            world.admin_actor(),
            certificate,
            "retired",
            Some(RevocationScope::Certificate),
        )
        .await?;
        let app = certsvc::app_with_openbao(pool.clone(), Environment::Test, client.clone());
        let approver = login(&app, &world.approver).await;
        // Stall phase 2 (after the OpenBao call) on the group row.
        let mut holder = pool.begin().await?;
        sqlx::query(
            "SELECT 1 FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2 FOR UPDATE",
        )
        .bind(world.tenant)
        .bind(world.group)
        .execute(&mut *holder)
        .await?;
        let body = json!({ "csrf_token": approver.csrf_token }).to_string();
        let path = format!(
            "/portal/api/tenants/{}/requests/{}/approve",
            world.tenant, revocation.request_id
        );
        let mut request = Box::pin(route(
            &app,
            "POST",
            &path,
            &approver,
            Body::from(body),
            "application/json",
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut request)
                .await
                .is_err(),
            "the approval waits on the held group row"
        );
        assert!(openbao_revocation_time(&pool, world.tenant, certificate).await > 0);
        drop(request); // the client disconnects
        holder.rollback().await?;
        let mut status = String::new();
        for _ in 0..100 {
            status = sqlx::query_scalar::<_, String>("SELECT status FROM requests WHERE id = $1")
                .bind(revocation.request_id)
                .fetch_one(&pool)
                .await?;
            if status == "issued" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(status, "issued", "the detached revocation completed");
        assert_eq!(
            status_of(&certificate_row(&pool, world.tenant, certificate).await),
            "revoked"
        );
        Ok(())
    })
    .await
}

/// Final review S-3: the eligibility pre-check counts only approvers
/// INDEPENDENT of the requester (`users::inviter_related`).  A single-root
/// tenant (every approver enrolled by the one admin) is refused up front
/// instead of filing requests nobody can approve; a second independent
/// approver makes the same filings acceptable.
#[tokio::test]
async fn eligibility_counts_only_independent_approvers() -> TestResult {
    use certsvc::policy::{self, PolicyRequestError, PolicyUpdate};
    with_owner(|pool, owner| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        let scope = world.scope();
        // Both approvers enrolled with invites the admin held.
        for approver in [world.approver.id, world.second_approver.id] {
            let invite: Uuid = sqlx::query_scalar(
                "INSERT INTO user_invites (user_id, token_hash, purpose, created_by, \
                     expires_at, used_at, accepted_at) \
                 VALUES ($1, $2, 'invite', $3, now(), now(), now()) RETURNING id",
            )
            .bind(approver)
            .bind(Sha256::digest(Uuid::new_v4().as_bytes()).to_vec())
            .bind(world.admin.id)
            .fetch_one(&owner)
            .await?;
            sqlx::query("UPDATE users SET enrolled_invite_id = $2 WHERE id = $1")
                .bind(approver)
                .bind(invite)
                .execute(&owner)
                .await?;
        }
        assert!(matches!(
            policy::update(&pool, scope, &weakened_policy("off"), world.admin.id).await,
            Err(PolicyRequestError::NoEligibleApprover)
        ));
        assert!(matches!(
            submit(
                &pool,
                &client,
                &world,
                issue(
                    &world,
                    CertificateKind::Recovery,
                    p256_csr("s3-alone", "s3-alone.invalid")
                ),
            )
            .await,
            Err(issuance::IssuanceError::NoEligibleApprover)
        ));
        let pending: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM requests WHERE tenant_id = $1) \
                  + (SELECT count(*) FROM policy_requests WHERE tenant_id = $1)",
        )
        .bind(world.tenant)
        .fetch_one(&pool)
        .await?;
        assert_eq!(pending, 0, "nothing filed");
        // A second, independent approver.
        insert_user(&pool, Some(world.tenant), "hospital_approver").await;
        assert!(matches!(
            policy::update(&pool, scope, &weakened_policy("off"), world.admin.id).await?,
            PolicyUpdate::Pending { .. }
        ));
        let recovery = submit(
            &pool,
            &client,
            &world,
            issue(
                &world,
                CertificateKind::Recovery,
                p256_csr("s3-pair", "s3-pair.invalid"),
            ),
        )
        .await?;
        assert_eq!(recovery.status, "pending");
        Ok(())
    })
    .await
}

/// Final review S-4: the actor is re-checked under the policy lock.  A
/// request that passed the first check, then waited for the lock while its
/// admin was disabled, is refused (`Forbidden`) and files nothing.
/// Deterministic: the test holds the lock and releases it only after the
/// submission is seen waiting on it and the disable committed.
#[tokio::test]
async fn actor_is_rechecked_under_the_policy_lock() -> TestResult {
    with_owner(|pool, owner| async move {
        let client = client();
        let world = make_world(&pool, "all").await;
        // A second admin, so the first may be disabled (last-admin rule).
        insert_user(&pool, Some(world.tenant), "hospital_admin").await;
        let mut holder = pool.begin().await?;
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await?;
        sqlx::query("SELECT 1 FROM policies WHERE tenant_id = $1 FOR UPDATE")
            .bind(world.tenant)
            .execute(&mut *holder)
            .await?;
        let submission = tokio::spawn({
            let (pool, client) = (pool.clone(), client.clone());
            let input = issue(
                &world,
                CertificateKind::Workstation,
                p256_csr("s4", "s4.invalid"),
            );
            let actor = world.admin_actor();
            async move { issuance::submit_issue(&pool, &client, actor, input).await }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid))",
            )
            .bind(holder_pid)
            .fetch_one(&owner)
            .await?;
            if waiting > 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "submission never waited on the lock"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
            .bind(world.admin.id)
            .execute(&owner)
            .await?;
        holder.commit().await?;
        let outcome = submission.await?;
        assert!(
            matches!(outcome, Err(issuance::IssuanceError::Forbidden)),
            "{outcome:?}"
        );
        let filed: i64 = sqlx::query_scalar("SELECT count(*) FROM requests WHERE tenant_id = $1")
            .bind(world.tenant)
            .fetch_one(&pool)
            .await?;
        assert_eq!(filed, 0);
        Ok(())
    })
    .await
}
