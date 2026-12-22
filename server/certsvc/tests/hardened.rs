//! Production gate "OpenBao hardening" (SOC 2 CC6.1/CC6.6/CC6.7, ISO 27001
//! A.5.17/A.8.24; UCF CR-008).
//!
//! Two parts:
//! - unit tests against an in-process OpenBao stub (`tests/support`) and the
//!   scratch database: the verify-only signer names what is missing, and
//!   issuer registration enforces the production names and audits;
//! - `#[ignore]` tests against the hardened stack that
//!   `scripts/test-hardened.sh` brings up (non-dev OpenBao, TLS 1.3 with a
//!   throwaway CA, raft, AppRole with token_ttl=60s, the policy from
//!   `deploy/openbao/certsvc-policy.hcl`).  The script runs them with
//!   `--ignored`; they need its `CERTSVC_HARDENED_*` variables.

mod common;
#[path = "support/stub_openbao.rs"]
mod stub;

use std::{
    env,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use certsvc::{
    config::Environment,
    issuance::{self, Actor, IssueInput, RevocationScope},
    model::{CertificateKind, TenantScope},
    openbao::{self, OpenBaoClient, OpenBaoError, RoleNames},
    openbao_auth::{refuse_root, Credential, TokenSource},
    signer::{BundleSigner, HybridVerifier, InitMode, OpenBaoBundleSigner, OpenBaoSignerConfig},
};
use common::{TestDb, TestResult};
use nxcert_bundle::SigVerify;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use serde_json::json;
use sqlx::{PgPool, Row};
use stub::Stub;
use uuid::Uuid;

const STATIC_TOKEN: &str = "static-token-test-only";

/// How long the computer slept, from the two clocks: `Instant` stands still
/// during a system sleep, the wall clock (which OpenBao's token TTLs follow)
/// does not.  Differences up to 5 s are clock corrections, not a sleep.
fn slept(awake: Duration, wall: Duration) -> Option<Duration> {
    wall.checked_sub(awake)
        .filter(|gap| *gap > Duration::from_secs(5))
}

#[test]
fn a_sleep_is_told_from_a_clock_correction() {
    let secs = Duration::from_secs;
    assert_eq!(slept(secs(46), secs(46)), None);
    assert_eq!(slept(secs(46), secs(49)), None);
    assert_eq!(slept(secs(46), secs(40)), None);
    assert_eq!(slept(secs(46), secs(525)), Some(secs(479)));
}

fn signer_config(address: String, credential: Credential) -> OpenBaoSignerConfig {
    OpenBaoSignerConfig {
        address,
        credential,
        ca_file: None,
        environment: Environment::Test,
        transit_mount: "transit".to_owned(),
        ed25519_key: "certsvc-bundle-ed25519".to_owned(),
        wrapping_key: "certsvc-bundle-seed-wrap".to_owned(),
        kv_mount: "certsvc-bundle".to_owned(),
        kv_path: "signer".to_owned(),
    }
}

async fn verify_only(config: OpenBaoSignerConfig) -> String {
    tokio::task::spawn_blocking(move || {
        OpenBaoBundleSigner::initialize(config, InitMode::VerifyOnly)
    })
    .await
    .unwrap()
    .expect_err("verify-only initialization must refuse")
    .to_string()
}

/// Ruling 1: the serving process never creates a mount or key.  A missing
/// object is a startup refusal that NAMES it (no token, no secret value),
/// and verify-only sends no write and no `sys/` request at all.
#[tokio::test]
async fn verify_only_names_missing_key() {
    let empty = Stub::start(|_| (404, r#"{"errors":[]}"#.to_owned()));
    let text = verify_only(signer_config(
        empty.url(),
        Credential::Static(STATIC_TOKEN.into()),
    ))
    .await;
    assert!(text.contains("certsvc-bundle-ed25519"), "{text}");
    assert!(text.contains("openbao-provision"), "{text}");
    assert!(!text.contains(STATIC_TOKEN), "{text}");

    // The Ed25519 key exists, the wrapped seed does not.
    let ed_public = base64_ed25519_public();
    let no_seed = Stub::start(move |request| match request.path.as_str() {
        "transit/keys/certsvc-bundle-ed25519" => (
            200,
            json!({"data": {"type": "ed25519", "keys": {"1": {"public_key": ed_public}}}})
                .to_string(),
        ),
        _ => (404, r#"{"errors":[]}"#.to_owned()),
    });
    let text = verify_only(signer_config(
        no_seed.url(),
        Credential::Static(STATIC_TOKEN.into()),
    ))
    .await;
    assert!(text.contains("certsvc-bundle/data/signer"), "{text}");
    assert!(!text.contains(STATIC_TOKEN), "{text}");

    // The key is there but of the wrong type: refused, still naming it.
    let wrong_type = Stub::start(|request| match request.path.as_str() {
        "transit/keys/certsvc-bundle-ed25519" => (
            200,
            json!({"data": {"type": "aes256-gcm96", "keys": {"1": 0}}}).to_string(),
        ),
        _ => (404, r#"{"errors":[]}"#.to_owned()),
    });
    let text = verify_only(signer_config(
        wrong_type.url(),
        Credential::Static(STATIC_TOKEN.into()),
    ))
    .await;
    assert!(text.contains("certsvc-bundle-ed25519"), "{text}");

    for stub in [&empty, &no_seed, &wrong_type] {
        for request in stub.requests() {
            assert_eq!(request.method, "GET", "verify-only wrote: {request:?}");
            assert!(!request.path.starts_with("sys/"), "{request:?}");
        }
    }
}

fn secret_id_file() -> PathBuf {
    let path = env::temp_dir().join(format!("certsvc-signer-secret-{}", Uuid::new_v4()));
    std::fs::write(&path, "secret-id-test-only").unwrap();
    path
}

fn login_ok() -> (u16, String) {
    (
        200,
        json!({"auth": {"client_token": "signer-token-test-only", "lease_duration": 60,
                        "renewable": true}})
        .to_string(),
    )
}

/// The blocking signer follows the client's 403 rule: JSON requests get one
/// re-login and one retry; the transit ENCRYPT (non-replayable reader that
/// carries the seed) gets none and stays fail-closed.
#[tokio::test]
async fn signer_relogs_in_once_on_403_but_never_retries_encrypt() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let credential = |path: PathBuf| Credential::AppRole {
        mount: "approle".into(),
        role_id: "role-id-test-only".into(),
        secret_id_file: path,
    };
    let ed_public = base64_ed25519_public();
    let first_key_read = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = first_key_read.clone();
    let verify = Stub::start(move |request| match request.path.as_str() {
        "auth/approle/login" => login_ok(),
        "transit/keys/certsvc-bundle-ed25519"
            if flag.swap(false, std::sync::atomic::Ordering::SeqCst) =>
        {
            (403, r#"{"errors":["permission denied"]}"#.to_owned())
        }
        "transit/keys/certsvc-bundle-ed25519" => (
            200,
            json!({"data": {"type": "ed25519", "keys": {"1": {"public_key": ed_public}}}})
                .to_string(),
        ),
        "certsvc-bundle/data/signer" => (
            200,
            json!({"data": {"data": {"ciphertext": "vault:v1:dGVzdC1vbmx5"}}}).to_string(),
        ),
        "transit/decrypt/certsvc-bundle-seed-wrap" => (
            200,
            json!({"data": {"plaintext": STANDARD.encode([9_u8; 32])}}).to_string(),
        ),
        _ => (404, r#"{"errors":[]}"#.to_owned()),
    });
    let config = signer_config(verify.url(), credential(secret_id_file()));
    tokio::task::spawn_blocking(move || {
        OpenBaoBundleSigner::initialize(config, InitMode::VerifyOnly)
    })
    .await
    .unwrap()
    .expect("one 403 is absorbed by a re-login");
    assert_eq!(verify.count("auth/approle/login"), 2);

    let provision = Stub::start(
        |request| match (request.method.as_str(), request.path.as_str()) {
            (_, "auth/approle/login") => login_ok(),
            ("GET", "sys/mounts") => (
                200,
                json!({"transit/": {}, "certsvc-bundle/": {}}).to_string(),
            ),
            ("GET", path) if path.starts_with("transit/keys/") => {
                (200, json!({"data": {"type": "ed25519"}}).to_string())
            }
            ("GET", "certsvc-bundle/data/signer") => (404, r#"{"errors":[]}"#.to_owned()),
            ("POST", "transit/encrypt/certsvc-bundle-seed-wrap") => {
                (403, r#"{"errors":["permission denied"]}"#.to_owned())
            }
            _ => (404, r#"{"errors":[]}"#.to_owned()),
        },
    );
    let config = signer_config(provision.url(), credential(secret_id_file()));
    let error = tokio::task::spawn_blocking(move || {
        OpenBaoBundleSigner::initialize(config, InitMode::Provision)
    })
    .await
    .unwrap()
    .expect_err("a refused encrypt fails closed");
    assert_eq!(error, certsvc::signer::SignerError::HttpStatus(403));
    assert_eq!(
        provision.count("transit/encrypt/certsvc-bundle-seed-wrap"),
        1
    );
    assert_eq!(provision.count("auth/approle/login"), 1);
}

/// Review fix round 1 (login stampede), blocking signer: eight threads
/// whose requests are refused with the same revoked token share one
/// re-login and all succeed.
#[tokio::test]
async fn signer_concurrent_403s_share_one_relogin() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let logins = Arc::new(AtomicUsize::new(0));
    let revoked = Arc::new(AtomicBool::new(false));
    let (issued, refusing) = (logins.clone(), revoked.clone());
    let ed_public = base64_ed25519_public();
    let stub = Stub::start(move |request| {
        if request.path == "auth/approle/login" {
            let n = issued.fetch_add(1, Ordering::SeqCst) + 1;
            return (
                200,
                json!({"auth": {"client_token": format!("signer-{n}-test-only"),
                                "lease_duration": 60, "renewable": true}})
                .to_string(),
            );
        }
        if refusing.load(Ordering::SeqCst) && request.token.as_deref() == Some("signer-1-test-only")
        {
            return (403, r#"{"errors":["permission denied"]}"#.to_owned());
        }
        match request.path.as_str() {
            "transit/keys/certsvc-bundle-ed25519" => (
                200,
                json!({"data": {"type": "ed25519", "keys": {"1": {"public_key": ed_public}}}})
                    .to_string(),
            ),
            "certsvc-bundle/data/signer" => (
                200,
                json!({"data": {"data": {"ciphertext": "vault:v1:dGVzdC1vbmx5"}}}).to_string(),
            ),
            "transit/decrypt/certsvc-bundle-seed-wrap" => (
                200,
                json!({"data": {"plaintext": STANDARD.encode([9_u8; 32])}}).to_string(),
            ),
            _ => (404, r#"{"errors":[]}"#.to_owned()),
        }
    });
    let config = signer_config(
        stub.url(),
        Credential::AppRole {
            mount: "approle".into(),
            role_id: "role-id-test-only".into(),
            secret_id_file: secret_id_file(),
        },
    );
    let signer = Arc::new(
        tokio::task::spawn_blocking(move || {
            OpenBaoBundleSigner::initialize(config, InitMode::VerifyOnly)
        })
        .await
        .unwrap()
        .unwrap(),
    );
    assert_eq!(logins.load(Ordering::SeqCst), 1);
    revoked.store(true, Ordering::SeqCst);
    let threads = (0..8)
        .map(|_| {
            let signer = signer.clone();
            std::thread::spawn(move || signer.public_keys())
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    assert_eq!(logins.load(Ordering::SeqCst), 2, "{:?}", stub.requests());
}

fn base64_ed25519_public() -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode([7_u8; 32])
}

fn ca_certificate(common_name: &str) -> (rcgen::Certificate, KeyPair) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, common_name);
    params.distinguished_name = name;
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let certificate = params.self_signed(&key).unwrap();
    (certificate, key)
}

async fn insert_tenant(pool: &PgPool, tenant: Uuid) {
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("hardened-{}", tenant.simple()))
        .bind("Hardened Test Hospital")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO policies \
         (tenant_id, board_quota, workstation_quota, approval_mode) VALUES ($1, 32, 32, 'off')",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
}

/// Ruling 2: in prod, issuers follow the existing names (`pki-shared` or
/// `pki-tenant/<uuid>` (nested: the tenant id is a whole ACL segment), roles `t<tenant>-{board,workstation,recovery}`), so
/// the static serving policy covers them; dev/test keep free names.
#[tokio::test]
async fn issuer_register_enforces_prod_names() -> TestResult {
    let db = TestDb::new().await;
    let pool = db.pool.clone();
    let result = async {
        let tenant = Uuid::new_v4();
        insert_tenant(&pool, tenant).await;
        let (ca, _) = ca_certificate("hardened names test-only CA");
        let ca_der = ca.der().to_vec();
        let production =
            OpenBaoClient::new("https://openbao.invalid", STATIC_TOKEN, Environment::Prod)?;
        let standard = || {
            RoleNames::new(
                format!("t{}-board", tenant.simple()),
                format!("t{}-workstation", tenant.simple()),
                format!("t{}-recovery", tenant.simple()),
            )
        };
        let sub_ca_mount = format!("pki-tenant/{}", tenant.simple());
        let other_tenant_mount = format!("pki-tenant/{}", Uuid::new_v4().simple());
        // The old flat shape (no ACL `+` can match it) and malformed nests.
        let flat_mount = format!("pki-tenant-{}", tenant.simple());
        let deep_mount = format!("pki-tenant/{}/x", tenant.simple());
        let refused = [
            ("shared", "pki-other", standard()),
            ("shared", sub_ca_mount.as_str(), standard()),
            ("sub-ca", "pki-shared", standard()),
            ("sub-ca", other_tenant_mount.as_str(), standard()),
            ("sub-ca", flat_mount.as_str(), standard()),
            ("sub-ca", deep_mount.as_str(), standard()),
            ("sub-ca", "pki-tenant/ABC", standard()),
            (
                "shared",
                "pki-shared",
                RoleNames::new(
                    "custom-board".into(),
                    format!("t{}-workstation", tenant.simple()),
                    format!("t{}-recovery", tenant.simple()),
                ),
            ),
            (
                "shared",
                "pki-shared",
                RoleNames::new(
                    format!("t{}-board", Uuid::new_v4().simple()),
                    format!("t{}-workstation", tenant.simple()),
                    format!("t{}-recovery", tenant.simple()),
                ),
            ),
        ];
        for (selection, mount, roles) in refused {
            assert_eq!(
                openbao::register_external_issuer(
                    &pool,
                    &production,
                    TenantScope::new(tenant),
                    selection,
                    mount,
                    roles,
                    &ca_der,
                )
                .await,
                Err(OpenBaoError::Configuration),
                "{selection} {mount}"
            );
        }
        for (selection, mount) in [("shared", "pki-shared"), ("sub-ca", sub_ca_mount.as_str())] {
            openbao::register_external_issuer(
                &pool,
                &production,
                TenantScope::new(tenant),
                selection,
                mount,
                standard(),
                &ca_der,
            )
            .await?;
        }
        let development =
            OpenBaoClient::new("http://openbao:8200", STATIC_TOKEN, Environment::Dev)?;
        openbao::register_external_issuer(
            &pool,
            &development,
            TenantScope::new(tenant),
            "shared",
            "pki-lab",
            RoleNames::new("lab-board".into(), "lab-ws".into(), "lab-recovery".into()),
            &ca_der,
        )
        .await?;
        // Only the one nested sub-CA shape may contain a `/`, in dev too.
        for (mount, roles) in [
            (
                "pki-lab/x",
                RoleNames::new("lab-board".into(), "lab-ws".into(), "lab-recovery".into()),
            ),
            (
                "pki-lab",
                RoleNames::new("lab/board".into(), "lab-ws".into(), "lab-recovery".into()),
            ),
        ] {
            assert_eq!(
                openbao::register_external_issuer(
                    &pool,
                    &development,
                    TenantScope::new(tenant),
                    "shared",
                    mount,
                    roles,
                    &ca_der,
                )
                .await,
                Err(OpenBaoError::Configuration),
                "{mount}"
            );
        }
        // The database CHECK (migration 0018) admits the nested shape only.
        let refused =
            sqlx::query("UPDATE issuing_cas SET mount = 'pki-lab/x' WHERE tenant_id = $1")
                .bind(tenant)
                .execute(&pool)
                .await;
        let refused = refused.expect_err("the mount CHECK must refuse other slashes");
        assert!(
            refused.to_string().contains("issuing_cas_mount_check"),
            "{refused}"
        );
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    db.close().await?;
    result
}

/// `certsvc issuer register` (`openbao::register_issuer`): reads the CA the
/// administrator created in OpenBao (nothing is created there), stores the
/// standard names and writes `issuer_registered` on the tenant chain and
/// the system chain, also when it replaces an existing issuer.
#[tokio::test]
async fn issuer_register_reads_ca_and_audits() -> TestResult {
    let db = TestDb::new().await;
    let pool = db.pool.clone();
    let result = async {
        let tenant = Uuid::new_v4();
        insert_tenant(&pool, tenant).await;
        let (ca, _) = ca_certificate("hardened register test-only CA");
        let pem = ca.pem();
        let ca_der = ca.der().to_vec();
        let sub_ca_path = format!("pki-tenant/{}/ca/pem", tenant.simple());
        let stub = Stub::start(move |request| {
            if request.method == "GET"
                && (request.path == "pki-shared/ca/pem" || request.path == sub_ca_path)
            {
                (200, pem.clone())
            } else {
                (404, r#"{"errors":[]}"#.to_owned())
            }
        });
        let client = OpenBaoClient::new(&stub.url(), STATIC_TOKEN, Environment::Test)?;
        let scope = TenantScope::new(tenant);
        let first = openbao::register_issuer(&pool, &client, scope, "shared", "cli").await?;
        assert!(!first.replaced);
        let again = openbao::register_issuer(&pool, &client, scope, "shared", "cli").await?;
        assert_eq!(again.id, first.id);
        assert!(again.replaced);
        let sub = openbao::register_issuer(&pool, &client, scope, "sub-ca", "cli").await?;
        assert_eq!(sub.mount, format!("pki-tenant/{}", tenant.simple()));
        let row = sqlx::query(
            "SELECT mount, role_board, role_workstation, role_recovery, certificate_der, \
             externally_provisioned FROM issuing_cas WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(first.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("mount"), "pki-shared");
        assert_eq!(
            row.get::<String, _>("role_board"),
            format!("t{}-board", tenant.simple())
        );
        assert_eq!(row.get::<Vec<u8>, _>("certificate_der"), ca_der);
        assert!(row.get::<bool, _>("externally_provisioned"));
        let audit = sqlx::query(
            "SELECT actor, outcome, details FROM audit \
             WHERE tenant_id = $1 AND action = 'issuer_registered' ORDER BY chain_seq",
        )
        .bind(tenant)
        .fetch_all(&pool)
        .await?;
        assert_eq!(audit.len(), 3);
        let details = audit
            .iter()
            .map(|row| row.get::<serde_json::Value, _>("details"))
            .collect::<Vec<_>>();
        assert_eq!(details[0]["replaced"], false);
        assert_eq!(details[1]["replaced"], true);
        assert_eq!(details[0]["mount"], "pki-shared");
        assert_eq!(details[0]["issuer_id"], first.id.to_string());
        assert_eq!(audit[0].get::<String, _>("actor"), "cli");
        let text = format!("{details:?}");
        assert!(
            !text.contains(STATIC_TOKEN) && !text.contains("BEGIN"),
            "{text}"
        );
        for request in stub.requests() {
            assert_eq!(
                request.method, "GET",
                "register created something: {request:?}"
            );
        }
        assert!(certsvc::audit::verify_chain(&pool, scope).await?);

        // Merge with gate I6: the same three registrations are on the system
        // chain too (an operator action), naming the tenant, written in the
        // same transaction as the tenant row, and that chain verifies.
        let system = sqlx::query(
            "SELECT actor, outcome, details FROM audit \
             WHERE tenant_id = $1 AND action = 'issuer_registered' \
             AND details->>'tenant_id' = $2 ORDER BY chain_seq",
        )
        .bind(certsvc::users::SYSTEM_TENANT)
        .bind(tenant.to_string())
        .fetch_all(&pool)
        .await?;
        assert_eq!(system.len(), 3);
        for (row, tenant_details) in system.iter().zip(&details) {
            let mut system_details = row.get::<serde_json::Value, _>("details");
            assert_eq!(system_details["tenant_id"], tenant.to_string());
            system_details
                .as_object_mut()
                .expect("details object")
                .remove("tenant_id");
            assert_eq!(&system_details, tenant_details);
            assert_eq!(row.get::<String, _>("actor"), "cli");
            assert_eq!(row.get::<String, _>("outcome"), "success");
        }
        assert!(certsvc::audit::verify_chain(&pool, certsvc::audit::SYSTEM_SCOPE).await?);

        // An unreadable or non-CA certificate registers nothing.
        let leaf = Stub::start(|_| (403, r#"{"errors":["permission denied"]}"#.to_owned()));
        let refusing = OpenBaoClient::new(&leaf.url(), STATIC_TOKEN, Environment::Test)?;
        let other = TenantScope::new(Uuid::new_v4());
        assert_eq!(
            openbao::register_issuer(&pool, &refusing, other, "shared", "cli")
                .await
                .unwrap_err(),
            OpenBaoError::HttpStatus(403)
        );
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    db.close().await?;
    result
}

// ---------------------------------------------------------------------------
// Hardened stack (scripts/test-hardened.sh).
// ---------------------------------------------------------------------------

struct Hardened {
    address: String,
    ca_file: PathBuf,
    role_id: String,
    secret_id_file: PathBuf,
    tenant: Uuid,
}

impl Hardened {
    fn from_env() -> Self {
        let get = |key: &str| {
            env::var(key).unwrap_or_else(|_| panic!("{key} (scripts/test-hardened.sh)"))
        };
        Self {
            address: get("CERTSVC_HARDENED_OPENBAO_ADDR"),
            ca_file: PathBuf::from(get("CERTSVC_HARDENED_OPENBAO_CA_FILE")),
            role_id: get("CERTSVC_HARDENED_ROLE_ID"),
            secret_id_file: PathBuf::from(get("CERTSVC_HARDENED_SECRET_ID_FILE")),
            tenant: get("CERTSVC_HARDENED_TENANT").parse().unwrap(),
        }
    }

    fn credential(&self) -> Credential {
        Credential::AppRole {
            mount: "approle".to_owned(),
            role_id: self.role_id.clone(),
            secret_id_file: self.secret_id_file.clone(),
        }
    }

    fn client(&self) -> OpenBaoClient {
        OpenBaoClient::with_credential(
            &self.address,
            self.credential(),
            Some(&self.ca_file),
            Environment::Prod,
        )
        .expect("hardened client")
    }

    fn signer(&self) -> OpenBaoSignerConfig {
        OpenBaoSignerConfig {
            ca_file: Some(self.ca_file.clone()),
            environment: Environment::Prod,
            ..signer_config(self.address.clone(), self.credential())
        }
    }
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
    .bind(certsvc::auth::hash_password("hardened-password-test-only").unwrap())
    .bind("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP")
    .execute(pool)
    .await
    .unwrap();
    id
}

fn workstation_csr(name: &str) -> Vec<u8> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, name);
    params.distinguished_name = distinguished;
    params.serialize_request(&key).unwrap().der().to_vec()
}

async fn sign_and_verify(signer: Arc<OpenBaoBundleSigner>) -> TestResult {
    let (signatures, public) = tokio::task::spawn_blocking(move || {
        let message = nxcert_bundle::bundle_message(
            nxcert_bundle::Version::V1,
            1,
            b"hardened test-only body",
        );
        Ok::<_, certsvc::signer::SignerError>((signer.sign(&message)?, signer.public_keys()?))
    })
    .await??;
    let message =
        nxcert_bundle::bundle_message(nxcert_bundle::Version::V1, 1, b"hardened test-only body");
    assert!(HybridVerifier.ed25519(&public.ed25519, &message, &signatures.ed25519));
    assert!(HybridVerifier.mldsa65(&public.mldsa65, &message, &signatures.mldsa65));
    Ok(())
}

/// Issue, renew, revoke and bundle signing through the AppRole token and
/// the least-privilege policy, before and after the 60 s token TTL ran out
/// (the next use logs in again; nothing fails over the expiry).
#[tokio::test]
#[ignore = "needs the hardened stack: scripts/test-hardened.sh"]
async fn hardened_issue_renew_revoke_and_sign_across_token_expiry() -> TestResult {
    let hardened = Hardened::from_env();
    let db = TestDb::new().await;
    let pool = db.pool.clone();
    let result = async {
        let tenant = hardened.tenant;
        let client = hardened.client();
        refuse_root(&client).await?;
        // The client's first AppRole login happened just now.
        let logged_in = Instant::now();
        let logged_in_wall = SystemTime::now();
        insert_tenant(&pool, tenant).await;
        let scope = TenantScope::new(tenant);
        let registered = openbao::register_issuer(&pool, &client, scope, "shared", "cli").await?;
        assert_eq!(registered.mount, "pki-shared");
        let admin = Actor::new(insert_user(&pool, tenant, "hospital_admin").await, tenant);
        let config = hardened.signer();
        let signer = Arc::new(
            tokio::task::spawn_blocking(move || {
                OpenBaoBundleSigner::initialize(config, InitMode::VerifyOnly)
            })
            .await??,
        );
        sign_and_verify(signer.clone()).await?;
        let first = issuance::submit_issue(
            &pool,
            &client,
            admin,
            IssueInput {
                certificate_kind: CertificateKind::Workstation,
                group_id: tenant,
                board_id: None,
                csr: workstation_csr("hardened-workstation"),
            },
        )
        .await?;
        assert_eq!(first.status, "issued", "{first:?}");

        // Review fix round 1: one real request between 2/3 of the TTL (40 s)
        // and the TTL, so the client RENEWS against the real server.  The
        // script then requires a successful `auth/token/renew-self` in the
        // OpenBao audit log: a wrong renew-self grant cannot hide behind
        // the re-login fallback.
        let renew_at = Duration::from_secs(46);
        let elapsed = logged_in.elapsed();
        assert!(
            elapsed < Duration::from_secs(38),
            "setup too slow: {elapsed:?}"
        );
        tokio::time::sleep(renew_at - elapsed).await;
        eprintln!("hardened: request at ~46 s of the 60 s token TTL (renew-self)");
        refuse_root(&client).await?;
        // A sleep in between expires the token on OpenBao's clock: certsvc
        // logs in again and the script would report a missing renewal
        // (2026-12-21: a Mac slept 8 minutes here).
        let wall = logged_in_wall.elapsed().unwrap_or_default();
        if let Some(gap) = slept(logged_in.elapsed(), wall) {
            panic!(
                "the computer slept for about {} s during this test, so the 60 s token \
                 expired before it could be renewed; keep it awake and run the test again",
                gap.as_secs()
            );
        }

        eprintln!("hardened: waiting 65 s for the 60 s AppRole token TTL to run out");
        tokio::time::sleep(Duration::from_secs(65)).await;

        let renewed =
            issuance::request_renewal(&pool, &client, admin, first.certificate_id.unwrap()).await?;
        assert_eq!(renewed.status, "issued", "{renewed:?}");
        let revoked = issuance::request_revocation(
            &pool,
            &client,
            admin,
            renewed.certificate_id.unwrap(),
            "hardened test-only revocation",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert_eq!(revoked.status, "issued", "{revoked:?}");
        let status: String =
            sqlx::query_scalar("SELECT status FROM certificates WHERE tenant_id = $1 AND id = $2")
                .bind(tenant)
                .bind(renewed.certificate_id.unwrap())
                .fetch_one(&pool)
                .await?;
        assert_eq!(status, "revoked");
        sign_and_verify(signer).await?;

        // Sub-CA leg (review fix round 1): the nested mount
        // `pki-tenant/<tenant>` the script created with an intermediate
        // signed by the shared CA; register, issue and revoke on it with
        // the serving AppRole token and the static policy.
        let sub = openbao::register_issuer(&pool, &client, scope, "sub-ca", "cli").await?;
        assert_eq!(sub.mount, format!("pki-tenant/{}", tenant.simple()));
        sqlx::query("UPDATE policies SET issuing_ca = 'sub-ca' WHERE tenant_id = $1")
            .bind(tenant)
            .execute(&pool)
            .await?;
        let on_sub = issuance::submit_issue(
            &pool,
            &client,
            admin,
            IssueInput {
                certificate_kind: CertificateKind::Workstation,
                group_id: tenant,
                board_id: None,
                csr: workstation_csr("hardened-sub-ca-workstation"),
            },
        )
        .await?;
        assert_eq!(on_sub.status, "issued", "{on_sub:?}");
        let issuer: Uuid = sqlx::query_scalar(
            "SELECT issuing_ca_id FROM certificates WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(on_sub.certificate_id.unwrap())
        .fetch_one(&pool)
        .await?;
        assert_eq!(issuer, sub.id, "issued by the sub-CA");
        let revoked_sub = issuance::request_revocation(
            &pool,
            &client,
            admin,
            on_sub.certificate_id.unwrap(),
            "hardened test-only sub-CA revocation",
            Some(RevocationScope::Certificate),
        )
        .await?;
        assert_eq!(revoked_sub.status, "issued", "{revoked_sub:?}");
        eprintln!("hardened: sub-CA issue and revoke ok on {}", sub.mount);
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    db.close().await?;
    result
}

async fn status_with(
    http: &reqwest::Client,
    hardened: &Hardened,
    token: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> u16 {
    let request = http
        .request(method, format!("{}/v1/{path}", hardened.address))
        .header("X-Vault-Token", token);
    let request = match body {
        Some(body) => request.json(&body),
        None => request,
    };
    request.send().await.unwrap().status().as_u16()
}

/// The serving token can do exactly what certsvc does and nothing more.
#[tokio::test]
#[ignore = "needs the hardened stack: scripts/test-hardened.sh"]
async fn hardened_policy_denies_everything_else() -> TestResult {
    let hardened = Hardened::from_env();
    let source = TokenSource::new(
        &hardened.address,
        hardened.credential(),
        Some(&hardened.ca_file),
        Environment::Prod,
    )?;
    let token = source.token().await?;
    let ca = std::fs::read(&hardened.ca_file)?;
    certsvc::tls::install_default();
    let http = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(&ca)?)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    use reqwest::Method;
    let denied = [
        (Method::GET, "sys/mounts".to_owned(), None),
        (
            Method::GET,
            "transit/export/signing-key/certsvc-bundle-ed25519".to_owned(),
            None,
        ),
        (
            Method::POST,
            "pki-other/sign/x".to_owned(),
            Some(json!({"csr": "x"})),
        ),
        (
            Method::PUT,
            "transit/keys/certsvc-bundle-ed25519/config".to_owned(),
            Some(json!({"exportable": true})),
        ),
        (
            Method::POST,
            "sys/policies/acl/x".to_owned(),
            Some(json!({"policy": "path \"*\" { capabilities = [\"sudo\"] }"})),
        ),
        // Serving never wraps a seed or writes the KV entry (ruling 1).
        (
            Method::POST,
            "transit/encrypt/certsvc-bundle-seed-wrap".to_owned(),
            Some(json!({"plaintext": "dGVzdC1vbmx5"})),
        ),
        (
            Method::POST,
            "certsvc-bundle/data/signer".to_owned(),
            Some(json!({"data": {"ciphertext": "vault:v1:test-only"}})),
        ),
        (
            Method::GET,
            "transit/keys/certsvc-bundle-seed-wrap".to_owned(),
            None,
        ),
        (
            Method::POST,
            "pki-shared/roles/x".to_owned(),
            Some(json!({"allow_any_name": true})),
        ),
        (
            Method::POST,
            "pki-shared/root/sign-intermediate".to_owned(),
            Some(json!({"csr": "x"})),
        ),
        (
            Method::POST,
            "auth/approle/role/certsvc/secret-id".to_owned(),
            Some(json!({})),
        ),
        // The nested sub-CA mount grants sign/revoke/ca only (fix round 1).
        (
            Method::POST,
            format!("pki-tenant/{}/roles/x", hardened.tenant.simple()),
            Some(json!({"allow_any_name": true})),
        ),
        (
            Method::POST,
            format!("pki-tenant/{}/config/urls", hardened.tenant.simple()),
            Some(json!({"issuing_certificates": ["https://example.invalid"]})),
        ),
    ];
    for (method, path, body) in denied {
        let status = status_with(&http, &hardened, &token, method.clone(), &path, body).await;
        eprintln!("hardened: negative {method} {path} -> {status}");
        assert_eq!(status, 403, "{method} {path}");
    }
    let lookup = http
        .get(format!("{}/v1/auth/token/lookup-self", hardened.address))
        .header("X-Vault-Token", &token)
        .send()
        .await?
        .json::<serde_json::Value>()
        .await?;
    assert_eq!(lookup["data"]["policies"], json!(["certsvc"]), "{lookup}");
    Ok(())
}

/// Production refuses plain http, and the CA file PINS the server CA: a
/// server certificate from any other CA (here: a fresh one) is refused.
#[tokio::test]
#[ignore = "needs the hardened stack: scripts/test-hardened.sh"]
async fn hardened_transport_refusals() -> TestResult {
    let hardened = Hardened::from_env();
    let plain = hardened.address.replacen("https://", "http://", 1);
    assert_eq!(
        OpenBaoClient::with_credential(
            &plain,
            hardened.credential(),
            Some(&hardened.ca_file),
            Environment::Prod
        )
        .unwrap_err(),
        OpenBaoError::Configuration
    );
    let (other, _) = ca_certificate("hardened unrelated test-only CA");
    let other_file = env::temp_dir().join(format!("certsvc-other-ca-{}.pem", Uuid::new_v4()));
    std::fs::write(&other_file, other.pem())?;
    let foreign = OpenBaoClient::with_credential(
        &hardened.address,
        hardened.credential(),
        Some(&other_file),
        Environment::Prod,
    )?;
    let refused = refuse_root(&foreign).await;
    std::fs::remove_file(&other_file)?;
    assert_eq!(refused, Err(OpenBaoError::Transport));
    // The pinned CA works with the same credential.
    refuse_root(&hardened.client()).await?;
    Ok(())
}
