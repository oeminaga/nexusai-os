mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    future::Future,
    sync::Arc,
};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use certsvc::{
    auth,
    board_api::BoardApi,
    bundles::{BundleBuilder, CeremonyRoot},
    config::Environment,
    model::{CertificateKind, Role, TenantScope},
    scheduler::Scheduler,
    signer::{
        BundleSigner, FileBundleSigner, HybridVerifier, OpenBaoBundleSigner, OpenBaoSignerConfig,
        SignerPublicKeys,
    },
};
use common::{Migrate, TestDb, TestResult};
use ed25519_dalek::{Signer as _, SigningKey as EdSigningKey, VerifyingKey as EdVerifyingKey};
use futures_util::future::join_all;
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Keypair as _, MlDsa65, Signature as MlSignature,
    SigningKey as MlSigningKey, VerifyingKey as MlVerifyingKey, B32,
};
use nxcert_bundle::{
    encode_signer, signer_message, verify, Kind, Pinned, RootKey, SigVerify, SignerFields, State,
};
use rand::{rngs::OsRng, RngCore};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SerialNumber, PKCS_ECDSA_P256_SHA256,
};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use tokio::{io::AsyncReadExt, io::AsyncWriteExt, net::TcpListener};
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
        ClientConfig, RootCertStore,
    },
    TlsConnector,
};
use totp_rs::{Algorithm, Secret, TOTP};
use tower::ServiceExt;
use uuid::Uuid;
use x509_parser::prelude::{FromDer, X509Certificate};

const PASSWORD: &str = "disposable-bundle-password";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";

/// Serving-login pool (`certsvc_serve`, tests/common) on a migrated database.
async fn with_scratch<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = TestResult>,
{
    TestDb::create(32, Migrate::All)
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
    TestDb::create(32, Migrate::All).await?.run(test).await
}

struct HybridKeys {
    ed: EdSigningKey,
    ml: MlSigningKey<MlDsa65>,
    ed_seed: [u8; 32],
    ml_seed: [u8; 32],
    public: SignerPublicKeys,
}

impl HybridKeys {
    fn generate() -> Self {
        let mut ed_seed = [0_u8; 32];
        let mut ml_seed = [0_u8; 32];
        OsRng.fill_bytes(&mut ed_seed);
        OsRng.fill_bytes(&mut ml_seed);
        let ed = EdSigningKey::from_bytes(&ed_seed);
        let ml = MlSigningKey::<MlDsa65>::from_seed(&B32::from(ml_seed));
        let encoded_ml = ml.verifying_key().encode();
        let mut mldsa65 = [0_u8; 1952];
        mldsa65.copy_from_slice(encoded_ml.as_slice());
        Self {
            public: SignerPublicKeys {
                ed25519: ed.verifying_key().to_bytes(),
                mldsa65,
            },
            ed,
            ml,
            ed_seed,
            ml_seed,
        }
    }

    fn sign(&self, message: &[u8]) -> ([u8; 64], [u8; 3309]) {
        let ed = self.ed.sign(message).to_bytes();
        let encoded = self
            .ml
            .expanded_key()
            .sign_deterministic(message, &[])
            .unwrap()
            .encode();
        let mut ml = [0_u8; 3309];
        ml.copy_from_slice(encoded.as_slice());
        (ed, ml)
    }

    fn root(&self) -> CeremonyRoot {
        CeremonyRoot {
            ed25519: self.public.ed25519,
            mldsa65: self.public.mldsa65,
        }
    }
}

struct IndependentVerifier;

