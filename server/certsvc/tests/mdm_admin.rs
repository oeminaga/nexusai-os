//! Device management from the hospital's side (`nxmdm 2`, migration 0023;
//! SOC 2 CC6.1 / CC8.1, ISO 27001 A.8.32, HIPAA 164.312(b)): registering the
//! signing key, upload, the second person, withdrawing, and what the pages
//! say.  Every step runs as the serving login.  Who may call which route is
//! `tests/auth_rbac.rs`; what a device does with a profile is `make
//! test-mdm-sync`.

mod common;

use certsvc::{
    cli,
    mdm_admin::{self, Decision, MdmError, SiteKey},
    model::TenantScope,
    users::SYSTEM_TENANT,
};
use common::{Migrate, TestDb, TestResult};
use ed25519_dalek::{Signer as _, SigningKey};
use ml_dsa::{signature::Signer as _, Keypair as _, MlDsa65, SigningKey as MlSigningKey, B32};
use sqlx::PgPool;
use uuid::Uuid;

const DEVICE: &str = "ward3-bed2";

/// A hospital's key pair, as its key tool makes it.
struct Site {
    ed: SigningKey,
    ml: MlSigningKey<MlDsa65>,
}

impl Site {
    fn new(seed: u8) -> Self {
        Self {
            ed: SigningKey::from_bytes(&[seed; 32]),
            ml: MlSigningKey::<MlDsa65>::from_seed(&B32::from([seed; 32])),
        }
    }

    fn public(&self) -> SiteKey {
        SiteKey {
            ed25519: self.ed.verifying_key().to_bytes(),
            mldsa65: self.ml.verifying_key().encode().into(),
        }
    }

    /// The text `tools/nxmdm.py sign` writes for an upload.
    fn sign(&self, body: &str, counter: u64) -> String {
        let prefix = mdm_admin::signed_prefix(body.as_bytes(), counter);
        let mut record = prefix.to_vec();
        record.extend(self.ed.sign(&prefix).to_bytes());
        record.extend(self.ml.sign(&prefix).encode());
        mdm_admin::write_upload(body.as_bytes(), &record).unwrap()
    }

    fn upload(&self, seq: u64) -> String {
        self.sign(&profile(DEVICE, seq, "lock on\n"), seq)
    }
}

fn profile(device: &str, seq: u64, lines: &str) -> String {
    profile_until(7 * 24 * 60, device, seq, lines)
}

/// Runs out `minutes` from now.
fn profile_until(minutes: i64, device: &str, seq: u64, lines: &str) -> String {
    let end = time::OffsetDateTime::now_utc().unix_timestamp() / 60 + minutes;
    let expires = nxmdm::time::format_minutes(end.unsigned_abs());
    format!("nxmdm 2\ndevice {device}\nseq {seq}\nexpires {expires}\n{lines}end\n")
}

struct Hospital {
    scope: TenantScope,
    admin: Uuid,
    approver: Uuid,
    board: Uuid,
}

async fn account(pool: &PgPool, tenant: Uuid, role: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, tenant_id, email, role, password_hash, totp_secret) \
         VALUES ($1, $2, $3, $4, 'test-only', 'test-only')",
    )
    .bind(id)
    .bind(tenant)
    .bind(format!("{role}-{}@example.invalid", id.simple()))
    .bind(role)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn hospital(pool: &PgPool) -> Hospital {
    let (tenant, board) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, 'Hospital')")
        .bind(tenant)
        .bind(tenant.simple().to_string())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO boards (id, tenant_id, group_id, board_serial, display_name) \
         VALUES ($1, $2, $2, $3, 'Bed 2')",
    )
    .bind(board)
    .bind(tenant)
    .bind(board.simple().to_string())
    .execute(pool)
    .await
    .unwrap();
    Hospital {
        scope: TenantScope::new(tenant),
        admin: account(pool, tenant, "hospital_admin").await,
        approver: account(pool, tenant, "hospital_approver").await,
        board,
    }
}

impl Hospital {
    async fn ready(pool: &PgPool, site: &Site) -> Self {
        let this = hospital(pool).await;
        mdm_admin::register_key(pool, this.scope, &site.public(), "console")
            .await
            .unwrap();
        this.name(pool, Some(DEVICE)).await.unwrap();
        this
    }

    async fn name(&self, pool: &PgPool, device: Option<&str>) -> Result<(), MdmError> {
        mdm_admin::set_device_id(pool, self.scope, self.admin, self.board, device).await
    }

    async fn upload(&self, pool: &PgPool, text: &str) -> Result<Uuid, MdmError> {
        mdm_admin::upload(pool, self.scope, self.admin, self.board, text).await
    }