impl SigVerify for IndependentVerifier {
    fn ed25519(&self, pk: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
        let Ok(pk) = EdVerifyingKey::from_bytes(pk) else {
            return false;
        };
        pk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(sig))
            .is_ok()
    }

    fn mldsa65(&self, pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool {
        let Ok(enc_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else {
            return false;
        };
        let Ok(enc_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else {
            return false;
        };
        let vk = MlVerifyingKey::<MlDsa65>::decode(enc_pk);
        let Some(signature) = MlSignature::<MlDsa65>::decode(enc_sig) else {
            return false;
        };
        vk.verify_with_context(msg, &[], &signature)
    }
}

struct Ceremony {
    root: HybridKeys,
    signer: HybridKeys,
}

impl Ceremony {
    fn new() -> Self {
        Self {
            root: HybridKeys::generate(),
            signer: HybridKeys::generate(),
        }
    }

    fn signer_certificate(&self, public: SignerPublicKeys, now: OffsetDateTime) -> Vec<u8> {
        let fields = SignerFields {
            key_id: 7,
            not_before: (now - Duration::days(1)).unix_timestamp() as u64,
            not_after: (now + Duration::days(90)).unix_timestamp() as u64,
            revokes_below: 2,
            ed25519_pk: public.ed25519,
            mldsa65_pk: public.mldsa65,
        };
        let (root_ed, root_ml) = self.root.sign(&signer_message(&fields));
        encode_signer(&fields, &root_ed, &root_ml)
    }

    fn file_builder(&self, pool: PgPool, now: OffsetDateTime) -> BundleBuilder {
        let signer = Arc::new(
            FileBundleSigner::from_seed_bytes(
                Environment::Test,
                self.signer.ed_seed,
                self.signer.ml_seed,
            )
            .unwrap(),
        );
        BundleBuilder::new(
            pool,
            signer,
            self.signer_certificate(self.signer.public, now),
            self.root.root(),
        )
        .unwrap()
    }

    fn verify(&self, tenant: Uuid, group: Uuid, built: &certsvc::bundles::BuiltBundle) {
        let verified = verify(
            &IndependentVerifier,
            &built.artifact,
            &RootKey {
                ed25519: &self.root.public.ed25519,
                mldsa65: &self.root.public.mldsa65,
            },
            &Pinned {
                tenant: *tenant.as_bytes(),
                group: *group.as_bytes(),
            },
            &State {
                seq: built.seq - 1,
                revokes_below: 2,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(built.issued_at),
        )
        .unwrap();
        assert_eq!(verified.parsed.body.seq, built.seq);
        assert_eq!(verified.next_state.revokes_below, 2);
    }
}

struct TestCa {
    id: Uuid,
    certificate: Certificate,
    key: KeyPair,
    der: Vec<u8>,
}

struct IssuedCert {
    id: Uuid,
    der: Vec<u8>,
    serial: String,
    certificate: Certificate,
    key: KeyPair,
}

struct World {
    tenant: Uuid,
    group: Uuid,
    ca: TestCa,
    recovery: IssuedCert,
}

fn certificate_params(
    tenant: Uuid,
    kind: CertificateKind,
    name: &str,
    now: OffsetDateTime,
) -> CertificateParams {
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, name);
    distinguished.push(DnType::OrganizationName, tenant.to_string());
    distinguished.push(DnType::OrganizationalUnitName, kind.as_str());
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name = distinguished;
    params.not_before = now - Duration::hours(1);
    params.not_after = now + Duration::days(60);
    if kind == CertificateKind::Board {
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    }
    params
}

fn make_ca(tenant: Uuid, now: OffsetDateTime) -> TestCa {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = certificate_params(tenant, CertificateKind::Board, "bundle-test-ca", now);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.extended_key_usages.clear();
    params.not_after = now + Duration::days(365);
    let certificate = params.self_signed(&key).unwrap();
    let der = certificate.der().to_vec();
    TestCa {
        id: Uuid::new_v4(),
        certificate,
        key,
        der,
    }
}

async fn insert_ca(pool: &PgPool, tenant: Uuid, ca: &TestCa) {
    let suffix = tenant.simple().to_string();
    sqlx::query(
        "INSERT INTO issuing_cas \
         (id, tenant_id, selection, mount, role_board, role_workstation, role_recovery, certificate_der) \
         VALUES ($1, $2, 'shared', $3, $4, $5, $6, $7)",
    )
    .bind(ca.id)
    .bind(tenant)
    .bind(format!("ca-{}", &suffix[..16]))
    .bind(format!("b-{}", &suffix[..16]))
    .bind(format!("w-{}", &suffix[..16]))
    .bind(format!("r-{}", &suffix[..16]))
    .bind(&ca.der)
    .execute(pool)
    .await
    .unwrap();
}

async fn insert_certificate(
    pool: &PgPool,
    tenant: Uuid,
    group: Uuid,
    ca: &TestCa,
    kind: CertificateKind,
    board_id: Option<Uuid>,
    serial_bytes: &[u8],
    name: &str,
    now: OffsetDateTime,
) -> IssuedCert {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = certificate_params(tenant, kind, name, now);
    params.serial_number = Some(SerialNumber::from_slice(serial_bytes));
    let certificate = params.signed_by(&key, &ca.certificate, &ca.key).unwrap();
    let der = certificate.der().to_vec();
    let (_, parsed) = X509Certificate::from_der(&der).unwrap();
    let serial = parsed.tbs_certificate.serial.to_str_radix(16);
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO certificates \
         (id, tenant_id, group_id, board_id, serial, kind, certificate_der, public_key_der, \
          not_before, not_after, issuing_ca_id, assigned_name) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(id)
    .bind(tenant)
    .bind(group)
    .bind(board_id)
    .bind(&serial)
    .bind(kind.as_str())
    .bind(&der)
    .bind([0x30_u8, 0x00])
    .bind(parsed.validity().not_before.to_datetime())
    .bind(parsed.validity().not_after.to_datetime())
    .bind(ca.id)
    .bind(name)
    .execute(pool)
    .await
    .unwrap();
    IssuedCert {
        id,
        der,
        serial,
        certificate,
        key,
    }
}

async fn make_world(pool: &PgPool, group: Uuid) -> World {
    let tenant = group;
    let now = OffsetDateTime::now_utc();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("bundle-{}", tenant.simple()))
        .bind("Bundle Test Hospital")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO policies (tenant_id, board_quota, workstation_quota) VALUES ($1, 100, 100)",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    let ca = make_ca(tenant, now);
    insert_ca(pool, tenant, &ca).await;
    let recovery = insert_certificate(
        pool,
        tenant,
        group,
        &ca,
        CertificateKind::Recovery,
        None,
        &[0x71],
        "recovery",
        now,
    )
    .await;
    World {
        tenant,
        group,
        ca,
        recovery,
    }
}

impl World {
    fn scope(&self) -> TenantScope {
        TenantScope::new(self.tenant)
    }

    async fn workstation(&self, pool: &PgPool, serial: u8, name: &str) -> IssuedCert {
        insert_certificate(
            pool,
            self.tenant,
            self.group,
            &self.ca,
            CertificateKind::Workstation,
            None,
            &[serial],
            name,
            OffsetDateTime::now_utc(),
        )
        .await
    }

    async fn board(&self, pool: &PgPool, serial: u8, stable: &str) -> (Uuid, IssuedCert) {
        let board_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(board_id)
        .bind(self.tenant)
        .bind(self.group)
        .bind(stable)
        .bind("Bundle API board")
        .execute(pool)
        .await
        .unwrap();
        let certificate = insert_certificate(
            pool,
            self.tenant,
            self.group,
            &self.ca,
            CertificateKind::Board,
            Some(board_id),
            &[serial],
            "board",
            OffsetDateTime::now_utc(),
        )
        .await;
        (board_id, certificate)
    }
}

#[tokio::test]
async fn built_bundle_passes_kernel_verify() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        world.workstation(&pool, 0x22, "workstation").await;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let builder = ceremony.file_builder(pool.clone(), now);
        let built = builder.build_at(world.scope(), group, now).await?;
        ceremony.verify(world.tenant, group, &built);
        assert_eq!(built.seq, 1);
        assert_eq!(built.not_after - built.issued_at, 90 * 86_400);
        let parsed = nxcert_bundle::parse(&built.artifact).unwrap();
        assert_eq!(parsed.body.recipients().count(), 2);
        assert_eq!(
            parsed
                .body
                .recipients()
                .filter(|recipient| recipient.kind == Kind::Recovery)
                .count(),
            1
        );
        assert_eq!(parsed.body.ca().count(), 1);
        assert_eq!(parsed.body.ca().next().unwrap(), world.ca.der);
        assert_eq!(builder.signer_fields().key_id, 7);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn seq_strictly_increasing_under_concurrent_builds() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let builder = ceremony.file_builder(pool.clone(), now);
        let builds = (0..8)
            .map(|_| {
                let builder = builder.clone();
                let scope = world.scope();
                tokio::spawn(async move { builder.build(scope, group).await })
            })
            .collect::<Vec<_>>();
        for build in join_all(builds).await {
            build??;
        }
        let sequences = sqlx::query_scalar::<_, i64>(
            "SELECT seq FROM bundles WHERE tenant_id = $1 AND group_id = $2 ORDER BY seq",
        )
        .bind(world.tenant)
        .bind(group)
        .fetch_all(&pool)
        .await?;
        assert_eq!(sequences, (1_i64..=8).collect::<Vec<_>>());

        sqlx::query(
            "UPDATE certificates SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(world.recovery.id)
        .bind(OffsetDateTime::now_utc() - Duration::seconds(1))
        .execute(&pool)
        .await?;
        assert!(builder.build(world.scope(), group).await.is_err());
        sqlx::query(
            "UPDATE certificates SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(world.recovery.id)
        .bind(OffsetDateTime::now_utc() + Duration::days(30))
        .execute(&pool)
        .await?;
        let recovered = builder.build(world.scope(), group).await?;
        assert_eq!(recovered.seq, 9);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn exactly_one_recovery_and_cap_16() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let builder = ceremony.file_builder(pool.clone(), now);
        for index in 0..15 {
            world
                .workstation(&pool, 0x10 + index, &format!("ws-{index}"))
                .await;
        }
        let full = builder.build_at(world.scope(), group, now).await?;
        assert_eq!(
            nxcert_bundle::parse(&full.artifact)
                .unwrap()
                .body
                .recipients()
                .count(),
            16
        );
        ceremony.verify(world.tenant, group, &full);

        world.workstation(&pool, 0x7f, "one-too-many").await;
        assert!(builder.build_at(world.scope(), group, now).await.is_err());
        sqlx::query("DELETE FROM certificates WHERE tenant_id = $1 AND serial = '7f'")
            .bind(world.tenant)
            .execute(&pool)
            .await?;
        sqlx::query(
            "UPDATE certificates SET status = 'retired' \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(world.recovery.id)
        .execute(&pool)
        .await?;
        assert!(builder.build_at(world.scope(), group, now).await.is_err());
        let replacement = insert_certificate(
            &pool,
            world.tenant,
            group,
            &world.ca,
            CertificateKind::Recovery,
            None,
            &[0x72],
            "replacement-recovery",
            now,
        )
        .await;
        let rebuilt = builder.build_at(world.scope(), group, now).await?;
        let parsed = nxcert_bundle::parse(&rebuilt.artifact).unwrap();
        let recoveries = parsed
            .body
            .recipients()
            .filter(|recipient| recipient.kind == Kind::Recovery)
            .collect::<Vec<_>>();
        assert_eq!(recoveries.len(), 1);
        assert_eq!(recoveries[0].der, replacement.der);
        assert!(parsed
            .body
            .recipients()
            .all(|recipient| recipient.der != world.recovery.der));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revoked_serials_included() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let workstation = world.workstation(&pool, 0x22, "revoked-workstation").await;
        let odd = insert_certificate(
            &pool,
            world.tenant,
            group,
            &world.ca,
            CertificateKind::Workstation,
            None,
            &[0x01, 0xaa],
            "odd-serial",
            OffsetDateTime::now_utc(),
        )
        .await;
        assert_eq!(odd.serial, "1aa");
        for id in [workstation.id, odd.id] {
            sqlx::query(
                "UPDATE certificates SET status = 'revoked', revoked_at = now() \
                 WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
            )
            .bind(world.tenant)
            .bind(group)
            .bind(id)
            .execute(&pool)
            .await?;
        }
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        ceremony.verify(world.tenant, group, &built);
        let parsed = nxcert_bundle::parse(&built.artifact).unwrap();
        let serials = parsed
            .body
            .revoked()
            .map(|serial| serial.to_vec())
            .collect::<BTreeSet<_>>();
        assert_eq!(serials, BTreeSet::from([vec![0x22], vec![0x01, 0xaa]]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn renewed_identity_keyed_to_correct_board() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let (_, old) = world.board(&pool, 0x41, "stable-board-a").await;
        let (_, other) = world.board(&pool, 0x42, "stable-board-b").await;
        sqlx::query(
            "UPDATE certificates SET status = 'retired' \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(old.id)
        .execute(&pool)
        .await?;
        let renewed = insert_certificate(
            &pool,
            world.tenant,
            group,
            &world.ca,
            CertificateKind::Board,
            sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT board_id FROM certificates WHERE tenant_id = $1 AND id = $2",
            )
            .bind(world.tenant)
            .bind(old.id)
            .fetch_one(&pool)
            .await?,
            &[0x43],
            "renewed-board",
            OffsetDateTime::now_utc(),
        )
        .await;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        ceremony.verify(world.tenant, group, &built);
        let parsed = nxcert_bundle::parse(&built.artifact).unwrap();
        let identities = parsed
            .body
            .identities()
            .map(|(serial, der)| (serial.to_owned(), der.to_vec()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(identities.len(), 2);
        assert_eq!(identities.get("stable-board-a"), Some(&renewed.der));
        assert_eq!(identities.get("stable-board-b"), Some(&other.der));
        assert_ne!(identities.get("stable-board-a"), Some(&other.der));
        Ok(())
    })
    .await
}

#[test]
fn file_backend_refused_outside_dev() {
    assert!(FileBundleSigner::from_seed_bytes(Environment::Prod, [1; 32], [2; 32]).is_err());
    assert!(FileBundleSigner::from_files(
        Environment::Prod,
        "/path/that/must/not/be/read",
        "/path/that/must/not/be/read"
    )
    .is_err());
    for environment in [Environment::Dev, Environment::Test] {
        let signer = FileBundleSigner::from_seed_bytes(environment, [1; 32], [2; 32]).unwrap();
        let message = nxcert_bundle::bundle_message(nxcert_bundle::Version::V1, 7, b"body");
        let signatures = signer.sign(&message).unwrap();
        let public = signer.public_keys().unwrap();
        assert!(HybridVerifier.ed25519(&public.ed25519, &message, &signatures.ed25519));
        assert!(HybridVerifier.mldsa65(&public.mldsa65, &message, &signatures.mldsa65));
    }
}

#[tokio::test]
async fn openbao_transit_signs_real_bundle_and_stores_only_wrapped_seed() -> TestResult {
    with_scratch(|pool| async move {
        let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
            .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
        let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
            .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
        let suffix = Uuid::new_v4().simple().to_string();
        let kv_mount = format!("kv-{}", &suffix[..16]);
        let kv_path = format!("bundle-signer-{}", &suffix[..16]);
        let config = OpenBaoSignerConfig {
            address: address.clone(),
            credential: certsvc::openbao_auth::Credential::Static(token.clone()),
            ca_file: None,
            environment: Environment::Test,
            transit_mount: "transit".to_owned(),
            ed25519_key: format!("ed-{}", &suffix[..16]),
            wrapping_key: format!("wrap-{}", &suffix[..16]),
            kv_mount: kv_mount.clone(),
            kv_path: kv_path.clone(),
        };
        let signer = tokio::task::spawn_blocking(move || {
            OpenBaoBundleSigner::initialize(config, certsvc::signer::InitMode::Provision)
        })
        .await??;
        let signer = Arc::new(signer);
        let public = {
            let signer = signer.clone();
            tokio::task::spawn_blocking(move || signer.public_keys()).await??
        };
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let certificate = ceremony.signer_certificate(public, now);
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let root = ceremony.root.root();
        let builder = tokio::task::spawn_blocking(move || {
            BundleBuilder::new(pool.clone(), signer, certificate, root)
        })
        .await??;
        let built = builder.build_at(world.scope(), group, now).await?;
        ceremony.verify(world.tenant, group, &built);

        let response = {
            certsvc::tls::install_default();
            reqwest::Client::new()
        }
        .get(format!("{address}/v1/{kv_mount}/data/{kv_path}"))
        .header("X-Vault-Token", &token)
        .send()
        .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let json: serde_json::Value = response.json().await?;
        let ciphertext = json["data"]["data"]["ciphertext"]
            .as_str()
            .expect("wrapped seed ciphertext")
            .to_owned();
        assert!(ciphertext.starts_with("vault:v"));
        assert!(!ciphertext.contains("plaintext"));
        assert!(!ciphertext.contains("seed"));
        assert!(json["data"]["data"].get("mldsa65").is_none());
        assert!(json["data"]["data"].get("private_key").is_none());
        Ok(())
    })
    .await
}

fn client_tls(
    server_root: &[u8],
    identity: Option<(&Certificate, &KeyPair, &TestCa)>,
) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(server_root.to_vec()))
        .unwrap();
    // The service's own provider (src/tls.rs), so the test client speaks what
    // the default build offers (2026-11-28 licence removal).
    let provider = certsvc::tls::provider();
    let builder = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots);
    match identity {
        Some((certificate, key, issuer)) => builder
            .with_client_auth_cert(
                vec![
                    CertificateDer::from(certificate.der().to_vec()),
                    CertificateDer::from(issuer.der.clone()),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .unwrap(),
        None => builder.with_no_client_auth(),
    }
}

struct HttpResponse {
    status: StatusCode,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn mtls_request(
    address: std::net::SocketAddr,
    configuration: ClientConfig,
    path: &str,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    mtls_send(address, configuration, "GET", path, b"").await
}

async fn mtls_send(
    address: std::net::SocketAddr,
    configuration: ClientConfig,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let connector = TlsConnector::from(Arc::new(configuration));
    let stream = tokio::net::TcpStream::connect(address).await?;
    let mut stream = connector
        .connect(ServerName::try_from("localhost")?.to_owned(), stream)
        .await?;
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
                 Content-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("incomplete HTTP response")?;
    let head = std::str::from_utf8(&response[..split])?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or("missing HTTP status")?
        .parse::<u16>()?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .collect::<BTreeMap<_, _>>();
    let mut body = response[split + 4..].to_vec();
    if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        let mut decoded = Vec::new();
        let mut remaining = body.as_slice();
        loop {
            let line_end = remaining
                .windows(2)
                .position(|window| window == b"\r\n")
                .ok_or("invalid chunk")?;
            let size = usize::from_str_radix(std::str::from_utf8(&remaining[..line_end])?, 16)?;
            remaining = &remaining[line_end + 2..];
            if size == 0 {
                break;
            }
            decoded.extend_from_slice(&remaining[..size]);
            remaining = &remaining[size + 2..];
        }
        body = decoded;
    }
    Ok(HttpResponse {
        status: StatusCode::from_u16(status)?,
        headers,
        body,
    })
}

fn server_identity(world: &World, now: OffsetDateTime) -> (Certificate, KeyPair) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    params.not_before = now - Duration::hours(1);
    params.not_after = now + Duration::days(30);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = params
        .signed_by(&key, &world.ca.certificate, &world.ca.key)
        .unwrap();
    (certificate, key)
}

async fn insert_expired_board(world: &World, pool: &PgPool, stable: &str) -> (Uuid, IssuedCert) {
    let now = OffsetDateTime::now_utc();
    let board_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(board_id)
    .bind(world.tenant)
    .bind(world.group)
    .bind(stable)
    .bind("Expired board")
    .execute(pool)
    .await
    .unwrap();
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = certificate_params(world.tenant, CertificateKind::Board, "expired-board", now);
    params.serial_number = Some(SerialNumber::from_slice(&[0x5e]));
    params.not_before = now - Duration::days(3);
    params.not_after = now - Duration::days(2);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let certificate = params
        .signed_by(&key, &world.ca.certificate, &world.ca.key)
        .unwrap();
    let der = certificate.der().to_vec();
    let (_, parsed) = X509Certificate::from_der(&der).unwrap();
    let serial = parsed.tbs_certificate.serial.to_str_radix(16);
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO certificates \
         (id, tenant_id, group_id, board_id, serial, kind, certificate_der, public_key_der, \
          not_before, not_after, issuing_ca_id, assigned_name) \
         VALUES ($1, $2, $3, $4, $5, 'board', $6, $7, $8, $9, $10, 'expired-board')",
    )
    .bind(id)
    .bind(world.tenant)
    .bind(world.group)
    .bind(board_id)
    .bind(&serial)
    .bind(&der)
    .bind([0x30_u8, 0x00])
    .bind(parsed.validity().not_before.to_datetime())
    .bind(parsed.validity().not_after.to_datetime())
    .bind(world.ca.id)
    .execute(pool)
    .await
    .unwrap();
    (
        board_id,
        IssuedCert {
            id,
            der,
            serial,
            certificate,
            key,
        },
    )
}

#[tokio::test]
async fn board_api_current_204_stale_bundle_other_tenant_refused_expired_identity_refused(
) -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let (_, identity) = world.board(&pool, 0x51, "mtls-board").await;
        let (_, revoked) = world.board(&pool, 0x52, "revoked-board").await;
        let (_, expired) = insert_expired_board(&world, &pool, "expired-board").await;
        let other_group = Uuid::new_v4();
        let other = make_world(&pool, other_group).await;
        let (_, other_identity) = other.board(&pool, 0x53, "other-board").await;
        sqlx::query(
            "UPDATE certificates SET status = 'revoked', revoked_at = now() \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(revoked.id)
        .execute(&pool)
        .await?;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        let (server_certificate, server_key) = server_identity(&world, now);
        let api = BoardApi::new(
            pool.clone(),
            server_certificate.pem().as_bytes(),
            server_key.serialize_pem().as_bytes(),
        )
        .await?
        .with_trust_ttl(TEST_TRUST_TTL);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(
            api.clone()
                .serve(listener, certsvc::shutdown::Shutdown::new()),
        );

        let current = mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&identity.certificate, &identity.key, &world.ca)),
            ),
            &format!("/v1/boards/self/bundle?after={}", built.seq),
        )
        .await?;
        assert_eq!(current.status, StatusCode::NO_CONTENT);
        assert_eq!(
            current.headers.get("cache-control").map(String::as_str),
            Some("no-store")
        );
        assert!(current.body.is_empty());

        let stale = mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&identity.certificate, &identity.key, &world.ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await?;
        assert_eq!(stale.status, StatusCode::OK);
        assert_eq!(stale.body, built.artifact);
        assert_eq!(
            stale.headers.get("content-type").map(String::as_str),
            Some("application/octet-stream")
        );
        assert_eq!(
            stale.headers.get("cache-control").map(String::as_str),
            Some("no-store")
        );
        assert_eq!(
            stale.headers.get("x-nxcb-seq").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            stale
                .headers
                .get("x-nxcb-not-after")
                .and_then(|value| value.parse::<u64>().ok()),
            Some(built.not_after)
        );
        for path in [
            "/v1/boards/self/bundle?after=2",
            "/v1/boards/self/bundle?after=nope",
            "/v1/boards/self/bundle?after=1&after=0",
        ] {
            let response = mtls_request(
                address,
                client_tls(
                    &world.ca.der,
                    Some((&identity.certificate, &identity.key, &world.ca)),
                ),
                path,
            )
            .await?;
            assert_eq!(response.status, StatusCode::BAD_REQUEST, "{path}");
        }

        let cross_tenant = mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&other_identity.certificate, &other_identity.key, &other.ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await?;
        assert_eq!(cross_tenant.status, StatusCode::NOT_FOUND);

        assert!(mtls_request(
            address,
            client_tls(&world.ca.der, None),
            "/v1/boards/self/bundle?after=0",
        )
        .await
        .is_err());
        assert!(mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&revoked.certificate, &revoked.key, &world.ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await
        .is_err());
        assert!(mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&expired.certificate, &expired.key, &world.ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await
        .is_err());
        let untrusted_ca = make_ca(world.tenant, now);
        let untrusted_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let untrusted_certificate =
            certificate_params(world.tenant, CertificateKind::Board, "untrusted-board", now)
                .signed_by(&untrusted_key, &untrusted_ca.certificate, &untrusted_ca.key)
                .unwrap();
        assert!(mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&untrusted_certificate, &untrusted_key, &untrusted_ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await
        .is_err());
        sqlx::query(
            "UPDATE certificates SET status = 'revoked', revoked_at = now() \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(identity.id)
        .execute(&pool)
        .await?;
        // Revoked while the listener runs: the per-request identity check
        // refuses it at once (403) while the handshake still runs on the
        // cached trust state (the long test TTL makes that deterministic);
        // the handshake gate follows at the next reload.
        let revoked_now = mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&identity.certificate, &identity.key, &world.ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await?;
        assert_eq!(revoked_now.status, StatusCode::FORBIDDEN);
        api.force_trust_reload().await;
        assert!(mtls_request(
            address,
            client_tls(
                &world.ca.der,
                Some((&identity.certificate, &identity.key, &world.ca)),
            ),
            "/v1/boards/self/bundle?after=0",
        )
        .await
        .is_err());
        server.abort();
        Ok(())
    })
    .await
}

async fn insert_user(pool: &PgPool, tenant: Option<Uuid>, role: Role, hash: &str) -> String {
    let id = Uuid::new_v4();
    let email = format!("{}-{id}@example.invalid", role.as_str());
    sqlx::query(
        "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tenant)
    .bind(&email)
    .bind(role.as_str())
    .bind(hash)
    .bind(TOTP_SECRET)
    .execute(pool)
    .await
    .unwrap();
    email
}

async fn login(pool: &PgPool, email: &str) -> String {
    let now = OffsetDateTime::now_utc();
    let secret = Secret::Encoded(TOTP_SECRET.to_owned()).to_bytes().unwrap();
    let totp = TOTP::new(Algorithm::SHA1, 6, 1, 30, secret).unwrap();
    let code = totp.generate(now.unix_timestamp() as u64);
    auth::login(
        pool,
        &auth::LoginRateLimiter::default(),
        email,
        PASSWORD,
        &code,
        now,
    )
    .await
    .unwrap()
    .token
}

async fn portal_get(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = token {
        builder = builder.header(header::COOKIE, format!("certsvc_session={token}"));
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn offline_download_is_admin_scoped_raw_and_never_rebuilds() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        let hash = auth::hash_password(PASSWORD).unwrap();
        let admin = insert_user(&pool, Some(world.tenant), Role::HospitalAdmin, &hash).await;
        let operator = insert_user(&pool, None, Role::Operator, &hash).await;
        let admin_token = login(&pool, &admin).await;
        let operator_token = login(&pool, &operator).await;
        let app = certsvc::app(pool.clone());
        let path = format!("/portal/tenants/{}/bundles/latest", world.tenant);
        let response = portal_get(&app, &path, Some(&admin_token)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert_eq!(response.headers().get("x-nxcb-seq").unwrap(), "1");
        assert_eq!(
            response.headers().get("x-nxcb-not-after").unwrap(),
            &built.not_after.to_string()
        );
        let body = to_bytes(response.into_body(), nxcert_bundle::MAX_FILE + 1).await?;
        assert_eq!(body.as_ref(), built.artifact);

        let forbidden = portal_get(&app, &path, Some(&operator_token)).await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let anonymous = portal_get(&app, &path, None).await;
        assert_eq!(anonymous.status(), StatusCode::SEE_OTHER);
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM bundles WHERE tenant_id = $1 AND group_id = $2",
        )
        .bind(world.tenant)
        .bind(group)
        .fetch_one(&pool)
        .await?;
        assert_eq!(count, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scheduler_retries_dirty_and_retains_last_valid_bundle() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let builder = ceremony.file_builder(pool.clone(), now);
        let good_group = Uuid::new_v4();
        let good = make_world(&pool, good_group).await;
        let first = builder.build_at(good.scope(), good_group, now).await?;
        let other_group = Uuid::new_v4();
        let other = make_world(&pool, other_group).await;
        for (tenant, group) in [(good.tenant, good_group), (other.tenant, other_group)] {
            let mut transaction = pool.begin().await?;
            certsvc::scheduler::enqueue_dirty(&mut transaction, tenant, group).await?;
            transaction.commit().await?;
        }
        sqlx::query(
            "UPDATE certificates SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(good.tenant)
        .bind(good_group)
        .bind(good.recovery.id)
        .bind(now - Duration::seconds(1))
        .execute(&pool)
        .await?;
        let scheduler = Scheduler::new(builder.clone());
        let report = scheduler.run_once(now + Duration::minutes(1)).await;
        assert_eq!(report.failed, 1);
        assert_eq!(report.succeeded, 1);
        let retained = certsvc::bundles::latest(&pool, good.scope(), good_group)
            .await?
            .expect("last valid bundle retained");
        assert_eq!(retained.artifact, first.artifact);
        assert_eq!(retained.seq, 1);
        assert!(sqlx::query_scalar::<_, bool>(
            "SELECT dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
        )
        .bind(good.tenant)
        .bind(good_group)
        .fetch_one(&pool)
        .await?);
        assert!(!sqlx::query_scalar::<_, bool>(
            "SELECT dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
        )
        .bind(other.tenant)
        .bind(other_group)
        .fetch_one(&pool)
        .await?);

        sqlx::query(
            "UPDATE certificates SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(good.tenant)
        .bind(good_group)
        .bind(good.recovery.id)
        .bind(now + Duration::days(30))
        .execute(&pool)
        .await?;
        let retry = scheduler.run_once(now + Duration::minutes(2)).await;
        assert_eq!(retry.failed, 0);
        assert_eq!(retry.succeeded, 1);
        assert_eq!(
            certsvc::bundles::latest(&pool, good.scope(), good_group)
                .await?
                .unwrap()
                .seq,
            2
        );

        sqlx::query("UPDATE bundles SET not_after = $3 WHERE tenant_id = $1 AND group_id = $2")
            .bind(other.tenant)
            .bind(other_group)
            .bind(now + Duration::hours(1))
            .execute(&pool)
            .await?;
        let refresh = scheduler.run_once(now + Duration::minutes(3)).await;
        assert_eq!(refresh.failed, 0);
        assert!(refresh.succeeded >= 1);
        assert_eq!(
            certsvc::bundles::latest(&pool, other.scope(), other_group)
                .await?
                .unwrap()
                .seq,
            2
        );

        let expiring = other.workstation(&pool, 0x61, "reminder").await;
        sqlx::query(
            "UPDATE certificates SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND id = $3",
        )
        .bind(other.tenant)
        .bind(other_group)
        .bind(expiring.id)
        .bind(now + Duration::days(1))
        .execute(&pool)
        .await?;
        let reminded = scheduler.run_once(now + Duration::minutes(4)).await;
        assert_eq!(reminded.reminders, 1);
        let deduplicated = scheduler.run_once(now + Duration::minutes(5)).await;
        assert_eq!(deduplicated.reminders, 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM renewal_reminders WHERE tenant_id = $1 AND certificate_id = $2",
            )
            .bind(other.tenant)
            .bind(expiring.id)
            .fetch_one(&pool)
            .await?,
            1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn shared_to_subca_transition_includes_every_live_issuer() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        world.workstation(&pool, 0x31, "shared-workstation").await;
        let now = OffsetDateTime::now_utc();
        let subca = make_ca(world.tenant, now);
        let suffix = world.tenant.simple().to_string();
        sqlx::query(
            "INSERT INTO issuing_cas \
             (id, tenant_id, selection, mount, role_board, role_workstation, role_recovery, certificate_der) \
             VALUES ($1, $2, 'sub-ca', $3, $4, $5, $6, $7)",
        )
        .bind(subca.id)
        .bind(world.tenant)
        .bind(format!("sub-{}", &suffix[..16]))
        .bind(format!("sub-b-{}", &suffix[..12]))
        .bind(format!("sub-w-{}", &suffix[..12]))
        .bind(format!("sub-r-{}", &suffix[..12]))
        .bind(&subca.der)
        .execute(&pool)
        .await?;
        insert_certificate(
            &pool,
            world.tenant,
            group,
            &subca,
            CertificateKind::Workstation,
            None,
            &[0x32],
            "subca-workstation",
            now,
        )
        .await;
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        ceremony.verify(world.tenant, group, &built);
        let issuers = nxcert_bundle::parse(&built.artifact)
            .unwrap()
            .body
            .ca()
            .map(ToOwned::to_owned)
            .collect::<BTreeSet<_>>();
        assert_eq!(issuers, BTreeSet::from([world.ca.der.clone(), subca.der.clone()]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn signer_backend_mismatch_and_untrusted_ceremony_fail_before_persistence() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let wrong_signer = HybridKeys::generate();
        let backend = Arc::new(
            FileBundleSigner::from_seed_bytes(
                Environment::Test,
                ceremony.signer.ed_seed,
                ceremony.signer.ml_seed,
            )
            .unwrap(),
        );
        let mismatched = ceremony.signer_certificate(wrong_signer.public, now);
        assert!(BundleBuilder::new(
            pool.clone(),
            backend.clone(),
            mismatched,
            ceremony.root.root(),
        )
        .is_err());

        let fields = SignerFields {
            key_id: 7,
            not_before: (now - Duration::days(1)).unix_timestamp() as u64,
            not_after: (now + Duration::days(90)).unix_timestamp() as u64,
            revokes_below: 2,
            ed25519_pk: ceremony.signer.public.ed25519,
            mldsa65_pk: ceremony.signer.public.mldsa65,
        };
        let other_root = HybridKeys::generate();
        let (root_ed, root_ml) = other_root.sign(&signer_message(&fields));
        let untrusted = encode_signer(&fields, &root_ed, &root_ml);
        let builder = BundleBuilder::new(pool.clone(), backend, untrusted, ceremony.root.root())?;
        assert!(matches!(
            builder.build_at(world.scope(), group, now).await,
            Err(certsvc::bundles::BundleError::Verification(
                nxcert_bundle::Refusal::SignerSig
            ))
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM bundles WHERE tenant_id = $1 AND group_id = $2",
            )
            .bind(world.tenant)
            .bind(group)
            .fetch_one(&pool)
            .await?,
            0
        );

        let long_fields = SignerFields {
            not_after: fields.not_before + 367 * 86_400,
            ..fields
        };
        let (root_ed, root_ml) = ceremony.root.sign(&signer_message(&long_fields));
        let over_cap = encode_signer(&long_fields, &root_ed, &root_ml);
        let signer = Arc::new(
            FileBundleSigner::from_seed_bytes(
                Environment::Test,
                ceremony.signer.ed_seed,
                ceremony.signer.ml_seed,
            )
            .unwrap(),
        );
        assert!(BundleBuilder::new(pool.clone(), signer, over_cap, ceremony.root.root()).is_err());
        Ok(())
    })
    .await
}

fn certificate_for_signer(
    ceremony: &Ceremony,
    signer: &HybridKeys,
    key_id: u32,
    not_before: u64,
    not_after: u64,
    revokes_below: u32,
) -> Vec<u8> {
    let fields = SignerFields {
        key_id,
        not_before,
        not_after,
        revokes_below,
        ed25519_pk: signer.public.ed25519,
        mldsa65_pk: signer.public.mldsa65,
    };
    let (root_ed, root_ml) = ceremony.root.sign(&signer_message(&fields));
    encode_signer(&fields, &root_ed, &root_ml)
}

fn builder_for_signer(
    ceremony: &Ceremony,
    pool: PgPool,
    signer: &HybridKeys,
    certificate: Vec<u8>,
) -> BundleBuilder {
    let backend = Arc::new(
        FileBundleSigner::from_seed_bytes(Environment::Test, signer.ed_seed, signer.ml_seed)
            .unwrap(),
    );
    BundleBuilder::new(pool, backend, certificate, ceremony.root.root()).unwrap()
}

fn verify_with_floor(
    ceremony: &Ceremony,
    tenant: Uuid,
    group: Uuid,
    built: &certsvc::bundles::BuiltBundle,
    revokes_below: u32,
) {
    verify(
        &IndependentVerifier,
        &built.artifact,
        &RootKey {
            ed25519: &ceremony.root.public.ed25519,
            mldsa65: &ceremony.root.public.mldsa65,
        },
        &Pinned {
            tenant: *tenant.as_bytes(),
            group: *group.as_bytes(),
        },
        &State {
            seq: built.seq - 1,
            revokes_below,
            min_version: nxcert_bundle::Version::V1,
        },
        Some(built.issued_at),
    )
    .unwrap();
}

#[tokio::test]
async fn bundle_not_after_is_capped_by_signer_validity() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let signer_expiry = (now + Duration::hours(1)).unix_timestamp() as u64;
        let certificate = certificate_for_signer(
            &ceremony,
            &ceremony.signer,
            7,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            signer_expiry,
            2,
        );
        let builder = builder_for_signer(&ceremony, pool.clone(), &ceremony.signer, certificate);
        let built = builder.build_at(world.scope(), group, now).await?;
        assert_eq!(built.not_after, signer_expiry);
        assert!(built.not_after - built.issued_at < 90 * 86_400);
        verify_with_floor(&ceremony, world.tenant, group, &built, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scheduler_rotates_signer_and_changed_certificate() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let certificate7 = certificate_for_signer(
            &ceremony,
            &ceremony.signer,
            7,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::hours(1)).unix_timestamp() as u64,
            2,
        );
        let builder7 = builder_for_signer(&ceremony, pool.clone(), &ceremony.signer, certificate7);
        let first = builder7.build_at(world.scope(), group, now).await?;
        assert_eq!(first.signer_key_id, 7);
        assert_eq!(
            verify(
                &IndependentVerifier,
                &first.artifact,
                &RootKey {
                    ed25519: &ceremony.root.public.ed25519,
                    mldsa65: &ceremony.root.public.mldsa65,
                },
                &Pinned {
                    tenant: *world.tenant.as_bytes(),
                    group: *group.as_bytes(),
                },
                &State {
                    seq: 0,
                    revokes_below: 2,
                    min_version: nxcert_bundle::Version::V1,
                },
                Some((now + Duration::hours(2)).unix_timestamp() as u64),
            )
            .unwrap_err(),
            nxcert_bundle::Refusal::SignerExpired
        );

        let signer8 = HybridKeys::generate();
        let certificate8 = certificate_for_signer(
            &ceremony,
            &signer8,
            8,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(90)).unix_timestamp() as u64,
            8,
        );
        let builder8 = builder_for_signer(&ceremony, pool.clone(), &signer8, certificate8.clone());
        let rotated = Scheduler::new(builder8)
            .run_once(now + Duration::hours(2))
            .await;
        assert_eq!(rotated.attempted, 1);
        assert_eq!(rotated.succeeded, 1);
        let second = certsvc::bundles::latest(&pool, world.scope(), group)
            .await?
            .unwrap();
        assert_eq!(second.seq, 2);
        assert_eq!(second.signer_key_id, 8);
        verify_with_floor(&ceremony, world.tenant, group, &second, 8);

        let changed8 = certificate_for_signer(
            &ceremony,
            &signer8,
            8,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(100)).unix_timestamp() as u64,
            8,
        );
        let builder8_changed = builder_for_signer(&ceremony, pool.clone(), &signer8, changed8);
        let scheduler8_changed = Scheduler::new(builder8_changed.clone());
        let changed = scheduler8_changed
            .run_once(now + Duration::hours(2) + Duration::minutes(1))
            .await;
        assert_eq!(changed.attempted, 1);
        assert_eq!(changed.succeeded, 1);
        let third = certsvc::bundles::latest(&pool, world.scope(), group)
            .await?
            .unwrap();
        assert_eq!(third.seq, 3);
        assert_eq!(third.signer_key_id, 8);
        verify_with_floor(&ceremony, world.tenant, group, &third, 8);
        let unchanged = scheduler8_changed
            .run_once(now + Duration::hours(2) + Duration::minutes(2))
            .await;
        assert_eq!(unchanged.attempted, 0);
        assert_eq!(
            certsvc::bundles::latest(&pool, world.scope(), group)
                .await?
                .unwrap()
                .seq,
            3
        );

        let signer9 = HybridKeys::generate();
        let certificate9 = certificate_for_signer(
            &ceremony,
            &signer9,
            9,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(110)).unix_timestamp() as u64,
            9,
        );
        let builder9 = builder_for_signer(&ceremony, pool.clone(), &signer9, certificate9);
        let revoked8 = Scheduler::new(builder9.clone())
            .run_once(now + Duration::hours(2) + Duration::minutes(2))
            .await;
        assert_eq!(revoked8.attempted, 1);
        assert_eq!(revoked8.succeeded, 1);
        let fourth = certsvc::bundles::latest(&pool, world.scope(), group)
            .await?
            .unwrap();
        assert_eq!(fourth.seq, 4);
        assert_eq!(fourth.signer_key_id, 9);
        verify_with_floor(&ceremony, world.tenant, group, &fourth, 9);
        assert_eq!(
            Scheduler::new(builder9)
                .run_once(now + Duration::hours(2) + Duration::minutes(3))
                .await
                .attempted,
            0
        );

        let expired_signer = HybridKeys::generate();
        let expired_certificate = certificate_for_signer(
            &ceremony,
            &expired_signer,
            10,
            (now - Duration::days(2)).unix_timestamp() as u64,
            (now - Duration::days(1)).unix_timestamp() as u64,
            10,
        );
        let expired_builder = builder_for_signer(
            &ceremony,
            pool.clone(),
            &expired_signer,
            expired_certificate,
        );
        let expired = Scheduler::new(expired_builder)
            .run_once(now + Duration::hours(2) + Duration::minutes(4))
            .await;
        assert_eq!(expired.attempted, 1);
        assert_eq!(expired.failed, 1);
        assert_eq!(
            certsvc::bundles::latest(&pool, world.scope(), group)
                .await?
                .unwrap()
                .artifact,
            fourth.artifact
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scheduler_does_not_loop_when_same_signer_cannot_extend_expiry() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let signer_expiry = (now + Duration::hours(1)).unix_timestamp() as u64;
        let certificate = certificate_for_signer(
            &ceremony,
            &ceremony.signer,
            7,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            signer_expiry,
            2,
        );
        let builder = builder_for_signer(&ceremony, pool.clone(), &ceremony.signer, certificate);
        let first = builder.build_at(world.scope(), group, now).await?;
        sqlx::query(
            "UPDATE bundles SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND seq = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(first.seq as i64)
        .bind(OffsetDateTime::from_unix_timestamp(signer_expiry as i64)?)
        .execute(&pool)
        .await?;
        let scheduler = Scheduler::new(builder);
        let report = scheduler.run_once(now + Duration::minutes(30)).await;
        assert_eq!(report.attempted, 0);
        assert_eq!(report.succeeded, 0);
        assert_eq!(
            certsvc::bundles::latest(&pool, world.scope(), group)
                .await?
                .unwrap()
                .seq,
            1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn migration_0004_backfills_preexisting_groups_history_and_quarantines_bad_serials(
) -> TestResult {
    with_owner(|_pool, pool| async move {
        let now = OffsetDateTime::now_utc();
        sqlx::query("DROP TABLE renewal_reminders, bundle_groups")
            .execute(&pool)
            .await?;
        sqlx::query("ALTER TABLE boards DROP CONSTRAINT boards_nxcb_serial_check")
            .execute(&pool)
            .await?;
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 4")
            .execute(&pool)
            .await?;
        let world = make_world(&pool, Uuid::new_v4()).await;
        let other = make_world(&pool, Uuid::new_v4()).await;
        let history_group = Uuid::new_v4();
        let board_only_group = Uuid::new_v4();
        let invalid_group = Uuid::new_v4();
        for (group, serial) in [
            (history_group, "history-board".to_owned()),
            (board_only_group, "board-only".to_owned()),
            (invalid_group, "x".repeat(33)),
        ] {
            sqlx::query(
                "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(Uuid::new_v4())
            .bind(world.tenant)
            .bind(group)
            .bind(serial)
            .bind("Upgrade fixture")
            .execute(&pool)
            .await?;
        }
        for seq in [7_i64, 12_i64] {
            sqlx::query(
                "INSERT INTO bundles \
                 (tenant_id, group_id, seq, issued_at, not_after, signer_key_id, artifact) \
                 VALUES ($1, $2, $3, $4, $5, 7, $6)",
            )
            .bind(world.tenant)
            .bind(history_group)
            .bind(seq)
            .bind(now - Duration::days(1))
            .bind(now + Duration::days(1))
            .bind([1_u8])
            .execute(&pool)
            .await?;
        }

        certsvc::db::migrate(&pool).await?;

        assert_eq!(
            group_state(&pool, world.tenant, world.group).await?,
            (1, true)
        );
        assert_eq!(
            group_state(&pool, other.tenant, other.group).await?,
            (1, true)
        );
        assert_eq!(
            group_state(&pool, world.tenant, history_group).await?,
            (13, false)
        );
        assert_eq!(
            group_state(&pool, world.tenant, board_only_group).await?,
            (1, true)
        );
        assert_eq!(
            group_state(&pool, world.tenant, invalid_group).await?,
            (1, true)
        );
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT is_active FROM boards WHERE tenant_id = $1 AND group_id = $2",
            )
            .bind(world.tenant)
            .bind(invalid_group)
            .fetch_one(&pool)
            .await?
        );
        let error = sqlx::query(
            "INSERT INTO boards (tenant_id, group_id, board_serial, display_name) \
             VALUES ($1, $2, $3, 'invalid')",
        )
        .bind(world.tenant)
        .bind(Uuid::new_v4())
        .bind("y".repeat(33))
        .execute(&pool)
        .await
        .expect_err("new overlong serials must be refused by the database");
        assert_eq!(
            error
                .as_database_error()
                .and_then(|error| error.code())
                .as_deref(),
            Some("23514")
        );
        insert_certificate(
            &pool,
            world.tenant,
            invalid_group,
            &world.ca,
            CertificateKind::Recovery,
            None,
            &[0x7e],
            "legacy-recovery",
            now,
        )
        .await;
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), invalid_group, now)
            .await?;
        ceremony.verify(world.tenant, invalid_group, &built);
        assert_eq!(
            nxcert_bundle::parse(&built.artifact)
                .unwrap()
                .body
                .identities()
                .count(),
            0
        );
        Ok(())
    })
    .await
}

async fn group_state(pool: &PgPool, tenant: Uuid, group: Uuid) -> Result<(i64, bool), sqlx::Error> {
    sqlx::query_as::<_, (i64, bool)>(
        "SELECT next_seq, dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
    )
    .bind(tenant)
    .bind(group)
    .fetch_one(pool)
    .await
}

#[tokio::test]
async fn board_enrollment_matches_nxcb_and_invalid_rows_cannot_poison_builds() -> TestResult {
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let hash = auth::hash_password(PASSWORD).unwrap();
        let email = insert_user(&pool, Some(world.tenant), Role::HospitalAdmin, &hash).await;
        let admin_id = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM users WHERE tenant_id = $1 AND email = $2",
        )
        .bind(world.tenant)
        .bind(&email)
        .fetch_one(&pool)
        .await?;
        let actor = certsvc::issuance::Actor::new(admin_id, world.tenant);
        let boundary = "a".repeat(32);
        let board_id =
            certsvc::issuance::enroll_board(&pool, actor, group, &boundary, "Boundary board")
                .await?;
        for invalid in [
            String::new(),
            "x".repeat(33),
            "bad\nserial".to_owned(),
            "é".to_owned(),
        ] {
            assert!(matches!(
                certsvc::issuance::enroll_board(&pool, actor, group, &invalid, "Invalid board")
                    .await,
                Err(certsvc::issuance::IssuanceError::InvalidInput)
            ));
        }
        let direct_error = sqlx::query(
            "INSERT INTO boards (tenant_id, group_id, board_serial, display_name) \
             VALUES ($1, $2, $3, 'invalid')",
        )
        .bind(world.tenant)
        .bind(group)
        .bind("z".repeat(33))
        .execute(&pool)
        .await
        .expect_err("direct SQL must enforce the NXCB serial contract");
        assert_eq!(
            direct_error
                .as_database_error()
                .and_then(|error| error.code())
                .as_deref(),
            Some("23514")
        );

        let now = OffsetDateTime::now_utc();
        let session_now = now;
        let secret = Secret::Encoded(TOTP_SECRET.to_owned()).to_bytes().unwrap();
        let totp = TOTP::new(Algorithm::SHA1, 6, 1, 30, secret).unwrap();
        let code = totp.generate(session_now.unix_timestamp() as u64);
        let session = auth::login(
            &pool,
            &auth::LoginRateLimiter::default(),
            &email,
            PASSWORD,
            &code,
            session_now,
        )
        .await
        .unwrap();
        let app = certsvc::app(pool.clone());
        let invalid_serial = "q".repeat(33);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/portal/api/tenants/{}/boards", world.tenant))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        header::COOKIE,
                        format!(
                            "certsvc_session={}; certsvc_csrf={}",
                            session.token, session.csrf_token
                        ),
                    )
                    .body(Body::from(
                        serde_json::json!({
                            "csrf_token": session.csrf_token,
                            "group_id": group,
                            "board_serial": invalid_serial,
                            "display_name": "Invalid API board"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let body = to_bytes(response.into_body(), 4096).await?;
        assert!(!String::from_utf8_lossy(&body).contains(&"q".repeat(33)));
        assert!(include_str!("../src/templates/boards.html").contains("maxlength=\"32\""));

        insert_certificate(
            &pool,
            world.tenant,
            group,
            &world.ca,
            CertificateKind::Board,
            Some(board_id),
            &[0x66],
            "boundary-board",
            now,
        )
        .await;
        let ceremony = Ceremony::new();
        let built = ceremony
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        ceremony.verify(world.tenant, group, &built);
        let identities = nxcert_bundle::parse(&built.artifact)
            .unwrap()
            .body
            .identities()
            .map(|(serial, der)| (serial.to_owned(), der.to_vec()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(identities.len(), 1);
        assert!(identities.contains_key(&boundary));
        Ok(())
    })
    .await
}

#[test]
fn ml_dsa_dependency_zeroizes_signing_and_expanded_keys() {
    fn assert_zeroize_on_drop<T: zeroize::ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<MlSigningKey<MlDsa65>>();
    assert_zeroize_on_drop::<ml_dsa::ExpandedSigningKey<MlDsa65>>();
}

// R2-1 (re-review 2026-11-26): permanently failing dirty groups in other
// tenants filled every 32-slot tick, so a healthy tenant never received its
// signer rotation or expiry refresh.  These fixtures model the real states
// that fail forever: a new tenant without a recovery certificate, and board
// groups without a recovery of their own.
async fn failing_tenant(pool: &PgPool) -> Result<Uuid, sqlx::Error> {
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("failing-{}", tenant.simple()))
        .bind("Tenant Without Recovery")
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO policies (tenant_id, board_quota, workstation_quota) VALUES ($1, 100, 100)",
    )
    .bind(tenant)
    .execute(pool)
    .await?;
    failing_group(pool, tenant, tenant).await?;
    Ok(tenant)
}

async fn failing_group(pool: &PgPool, tenant: Uuid, group: Uuid) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    certsvc::scheduler::enqueue_dirty(&mut transaction, tenant, group).await?;
    transaction.commit().await
}

async fn retry_state(
    pool: &PgPool,
    tenant: Uuid,
    group: Uuid,
) -> Result<(bool, i32, Option<String>, i64), sqlx::Error> {
    sqlx::query_as::<_, (bool, i32, Option<String>, i64)>(
        "SELECT bg.dirty, bg.failure_count, bg.last_error, \
                (SELECT count(*) FROM bundles b \
                 WHERE b.tenant_id = bg.tenant_id AND b.group_id = bg.group_id) \
         FROM bundle_groups bg WHERE bg.tenant_id = $1 AND bg.group_id = $2",
    )
    .bind(tenant)
    .bind(group)
    .fetch_one(pool)
    .await
}

#[tokio::test]
async fn scheduler_rotation_and_refresh_not_starved_by_failing_groups_in_other_tenants(
) -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let certificate7 = certificate_for_signer(
            &ceremony,
            &ceremony.signer,
            7,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(90)).unix_timestamp() as u64,
            2,
        );
        let builder7 = builder_for_signer(&ceremony, pool.clone(), &ceremony.signer, certificate7);
        assert_eq!(
            builder7
                .build_at(world.scope(), group, now)
                .await?
                .signer_key_id,
            7
        );
        let mut failing = Vec::new();
        for _ in 0..40 {
            failing.push(failing_tenant(&pool).await?);
        }

        let signer8 = HybridKeys::generate();
        let certificate8 = certificate_for_signer(
            &ceremony,
            &signer8,
            8,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(90)).unix_timestamp() as u64,
            8,
        );
        let scheduler = Scheduler::new(builder_for_signer(
            &ceremony,
            pool.clone(),
            &signer8,
            certificate8,
        ));
        let tick = scheduler.run_once(now + Duration::minutes(1)).await;
        assert!(
            tick.failed >= 32,
            "failing work was not attempted: {tick:?}"
        );
        let rotated = certsvc::bundles::latest(&pool, world.scope(), group)
            .await?
            .unwrap();
        assert_eq!(
            (rotated.seq, rotated.signer_key_id),
            (2, 8),
            "healthy tenant starved of signer rotation: {tick:?}"
        );
        verify_with_floor(&ceremony, world.tenant, group, &rotated, 8);

        let again = scheduler.run_once(now + Duration::minutes(2)).await;
        assert_eq!(again.succeeded, 0, "no-op rebuild loop: {again:?}");
        assert_eq!(
            certsvc::bundles::latest(&pool, world.scope(), group)
                .await?
                .unwrap()
                .seq,
            2
        );

        sqlx::query(
            "UPDATE bundles SET not_after = $4 \
             WHERE tenant_id = $1 AND group_id = $2 AND seq = $3",
        )
        .bind(world.tenant)
        .bind(group)
        .bind(2_i64)
        .bind(now + Duration::hours(1))
        .execute(&pool)
        .await?;
        let refresh = scheduler.run_once(now + Duration::minutes(3)).await;
        let refreshed = certsvc::bundles::latest(&pool, world.scope(), group)
            .await?
            .unwrap();
        assert_eq!(
            (refreshed.seq, refreshed.signer_key_id),
            (3, 8),
            "healthy tenant starved of expiry refresh: {refresh:?}"
        );
        verify_with_floor(&ceremony, world.tenant, group, &refreshed, 8);

        // Fail closed and retried eventually: past the backoff cap every
        // failing group is attempted again, stays dirty and never gets a bundle.
        for step in 1..=4 {
            scheduler.run_once(now + Duration::hours(7 * step)).await;
        }
        for tenant in failing {
            let (dirty, failures, error, bundles) = retry_state(&pool, tenant, tenant).await?;
            assert!(dirty);
            assert!(failures >= 2, "failing group not retried: {failures}");
            assert_eq!(error.as_deref(), Some("bundle build failed"));
            assert_eq!(bundles, 0);
        }
        assert_eq!(
            certsvc::bundles::latest(&pool, world.scope(), group)
                .await?
                .unwrap()
                .seq,
            3
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scheduler_stays_fair_with_hundreds_of_failing_groups() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let rotating_group = Uuid::new_v4();
        let rotating = make_world(&pool, rotating_group).await;
        let certificate7 = certificate_for_signer(
            &ceremony,
            &ceremony.signer,
            7,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(90)).unix_timestamp() as u64,
            2,
        );
        builder_for_signer(&ceremony, pool.clone(), &ceremony.signer, certificate7)
            .build_at(rotating.scope(), rotating_group, now)
            .await?;

        // One tenant with 150 failing groups, then 150 failing tenants: 301
        // permanently failing groups, almost ten batches' worth.
        let big = failing_tenant(&pool).await?;
        let mut big_groups = Vec::new();
        for _ in 0..150 {
            let group = Uuid::new_v4();
            failing_group(&pool, big, group).await?;
            big_groups.push(group);
        }
        for _ in 0..150 {
            failing_tenant(&pool).await?;
        }
        // A healthy first build queued after all of them.
        let fresh_group = Uuid::new_v4();
        let fresh = make_world(&pool, fresh_group).await;
        failing_group(&pool, fresh.tenant, fresh_group).await?;

        let signer8 = HybridKeys::generate();
        let certificate8 = certificate_for_signer(
            &ceremony,
            &signer8,
            8,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            (now + Duration::days(90)).unix_timestamp() as u64,
            8,
        );
        let scheduler = Scheduler::new(builder_for_signer(
            &ceremony,
            pool.clone(),
            &signer8,
            certificate8,
        ));
        let first = scheduler.run_once(now + Duration::minutes(1)).await;
        let rotated = certsvc::bundles::latest(&pool, rotating.scope(), rotating_group)
            .await?
            .unwrap();
        assert_eq!(
            (rotated.seq, rotated.signer_key_id),
            (2, 8),
            "rotation starved by hundreds of failing groups: {first:?}"
        );

        // 302 groups with dirty work across 152 tenants: the fresh build
        // must land within ceil(152 / 32) + 1 ticks, not behind every retry.
        let mut built_at_tick = None;
        for tick in 1..=6 {
            if tick > 1 {
                let report = scheduler.run_once(now + Duration::minutes(tick)).await;
                assert!(report.attempted <= 64, "unbounded tick: {report:?}");
            }
            if certsvc::bundles::latest(&pool, fresh.scope(), fresh_group)
                .await?
                .is_some()
            {
                built_at_tick = Some(tick);
                break;
            }
        }
        let built = built_at_tick.expect("fresh group starved by failing groups");
        let first_build = certsvc::bundles::latest(&pool, fresh.scope(), fresh_group)
            .await?
            .unwrap();
        assert_eq!((first_build.seq, first_build.signer_key_id), (1, 8));
        verify_with_floor(&ceremony, fresh.tenant, fresh_group, &first_build, 8);
        assert!(built <= 6);

        let mut big_attempted = 0;
        for group in &big_groups {
            let (dirty, failures, _, bundles) = retry_state(&pool, big, *group).await?;
            assert!(dirty);
            assert_eq!(bundles, 0);
            if failures > 0 {
                big_attempted += 1;
            }
        }
        assert!(big_attempted >= 1, "large failing tenant never attempted");
        assert_eq!(
            certsvc::bundles::latest(&pool, rotating.scope(), rotating_group)
                .await?
                .unwrap()
                .seq,
            2,
            "rotated group rebuilt again"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scheduler_corrects_overlong_bundle_behind_capped_groups() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let signer_expiry = (now + Duration::days(3)).unix_timestamp() as u64;
        let certificate = certificate_for_signer(
            &ceremony,
            &ceremony.signer,
            7,
            (now - Duration::hours(1)).unix_timestamp() as u64,
            signer_expiry,
            2,
        );
        let builder = builder_for_signer(&ceremony, pool.clone(), &ceremony.signer, certificate);
        for _ in 0..33 {
            let group = Uuid::new_v4();
            let world = make_world(&pool, group).await;
            let built = builder.build_at(world.scope(), group, now).await?;
            assert_eq!(built.not_after, signer_expiry);
        }
        let group = Uuid::new_v4();
        let overlong = make_world(&pool, group).await;
        builder.build_at(overlong.scope(), group, now).await?;
        sqlx::query("UPDATE bundles SET not_after = $3 WHERE tenant_id = $1 AND group_id = $2")
            .bind(overlong.tenant)
            .bind(group)
            .bind(now + Duration::days(30))
            .execute(&pool)
            .await?;

        let report = Scheduler::new(builder)
            .run_once(now + Duration::minutes(1))
            .await;
        assert_eq!(
            report.attempted, 1,
            "overlong correction starved: {report:?}"
        );
        assert_eq!(report.succeeded, 1);
        let corrected = certsvc::bundles::latest(&pool, overlong.scope(), group)
            .await?
            .unwrap();
        assert_eq!(corrected.seq, 2);
        assert_eq!(corrected.not_after, signer_expiry);
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Plan D Task 4 (2026-11-26): board listener trust refresh and check-in audit.
// ---------------------------------------------------------------------------

async fn insert_tenant_row(pool: &PgPool, tenant: Uuid) {
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("bundle-{}", tenant.simple()))
        .bind("Bundle Test Hospital")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO policies (tenant_id, board_quota, workstation_quota) VALUES ($1, 100, 100)",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
}