    async fn decide(
        &self,
        pool: &PgPool,
        who: Uuid,
        id: Uuid,
        decision: Decision,
    ) -> Result<&'static str, MdmError> {
        mdm_admin::decide(pool, self.scope, who, self.board, id, decision, "a reason").await
    }

    async fn offered(&self, pool: &PgPool) -> Option<i64> {
        mdm_admin::device(pool, self.scope, self.board)
            .await
            .unwrap()
            .unwrap()
            .offered_seq
    }

    async fn status(&self, pool: &PgPool, id: Uuid) -> String {
        mdm_admin::profiles(pool, self.scope, self.board)
            .await
            .unwrap()
            .into_iter()
            .find(|profile| profile.id == id)
            .unwrap()
            .status
    }

    async fn audited(&self, pool: &PgPool, action: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = $2")
            .bind(self.scope.tenant_id())
            .bind(action)
            .fetch_one(pool)
            .await
            .unwrap()
    }
}

fn refusal(result: Result<Uuid, MdmError>) -> String {
    match result {
        Err(MdmError::Refused(text)) => text,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

async fn with_db<F, Fut>(test: F) -> TestResult
where
    F: FnOnce(PgPool, PgPool) -> Fut,
    Fut: std::future::Future<Output = TestResult>,
{
    TestDb::create(4, Migrate::All).await?.run(test).await
}

#[tokio::test]
async fn a_profile_needs_two_people_and_can_be_taken_back() -> TestResult {
    with_db(|pool, _owner| async move {
        let site = Site::new(1);
        let h = Hospital::ready(&pool, &site).await;

        let first = h.upload(&pool, &site.upload(5)).await?;
        assert_eq!(h.offered(&pool).await, None, "nobody approved it yet");
        // The uploader has no approver role, and one who changed role since
        // is still the uploader.
        let approve = Decision::Approve;
        let own = h.decide(&pool, h.admin, first, approve).await;
        assert_eq!(own, Err(MdmError::Forbidden));
        assert_eq!(
            h.decide(&pool, h.approver, first, approve).await?,
            "approved"
        );
        assert_eq!(h.offered(&pool).await, Some(5));
        assert!(matches!(
            h.decide(&pool, h.approver, first, approve).await,
            Err(MdmError::Conflict(_))
        ));

        let second = h.upload(&pool, &site.upload(6)).await?;
        assert_eq!(h.offered(&pool).await, Some(5));
        h.decide(&pool, h.approver, second, Decision::Refuse)
            .await?;
        assert_eq!(h.status(&pool, second).await, "refused");

        // An older one is not approved after a newer one.
        let third = h.upload(&pool, &site.upload(7)).await?;
        let fourth = h.upload(&pool, &site.upload(8)).await?;
        h.decide(&pool, h.approver, fourth, approve).await?;
        assert!(matches!(
            h.decide(&pool, h.approver, third, approve).await,
            Err(MdmError::Conflict(_))
        ));

        // Withdrawing is the admin's.  It does not bring the one before back:
        // one person would undo what two decided.
        let withdraw = Decision::Withdraw;
        let wrong = h.decide(&pool, h.approver, fourth, withdraw).await;
        assert_eq!(wrong, Err(MdmError::Forbidden));
        h.decide(&pool, h.admin, fourth, withdraw).await?;
        assert_eq!(h.offered(&pool).await, None);
        let board = certsvc::mdm::Board {
            tenant: h.scope.tenant_id(),
            id: h.board,
            serial: "01",
        };
        assert!(!certsvc::mdm::offered(&pool, &board)
            .await?
            .unwrap()
            .is_open());
        assert!(matches!(
            h.decide(&pool, h.approver, third, approve).await,
            Err(MdmError::Conflict(_))
        ));

        for (action, rows) in [
            ("mdm_key_registered", 1),
            ("mdm_device_id_set", 1),
            ("mdm_profile_uploaded", 4),
            ("mdm_profile_approved", 2),
            ("mdm_profile_refused", 1),
            ("mdm_profile_withdrawn", 1),
        ] {
            assert_eq!(h.audited(&pool, action).await, rows, "{action}");
        }
        let chain = certsvc::audit::verify(&pool, h.scope).await?;
        assert!(chain.is_valid());

        // The approver reads the profile in words.
        let shown = mdm_admin::profiles(&pool, h.scope, h.board).await?;
        assert_eq!(shown.len(), 4);
        assert!(shown[0].lines[0].careful && shown[0].lines[0].text.starts_with("LOCKS"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_upload_the_device_would_refuse_is_refused_here() -> TestResult {
    with_db(|pool, _owner| async move {
        let (site, stranger) = (Site::new(1), Site::new(2));
        let h = hospital(&pool).await;
        h.name(&pool, Some(DEVICE)).await?;
        assert!(
            matches!(
                h.upload(&pool, &site.upload(5)).await,
                Err(MdmError::Conflict(_))
            ),
            "no key registered"
        );
        mdm_admin::register_key(&pool, h.scope, &site.public(), "console").await?;

        let sign = |device: &str, seq, lines: &str, counter| {
            site.sign(&profile(device, seq, lines), counter)
        };
        let long_ago = profile_until(-1, DEVICE, 5, "");
        for (why, text) in [
            ("not the upload text", profile(DEVICE, 5, "")),
            ("not by the key", stranger.upload(5)),
            ("not for this profile", sign(DEVICE, 5, "", 6)),
            ("for 'ward9-bed9'", sign("ward9-bed9", 5, "", 5)),
            ("every device", sign("*", 5, "", 5)),
            ("MD03", sign(DEVICE, 5, "wipe\n", 5)),
            ("run out", site.sign(&long_ago, 5)),
        ] {
            let said = refusal(h.upload(&pool, &text).await);
            assert!(said.contains(why), "{why}: {said}");
        }

        h.upload(&pool, &site.upload(5)).await?;
        assert!(refusal(h.upload(&pool, &site.upload(5)).await).contains("not higher"));
        // A profile can reach a device without the service: its report counts.
        sqlx::query(
            "INSERT INTO mdm_reports (tenant_id, board_id, body, outcome) VALUES ($1, $2, $3, '')",
        )
        .bind(h.scope.tenant_id())
        .bind(h.board)
        .bind(report(9))
        .execute(&pool)
        .await?;
        assert!(refusal(h.upload(&pool, &site.upload(9)).await).contains("not higher than 9"));

        // Another hospital's admin cannot reach this board.
        let other = Hospital::ready(&pool, &stranger).await;
        let foreign = mdm_admin::upload(
            &pool,
            other.scope,
            other.admin,
            h.board,
            &stranger.upload(5),
        )
        .await;
        assert_eq!(foreign, Err(MdmError::NotFound));

        sqlx::query("UPDATE boards SET is_active = false WHERE id = $1")
            .bind(h.board)
            .execute(&pool)
            .await?;
        assert!(matches!(
            h.upload(&pool, &site.upload(10)).await,
            Err(MdmError::Conflict(_))
        ));
        Ok(())
    })
    .await
}

/// A device skips a command id it had before, and a report belongs to the id
/// it was written under.
#[tokio::test]
async fn used_command_ids_other_reports_and_run_out_profiles() -> TestResult {
    with_db(|pool, owner| async move {
        let site = Site::new(1);
        let h = Hospital::ready(&pool, &site).await;
        let restart = |seq, id: u32| {
            let lines = format!("command {id} reboot\n");
            site.sign(&profile(DEVICE, seq, &lines), seq)
        };
        let first = h.upload(&pool, &restart(1, 1)).await?;
        let same = h.upload(&pool, &restart(2, 1)).await?;
        h.decide(&pool, h.approver, first, Decision::Approve)
            .await?;
        let late = h.decide(&pool, h.approver, same, Decision::Approve).await;
        assert!(matches!(late, Err(MdmError::Refused(_))), "{late:?}");
        assert!(refusal(h.upload(&pool, &restart(3, 1)).await).contains("would not run"));
        h.upload(&pool, &restart(3, 2)).await?;

        sqlx::query(
            "INSERT INTO mdm_reports (tenant_id, board_id, body, outcome) VALUES ($1, $2, $3, '')",
        )
        .bind(h.scope.tenant_id())
        .bind(h.board)
        .bind(report(9))
        .execute(&pool)
        .await?;
        let shown = || async {
            let view = mdm_admin::device(&pool, h.scope, h.board).await.unwrap();
            view.unwrap().report.map(|report| report.seq)
        };
        assert_eq!(shown().await, Some(9));
        h.name(&pool, Some("ward3-bed7")).await?;
        assert_eq!(shown().await, None, "another device's report");
        h.name(&pool, Some(DEVICE)).await?;

        // Approved and run out: neither handed out nor shown as waiting.
        assert_eq!(h.offered(&pool).await, Some(1));
        sqlx::query("ALTER TABLE mdm_profiles DISABLE TRIGGER mdm_profiles_guard")
            .execute(&owner)
            .await?;
        sqlx::query("UPDATE mdm_profiles SET body = $2 WHERE id = $1")
            .bind(first)
            .bind(profile_until(-1, DEVICE, 1, "").into_bytes())
            .execute(&owner)
            .await?;
        assert_eq!(h.offered(&pool).await, None);
        let board = certsvc::mdm::Board {
            tenant: h.scope.tenant_id(),
            id: h.board,
            serial: "01",
        };
        assert!(!certsvc::mdm::offered(&pool, &board)
            .await?
            .unwrap()
            .is_open());
        Ok(())
    })
    .await
}

/// A report as a device writes it.
fn report(seq: u64) -> String {
    format!(
        "nxmdm-report 2\ndevice {DEVICE}\nos 0.7.0\nprofile-seq {seq}\nlast-command 0\n\
         lock off\nstartup none\ncompliant yes\nend\n"
    )
}

#[tokio::test]
async fn what_changed_since_the_upload_stops_the_approval() -> TestResult {
    with_db(|pool, owner| async move {
        let (site, next) = (Site::new(1), Site::new(2));
        let h = Hospital::ready(&pool, &site).await;
        let id = h.upload(&pool, &site.upload(5)).await?;
        let approve = Decision::Approve;

        h.name(&pool, Some("ward3-bed3")).await?;
        let moved = h.decide(&pool, h.approver, id, approve).await;
        assert!(matches!(moved, Err(MdmError::Refused(_))), "{moved:?}");
        h.name(&pool, Some(DEVICE)).await?;

        // The uploader enrolled this approver: not a second, independent person.
        sqlx::query(
            "INSERT INTO user_invites (user_id, token_hash, purpose, created_by, expires_at, \
                 used_at, accepted_at) \
             VALUES ($1, sha256('test-only'), 'invite', $2, now(), now(), now())",
        )
        .bind(h.approver)
        .bind(h.admin)
        .execute(&owner)
        .await?;
        let related = h.decide(&pool, h.approver, id, approve).await;
        assert_eq!(related, Err(MdmError::NotIndependent));
        assert!(
            matches!(
                h.upload(&pool, &site.upload(6)).await,
                Err(MdmError::Conflict(_))
            ),
            "nobody could approve it"
        );
        let second = account(&pool, h.scope.tenant_id(), "hospital_approver").await;

        // A key that was replaced approves nothing any more.
        assert!(
            mdm_admin::register_key(&pool, h.scope, &next.public(), "console").await?,
            "replaced"
        );
        let old_key = h.decide(&pool, second, id, approve).await;
        assert!(matches!(old_key, Err(MdmError::Refused(_))), "{old_key:?}");
        let again = mdm_admin::register_key(&pool, h.scope, &site.public(), "console").await;
        assert!(matches!(again, Err(MdmError::Conflict(_))));

        // Too late: it expires, and the row says so.
        let late = h.upload(&pool, &next.upload(6)).await?;
        sqlx::query("ALTER TABLE mdm_profiles DISABLE TRIGGER mdm_profiles_guard")
            .execute(&owner)
            .await?;
        sqlx::query(
            "UPDATE mdm_profiles SET uploaded_at = now() - interval '400 days' WHERE id = $1",
        )
        .bind(late)
        .execute(&owner)
        .await?;
        assert_eq!(h.status(&pool, late).await, "expired");
        assert!(matches!(
            h.decide(&pool, second, late, approve).await,
            Err(MdmError::Conflict(_))
        ));
        assert_eq!(h.audited(&pool, "mdm_profile_expired").await, 1);
        assert_eq!(h.offered(&pool).await, None);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_console_registers_a_key() -> TestResult {
    with_db(|pool, _owner| async move {
        let site = Site::new(3);
        let h = hospital(&pool).await;
        let key = site.public();
        let file = std::env::temp_dir().join(format!("mdm-{}.pub", Uuid::new_v4()));
        std::fs::write(&file, key.mldsa65)?;
        let path = file.to_str().unwrap();
        let tenant = h.scope.tenant_id();
        let mut out = Vec::new();
        cli::run_mdm_key(&pool, tenant, key.ed25519, path, &mut out).await?;
        let said = String::from_utf8(out)?;
        assert!(said.contains(&key.fingerprint()), "{said}");
        std::fs::write(&file, &key.mldsa65[1..])?;
        let short = cli::run_mdm_key(&pool, tenant, key.ed25519, path, &mut Vec::new()).await;
        std::fs::remove_file(&file)?;
        assert!(short.is_err());
        // On the hospital's chain and on the operators' chain.
        assert_eq!(h.audited(&pool, "mdm_key_registered").await, 1);
        let system: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit WHERE tenant_id = $1 AND action = 'mdm_key_registered' \
             AND details->>'tenant_id' = $2",
        )
        .bind(SYSTEM_TENANT)
        .bind(tenant.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(system, 1);
        Ok(())
    })
    .await
}