fn server_identity_for(ca: &TestCa, now: OffsetDateTime) -> (Certificate, KeyPair) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    params.not_before = now - Duration::hours(1);
    params.not_after = now + Duration::days(30);
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = params.signed_by(&key, &ca.certificate, &ca.key).unwrap();
    (certificate, key)
}

/// A trust-cache TTL no test run reaches (second review M7): tests that
/// depend on WHEN trust is reloaded use it and reload explicitly with
/// `BoardApi::force_trust_reload`, instead of sleeping past the 2 s default.
const TEST_TRUST_TTL: std::time::Duration = std::time::Duration::from_secs(3600);

async fn start_board_api(
    pool: &PgPool,
    server_ca: &TestCa,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>), Box<dyn std::error::Error>> {
    let (address, server, _) =
        start_board_api_with_ttl(pool, server_ca, certsvc::board_api::TRUST_CACHE_TTL).await?;
    Ok((address, server))
}

/// Starts the listener with `ttl` and also returns a handle to it, for
/// `force_trust_reload`.
async fn start_board_api_with_ttl(
    pool: &PgPool,
    server_ca: &TestCa,
    ttl: std::time::Duration,
) -> Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>, BoardApi), Box<dyn std::error::Error>>
{
    let (certificate, key) = server_identity_for(server_ca, OffsetDateTime::now_utc());
    let api = BoardApi::new(
        pool.clone(),
        certificate.pem().as_bytes(),
        key.serialize_pem().as_bytes(),
    )
    .await?
    .with_trust_ttl(ttl);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let serving = api.clone();
    let server = tokio::spawn(async move {
        let _ = serving
            .serve(listener, certsvc::shutdown::Shutdown::new())
            .await;
    });
    Ok((address, server, api))
}

async fn checkin_as(
    address: std::net::SocketAddr,
    server_ca: &TestCa,
    certificate: &Certificate,
    key: &KeyPair,
    issuer: &TestCa,
    after: i64,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    mtls_request(
        address,
        client_tls(&server_ca.der, Some((certificate, key, issuer))),
        &format!("/v1/boards/self/bundle?after={after}"),
    )
    .await
}

/// `(outcome, certificate_serial, actor, details)` of every board check-in
/// audit row of `tenant`, in chain order.
async fn checkin_rows(
    pool: &PgPool,
    tenant: Uuid,
) -> Vec<(String, Option<String>, String, serde_json::Value)> {
    sqlx::query_as::<_, (String, Option<String>, String, serde_json::Value)>(
        "SELECT outcome, certificate_serial, actor, details FROM audit \
         WHERE tenant_id = $1 AND action = 'board_checkin' ORDER BY chain_seq",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn set_board_active(pool: &PgPool, tenant: Uuid, board: Uuid, active: bool) {
    sqlx::query("UPDATE boards SET is_active = $3 WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(board)
        .bind(active)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn board_listener_starts_without_issuer_and_trusts_new_issuer_without_restart() -> TestResult
{
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let tenant = Uuid::new_v4();
        insert_tenant_row(&pool, tenant).await;
        let ca = make_ca(tenant, now);
        // No issuing CA anywhere: the listener must still start.
        let (address, server, api) = start_board_api_with_ttl(&pool, &ca, TEST_TRUST_TTL).await?;

        let early_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let early = certificate_params(tenant, CertificateKind::Board, "early-board", now)
            .signed_by(&early_key, &ca.certificate, &ca.key)
            .unwrap();
        assert!(
            checkin_as(address, &ca, &early, &early_key, &ca, 0)
                .await
                .is_err(),
            "zero trust anchors must refuse every client"
        );

        // The issuer appears while the listener runs: trusted after the next
        // trust reload (in production at most TRUST_CACHE_TTL later; forced
        // here), without a restart.
        insert_ca(&pool, tenant, &ca).await;
        let recovery = insert_certificate(
            &pool,
            tenant,
            tenant,
            &ca,
            CertificateKind::Recovery,
            None,
            &[0x71],
            "recovery",
            now,
        )
        .await;
        let world = World {
            tenant,
            group: tenant,
            ca,
            recovery,
        };
        let (_, identity) = world.board(&pool, 0x61, "late-issuer-board").await;
        let built = Ceremony::new()
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), world.group, now)
            .await?;
        api.force_trust_reload().await;
        let response = checkin_as(
            address,
            &world.ca,
            &identity.certificate,
            &identity.key,
            &world.ca,
            0,
        )
        .await?;
        assert_eq!(response.status, StatusCode::OK);
        assert_eq!(response.body, built.artifact);

        // A second tenant's issuer added later is trusted too, but only for
        // certificates mapped to that tenant.
        let other_tenant = Uuid::new_v4();
        insert_tenant_row(&pool, other_tenant).await;
        let other_ca = make_ca(other_tenant, now);
        insert_ca(&pool, other_tenant, &other_ca).await;
        api.force_trust_reload().await;
        let forged_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut forged_params =
            certificate_params(world.tenant, CertificateKind::Board, "forged-board", now);
        forged_params.serial_number = Some(SerialNumber::from_slice(&[0x61]));
        let forged = forged_params
            .signed_by(&forged_key, &other_ca.certificate, &other_ca.key)
            .unwrap();
        let refused = checkin_as(address, &world.ca, &forged, &forged_key, &other_ca, 0).await?;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "tenant B's issuer must never authenticate a tenant A identity"
        );
        server.abort();
        Ok(())
    })
    .await
}

/// Plan D Task 4 review (2026-11-26): the listener reads its trust state
/// (issuers + revoked serials) at most once per TTL, not per TCP connection,
/// so unauthenticated connections cost no database round trip.  Proven by
/// making the trust table unreadable: until the next reload connections
/// still complete the handshake from the cache; after it the listener fails
/// closed, stays closed until the next reload attempt one TTL later (a
/// short-TTL listener, third review N7), and recovers.  A reload stuck on a
/// table lock is abandoned by the database after `TRUST_RELOAD_DB_TIMEOUT`
/// and fails closed, leaving no backend waiting (second review M1, third
/// review N5).  Apart from the short-TTL section the TTL is the long test
/// TTL and every reload is forced (M7).
#[tokio::test]
async fn board_listener_caches_trust_for_the_ttl_and_fails_closed_after_it() -> TestResult {
    with_owner(|pool, owner| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let (_, identity) = world.board(&pool, 0x62, "db-down-board").await;
        let (address, server, api) =
            start_board_api_with_ttl(&pool, &world.ca, TEST_TRUST_TTL).await?;
        let poll = || {
            checkin_as(
                address,
                &world.ca,
                &identity.certificate,
                &identity.key,
                &world.ca,
                0,
            )
        };
        assert_eq!(poll().await?.status, StatusCode::NOT_FOUND, "no bundle yet");
        // The trust tables become unreadable.
        sqlx::query("ALTER TABLE issuing_cas RENAME TO issuing_cas_unavailable")
            .execute(&owner)
            .await?;
        // A burst of connections before the next reload: every handshake
        // completes from the cached trust state (no trust query ran, or it
        // would have failed); the per-request identity lookup then reports
        // 503.
        let burst = join_all((0..16).map(|_| poll())).await;
        for response in burst {
            assert_eq!(response?.status, StatusCode::SERVICE_UNAVAILABLE);
        }
        // The next reload fails: no client is accepted.
        api.force_trust_reload().await;
        assert!(poll().await.is_err(), "fail closed after a failed reload");
        sqlx::query("ALTER TABLE issuing_cas_unavailable RENAME TO issuing_cas")
            .execute(&owner)
            .await?;
        api.force_trust_reload().await;
        assert_eq!(poll().await?.status, StatusCode::NOT_FOUND);

        // A failed reload is not retried before the TTL, and is retried
        // after it without any forced reload.  The 1 h test TTL made the
        // first half trivially true (third review N7), so a second listener
        // with a short TTL exercises the TTL itself.
        let ttl = std::time::Duration::from_secs(3);
        let (short_address, short_server, short_api) =
            start_board_api_with_ttl(&pool, &world.ca, ttl).await?;
        let short_poll = || {
            checkin_as(
                short_address,
                &world.ca,
                &identity.certificate,
                &identity.key,
                &world.ca,
                0,
            )
        };
        sqlx::query("ALTER TABLE issuing_cas RENAME TO issuing_cas_unavailable")
            .execute(&owner)
            .await?;
        short_api.force_trust_reload().await;
        let failed_at = tokio::time::Instant::now();
        assert!(short_poll().await.is_err(), "the reload fails");
        sqlx::query("ALTER TABLE issuing_cas_unavailable RENAME TO issuing_cas")
            .execute(&owner)
            .await?;
        let early = short_poll().await;
        assert!(
            failed_at.elapsed() < ttl,
            "precondition: the early poll ran inside the TTL"
        );
        assert!(early.is_err(), "a failed reload is not retried early");
        tokio::time::sleep_until(failed_at + ttl + std::time::Duration::from_secs(1)).await;
        assert_eq!(
            short_poll().await?.status,
            StatusCode::NOT_FOUND,
            "retried once the TTL passed, without a forced reload"
        );
        short_server.abort();

        // A reload blocked by a lock on the trust table gives up after
        // TRUST_RELOAD_DB_TIMEOUT (the database aborts the wait, third review
        // N5) instead of the 30 s connection budget, and refuses (fail
        // closed).
        let mut lock = pool.begin().await?;
        sqlx::query("LOCK TABLE issuing_cas IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await?;
        api.force_trust_reload().await;
        let started = std::time::Instant::now();
        assert!(poll().await.is_err(), "a stalled reload fails closed");
        let waited = started.elapsed();
        assert!(
            // Each of the reload's two statements gets half the database
            // bound (scoped review m5); the first one waits for the lock.
            // PostgreSQL times that wait on its own clock (a VM's, with
            // Docker Desktop), which can differ slightly from ours: 1.242 s
            // was measured for 1.25 s (2026-12-22), hence the 100 ms margin.
            waited + std::time::Duration::from_millis(100)
                >= certsvc::board_api::TRUST_RELOAD_DB_TIMEOUT / 2
                && waited < certsvc::board_api::TRUST_RELOAD_TIMEOUT
                && waited < certsvc::board_api::TRUST_RELOAD_TIMEOUT * 3,
            "reload bounded by TRUST_RELOAD_DB_TIMEOUT, waited {waited:?}"
        );
        // N5: PostgreSQL abandoned the reload's lock wait itself, so no
        // pooled connection is still queued behind the lock.
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&mut *lock)
            .await?,
            0,
            "no backend left waiting for the trust-table lock"
        );
        lock.rollback().await?;
        api.force_trust_reload().await;
        assert_eq!(poll().await?.status, StatusCode::NOT_FOUND);
        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
async fn board_checkin_audits_outcome_changes_not_polls() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let (board_id, identity) = world.board(&pool, 0x63, "audited-board").await;
        let other = make_world(&pool, Uuid::new_v4()).await;
        let ceremony = Ceremony::new();
        let builder = ceremony.file_builder(pool.clone(), now);
        builder.build_at(world.scope(), group, now).await?;
        let (address, server) = start_board_api(&pool, &world.ca).await?;
        let poll = |after: i64| {
            checkin_as(
                address,
                &world.ca,
                &identity.certificate,
                &identity.key,
                &world.ca,
                after,
            )
        };

        assert_eq!(poll(0).await?.status, StatusCode::OK);
        let rows = checkin_rows(&pool, world.tenant).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, "first_seen");
        assert_eq!(rows[0].1.as_deref(), Some(identity.serial.as_str()));
        assert_eq!(rows[0].2, format!("board:{board_id}"));
        assert_eq!(rows[0].3["seq"], 1);
        assert_eq!(rows[0].3["http_status"], 200);
        assert_eq!(rows[0].3["board_id"], board_id.to_string());

        // Up-to-date polls, and a repeated download of the same seq, add nothing.
        for _ in 0..3 {
            assert_eq!(poll(1).await?.status, StatusCode::NO_CONTENT);
        }
        assert_eq!(poll(0).await?.status, StatusCode::OK);
        assert_eq!(checkin_rows(&pool, world.tenant).await.len(), 1);

        // A new sequence served: one row.
        world.workstation(&pool, 0x24, "late-workstation").await;
        let second = builder.build_at(world.scope(), group, now).await?;
        assert_eq!(second.seq, 2);
        assert_eq!(poll(1).await?.status, StatusCode::OK);
        assert_eq!(poll(2).await?.status, StatusCode::NO_CONTENT);
        let rows = checkin_rows(&pool, world.tenant).await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1].0, "bundle_served");
        assert_eq!(rows[1].3["seq"], 2);

        // Deactivated: HTTP 403, audited once however often the board polls.
        set_board_active(&pool, world.tenant, board_id, false).await;
        for _ in 0..2 {
            assert_eq!(poll(2).await?.status, StatusCode::FORBIDDEN);
        }
        let rows = checkin_rows(&pool, world.tenant).await;
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[2].0, "refused");
        assert_eq!(rows[2].3["reason"], "board_inactive");
        assert_eq!(rows[2].3["http_status"], 403);

        // Reactivated: the recovery is one row.
        set_board_active(&pool, world.tenant, board_id, true).await;
        assert_eq!(poll(2).await?.status, StatusCode::NO_CONTENT);
        assert_eq!(poll(2).await?.status, StatusCode::NO_CONTENT);
        let rows = checkin_rows(&pool, world.tenant).await;
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert_eq!(rows[3].0, "up_to_date");
        assert_eq!(rows[3].3["seq"], 2);

        // Retired certificate: refused with its own reason.
        sqlx::query("UPDATE certificates SET status = 'retired' WHERE tenant_id = $1 AND id = $2")
            .bind(world.tenant)
            .bind(identity.id)
            .execute(&pool)
            .await?;
        assert_eq!(poll(2).await?.status, StatusCode::FORBIDDEN);
        let rows = checkin_rows(&pool, world.tenant).await;
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert_eq!(rows[4].3["reason"], "certificate_retired");

        // Unknown mapping (a trusted issuer, no stored certificate): 403, and
        // no row, because no board is authenticated.
        let stranger_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut stranger_params =
            certificate_params(world.tenant, CertificateKind::Board, "stranger", now);
        stranger_params.serial_number = Some(SerialNumber::from_slice(&[0x7e]));
        let stranger = stranger_params
            .signed_by(&stranger_key, &world.ca.certificate, &world.ca.key)
            .unwrap();
        let response =
            checkin_as(address, &world.ca, &stranger, &stranger_key, &world.ca, 0).await?;
        assert_eq!(response.status, StatusCode::FORBIDDEN);
        assert_eq!(checkin_rows(&pool, world.tenant).await.len(), 5);

        // Nothing leaks into another tenant's chain; both chains verify.
        assert!(checkin_rows(&pool, other.tenant).await.is_empty());
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        assert!(certsvc::audit::verify_chain(&pool, other.scope()).await?);
        server.abort();
        Ok(())
    })
    .await
}

/// Renewal as `issuance` does it for a board: the predecessor retired with a
/// bounded hand-off (`handoff_expires_at`, migration 0009), the successor
/// issued with `renewed_from_id`.
async fn renew_in_db(
    pool: &PgPool,
    world: &World,
    board_id: Uuid,
    predecessor: Uuid,
    serial: u8,
) -> IssuedCert {
    sqlx::query(
        "UPDATE certificates SET status = 'retired', \
                handoff_expires_at = now() + make_interval(days => $3) \
         WHERE tenant_id = $1 AND id = $2 AND status = 'issued'",
    )
    .bind(world.tenant)
    .bind(predecessor)
    .bind(certsvc::issuance::RENEWAL_HANDOFF_DAYS)
    .execute(pool)
    .await
    .unwrap();
    let successor = insert_certificate(
        pool,
        world.tenant,
        world.group,
        &world.ca,
        CertificateKind::Board,
        Some(board_id),
        &[serial],
        "board",
        OffsetDateTime::now_utc(),
    )
    .await;
    sqlx::query("UPDATE certificates SET renewed_from_id = $3 WHERE tenant_id = $1 AND id = $2")
        .bind(world.tenant)
        .bind(successor.id)
        .bind(predecessor)
        .execute(pool)
        .await
        .unwrap();
    successor
}

/// The row change `issuance::execute_revocation` makes (it now accepts a
/// retired certificate as well as an issued one).
async fn revoke_in_db(pool: &PgPool, tenant: Uuid, id: Uuid) {
    let changed = sqlx::query(
        "UPDATE certificates SET status = 'revoked', revoked_at = now(), \
                revocation_reason = 'test' \
         WHERE tenant_id = $1 AND id = $2 AND status IN ('issued', 'retired')",
    )
    .bind(tenant)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
}

/// A refused board: either the TLS handshake fails (revocation gate) or the
/// request gets 403.
fn refused(result: &Result<HttpResponse, Box<dyn std::error::Error>>) -> bool {
    match result {
        Err(_) => true,
        Ok(response) => response.status == StatusCode::FORBIDDEN,
    }
}

async fn last_refusal_reason(pool: &PgPool, tenant: Uuid) -> serde_json::Value {
    let rows = checkin_rows(pool, tenant).await;
    let last = rows.last().expect("a check-in row");
    assert_eq!(last.0, "refused", "{rows:?}");
    last.3["reason"].clone()
}

/// Plan D Task 4 (first QEMU end-to-end run, bounded in the Task 4 review):
/// renewing a board retires its certificate, but the board learns the
/// renewal only from a bundle fetched WITH that certificate.  The retired
/// predecessor keeps checking in only while (a) its hand-off has not expired,
/// (b) its successor is issued and (c) the successor has never checked in.
/// Expiry, revoking the successor, revoking the predecessor and the
/// successor's first check-in each close it.
#[tokio::test]
async fn retired_predecessor_checks_in_only_during_a_bounded_open_handoff() -> TestResult {
    with_scratch(|pool| async move {
        let now = OffsetDateTime::now_utc();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        // 0x71 is the world's recovery certificate (was a serial clash).
        let (board_id, old) = world.board(&pool, 0x76, "handoff-board").await;
        let (second_board, second_old) = world.board(&pool, 0x74, "handoff-board-2").await;
        let (third_board, third_old) = world.board(&pool, 0x77, "handoff-board-3").await;
        let ceremony = Ceremony::new();
        let builder = ceremony.file_builder(pool.clone(), now);
        builder.build_at(world.scope(), group, now).await?;
        let (address, server) = start_board_api(&pool, &world.ca).await?;
        let poll = |cert: &'static IssuedCert, after: i64| {
            checkin_as(
                address,
                &world.ca,
                &cert.certificate,
                &cert.key,
                &world.ca,
                after,
            )
        };
        let old: &'static IssuedCert = Box::leak(Box::new(old));
        let second_old: &'static IssuedCert = Box::leak(Box::new(second_old));
        let third_old: &'static IssuedCert = Box::leak(Box::new(third_old));
        assert_eq!(poll(old, 0).await?.status, StatusCode::OK);

        // A retired certificate whose only successor is revoked: no hand-off.
        sqlx::query(
            "UPDATE certificates SET status = 'retired', \
                    handoff_expires_at = now() + interval '7 days' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(old.id)
        .execute(&pool)
        .await?;
        let revoked_successor = insert_certificate(
            &pool,
            world.tenant,
            group,
            &world.ca,
            CertificateKind::Board,
            Some(board_id),
            &[0x72],
            "board",
            now,
        )
        .await;
        sqlx::query(
            "UPDATE certificates SET status = 'revoked', renewed_from_id = $3, \
             revoked_at = now(), revocation_reason = 'test' WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(revoked_successor.id)
        .bind(old.id)
        .execute(&pool)
        .await?;
        assert_eq!(
            poll(old, 1).await?.status,
            StatusCode::FORBIDDEN,
            "no issued successor"
        );
        assert_eq!(
            last_refusal_reason(&pool, world.tenant).await,
            "certificate_retired"
        );

        // An issued successor: the hand-off is open.
        let new = insert_certificate(
            &pool,
            world.tenant,
            group,
            &world.ca,
            CertificateKind::Board,
            Some(board_id),
            &[0x73],
            "board",
            now,
        )
        .await;
        sqlx::query(
            "UPDATE certificates SET renewed_from_id = $3 WHERE tenant_id = $1 AND id = $2",
        )
        .bind(world.tenant)
        .bind(new.id)
        .bind(old.id)
        .execute(&pool)
        .await?;
        let new: &'static IssuedCert = Box::leak(Box::new(new));
        builder.build_at(world.scope(), group, now).await?;
        // The predecessor fetches the bundle carrying its successor, twice
        // if need be (a lost response must not strand the board).
        assert_eq!(poll(old, 1).await?.status, StatusCode::OK);
        assert_eq!(poll(old, 1).await?.status, StatusCode::OK);

        // Expired hand-off: refused as retired; it was the bound that did it.
        let set_expiry = |expression: &'static str| {
            let pool = pool.clone();
            let tenant = world.tenant;
            let id = old.id;
            async move {
                sqlx::query(&format!(
                    "UPDATE certificates SET handoff_expires_at = {expression} \
                     WHERE tenant_id = $1 AND id = $2"
                ))
                .bind(tenant)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        set_expiry("now() - interval '1 second'").await;
        assert_eq!(poll(old, 1).await?.status, StatusCode::FORBIDDEN, "expired");
        assert_eq!(
            last_refusal_reason(&pool, world.tenant).await,
            "certificate_retired"
        );
        set_expiry("NULL").await;
        assert_eq!(
            poll(old, 1).await?.status,
            StatusCode::FORBIDDEN,
            "no bound"
        );
        set_expiry("now() + interval '7 days'").await;
        assert_eq!(poll(old, 1).await?.status, StatusCode::OK);

        // The successor checks in: hand-off closed for good.
        assert_eq!(poll(new, 2).await?.status, StatusCode::NO_CONTENT);
        let response = poll(old, 2).await?;
        assert_eq!(response.status, StatusCode::FORBIDDEN, "hand-off closed");
        assert_eq!(
            last_refusal_reason(&pool, world.tenant).await,
            "certificate_retired"
        );
        assert_eq!(poll(new, 2).await?.status, StatusCode::NO_CONTENT);

        // A second board: the predecessor revoked DURING an open hand-off.
        let second_new = renew_in_db(&pool, &world, second_board, second_old.id, 0x75).await;
        let second_new: &'static IssuedCert = Box::leak(Box::new(second_new));
        builder.build_at(world.scope(), group, now).await?;
        assert_eq!(poll(second_old, 0).await?.status, StatusCode::OK, "open");
        revoke_in_db(&pool, world.tenant, second_old.id).await;
        assert!(
            refused(&poll(second_old, 0).await),
            "revoked predecessor refused"
        );
        // The successor is unaffected and works.
        assert_eq!(poll(second_new, 0).await?.status, StatusCode::OK);

        // A third board: the SUCCESSOR revoked during an open hand-off.
        let third_new = renew_in_db(&pool, &world, third_board, third_old.id, 0x78).await;
        builder.build_at(world.scope(), group, now).await?;
        assert_eq!(poll(third_old, 0).await?.status, StatusCode::OK, "open");
        revoke_in_db(&pool, world.tenant, third_new.id).await;
        assert_eq!(
            poll(third_old, 0).await?.status,
            StatusCode::FORBIDDEN,
            "successor revoked"
        );
        assert_eq!(
            last_refusal_reason(&pool, world.tenant).await,
            "certificate_retired"
        );
        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
async fn board_checkin_audit_failure_is_fail_open() -> TestResult {
    with_owner(|pool, owner| async move {
        let now = OffsetDateTime::now_utc();
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let (board_id, identity) = world.board(&pool, 0x64, "audit-outage-board").await;
        let built = Ceremony::new()
            .file_builder(pool.clone(), now)
            .build_at(world.scope(), group, now)
            .await?;
        sqlx::query(
            "CREATE FUNCTION test_refuse_checkin_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NEW.action = 'board_checkin' THEN RAISE EXCEPTION 'test audit outage'; \
             END IF; RETURN NEW; END; $$",
        )
        .execute(&owner)
        .await?;
        sqlx::query(
            "CREATE TRIGGER test_refuse_checkin BEFORE INSERT ON audit \
             FOR EACH ROW EXECUTE FUNCTION test_refuse_checkin_audit()",
        )
        .execute(&owner)
        .await?;
        let (address, server) = start_board_api(&pool, &world.ca).await?;
        let poll = |after: i64| {
            checkin_as(
                address,
                &world.ca,
                &identity.certificate,
                &identity.key,
                &world.ca,
                after,
            )
        };
        let served = poll(0).await?;
        assert_eq!(
            served.status,
            StatusCode::OK,
            "audit outage must not refuse"
        );
        assert_eq!(served.body, built.artifact);
        assert_eq!(poll(1).await?.status, StatusCode::NO_CONTENT);
        set_board_active(&pool, world.tenant, board_id, false).await;
        assert_eq!(poll(1).await?.status, StatusCode::FORBIDDEN);
        set_board_active(&pool, world.tenant, board_id, true).await;
        assert!(checkin_rows(&pool, world.tenant).await.is_empty());

        // The audit path recovers: the outcome was never recorded, so the
        // next poll writes it.
        sqlx::query("DROP TRIGGER test_refuse_checkin ON audit")
            .execute(&owner)
            .await?;
        assert_eq!(poll(1).await?.status, StatusCode::NO_CONTENT);
        let rows = checkin_rows(&pool, world.tenant).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, "first_seen");
        assert_eq!(rows[0].3["http_status"], 204);
        assert!(certsvc::audit::verify_chain(&pool, world.scope()).await?);
        server.abort();
        Ok(())
    })
    .await
}

// --- Real service path: issuance/renewal/revocation through `issuance` and
// --- OpenBao, then board check-ins with the certificates it signed (second
// --- review M8 and I1 scenario B, 2026-11-26).

/// A tenant provisioned like production: an OpenBao-backed issuer, an admin,
/// an approver and one enrolled board.  Certificates are signed by OpenBao.
struct RealWorld {
    tenant: Uuid,
    group: Uuid,
    board: Uuid,
    admin: certsvc::issuance::Actor,
    approver: certsvc::issuance::Actor,
}

fn real_openbao() -> certsvc::openbao::OpenBaoClient {
    let address = env::var("CERTSVC_TEST_OPENBAO_ADDR")
        .unwrap_or_else(|_| "http://127.0.0.1:28202".to_owned());
    let token = env::var("CERTSVC_TEST_OPENBAO_TOKEN")
        .unwrap_or_else(|_| "certsvc-test-root-token".to_owned());
    certsvc::openbao::OpenBaoClient::new(&address, &token, Environment::Test)
        .expect("OpenBao test client")
}

async fn real_world(
    pool: &PgPool,
    client: &certsvc::openbao::OpenBaoClient,
    approval_mode: &str,
) -> RealWorld {
    static PROVISION: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    let tenant = Uuid::new_v4();
    let group = Uuid::new_v4();
    let board = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(tenant)
        .bind(format!("real-{}", tenant.simple()))
        .bind("Real Path Hospital")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO policies (tenant_id, board_quota, workstation_quota, approval_mode) \
         VALUES ($1, 32, 32, $2)",
    )
    .bind(tenant)
    .bind(approval_mode)
    .execute(pool)
    .await
    .unwrap();
    let hash = auth::hash_password(PASSWORD).unwrap();
    let mut actors = Vec::new();
    for role in [Role::HospitalAdmin, Role::HospitalApprover] {
        let email = insert_user(pool, Some(tenant), role, &hash).await;
        let id = sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE email = $1")
            .bind(email)
            .fetch_one(pool)
            .await
            .unwrap();
        actors.push(certsvc::issuance::Actor::new(id, tenant));
    }
    sqlx::query(
        "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
         VALUES ($1, $2, $3, $4, 'Real path board')",
    )
    .bind(board)
    .bind(tenant)
    .bind(group)
    .bind(board.simple().to_string())
    .execute(pool)
    .await
    .unwrap();
    {
        let _guard = PROVISION
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        certsvc::openbao::provision_dev_issuer(
            pool,
            client,
            TenantScope::new(tenant),
            "shared",
            Environment::Test,
        )
        .await
        .unwrap();
    }
    RealWorld {
        tenant,
        group,
        board,
        admin: actors[0],
        approver: actors[1],
    }
}

/// A board key and the PKCS#10 CSR for it (OpenBao sets the subject).
fn board_key_and_csr() -> (KeyPair, Vec<u8>) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut distinguished = DistinguishedName::new();
    distinguished.push(DnType::CommonName, "real-path-board");
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name = distinguished;
    let csr = params.serialize_request(&key).unwrap().der().to_vec();
    (key, csr)
}

fn board_input(world: &RealWorld, csr: Vec<u8>) -> certsvc::issuance::IssueInput {
    certsvc::issuance::IssueInput {
        certificate_kind: CertificateKind::Board,
        group_id: world.group,
        board_id: Some(world.board),
        csr,
    }
}

/// `(serial, certificate DER, status)` of a stored certificate.
async fn stored(pool: &PgPool, tenant: Uuid, id: Uuid) -> (String, Vec<u8>, String) {
    sqlx::query_as::<_, (String, Vec<u8>, String)>(
        "SELECT serial, certificate_der, status FROM certificates \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// One check-in presenting an OpenBao-signed board certificate.
async fn real_checkin(
    address: std::net::SocketAddr,
    server_root: &[u8],
    certificate_der: &[u8],
    key: &KeyPair,
) -> Result<HttpResponse, Box<dyn std::error::Error>> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(server_root.to_vec()))?;
    // The service's own provider (src/tls.rs), so the test client speaks what
    // the default build offers (2026-11-28 licence removal).
    let provider = certsvc::tls::provider();
    let configuration = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots)
        .with_client_auth_cert(
            vec![CertificateDer::from(certificate_der.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )?;
    mtls_request(address, configuration, "/v1/boards/self/bundle?after=0").await
}

/// M8: a REAL board renewal (`issuance::request_renewal`, OpenBao-signed,
/// same key) followed by check-ins with the predecessor and the successor.
/// No bundle exists, so an authenticated board gets 404 and a refused one
/// 403: the status alone tells the hand-off state.  Also M3: the successor
/// cannot be renewed again while its predecessor's hand-off is open.
#[tokio::test]
async fn real_renewal_then_checkins_with_predecessor_and_successor() -> TestResult {
    with_scratch(|pool| async move {
        let client = real_openbao();
        let world = real_world(&pool, &client, "off").await;
        let (key, csr) = board_key_and_csr();
        let original =
            certsvc::issuance::submit_issue(&pool, &client, world.admin, board_input(&world, csr))
                .await?;
        assert_eq!(original.status, "issued");
        let original = original.certificate_id.unwrap();
        let server_ca = make_ca(world.tenant, OffsetDateTime::now_utc());
        let (address, server) = start_board_api(&pool, &server_ca).await?;
        let (_, original_der, _) = stored(&pool, world.tenant, original).await;
        let poll = |der: Vec<u8>| {
            let server_root = server_ca.der.clone();
            let key = &key;
            async move { real_checkin(address, &server_root, &der, key).await }
        };
        assert_eq!(
            poll(original_der.clone()).await?.status,
            StatusCode::NOT_FOUND,
            "the issued certificate authenticates"
        );

        let renewed =
            certsvc::issuance::request_renewal(&pool, &client, world.admin, original).await?;
        assert_eq!(renewed.status, "issued");
        let renewed = renewed.certificate_id.unwrap();
        let (_, renewed_der, _) = stored(&pool, world.tenant, renewed).await;
        assert_ne!(renewed_der, original_der);
        assert_eq!(stored(&pool, world.tenant, original).await.2, "retired");
        // Hand-off open: the retired predecessor still authenticates.
        assert_eq!(
            poll(original_der.clone()).await?.status,
            StatusCode::NOT_FOUND,
            "predecessor during the open hand-off"
        );
        // M3: renewing the successor before the board picked it up would
        // strand the board.
        assert!(matches!(
            certsvc::issuance::request_renewal(&pool, &client, world.admin, renewed).await,
            Err(certsvc::issuance::IssuanceError::HandoffOpen)
        ));
        // The successor's first check-in closes the hand-off.
        assert_eq!(
            poll(renewed_der.clone()).await?.status,
            StatusCode::NOT_FOUND,
            "successor"
        );
        assert_eq!(
            poll(original_der.clone()).await?.status,
            StatusCode::FORBIDDEN,
            "predecessor after the successor checked in"
        );
        assert_eq!(
            poll(renewed_der).await?.status,
            StatusCode::NOT_FOUND,
            "successor keeps working"
        );
        // Now the successor may be renewed again.
        assert_eq!(
            certsvc::issuance::request_renewal(&pool, &client, world.admin, renewed)
                .await?
                .status,
            "issued"
        );
        server.abort();
        Ok(())
    })
    .await
}

/// OpenBao's `revocation_time` for a stored certificate, read back from
/// `<mount>/cert/<serial>` (0 = not revoked in OpenBao).  Third review N7:
/// revocation tests prove OpenBao revoked the certificate, not only the
/// database row.
async fn openbao_revocation_time(pool: &PgPool, tenant: Uuid, serial: &str) -> i64 {
    let mount = sqlx::query_scalar::<_, String>(
        "SELECT ca.mount FROM certificates c \
         JOIN issuing_cas ca ON ca.tenant_id = c.tenant_id AND ca.id = c.issuing_ca_id \
         WHERE c.tenant_id = $1 AND c.serial = $2",
    )
    .bind(tenant)
    .bind(serial)
    .fetch_one(pool)
    .await
    .unwrap();
    let padded = if serial.len() % 2 == 1 {
        format!("0{serial}")
    } else {
        serial.to_owned()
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
    let response: serde_json::Value = {
        certsvc::tls::install_default();
        reqwest::Client::new()
    }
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

/// I1 scenario B: a revocation is filed (pending, two-person), then a
/// renewal of the same certificate executes before it is approved.  With
/// key scope the approved revocation revokes the successor too (same key),
/// one audit row per certificate, both serials revoked IN OPENBAO (read
/// back, third review N7); the key is then refused for issue in this tenant
/// but not in another; a new key enrols.  With certificate scope the outcome
/// and the audit row name the live successor instead of a bare "revoked",
/// and the successor stays renewable (no ban, third review N1).
#[tokio::test]
async fn revocation_filed_before_a_renewal_covers_the_successor_on_the_same_key() -> TestResult {
    with_scratch(|pool| async move {
        use certsvc::issuance::{self, IssuanceError, RevocationScope};
        let client = real_openbao();
        // Revocations need a second person; renewals do not.
        let world = real_world(&pool, &client, "revoke+recovery").await;
        let (key, csr) = board_key_and_csr();
        let original = issuance::submit_issue(
            &pool,
            &client,
            world.admin,
            board_input(&world, csr.clone()),
        )
        .await?
        .certificate_id
        .unwrap();
        let pending = issuance::request_revocation(
            &pool,
            &client,
            world.admin,
            original,
            "key compromised",
            Some(RevocationScope::Key),
        )
        .await?;
        assert_eq!(pending.status, "pending");
        assert_eq!(pending.revocation_scope, Some("key"));
        // Approved first: the renewal of the same certificate.
        let renewed = issuance::request_renewal(&pool, &client, world.admin, original)
            .await?
            .certificate_id
            .unwrap();
        let (original_serial, _, _) = stored(&pool, world.tenant, original).await;
        let (renewed_serial, renewed_der, _) = stored(&pool, world.tenant, renewed).await;
        let done = issuance::approve(&pool, &client, world.approver, pending.request_id).await?;
        assert_eq!(done.status, "issued");
        assert_eq!(
            done.revoked_serials,
            vec![original_serial.clone(), renewed_serial.clone()]
        );
        assert!(done.live_key_siblings.is_empty());
        assert_eq!(stored(&pool, world.tenant, original).await.2, "revoked");
        assert_eq!(stored(&pool, world.tenant, renewed).await.2, "revoked");
        for serial in [&original_serial, &renewed_serial] {
            assert!(
                openbao_revocation_time(&pool, world.tenant, serial).await > 0,
                "{serial} revoked in OpenBao"
            );
        }
        let mut revoked = issuance::revoked_serials_for_bundle(
            &pool,
            TenantScope::new(world.tenant),
            world.group,
        )
        .await?;
        revoked.sort();
        let mut expected = vec![original_serial.clone(), renewed_serial.clone()];
        expected.sort();
        assert_eq!(revoked, expected);
        let audited = sqlx::query_as::<_, (String, Option<String>, String)>(
            "SELECT action, certificate_serial, outcome FROM audit \
             WHERE tenant_id = $1 AND action IN ('certificate_revoked', 'request_approved') \
             ORDER BY chain_seq",
        )
        .bind(world.tenant)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            audited,
            [
                (
                    "certificate_revoked".to_owned(),
                    Some(original_serial.clone()),
                    "revoked".to_owned()
                ),
                (
                    "certificate_revoked".to_owned(),
                    Some(renewed_serial.clone()),
                    "revoked".to_owned()
                ),
                (
                    "request_approved".to_owned(),
                    Some(original_serial),
                    "revoked".to_owned()
                ),
            ]
        );
        assert!(certsvc::audit::verify_chain(&pool, TenantScope::new(world.tenant)).await?);
        // The successor no longer authenticates.
        let server_ca = make_ca(world.tenant, OffsetDateTime::now_utc());
        let (address, server) = start_board_api(&pool, &server_ca).await?;
        assert!(refused(
            &real_checkin(address, &server_ca.der, &renewed_der, &key).await
        ));
        server.abort();
        // The revoked key is never issued again in this tenant...
        assert!(matches!(
            issuance::submit_issue(
                &pool,
                &client,
                world.admin,
                board_input(&world, csr.clone())
            )
            .await,
            Err(IssuanceError::KeyRevoked)
        ));
        // ...a new key enrols the same board...
        let (_, fresh) = board_key_and_csr();
        assert_eq!(
            issuance::submit_issue(&pool, &client, world.admin, board_input(&world, fresh))
                .await?
                .status,
            "issued"
        );
        // ...and another tenant's revocations say nothing about its keys.
        let other = real_world(&pool, &client, "off").await;
        assert_eq!(
            issuance::submit_issue(&pool, &client, other.admin, board_input(&other, csr))
                .await?
                .status,
            "issued"
        );

        // Certificate scope, same race: the outcome names the live successor.
        let second = real_world(&pool, &client, "revoke+recovery").await;
        let (_, second_csr) = board_key_and_csr();
        let first = issuance::submit_issue(
            &pool,
            &client,
            second.admin,
            board_input(&second, second_csr),
        )
        .await?
        .certificate_id
        .unwrap();
        let pending = issuance::request_revocation(
            &pool,
            &client,
            second.admin,
            first,
            "end this certificate only",
            Some(RevocationScope::Certificate),
        )
        .await?;
        // Scoped review m3: the renewal is refused while a CERTIFICATE-scope
        // revocation of the same key is pending.  Otherwise the revocation
        // executes after it: the old certificate is revoked, the suspect key
        // lives on in the successor and nothing is banned.
        assert!(matches!(
            issuance::request_renewal(&pool, &client, second.admin, first).await,
            Err(IssuanceError::RevocationPending)
        ));
        let done = issuance::approve(&pool, &client, second.approver, pending.request_id).await?;
        assert_eq!(done.revocation_scope, Some("certificate"));
        assert!(done.live_key_siblings.is_empty());
        assert_eq!(stored(&pool, second.tenant, first).await.2, "revoked");
        Ok(())
    })
    .await
}

/// A file signer that reports when signing starts and then takes `delay`:
/// the bundle builder holds its `bundle_groups` row across `sign`, exactly
/// as with OpenBao transit.
struct SlowSigner {
    inner: FileBundleSigner,
    started: tokio::sync::mpsc::UnboundedSender<()>,
    delay: std::time::Duration,
}

impl BundleSigner for SlowSigner {
    fn sign(
        &self,
        message: &[u8],
    ) -> Result<certsvc::signer::SignerOut, certsvc::signer::SignerError> {
        let _ = self.started.send(());
        std::thread::sleep(self.delay);
        self.inner.sign(message)
    }

    fn public_keys(&self) -> Result<SignerPublicKeys, certsvc::signer::SignerError> {
        self.inner.public_keys()
    }
}

/// Whole-service review I3: a KEY-scope revocation that runs while the
/// scheduler builds a bundle for the same group completes, and so does the
/// build.  Before the fix the revocation wrote its per-certificate audit
/// rows (tenant audit head) and then waited for the group row the builder
/// held while signing; the builder then waited for the audit head:
/// PostgreSQL aborted one of them as a deadlock (after OpenBao had already
/// revoked the certificate).  Lock order: `src/audit.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn key_scope_revocation_and_bundle_build_do_not_deadlock() -> TestResult {
    with_scratch(|pool| async move {
        use certsvc::issuance::{self, IssueInput, RevocationScope};
        let client = real_openbao();
        let world = real_world(&pool, &client, "off").await;
        let (_, recovery_csr) = board_key_and_csr();
        let recovery = issuance::submit_issue(
            &pool,
            &client,
            world.admin,
            IssueInput {
                certificate_kind: CertificateKind::Recovery,
                group_id: world.group,
                board_id: None,
                csr: recovery_csr,
            },
        )
        .await?;
        assert_eq!(recovery.status, "pending", "recovery always needs approval");
        issuance::approve(&pool, &client, world.approver, recovery.request_id).await?;
        let (_, workstation_csr) = board_key_and_csr();
        let workstation = issuance::submit_issue(
            &pool,
            &client,
            world.admin,
            IssueInput {
                certificate_kind: CertificateKind::Workstation,
                group_id: world.group,
                board_id: None,
                csr: workstation_csr,
            },
        )
        .await?
        .certificate_id
        .unwrap();

        let now = OffsetDateTime::now_utc();
        let ceremony = Ceremony::new();
        let (started, mut signing) = tokio::sync::mpsc::unbounded_channel();
        let builder = certsvc::bundles::BundleBuilder::new(
            pool.clone(),
            Arc::new(SlowSigner {
                inner: FileBundleSigner::from_seed_bytes(
                    Environment::Test,
                    ceremony.signer.ed_seed,
                    ceremony.signer.ml_seed,
                )
                .unwrap(),
                started,
                delay: std::time::Duration::from_secs(2),
            }),
            ceremony.signer_certificate(ceremony.signer.public, now),
            ceremony.root.root(),
        )?;
        let scope = TenantScope::new(world.tenant);
        let group = world.group;
        let build = tokio::spawn(async move { builder.build_at(scope, group, now).await });
        // The builder now holds the group row and is signing.
        signing.recv().await.expect("the build reached signing");
        let revocation_pool = pool.clone();
        let revocation_client = client.clone();
        let admin = world.admin;
        let revocation = tokio::spawn(async move {
            issuance::request_revocation(
                &revocation_pool,
                &revocation_client,
                admin,
                workstation,
                "key compromised during a build",
                Some(RevocationScope::Key),
            )
            .await
        });
        let (built, revoked) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            (build.await, revocation.await)
        })
        .await
        .expect("revocation and build finish (no deadlock, bounded time)");
        let built = built?.expect("the bundle build completes");
        let revoked = revoked?.expect("the key-scope revocation completes");
        assert_eq!(revoked.status, "issued");
        assert_eq!(revoked.revoked_serials.len(), 1);
        assert_eq!(built.seq, 1);
        // The revocation re-dirtied the group after the build, so the next
        // build drops the workstation.
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT dirty FROM bundle_groups WHERE tenant_id = $1 AND group_id = $2",
            )
            .bind(world.tenant)
            .bind(world.group)
            .fetch_one(&pool)
            .await?
        );
        assert!(certsvc::audit::verify_chain(&pool, scope).await?);
        Ok(())
    })
    .await
}

/// Zero-trust plan Task 7: every bundle is v2; an approved client grant is
/// in `clients`, an approved revocation moves its fingerprint to
/// `revoked_fp` in every later bundle, and the artifact re-verifies with
/// the real `nxcert-bundle` verifier (the builder's own self-check and the
/// independent one here).
#[tokio::test]
async fn bundle_is_v2_and_reverifies() -> TestResult {
    use certsvc::zt_clients::{self, ZtDecision};
    use sha2::{Digest, Sha256};
    with_scratch(|pool| async move {
        let group = Uuid::new_v4();
        let world = make_world(&pool, group).await;
        let hash = auth::hash_password(PASSWORD).unwrap();
        let mut ids = Vec::new();
        for role in [Role::HospitalAdmin, Role::HospitalApprover] {
            let email = insert_user(&pool, Some(world.tenant), role, &hash).await;
            ids.push(
                sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE email = $1")
                    .bind(email)
                    .fetch_one(&pool)
                    .await?,
            );
        }
        let (admin, approver) = (ids[0], ids[1]);
        let granted = world.workstation(&pool, 0x31, "zt-a").await;
        let revoked = world.workstation(&pool, 0x32, "zt-b").await;
        let mut clients = Vec::new();
        for certificate in [&granted, &revoked] {
            let request =
                zt_clients::request_grant(&pool, world.scope(), admin, certificate.id, 0x3).await?;
            zt_clients::decide(
                &pool,
                world.scope(),
                approver,
                request,
                ZtDecision::Approve,
                None,
            )
            .await?;
            clients.push(
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM zt_clients WHERE tenant_id = $1 AND certificate_id = $2",
                )
                .bind(world.tenant)
                .bind(certificate.id)
                .fetch_one(&pool)
                .await?,
            );
        }
        let ceremony = Ceremony::new();
        let now = OffsetDateTime::now_utc();
        let builder = ceremony.file_builder(pool.clone(), now);
        let first = builder.build_at(world.scope(), group, now).await?;
        ceremony.verify(world.tenant, group, &first);
        let parsed = nxcert_bundle::parse(&first.artifact).unwrap();
        assert_eq!(parsed.version, nxcert_bundle::Version::V2);
        let listed = parsed.body.clients().collect::<Vec<_>>();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].fp, <[u8; 32]>::from(Sha256::digest(&granted.der)));
        assert_eq!(listed[0].scope_mask, 0x3);
        assert_eq!(i64::from(listed[0].client_id), clients[0]);
        assert_eq!(parsed.body.revoked_fp().count(), 0);

        let request = zt_clients::request_revoke(
            &pool,
            world.scope(),
            admin,
            u32::try_from(clients[1]).unwrap(),
        )
        .await?;
        zt_clients::decide(
            &pool,
            world.scope(),
            approver,
            request,
            ZtDecision::Approve,
            None,
        )
        .await?;
        for seq in [2, 3] {
            let built = builder
                .build_at(world.scope(), group, OffsetDateTime::now_utc())
                .await?;
            assert_eq!(built.seq, seq);
            ceremony.verify(world.tenant, group, &built);
            let parsed = nxcert_bundle::parse(&built.artifact).unwrap();
            assert_eq!(parsed.version, nxcert_bundle::Version::V2);
            let listed = parsed.body.clients().collect::<Vec<_>>();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].fp, <[u8; 32]>::from(Sha256::digest(&granted.der)));
            assert_eq!(
                parsed.body.revoked_fp().copied().collect::<Vec<_>>(),
                vec![<[u8; 32]>::from(Sha256::digest(&revoked.der))]
            );
        }
        Ok(())
    })
    .await
}

/// `nxmdm 2` over the board listener: what a board is offered and what of its
/// report is kept.
#[tokio::test]
async fn a_board_gets_its_approved_profile_and_leaves_its_report() -> TestResult {
    with_owner(|pool, owner| async move {
        let world = make_world(&pool, Uuid::new_v4()).await;
        let (board, issued) = world.board(&pool, 31, "MDM-0001").await;
        let (address, server) = start_board_api(&pool, &world.ca).await?;
        let send = |method: &'static str, path: &'static str, body: Vec<u8>| {
            let tls = client_tls(
                &world.ca.der,
                Some((&issued.certificate, &issued.key, &world.ca)),
            );
            async move { mtls_send(address, tls, method, path, &body).await.unwrap() }
        };
        let profile = |after| send("GET", after, Vec::new());
        const FROM_0: &str = "/v1/boards/self/profile?after=0";
        const FROM_5: &str = "/v1/boards/self/profile?after=5";
        const REPORT: &str = "/v1/boards/self/report";
        let report = |device: &str, seq: u32, lock: &str| {
            format!(
                "nxmdm-report 2\ndevice {device}\nos 1.0\nprofile-seq {seq}\nlast-command 0\n\
                 lock {lock}\nstartup none\ncompliant yes\nend\n"
            )
            .into_bytes()
        };

        // Nobody set this board up for management.
        assert_eq!(profile(FROM_0).await.status, StatusCode::NOT_FOUND);
        let answer = send("POST", REPORT, report("bed2", 0, "off")).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        sqlx::query("INSERT INTO mdm_boards (tenant_id, board_id, device_id) VALUES ($1, $2, 'bed2')")
            .bind(world.tenant)
            .bind(board)
            .execute(&pool)
            .await?;

        let mut people = Vec::new();
        for _ in 0..2 {
            let email = insert_user(&owner, Some(world.tenant), Role::HospitalAdmin, "x").await;
            let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
                .bind(email)
                .fetch_one(&pool)
                .await?;
            people.push(id);
        }
        for (seq, status) in [(4i64, "approved"), (5, "approved"), (6, "pending")] {
            sqlx::query(
                "INSERT INTO mdm_profiles (tenant_id, board_id, device_id, seq, body, signature, \
                                           uploaded_by, status, decided_by) \
                 VALUES ($1, $2, 'bed2', $3, $4, $5, $6, $7, \
                         CASE WHEN $7 = 'approved' THEN $8::uuid END)",
            )
            .bind(world.tenant)
            .bind(board)
            .bind(seq)
            .bind(format!("profile {seq}").into_bytes())
            .bind(b"signature".to_vec())
            .bind(people[0])
            .bind(status)
            .bind(people[1])
            .execute(&pool)
            .await?;
        }
        // The newest approved one, whole; not the one that waits.
        for _ in 0..2 {
            let answer = profile(FROM_0).await;
            assert_eq!(answer.status, StatusCode::OK);
            assert_eq!(
                nxmdm::sync::unpack(&answer.body),
                Some((&b"profile 5"[..], &b"signature"[..]))
            );
        }
        assert_eq!(profile(FROM_5).await.status, StatusCode::NO_CONTENT);
        assert_eq!(
            profile("/v1/boards/self/profile?after=x").await.status,
            StatusCode::BAD_REQUEST
        );
        // Withdrawn: a board that has it is not told to go back or to err.
        sqlx::query(
            "UPDATE mdm_profiles SET status = 'withdrawn', withdrawn_by = $2, withdrawn_at = now() \
             WHERE tenant_id = $1 AND seq = 5",
        )
        .bind(world.tenant)
        .bind(people[0])
        .execute(&pool)
        .await?;
        assert_eq!(profile(FROM_5).await.status, StatusCode::NO_CONTENT);
        // Nor does one that never had it get the one before.
        assert_eq!(profile(FROM_0).await.status, StatusCode::NO_CONTENT);

        // The database refuses what the pages must never do.
        for refused in [
            "UPDATE mdm_profiles SET body = 'x' WHERE seq = 4",
            "UPDATE mdm_profiles SET status = 'pending' WHERE seq = 5",
            "UPDATE mdm_profiles SET status = 'refused', refusal_reason = 'x' WHERE seq = 4",
            "UPDATE mdm_profiles SET status = 'approved', decided_by = uploaded_by WHERE seq = 6",
            "DELETE FROM mdm_report_history",
        ] {
            assert!(sqlx::query(refused).execute(&pool).await.is_err(), "{refused}");
        }

        for (body, want) in [
            (report("bed3", 5, "off"), StatusCode::BAD_REQUEST),
            (b"hello".to_vec(), StatusCode::BAD_REQUEST),
            (vec![b'a'; 32 * 1024 + 1], StatusCode::PAYLOAD_TOO_LARGE),
            (report("bed2", 5, "off"), StatusCode::NO_CONTENT),
            (report("bed2", 5, "off"), StatusCode::NO_CONTENT),
            (report("bed2", 5, "on"), StatusCode::NO_CONTENT),
        ] {
            assert_eq!(send("POST", REPORT, body).await.status, want);
        }
        let kept: String =
            sqlx::query_scalar("SELECT body FROM mdm_reports WHERE tenant_id = $1 AND board_id = $2")
                .bind(world.tenant)
                .bind(board)
                .fetch_one(&pool)
                .await?;
        assert_eq!(kept.as_bytes(), report("bed2", 5, "on"));
        // One row per change, not per request.
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit WHERE tenant_id = $1 AND action LIKE 'mdm%' ORDER BY chain_seq",
        )
        .bind(world.tenant)
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows, ["mdm_profile_fetched", "mdm_report", "mdm_report"]);

        set_board_active(&pool, world.tenant, board, false).await;
        assert_eq!(profile(FROM_0).await.status, StatusCode::FORBIDDEN);
        let answer = send("POST", REPORT, report("bed2", 5, "off")).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        server.abort();
        Ok(())
    })
    .await
}
