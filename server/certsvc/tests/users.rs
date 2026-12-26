//! Production gate I6, part 1 (SOC 2 CC6.1/CC6.2/CC6.3, ISO 27001
//! A.5.16/A.5.18, HIPAA 164.308(a)(3)(ii)(C), 164.308(a)(4)): user states,
//! single-use invites with TOTP enrolment, self-service credential changes
//! and the reserved system audit chain (`certsvc::users`, migrations 0016
//! and 0017).  Every test runs as the serving login; the owner pool only
//! builds fixtures (expired invites, a user disabled in between, a second
//! session).

mod common;

use std::time::{SystemTime, UNIX_EPOCH};

use certsvc::{
    audit,
    auth::{self, AuthenticatedUser, IssuedSession, LoginError, LoginRateLimiter},
    model::{Role, TenantScope},
    policy, portal, scheduler,
    users::{self, ActOutcome, Actor, Decision, UserAction, UserError, SYSTEM_TENANT},
};
use common::{TestDb, TestResult};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;
use totp_rs::{Algorithm, Secret, TOTP};
use uuid::Uuid;

const PASSWORD: &str = "test-only-user-password";
const NEW_PASSWORD: &str = "test-only-user-password-2";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn code(secret: &str, timestamp: u64) -> String {
    let bytes = Secret::Encoded(secret.to_owned()).to_bytes().unwrap();
    TOTP::new(Algorithm::SHA1, 6, 1, 30, bytes)
        .unwrap()
        .generate(timestamp)
}

fn at(timestamp: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(i64::try_from(timestamp).unwrap()).unwrap()
}

fn email(label: &str) -> String {
    format!("{label}-{}@test-only.example", Uuid::new_v4().simple())
}

async fn tenant(pool: &PgPool, slug: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, slug, display_name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(format!("{slug}-{}", &id.simple().to_string()[..8]))
        .bind(format!("Hospital {slug}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

/// An enrolled, signed-in account.
struct Account {
    id: Uuid,
    email: String,
    secret: String,
    session: IssuedSession,
}

impl Account {
    fn user(&self) -> &AuthenticatedUser {
        &self.session.user
    }

    fn actor(&self) -> Actor {
        Actor::User(self.session.user.clone())
    }
}

async fn login(
    pool: &PgPool,
    address: &str,
    password: &str,
    secret: &str,
    timestamp: u64,
) -> Result<IssuedSession, LoginError> {
    auth::login(
        pool,
        &LoginRateLimiter::default(),
        address,
        password,
        &code(secret, timestamp),
        at(timestamp),
    )
    .await
}

/// Enrols `token` with a fresh secret confirmed at `enrol_at` and signs in
/// at `login_at` (a later TOTP step: the confirmation step is claimed).
async fn enrol(
    pool: &PgPool,
    address: &str,
    token: &users::InviteToken,
    enrol_at: u64,
    login_at: u64,
) -> Account {
    let secret = users::new_totp_secret();
    let id = users::accept_invite(
        pool,
        token.as_str(),
        PASSWORD,
        &secret,
        &code(&secret, enrol_at),
        enrol_at,
    )
    .await
    .expect("invite accepted");
    let session = login(pool, address, PASSWORD, &secret, login_at)
        .await
        .expect("enrolled user signs in");
    assert_eq!(session.user.id, id);
    Account {
        id,
        email: address.to_owned(),
        secret,
        session,
    }
}

/// The first operator, created on the console and enrolled.
async fn operator(pool: &PgPool, base: u64) -> Account {
    let address = email("operator");
    let (_, token) = users::create_user(pool, &Actor::Console, None, &address, Role::Operator)
        .await
        .expect("console creates the first operator");
    enrol(pool, &address, &token, base, base + 30).await
}

/// The first admin of `tenant_id`, created by `operator` and enrolled.
async fn first_admin(pool: &PgPool, operator: &Account, tenant_id: Uuid, base: u64) -> Account {
    let address = email("admin");
    let (_, token) = users::create_user(
        pool,
        &operator.actor(),
        Some(TenantScope::new(tenant_id)),
        &address,
        Role::HospitalAdmin,
    )
    .await
    .expect("operator creates the first admin");
    enrol(pool, &address, &token, base, base + 30).await
}

async fn audit_actions(pool: &PgPool, tenant_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM audit WHERE tenant_id = $1 ORDER BY chain_seq")
        .bind(tenant_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn invite_then_enrol_then_login() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "invite").await;
            let address = email("admin");
            let (user_id, token) = users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_id)),
                &address,
                Role::HospitalAdmin,
            )
            .await?;
            assert_eq!(token.as_str().len(), 43, "32 bytes base64url");
            assert_eq!(format!("{token:?}"), "InviteToken(<redacted>)");
            let stored: Vec<u8> =
                sqlx::query_scalar("SELECT token_hash FROM user_invites WHERE user_id = $1")
                    .bind(user_id)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(stored, Sha256::digest(token.as_str().as_bytes()).to_vec());
            let state: String = sqlx::query_scalar("SELECT state FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_one(&pool)
                .await?;
            assert_eq!(state, "invited");

            let account = enrol(&pool, &address, &token, base + 120, base + 150).await;
            assert_eq!(account.id, user_id);
            assert_eq!(account.user().role, Role::HospitalAdmin);
            assert_eq!(account.user().tenant_id, Some(tenant_id));

            let tenant_actions = audit_actions(&pool, tenant_id).await;
            assert_eq!(tenant_actions, ["user_invited", "user_enrolled"]);
            let system_actions = audit_actions(&pool, SYSTEM_TENANT).await;
            assert!(
                system_actions
                    .iter()
                    .filter(|a| *a == "user_invited")
                    .count()
                    == 2,
                "operator invite and admin invite on the system chain: {system_actions:?}"
            );
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            assert!(audit::verify_chain(&pool, TenantScope::new(SYSTEM_TENANT)).await?);

            // Ids only: no address, token or secret anywhere in the audit.
            let rows: Vec<(String, String, String)> =
                sqlx::query_as("SELECT actor, outcome, details::text FROM audit")
                    .fetch_all(&pool)
                    .await?;
            for (actor, outcome, details) in rows {
                for secret in [
                    address.as_str(),
                    operator.email.as_str(),
                    token.as_str(),
                    account.secret.as_str(),
                    operator.secret.as_str(),
                    PASSWORD,
                ] {
                    for field in [&actor, &outcome, &details] {
                        assert!(!field.contains(secret), "audit leaks a secret: {field}");
                    }
                }
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn invited_user_cannot_log_in() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "invited").await;
            let address = email("admin");
            users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_id)),
                &address,
                Role::HospitalAdmin,
            )
            .await?;
            let secret = users::new_totp_secret();
            let result = login(&pool, &address, PASSWORD, &secret, base + 200).await;
            assert!(
                matches!(result, Err(LoginError::Invalid)),
                "{:?}",
                result.err()
            );

            // A disabled account with correct credentials fails the same way
            // (an approver: the tenant's last active admin cannot be
            // disabled, migration 0019).
            let disabled_tenant = tenant(&pool, "disabled").await;
            let admin = first_admin(&pool, &operator, disabled_tenant, base + 60).await;
            let disabled = approver(&pool, &admin, disabled_tenant, base + 120).await;
            sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
                .bind(disabled.id)
                .execute(&owner)
                .await?;
            let result = login(
                &pool,
                &disabled.email,
                PASSWORD,
                &disabled.secret,
                base + 300,
            )
            .await;
            assert!(
                matches!(result, Err(LoginError::Invalid)),
                "{:?}",
                result.err()
            );
            // So does a removed one (Task 5 review item b), by its old address.
            let removed = approver(&pool, &admin, disabled_tenant, base + 180).await;
            let outcome = users::act(
                &pool,
                &admin.actor(),
                Some(TenantScope::new(disabled_tenant)),
                Some(removed.id),
                UserAction::Remove,
            )
            .await?;
            assert!(matches!(outcome, ActOutcome::Done { invite: None }));
            let result = login(&pool, &removed.email, PASSWORD, &removed.secret, base + 330).await;
            assert!(
                matches!(result, Err(LoginError::Invalid)),
                "{:?}",
                result.err()
            );
            let unknown = login(&pool, &email("nobody"), PASSWORD, &secret, base + 300).await;
            assert!(
                matches!(unknown, Err(LoginError::Invalid)),
                "{:?}",
                unknown.err()
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn invite_is_single_use_and_expires() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 900;
            let operator = operator(&pool, base).await;

            // Single use: the second acceptance fails, the first password stays.
            let tenant_a = tenant(&pool, "single").await;
            let address = email("admin");
            let (_, token) = users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_a)),
                &address,
                Role::HospitalAdmin,
            )
            .await?;
            let admin = enrol(&pool, &address, &token, base + 60, base + 90).await;
            let other = users::new_totp_secret();
            let again = users::accept_invite(
                &pool,
                token.as_str(),
                "test-only-attacker-password",
                &other,
                &code(&other, base + 120),
                base + 120,
            )
            .await;
            assert_eq!(again, Err(UserError::InvalidInvite));
            login(&pool, &admin.email, PASSWORD, &admin.secret, base + 150)
                .await
                .expect("the first password still signs in");

            // Expired.
            let tenant_b = tenant(&pool, "expired").await;
            let (expired_user, expired) = users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_b)),
                &email("admin"),
                Role::HospitalAdmin,
            )
            .await?;
            // Invite rows are write-once (migration 0021): the owner moves
            // time with the trigger off, in one transaction.
            let mut moved = owner.begin().await?;
            sqlx::query("ALTER TABLE user_invites DISABLE TRIGGER user_invites_write_once")
                .execute(&mut *moved)
                .await?;
            sqlx::query(
                "UPDATE user_invites SET created_at = now() - interval '73 hours', \
                        expires_at = now() - interval '1 hour' WHERE user_id = $1",
            )
            .bind(expired_user)
            .execute(&mut *moved)
            .await?;
            sqlx::query("ALTER TABLE user_invites ENABLE TRIGGER user_invites_write_once")
                .execute(&mut *moved)
                .await?;
            moved.commit().await?;
            let secret = users::new_totp_secret();
            let result = users::accept_invite(
                &pool,
                expired.as_str(),
                PASSWORD,
                &secret,
                &code(&secret, base + 180),
                base + 180,
            )
            .await;
            assert_eq!(result, Err(UserError::InvalidInvite));

            // The invitee was disabled between invite and acceptance.
            let (approver, approver_token) = users::create_user(
                &pool,
                &admin.actor(),
                Some(TenantScope::new(tenant_a)),
                &email("approver"),
                Role::HospitalApprover,
            )
            .await?;
            sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
                .bind(approver)
                .execute(&owner)
                .await?;
            let result = users::accept_invite(
                &pool,
                approver_token.as_str(),
                PASSWORD,
                &secret,
                &code(&secret, base + 240),
                base + 240,
            )
            .await;
            assert_eq!(result, Err(UserError::InvalidInvite));
            let state: String = sqlx::query_scalar("SELECT state FROM users WHERE id = $1")
                .bind(approver)
                .fetch_one(&pool)
                .await?;
            assert_eq!(state, "disabled");

            // Garbage tokens.
            for garbage in ["", "short", &"A".repeat(43), &"!".repeat(43)] {
                let result = users::accept_invite(
                    &pool,
                    garbage,
                    PASSWORD,
                    &secret,
                    &code(&secret, base + 300),
                    base + 300,
                )
                .await;
                assert_eq!(result, Err(UserError::InvalidInvite), "{garbage:?}");
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn invite_requires_valid_totp_confirmation() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "totp").await;
            let address = email("admin");
            let (_, token) = users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_id)),
                &address,
                Role::HospitalAdmin,
            )
            .await?;
            let secret = users::new_totp_secret();
            let wrong = users::accept_invite(
                &pool,
                token.as_str(),
                PASSWORD,
                &secret,
                &code(&secret, base - 3600),
                base + 60,
            )
            .await;
            assert_eq!(wrong, Err(UserError::BadCredentials));
            let bad_secret = users::accept_invite(
                &pool,
                token.as_str(),
                PASSWORD,
                "not base32!",
                "123456",
                base + 60,
            )
            .await;
            assert_eq!(bad_secret, Err(UserError::BadCredentials));
            let weak = users::accept_invite(
                &pool,
                token.as_str(),
                "short",
                &secret,
                &code(&secret, base + 60),
                base + 60,
            )
            .await;
            assert_eq!(weak, Err(UserError::WeakPassword));
            // Still usable after the failures.
            enrol(&pool, &address, &token, base + 90, base + 120).await;
            assert_eq!(
                audit_actions(&pool, tenant_id).await,
                ["user_invited", "user_enrolled"]
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn admin_creates_approver_alone_but_not_admin() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "approver").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let address = email("approver");
            let (_, token) = users::create_user(
                &pool,
                &admin.actor(),
                scope,
                &address,
                Role::HospitalApprover,
            )
            .await?;
            let approver = enrol(&pool, &address, &token, base + 120, base + 150).await;
            assert_eq!(approver.user().role, Role::HospitalApprover);
            // An admin inviting in their own tenant writes the tenant chain only.
            let system = audit_actions(&pool, SYSTEM_TENANT).await;
            assert_eq!(system, ["user_invited", "user_enrolled", "user_invited"]);

            let second = users::create_user(
                &pool,
                &admin.actor(),
                scope,
                &email("admin2"),
                Role::HospitalAdmin,
            )
            .await;
            assert_eq!(second.err(), Some(UserError::NeedsApproval));
            let by_operator = users::create_user(
                &pool,
                &operator.actor(),
                scope,
                &email("admin3"),
                Role::HospitalAdmin,
            )
            .await;
            assert_eq!(by_operator.err(), Some(UserError::NeedsApproval));
            let operator_by_admin =
                users::create_user(&pool, &admin.actor(), None, &email("op"), Role::Operator).await;
            assert_eq!(operator_by_admin.err(), Some(UserError::Forbidden));
            let operator_by_operator =
                users::create_user(&pool, &operator.actor(), None, &email("op"), Role::Operator)
                    .await;
            assert_eq!(operator_by_operator.err(), Some(UserError::NeedsApproval));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn approver_cannot_create_users() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "noapprover").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let address = email("approver");
            let (_, token) = users::create_user(
                &pool,
                &admin.actor(),
                scope,
                &address,
                Role::HospitalApprover,
            )
            .await?;
            let approver = enrol(&pool, &address, &token, base + 120, base + 150).await;
            for role in [Role::HospitalApprover, Role::HospitalAdmin] {
                let result =
                    users::create_user(&pool, &approver.actor(), scope, &email("x"), role).await;
                assert_eq!(result.err(), Some(UserError::Forbidden));
            }
            Ok(())
        })
        .await
}

#[tokio::test]
async fn admin_cannot_create_in_other_tenant() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_a = tenant(&pool, "a").await;
            let tenant_b = tenant(&pool, "b").await;
            let admin = first_admin(&pool, &operator, tenant_a, base + 60).await;
            for target in [tenant_b, SYSTEM_TENANT, Uuid::new_v4()] {
                let result = users::create_user(
                    &pool,
                    &admin.actor(),
                    Some(TenantScope::new(target)),
                    &email("approver"),
                    Role::HospitalApprover,
                )
                .await;
                assert!(
                    matches!(result, Err(UserError::Forbidden | UserError::NotFound)),
                    "{:?}",
                    result.err()
                );
            }
            // An operator cannot put hospital users on the system tenant or
            // on a tenant that does not exist.
            for target in [SYSTEM_TENANT, Uuid::new_v4()] {
                let result = users::create_user(
                    &pool,
                    &operator.actor(),
                    Some(TenantScope::new(target)),
                    &email("admin"),
                    Role::HospitalAdmin,
                )
                .await;
                assert_eq!(result.err(), Some(UserError::NotFound));
            }
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE tenant_id = $1")
                .bind(tenant_b)
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 0);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn change_own_password_revokes_other_sessions() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "password").await;
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            // A second device: another live session of the same user.
            let other_token = "test-only-other-session-token";
            sqlx::query(
                "INSERT INTO sessions (token_hash, user_id, tenant_id, csrf_hash, created_at, \
                     last_seen_at, idle_expires_at, absolute_expires_at) \
                 VALUES ($1, $2, $3, $4, now(), now(), now() + interval '20 minutes', \
                         now() + interval '1 hour')",
            )
            .bind(Sha256::digest(other_token.as_bytes()).to_vec())
            .bind(admin.id)
            .bind(tenant_id)
            .bind(Sha256::digest(b"test-only-csrf").to_vec())
            .execute(&owner)
            .await?;
            let now = OffsetDateTime::now_utc();
            assert!(auth::authenticate(&pool, other_token, now).await?.is_some());

            let next = code(&admin.secret, now_secs() + 30);
            let wrong_password = users::change_own_password(
                &pool,
                admin.user(),
                "test-only-wrong-password",
                &next,
                NEW_PASSWORD,
            )
            .await;
            assert_eq!(wrong_password, Err(UserError::BadCredentials));
            let wrong_code = users::change_own_password(
                &pool,
                admin.user(),
                PASSWORD,
                &code(&admin.secret, base - 3600),
                NEW_PASSWORD,
            )
            .await;
            assert_eq!(wrong_code, Err(UserError::BadCredentials));
            let weak =
                users::change_own_password(&pool, admin.user(), PASSWORD, &next, "short").await;
            assert_eq!(weak, Err(UserError::WeakPassword));

            users::change_own_password(&pool, admin.user(), PASSWORD, &next, NEW_PASSWORD).await?;
            // The same code cannot be used twice (replay protection).
            let replay =
                users::change_own_password(&pool, admin.user(), NEW_PASSWORD, &next, PASSWORD)
                    .await;
            assert_eq!(replay, Err(UserError::BadCredentials));

            let now = OffsetDateTime::now_utc();
            assert!(auth::authenticate(&pool, other_token, now).await?.is_none());
            assert!(auth::authenticate(&pool, &admin.session.token, now)
                .await?
                .is_some());
            let later = now_secs() + 90;
            let old = login(&pool, &admin.email, PASSWORD, &admin.secret, later).await;
            assert!(matches!(old, Err(LoginError::Invalid)));
            login(&pool, &admin.email, NEW_PASSWORD, &admin.secret, later)
                .await
                .expect("the new password signs in");
            assert!(audit_actions(&pool, tenant_id)
                .await
                .contains(&"user_password_changed".to_owned()));
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn reenrol_totp_needs_current_code() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "reenrol").await;
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let new_secret = users::new_totp_secret();
            let soon = now_secs() + 30;
            let wrong_current = users::reenrol_own_totp(
                &pool,
                admin.user(),
                PASSWORD,
                &code(&admin.secret, base - 3600),
                &new_secret,
                &code(&new_secret, soon),
            )
            .await;
            assert_eq!(wrong_current, Err(UserError::BadCredentials));
            let wrong_new = users::reenrol_own_totp(
                &pool,
                admin.user(),
                PASSWORD,
                &code(&admin.secret, soon),
                &new_secret,
                &code(&new_secret, base - 3600),
            )
            .await;
            assert_eq!(wrong_new, Err(UserError::BadCredentials));
            let wrong_password = users::reenrol_own_totp(
                &pool,
                admin.user(),
                "test-only-wrong-password",
                &code(&admin.secret, soon),
                &new_secret,
                &code(&new_secret, soon),
            )
            .await;
            assert_eq!(wrong_password, Err(UserError::BadCredentials));

            users::reenrol_own_totp(
                &pool,
                admin.user(),
                PASSWORD,
                &code(&admin.secret, soon),
                &new_secret,
                &code(&new_secret, soon),
            )
            .await?;
            let later = now_secs() + 120;
            let old = login(&pool, &admin.email, PASSWORD, &admin.secret, later).await;
            assert!(matches!(old, Err(LoginError::Invalid)));
            login(&pool, &admin.email, PASSWORD, &new_secret, later)
                .await
                .expect("the new secret signs in");
            assert!(audit_actions(&pool, tenant_id)
                .await
                .contains(&"user_totp_reenrolled".to_owned()));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn system_tenant_is_invisible() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let a = tenant(&pool, "visible-a").await;
            let b = tenant(&pool, "visible-b").await;
            let mut expected = vec![a, b];
            expected.sort();

            let mut listed = portal::list_tenants(&pool)
                .await?
                .into_iter()
                .map(|tenant| tenant.id)
                .collect::<Vec<_>>();
            listed.sort();
            assert_eq!(listed, expected, "tenant list page");

            let mut connection = pool.acquire().await?;
            for tenant_id in [a, b] {
                scheduler::enqueue_dirty(&mut connection, tenant_id, tenant_id).await?;
            }
            drop(connection);
            let mut groups = scheduler::due_dirty_groups(&pool, OffsetDateTime::now_utc(), 100)
                .await?
                .into_iter()
                .map(|(tenant_id, _)| tenant_id)
                .collect::<Vec<_>>();
            groups.sort();
            assert_eq!(groups, expected, "scheduler group enumeration");

            // Stale pending policy requests in both tenants.
            for (tenant_id, start) in [(a, base + 60), (b, base + 120)] {
                let admin = first_admin(&pool, &operator, tenant_id, start).await;
                sqlx::query(
                    "INSERT INTO policies (tenant_id) VALUES ($1) ON CONFLICT DO NOTHING",
                )
                .bind(tenant_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO policy_requests (tenant_id, requested_by, base_policy, \
                         proposed_policy, weakened_fields, requested_at) \
                     VALUES ($1, $2, '{}', '{}', ARRAY['approval_mode'], \
                             now() - interval '30 days')",
                )
                .bind(tenant_id)
                .bind(admin.id)
                .execute(&owner)
                .await?;
            }
            let mut stale = policy::stale_request_tenants(&pool).await?;
            stale.sort();
            assert_eq!(stale, expected, "policy request enumeration");

            // The system row cannot own hospital data.
            let refused = [
                sqlx::query(
                    "INSERT INTO users (tenant_id, email, role, state) \
                     VALUES ($1, 'sys-admin@test-only.example', 'hospital_admin', 'invited')",
                )
                .bind(SYSTEM_TENANT)
                .execute(&pool)
                .await,
                sqlx::query(
                    "INSERT INTO boards (tenant_id, group_id, board_serial, display_name) \
                     VALUES ($1, $1, 'test-only-board', 'Board')",
                )
                .bind(SYSTEM_TENANT)
                .execute(&pool)
                .await,
                sqlx::query(
                    "INSERT INTO certificates (tenant_id, group_id, serial, kind, \
                         certificate_der, public_key_der, not_before, not_after) \
                     VALUES ($1, $1, 'abc', 'workstation', '\\x01', '\\x01', now(), \
                             now() + interval '1 day')",
                )
                .bind(SYSTEM_TENANT)
                .execute(&pool)
                .await,
                sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
                    .bind(SYSTEM_TENANT)
                    .execute(&pool)
                    .await,
                sqlx::query("INSERT INTO bundle_groups (tenant_id, group_id) VALUES ($1, $1)")
                    .bind(SYSTEM_TENANT)
                    .execute(&pool)
                    .await,
            ];
            for result in refused {
                let error = result.expect_err("system tenant refused");
                let code = error.as_database_error().and_then(|e| e.code());
                assert_eq!(code.as_deref(), Some("23514"), "{error:?}");
            }
            // The system row itself cannot be changed, removed or duplicated.
            for statement in [
                "UPDATE tenants SET display_name = 'x' WHERE is_system",
                "DELETE FROM tenants WHERE is_system",
                "UPDATE tenants SET is_system = true WHERE id <> '00000000-0000-0000-0000-000000000000'",
            ] {
                assert!(
                    sqlx::query(statement).execute(&pool).await.is_err(),
                    "{statement}"
                );
            }
            let hidden: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM tenants_visible WHERE id = $1",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            assert_eq!(hidden, 0);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn operator_actions_chain_on_system_tenant() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "chain").await;
            first_admin(&pool, &operator, tenant_id, base + 60).await;
            let actor: String = sqlx::query_scalar(
                "SELECT actor FROM audit WHERE tenant_id = $1 AND action = 'user_invited' \
                 ORDER BY chain_seq DESC LIMIT 1",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            assert_eq!(actor, format!("user:{}", operator.id));
            let console: String = sqlx::query_scalar(
                "SELECT actor FROM audit WHERE tenant_id = $1 ORDER BY chain_seq LIMIT 1",
            )
            .bind(SYSTEM_TENANT)
            .fetch_one(&pool)
            .await?;
            assert_eq!(console, "console");
            let status = audit::verify(&pool, TenantScope::new(SYSTEM_TENANT)).await?;
            assert!(status.is_valid(), "{status:?}");
            let csv = audit::export_csv(&pool, TenantScope::new(SYSTEM_TENANT)).await?;
            assert!(csv.contains("user_invited"));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn email_is_globally_unique_across_states() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_a = tenant(&pool, "unique-a").await;
            let tenant_b = tenant(&pool, "unique-b").await;
            let admin = first_admin(&pool, &operator, tenant_a, base + 60).await;
            let invited = email("invited");
            users::create_user(
                &pool,
                &admin.actor(),
                Some(TenantScope::new(tenant_a)),
                &invited,
                Role::HospitalApprover,
            )
            .await?;
            let disabled = email("disabled");
            let (disabled_id, _) = users::create_user(
                &pool,
                &admin.actor(),
                Some(TenantScope::new(tenant_a)),
                &disabled,
                Role::HospitalApprover,
            )
            .await?;
            sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
                .bind(disabled_id)
                .execute(&owner)
                .await?;
            for taken in [
                invited.clone(),
                invited.to_uppercase(),
                admin.email.clone(),
                disabled.clone(),
                operator.email.clone(),
            ] {
                let result = users::create_user(
                    &pool,
                    &operator.actor(),
                    Some(TenantScope::new(tenant_b)),
                    &taken,
                    Role::HospitalAdmin,
                )
                .await;
                assert_eq!(result.err(), Some(UserError::EmailTaken), "{taken}");
                let console =
                    users::create_user(&pool, &Actor::Console, None, &taken, Role::Operator).await;
                assert_eq!(console.err(), Some(UserError::EmailTaken), "{taken}");
            }
            let invalid = users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_b)),
                "no-at-sign",
                Role::HospitalAdmin,
            )
            .await;
            assert_eq!(invalid.err(), Some(UserError::InvalidEmail));
            Ok(())
        })
        .await
}

// ---------------------------------------------------------------------------
// Production gate I6, part 2 (Task 6): disable, enable, remove, role change,
// two-person requests, break-glass (`users::act`, `users::decide_request`,
// migration 0019).
// ---------------------------------------------------------------------------

/// A hospital approver of `tenant_id` created by `admin` and enrolled.
async fn approver(pool: &PgPool, admin: &Account, tenant_id: Uuid, base: u64) -> Account {
    let address = email("approver");
    let (_, token) = users::create_user(
        pool,
        &admin.actor(),
        Some(TenantScope::new(tenant_id)),
        &address,
        Role::HospitalApprover,
    )
    .await
    .expect("admin creates an approver");
    enrol(pool, &address, &token, base, base + 30).await
}

fn done_invite(outcome: ActOutcome) -> users::InviteToken {
    match outcome {
        ActOutcome::Done {
            invite: Some(token),
        } => token,
        other => panic!("expected Done with an invite, got {other:?}"),
    }
}

fn requested(outcome: ActOutcome) -> Uuid {
    match outcome {
        ActOutcome::Requested(id) => id,
        other => panic!("expected Requested, got {other:?}"),
    }
}

/// A further admin of `tenant_id`: requested by `admin`, approved by
/// `operator` (ruling 3), enrolled at `base`.
async fn second_admin(
    pool: &PgPool,
    admin: &Account,
    operator: &Account,
    tenant_id: Uuid,
    base: u64,
) -> Account {
    let address = email("admin2");
    let request = requested(
        users::act(
            pool,
            &admin.actor(),
            Some(TenantScope::new(tenant_id)),
            None,
            UserAction::Create {
                email: address.clone(),
                role: Role::HospitalAdmin,
            },
        )
        .await
        .expect("a further admin is requested"),
    );
    let token = done_invite(
        users::decide_request(pool, &operator.actor(), request, Decision::Approve)
            .await
            .expect("an operator approves"),
    );
    enrol(pool, &address, &token, base, base + 30).await
}

/// A second operator, created on the console while one exists, enrolled.
async fn second_operator(pool: &PgPool, base: u64) -> Account {
    let address = email("operator2");
    let (_, token) = users::create_user(pool, &Actor::Console, None, &address, Role::Operator)
        .await
        .expect("console creates the second operator");
    enrol(pool, &address, &token, base, base + 30).await
}

async fn state_of(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn session_alive(pool: &PgPool, account: &Account, timestamp: u64) -> bool {
    auth::authenticate(pool, &account.session.token, at(timestamp))
        .await
        .unwrap()
        .is_some()
}

async fn active_admins(pool: &PgPool, tenant_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM users \
         WHERE tenant_id = $1 AND role = 'hospital_admin' AND state = 'active'",
    )
    .bind(tenant_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn request_status(pool: &PgPool, table: &str, id: Uuid) -> (String, Option<Uuid>) {
    sqlx::query_as(&format!(
        "SELECT status, decided_by FROM {table} WHERE id = $1"
    ))
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// No address, token, TOTP secret or password anywhere in the audit.
async fn assert_audit_free_of(pool: &PgPool, secrets: &[&str]) {
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT actor, outcome, details::text FROM audit")
            .fetch_all(pool)
            .await
            .unwrap();
    for (actor, outcome, details) in rows {
        for secret in secrets {
            for field in [&actor, &outcome, &details] {
                assert!(!field.contains(secret), "audit leaks a secret: {field}");
            }
        }
    }
}

#[test]
fn needs_second_person_table() {
    use Role::{HospitalAdmin as Admin, HospitalApprover as Approver, Operator};
    let create = |role| UserAction::Create {
        email: "x@test-only.example".to_owned(),
        role,
    };
    // (action, target role, active operators, actor role (None = console),
    //  another admin in the tenant, target ever enrolled) -> two persons?
    type Row = (
        UserAction,
        Option<Role>,
        i64,
        Option<Role>,
        bool,
        bool,
        bool,
    );
    let rows: Vec<Row> = vec![
        // Ruling 3: the first admin of a tenant by an operator is single.
        (create(Admin), None, 1, Some(Operator), false, false, false),
        (create(Admin), None, 1, Some(Operator), true, false, true),
        (create(Admin), None, 1, Some(Admin), true, false, true),
        (create(Approver), None, 1, Some(Admin), true, false, false),
        // Further operators from the portal always need a second operator;
        // the console never files a request (override once two exist).
        (
            create(Operator),
            None,
            1,
            Some(Operator),
            false,
            false,
            true,
        ),
        (
            create(Operator),
            None,
            2,
            Some(Operator),
            false,
            false,
            true,
        ),
        (create(Operator), None, 1, None, false, false, false),
        (create(Operator), None, 2, None, false, false, false),
        // Enable: an admin is two-person (except the first admin by an
        // operator), an approver is not; an operator once two exist.
        (
            UserAction::Enable,
            Some(Admin),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::Enable,
            Some(Admin),
            1,
            Some(Operator),
            true,
            true,
            true,
        ),
        (
            UserAction::Enable,
            Some(Admin),
            1,
            Some(Operator),
            false,
            false,
            false,
        ),
        (
            UserAction::Enable,
            Some(Approver),
            1,
            Some(Admin),
            true,
            true,
            false,
        ),
        // Review finding 3: enabling an operator from the portal is always
        // two-person (below two active operators: the console's).
        (
            UserAction::Enable,
            Some(Operator),
            1,
            Some(Operator),
            false,
            true,
            true,
        ),
        (
            UserAction::Enable,
            Some(Operator),
            2,
            Some(Operator),
            false,
            true,
            true,
        ),
        // Role change to admin is two-person; to approver only for an
        // approver.
        (
            UserAction::ChangeRole(Admin),
            Some(Approver),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::ChangeRole(Admin),
            Some(Approver),
            1,
            Some(Operator),
            true,
            true,
            true,
        ),
        (
            UserAction::ChangeRole(Admin),
            Some(Approver),
            1,
            Some(Operator),
            false,
            true,
            false,
        ),
        // Review finding 2: demoting an admin is two-person.
        (
            UserAction::ChangeRole(Approver),
            Some(Admin),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::ChangeRole(Approver),
            Some(Admin),
            1,
            Some(Operator),
            false,
            true,
            true,
        ),
        // Disable / remove of an admin, of an operator once two exist.
        (
            UserAction::Disable,
            Some(Admin),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::Disable,
            Some(Admin),
            1,
            Some(Operator),
            false,
            true,
            true,
        ),
        (
            UserAction::Disable,
            Some(Approver),
            1,
            Some(Admin),
            true,
            true,
            false,
        ),
        (
            UserAction::Disable,
            Some(Approver),
            2,
            Some(Operator),
            true,
            true,
            false,
        ),
        (
            UserAction::Disable,
            Some(Operator),
            1,
            Some(Operator),
            false,
            true,
            false,
        ),
        (
            UserAction::Disable,
            Some(Operator),
            2,
            Some(Operator),
            false,
            true,
            true,
        ),
        (
            UserAction::Remove,
            Some(Admin),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::Remove,
            Some(Approver),
            1,
            Some(Admin),
            true,
            true,
            false,
        ),
        (
            UserAction::Remove,
            Some(Operator),
            1,
            Some(Operator),
            false,
            false,
            false,
        ),
        (
            UserAction::Remove,
            Some(Operator),
            3,
            Some(Operator),
            false,
            false,
            true,
        ),
        // Reset: always two-person, except re-inviting a never-enrolled
        // account its actor could have created alone.
        (
            UserAction::ResetCredentials,
            Some(Admin),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Approver),
            1,
            Some(Admin),
            true,
            true,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Approver),
            1,
            Some(Admin),
            true,
            false,
            false,
        ),
        (
            UserAction::ResetCredentials,
            Some(Admin),
            1,
            Some(Operator),
            false,
            false,
            false,
        ),
        (
            UserAction::ResetCredentials,
            Some(Admin),
            1,
            Some(Operator),
            true,
            false,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Admin),
            1,
            Some(Operator),
            false,
            true,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Admin),
            1,
            Some(Admin),
            true,
            false,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Operator),
            1,
            Some(Operator),
            false,
            false,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Operator),
            2,
            Some(Operator),
            false,
            true,
            true,
        ),
        (
            UserAction::ResetCredentials,
            Some(Operator),
            1,
            None,
            false,
            false,
            false,
        ),
    ];
    for (action, target_role, operators, actor_role, has_admin, enrolled, expected) in rows {
        assert_eq!(
            users::needs_second_person(
                &action,
                target_role,
                operators,
                actor_role,
                has_admin,
                enrolled,
                true
            ),
            expected,
            "{action:?} target={target_role:?} operators={operators} actor={actor_role:?} \
             has_admin={has_admin} enrolled={enrolled}"
        );
    }
    // Review finding 3: an Enable that issues an invite (no credentials)
    // follows the re-invite rule.
    // (target role, actor role, another admin, ever enrolled) -> two persons?
    let without_credentials = [
        (Approver, Admin, true, false, false),
        (Approver, Admin, true, true, true),
        (Admin, Operator, false, false, false),
        (Admin, Operator, true, false, true),
        (Admin, Admin, true, false, true),
        (Approver, Operator, true, false, true),
        (Operator, Operator, false, false, true),
    ];
    for (target, actor, has_admin, enrolled, expected) in without_credentials {
        assert_eq!(
            users::needs_second_person(
                &UserAction::Enable,
                Some(target),
                1,
                Some(actor),
                has_admin,
                enrolled,
                false
            ),
            expected,
            "Enable without credentials target={target:?} actor={actor:?} \
             has_admin={has_admin} enrolled={enrolled}"
        );
    }
    // UserAction's Debug never prints the address.
    assert!(!format!("{:?}", create(Admin)).contains("test-only.example"));
}

#[tokio::test]
async fn disable_approver_is_single_admin() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "disable-approver").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let approver = approver(&pool, &admin, tenant_id, base + 120).await;
            assert!(session_alive(&pool, &approver, base + 160).await);

            let outcome = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(approver.id),
                UserAction::Disable,
            )
            .await?;
            assert!(
                matches!(outcome, ActOutcome::Done { invite: None }),
                "{outcome:?}"
            );
            assert_eq!(state_of(&pool, approver.id).await, "disabled");
            assert!(!session_alive(&pool, &approver, base + 170).await);
            let again = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(approver.id),
                UserAction::Disable,
            )
            .await;
            assert_eq!(again.err(), Some(UserError::WrongState));

            // Enabling an account that kept its credentials makes it active.
            let outcome = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(approver.id),
                UserAction::Enable,
            )
            .await?;
            assert!(
                matches!(outcome, ActOutcome::Done { invite: None }),
                "{outcome:?}"
            );
            assert_eq!(state_of(&pool, approver.id).await, "active");
            login(
                &pool,
                &approver.email,
                PASSWORD,
                &approver.secret,
                base + 240,
            )
            .await
            .expect("re-enabled approver signs in");

            let tenant_actions = audit_actions(&pool, tenant_id).await;
            for action in ["user_disabled", "user_enabled"] {
                assert!(tenant_actions.iter().any(|a| a == action), "{action}");
            }
            // An admin acting in their own tenant: the tenant chain only.
            let system = audit_actions(&pool, SYSTEM_TENANT).await;
            assert!(!system.iter().any(|a| a == "user_disabled"), "{system:?}");

            // Nobody acts on themselves; approvers act on nobody; another
            // tenant is absent.
            let own = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(admin.id),
                UserAction::Disable,
            )
            .await;
            assert_eq!(own.err(), Some(UserError::Forbidden));
            let by_approver = users::act(
                &pool,
                &approver.actor(),
                scope,
                Some(admin.id),
                UserAction::Disable,
            )
            .await;
            assert_eq!(by_approver.err(), Some(UserError::Forbidden));
            let other = tenant(&pool, "other").await;
            let cross = users::act(
                &pool,
                &admin.actor(),
                Some(TenantScope::new(other)),
                Some(approver.id),
                UserAction::Disable,
            )
            .await;
            assert_eq!(cross.err(), Some(UserError::NotFound));
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn enable_without_credentials_returns_to_invited() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "enable-invited").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let address = email("approver");
            let (invitee, first_token) = users::create_user(
                &pool,
                &admin.actor(),
                scope,
                &address,
                Role::HospitalApprover,
            )
            .await?;
            users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(invitee),
                UserAction::Disable,
            )
            .await?;
            assert_eq!(state_of(&pool, invitee).await, "disabled");
            let token = done_invite(
                users::act(
                    &pool,
                    &admin.actor(),
                    scope,
                    Some(invitee),
                    UserAction::Enable,
                )
                .await?,
            );
            assert_eq!(state_of(&pool, invitee).await, "invited");
            // The invite issued before the disable is void.
            let secret = users::new_totp_secret();
            let stale = users::accept_invite(
                &pool,
                first_token.as_str(),
                PASSWORD,
                &secret,
                &code(&secret, base + 200),
                base + 200,
            )
            .await;
            assert_eq!(stale, Err(UserError::InvalidInvite));
            enrol(&pool, &address, &token, base + 260, base + 290).await;
            assert_eq!(state_of(&pool, invitee).await, "active");
            Ok(())
        })
        .await
}

#[tokio::test]
async fn disable_admin_needs_second_person() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "disable-admin").await;
            let scope = Some(TenantScope::new(tenant_id));
            let first = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let second = second_admin(&pool, &first, &operator, tenant_id, base + 120).await;
            let request = requested(
                users::act(
                    &pool,
                    &first.actor(),
                    scope,
                    Some(second.id),
                    UserAction::Disable,
                )
                .await?,
            );
            assert_eq!(state_of(&pool, second.id).await, "active");
            // One pending request per target.
            let duplicate = users::act(
                &pool,
                &first.actor(),
                scope,
                Some(second.id),
                UserAction::Remove,
            )
            .await;
            assert_eq!(duplicate.err(), Some(UserError::PendingExists));
            let own =
                users::decide_request(&pool, &first.actor(), request, Decision::Approve).await;
            assert_eq!(own.err(), Some(UserError::Forbidden), "the requester");
            let target =
                users::decide_request(&pool, &second.actor(), request, Decision::Approve).await;
            assert_eq!(target.err(), Some(UserError::Forbidden), "the target");
            let outcome =
                users::decide_request(&pool, &operator.actor(), request, Decision::Approve).await?;
            assert!(
                matches!(outcome, ActOutcome::Done { invite: None }),
                "{outcome:?}"
            );
            assert_eq!(state_of(&pool, second.id).await, "disabled");
            assert!(!session_alive(&pool, &second, base + 200).await);
            assert_eq!(
                request_status(&pool, "user_requests", request).await,
                ("applied".to_owned(), Some(operator.id))
            );
            let tenant_actions = audit_actions(&pool, tenant_id).await;
            for action in [
                "user_request_created",
                "user_request_approved",
                "user_disabled",
            ] {
                assert!(tenant_actions.iter().any(|a| a == action), "{action}");
            }
            // The operator acted on a hospital account: both chains.
            let system = audit_actions(&pool, SYSTEM_TENANT).await;
            assert!(system.iter().any(|a| a == "user_disabled"), "{system:?}");
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            assert!(audit::verify_chain(&pool, TenantScope::new(SYSTEM_TENANT)).await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn disable_revokes_sessions_and_cancels_requests() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "cancel").await;
            let scope = Some(TenantScope::new(tenant_id));
            let first = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let second = second_admin(&pool, &first, &operator, tenant_id, base + 120).await;
            let approver = approver(&pool, &first, tenant_id, base + 180).await;
            sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
                .bind(tenant_id)
                .execute(&pool)
                .await?;
            // Pending requests filed by `second`: a certificate request, a
            // revocation that already diverged in OpenBao (retry needed,
            // migration 0013), a policy change and an account change.
            let certificate_request = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO requests (id, tenant_id, requested_by, request_kind, \
                     certificate_kind, csr_der) \
                 VALUES ($1, $2, $3, 'issue', 'workstation', $4)",
            )
            .bind(certificate_request)
            .bind(tenant_id)
            .bind(second.id)
            .bind([0x30_u8, 0x00])
            .execute(&owner)
            .await?;
            let certificate: Uuid = sqlx::query_scalar(
                "INSERT INTO certificates (tenant_id, group_id, serial, kind, certificate_der, \
                     public_key_der, not_before, not_after) \
                 VALUES ($1, $1, '1a2b', 'workstation', $2, $2, now(), \
                         now() + interval '30 days') RETURNING id",
            )
            .bind(tenant_id)
            .bind([0x30_u8, 0x00])
            .fetch_one(&owner)
            .await?;
            let diverged = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO requests (id, tenant_id, certificate_id, requested_by, request_kind, \
                     certificate_kind, revocation_reason, revocation_scope, retry_needed, \
                     openbao_revoked_serials) \
                 VALUES ($1, $2, $4, $3, 'revocation', 'workstation', 'test-only', \
                         'certificate', true, ARRAY['1a2b'])",
            )
            .bind(diverged)
            .bind(tenant_id)
            .bind(second.id)
            .bind(certificate)
            .execute(&owner)
            .await?;
            let policy_request: Uuid = sqlx::query_scalar(
                "INSERT INTO policy_requests (tenant_id, requested_by, base_policy, \
                     proposed_policy, weakened_fields) \
                 VALUES ($1, $2, '{}', '{}', ARRAY['approval_mode']) RETURNING id",
            )
            .bind(tenant_id)
            .bind(second.id)
            .fetch_one(&owner)
            .await?;
            let user_request = requested(
                users::act(
                    &pool,
                    &second.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: email("admin3"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            // A device profile waiting for approval (migration 0023).
            let board: Uuid = sqlx::query_scalar(
                "INSERT INTO boards (tenant_id, group_id, board_serial, display_name) \
                 VALUES ($1, $1, 'cancel-board', 'Bed') RETURNING id",
            )
            .bind(tenant_id)
            .fetch_one(&owner)
            .await?;
            let profile: Uuid = sqlx::query_scalar(
                "INSERT INTO mdm_profiles (tenant_id, board_id, device_id, seq, body, signature, \
                     uploaded_by) \
                 VALUES ($1, $2, 'bed', 1, 'test-only', 'test-only', $3) RETURNING id",
            )
            .bind(tenant_id)
            .bind(board)
            .bind(second.id)
            .fetch_one(&owner)
            .await?;
            assert!(session_alive(&pool, &second, base + 240).await);

            // Disabling an admin is two-person; the operator applies it.
            let disable = requested(
                users::act(
                    &pool,
                    &first.actor(),
                    scope,
                    Some(second.id),
                    UserAction::Disable,
                )
                .await?,
            );
            users::decide_request(&pool, &operator.actor(), disable, Decision::Approve).await?;
            assert!(!session_alive(&pool, &second, base + 250).await);
            for (table, id) in [
                ("requests", certificate_request),
                ("policy_requests", policy_request),
                ("user_requests", user_request),
                ("mdm_profiles", profile),
            ] {
                assert_eq!(
                    request_status(&pool, table, id).await,
                    ("cancelled".to_owned(), Some(operator.id)),
                    "{table}"
                );
            }
            // The diverged revocation stays pending for an approver to
            // complete: OpenBao already revoked serials.
            assert_eq!(
                request_status(&pool, "requests", diverged).await,
                ("pending".to_owned(), None)
            );
            let client = certsvc::openbao::OpenBaoClient::new(
                "http://127.0.0.1:9",
                "certsvc-unused-test-only",
                certsvc::config::Environment::Test,
            )?;
            let approve = certsvc::issuance::approve(
                &pool,
                &client,
                certsvc::issuance::Actor::new(approver.id, tenant_id),
                certificate_request,
            )
            .await;
            assert!(
                matches!(approve, Err(certsvc::issuance::IssuanceError::Conflict)),
                "{approve:?}"
            );
            let user_approve =
                users::decide_request(&pool, &approver.actor(), user_request, Decision::Approve)
                    .await;
            assert_eq!(user_approve.err(), Some(UserError::Conflict));
            let actions = audit_actions(&pool, tenant_id).await;
            for action in [
                "request_cancelled",
                "policy_change_cancelled",
                "user_request_cancelled",
                "mdm_profile_cancelled",
            ] {
                assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
            }
            // A cancelled row never leaves its terminal state.
            let reopened = sqlx::query("UPDATE requests SET status = 'pending' WHERE id = $1")
                .bind(certificate_request)
                .execute(&pool)
                .await;
            assert!(reopened.is_err());
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn last_admin_cannot_be_disabled_or_removed() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "last-admin").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            for action in [
                UserAction::Disable,
                UserAction::Remove,
                UserAction::ChangeRole(Role::HospitalApprover),
            ] {
                let result =
                    users::act(&pool, &operator.actor(), scope, Some(admin.id), action).await;
                assert_eq!(result.err(), Some(UserError::LastAdmin));
            }
            assert_eq!(state_of(&pool, admin.id).await, "active");

            // The trigger refuses the same as the serving login by raw SQL.
            for statement in [
                "UPDATE users SET state = 'disabled' WHERE id = $1",
                "UPDATE users SET role = 'hospital_approver' WHERE id = $1",
                "UPDATE users SET state = 'removed', removed_at = now(), password_hash = NULL, \
                     totp_secret = NULL WHERE id = $1",
            ] {
                let error = sqlx::query(statement)
                    .bind(admin.id)
                    .execute(&pool)
                    .await
                    .expect_err("the trigger refuses");
                assert_eq!(
                    error.as_database_error().and_then(|e| e.code()).as_deref(),
                    Some("23514"),
                    "{statement}"
                );
                assert_eq!(UserError::from(error), UserError::LastAdmin, "{statement}");
            }
            // The last active operator: only another active operator could
            // act on it, so the code path cannot be reached; the trigger
            // and its error mapping hold the line.
            let error = sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
                .bind(operator.id)
                .execute(&pool)
                .await
                .expect_err("the trigger refuses");
            assert_eq!(UserError::from(error), UserError::LastOperator);
            let own = users::act(
                &pool,
                &operator.actor(),
                None,
                Some(operator.id),
                UserAction::Disable,
            )
            .await;
            assert_eq!(own.err(), Some(UserError::Forbidden));
            assert_eq!(state_of(&pool, operator.id).await, "active");
            Ok(())
        })
        .await
}

/// Review Focus 3: two cross requests against the only two admins, approved
/// concurrently, leave one active admin.
#[tokio::test]
async fn cross_disable_race_keeps_one_admin() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 2400;
            let operator = operator(&pool, base).await;
            let operator_2 = second_operator(&pool, base + 60).await;

            // As the brief states it: A requests "disable B", B requests
            // "disable A".  Whichever applies first cancels the other
            // (its requester is disabled), so the loser is LastAdmin or
            // Conflict.
            let tenant_id = tenant(&pool, "race").await;
            let scope = Some(TenantScope::new(tenant_id));
            let a = first_admin(&pool, &operator, tenant_id, base + 120).await;
            let b = second_admin(&pool, &a, &operator, tenant_id, base + 180).await;
            // Independent of A (the target of the request C decides, final
            // review I-1) and of B: held by a third admin T, who is then
            // disabled so that A and B are the last two admins.
            let t = second_admin(&pool, &a, &operator, tenant_id, base + 210).await;
            let c = approver(&pool, &t, tenant_id, base + 240).await;
            let disable_t = requested(
                users::act(&pool, &a.actor(), scope, Some(t.id), UserAction::Disable).await?,
            );
            users::decide_request(&pool, &operator.actor(), disable_t, Decision::Approve).await?;
            let disable_a = requested(
                users::act(&pool, &b.actor(), scope, Some(a.id), UserAction::Disable).await?,
            );
            let disable_b = requested(
                users::act(&pool, &a.actor(), scope, Some(b.id), UserAction::Disable).await?,
            );
            let (c_actor, operator_actor) = (c.actor(), operator.actor());
            let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(
                    users::decide_request(&pool, &c_actor, disable_a, Decision::Approve),
                    users::decide_request(&pool, &operator_actor, disable_b, Decision::Approve),
                )
            })
            .await?;
            let results = [first.map(|_| ()), second.map(|_| ())];
            assert_eq!(
                results.iter().filter(|r| r.is_ok()).count(),
                1,
                "{results:?}"
            );
            assert!(
                results
                    .iter()
                    .any(|r| matches!(r, Err(UserError::LastAdmin | UserError::Conflict))),
                "{results:?}"
            );
            assert_eq!(active_admins(&pool, tenant_id).await, 1);

            // Both requests filed by an operator: nothing cancels the other,
            // so the loser is exactly LastAdmin.
            let tenant_2 = tenant(&pool, "race-2").await;
            let scope_2 = Some(TenantScope::new(tenant_2));
            let a2 = first_admin(&pool, &operator, tenant_2, base + 300).await;
            let b2 = second_admin(&pool, &a2, &operator, tenant_2, base + 360).await;
            // Held by B2, so independent of A2, the target it decides on
            // (final review I-1).
            let c2 = approver(&pool, &b2, tenant_2, base + 420).await;
            let disable_a2 = requested(
                users::act(
                    &pool,
                    &operator.actor(),
                    scope_2,
                    Some(a2.id),
                    UserAction::Disable,
                )
                .await?,
            );
            let disable_b2 = requested(
                users::act(
                    &pool,
                    &operator.actor(),
                    scope_2,
                    Some(b2.id),
                    UserAction::Disable,
                )
                .await?,
            );
            let (c2_actor, operator_2_actor) = (c2.actor(), operator_2.actor());
            let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(
                    users::decide_request(&pool, &c2_actor, disable_a2, Decision::Approve),
                    users::decide_request(&pool, &operator_2_actor, disable_b2, Decision::Approve),
                )
            })
            .await?;
            let results = [first.map(|_| ()), second.map(|_| ())];
            assert_eq!(
                results.iter().filter(|r| r.is_ok()).count(),
                1,
                "{results:?}"
            );
            assert!(results.contains(&Err(UserError::LastAdmin)), "{results:?}");
            assert_eq!(active_admins(&pool, tenant_2).await, 1);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn reset_is_two_person_and_token_goes_to_approver() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1800;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "reset").await;
            let scope = Some(TenantScope::new(tenant_id));
            let first = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let second = second_admin(&pool, &first, &operator, tenant_id, base + 120).await;
            // Independent of the requester AND of the target (final review
            // I-1): held by a third admin an operator approved.
            let third = second_admin(&pool, &first, &operator, tenant_id, base + 150).await;
            let approver = approver(&pool, &third, tenant_id, base + 180).await;

            let request = requested(
                users::act(
                    &pool,
                    &first.actor(),
                    scope,
                    Some(second.id),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            let own =
                users::decide_request(&pool, &first.actor(), request, Decision::Approve).await;
            assert_eq!(own.err(), Some(UserError::Forbidden));
            let target =
                users::decide_request(&pool, &second.actor(), request, Decision::Approve).await;
            assert_eq!(target.err(), Some(UserError::Forbidden));
            assert!(session_alive(&pool, &second, base + 240).await);
            let token = done_invite(
                users::decide_request(&pool, &approver.actor(), request, Decision::Approve).await?,
            );
            assert_eq!(state_of(&pool, second.id).await, "invited");
            assert!(!session_alive(&pool, &second, base + 250).await);
            let old = login(&pool, &second.email, PASSWORD, &second.secret, base + 300).await;
            assert!(matches!(old, Err(LoginError::Invalid)), "{:?}", old.err());

            let secret = users::new_totp_secret();
            users::accept_invite(
                &pool,
                token.as_str(),
                NEW_PASSWORD,
                &secret,
                &code(&secret, base + 330),
                base + 330,
            )
            .await?;
            login(&pool, &second.email, NEW_PASSWORD, &secret, base + 360)
                .await
                .expect("the reset account signs in with its new factors");
            let actions = audit_actions(&pool, tenant_id).await;
            assert!(
                actions.iter().any(|a| a == "user_credentials_reset"),
                "{actions:?}"
            );
            assert_audit_free_of(
                &pool,
                &[
                    token.as_str(),
                    &secret,
                    &second.secret,
                    &second.email,
                    PASSWORD,
                    NEW_PASSWORD,
                ],
            )
            .await;
            Ok(())
        })
        .await
}

#[tokio::test]
async fn reinvite_of_invited_account() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1800;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "reinvite").await;
            let scope = Some(TenantScope::new(tenant_id));
            // An operator re-invites a tenant's first admin alone.
            let address = email("admin");
            let (invited_admin, lost) = users::create_user(
                &pool,
                &operator.actor(),
                scope,
                &address,
                Role::HospitalAdmin,
            )
            .await?;
            let fresh = done_invite(
                users::act(
                    &pool,
                    &operator.actor(),
                    scope,
                    Some(invited_admin),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            let secret = users::new_totp_secret();
            let stale = users::accept_invite(
                &pool,
                lost.as_str(),
                PASSWORD,
                &secret,
                &code(&secret, base + 60),
                base + 60,
            )
            .await;
            assert_eq!(stale, Err(UserError::InvalidInvite));
            let admin = enrol(&pool, &address, &fresh, base + 90, base + 120).await;

            // An admin re-invites an approver alone.
            let (invited_approver, _) = users::create_user(
                &pool,
                &admin.actor(),
                scope,
                &email("approver"),
                Role::HospitalApprover,
            )
            .await?;
            done_invite(
                users::act(
                    &pool,
                    &admin.actor(),
                    scope,
                    Some(invited_approver),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            // Re-inviting a further (never enrolled) admin is two-person.
            let pending_admin = requested(
                users::act(
                    &pool,
                    &admin.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: email("admin2"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let invite = done_invite(
                users::decide_request(&pool, &operator.actor(), pending_admin, Decision::Approve)
                    .await?,
            );
            drop(invite);
            let further: Uuid = sqlx::query_scalar(
                "SELECT id FROM users WHERE tenant_id = $1 AND role = 'hospital_admin' \
                   AND state = 'invited'",
            )
            .bind(tenant_id)
            .fetch_one(&pool)
            .await?;
            requested(
                users::act(
                    &pool,
                    &admin.actor(),
                    scope,
                    Some(further),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            // The console re-invites a never-enrolled operator.
            let (invited_operator, _) = users::create_user(
                &pool,
                &Actor::Console,
                None,
                &email("operator2"),
                Role::Operator,
            )
            .await?;
            done_invite(
                users::act(
                    &pool,
                    &Actor::Console,
                    None,
                    Some(invited_operator),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            // The console does nothing else through act.
            let console = users::act(
                &pool,
                &Actor::Console,
                scope,
                Some(admin.id),
                UserAction::Disable,
            )
            .await;
            assert_eq!(console.err(), Some(UserError::Forbidden));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn remove_tombstones_and_frees_email() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "remove").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let approver = approver(&pool, &admin, tenant_id, base + 120).await;
            let outcome = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(approver.id),
                UserAction::Remove,
            )
            .await?;
            assert!(
                matches!(outcome, ActOutcome::Done { invite: None }),
                "{outcome:?}"
            );
            let row: (String, String, Option<String>, Option<String>, bool) = sqlx::query_as(
                "SELECT state, email, password_hash, totp_secret, removed_at IS NOT NULL \
                 FROM users WHERE id = $1",
            )
            .bind(approver.id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                row,
                (
                    "removed".to_owned(),
                    format!("removed+{}@invalid", approver.id.simple()),
                    None,
                    None,
                    true
                )
            );
            assert!(!session_alive(&pool, &approver, base + 200).await);
            let again = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(approver.id),
                UserAction::Enable,
            )
            .await;
            assert_eq!(again.err(), Some(UserError::WrongState));
            // The original address can be invited again.
            users::create_user(
                &pool,
                &admin.actor(),
                scope,
                &approver.email,
                Role::HospitalApprover,
            )
            .await?;
            // The removed user's audit rows stay and still verify.
            let enrolled: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit WHERE tenant_id = $1 AND actor = $2",
            )
            .bind(tenant_id)
            .bind(format!("user:{}", approver.id))
            .fetch_one(&pool)
            .await?;
            assert!(enrolled >= 1);
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            let actions = audit_actions(&pool, tenant_id).await;
            assert!(actions.iter().any(|a| a == "user_removed"), "{actions:?}");
            assert_audit_free_of(&pool, &[&approver.email, &approver.secret, PASSWORD]).await;
            Ok(())
        })
        .await
}

#[tokio::test]
async fn role_change_revokes_sessions() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "role").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let approver = approver(&pool, &admin, tenant_id, base + 120).await;
            // Promotion to admin is two-person.
            let request = requested(
                users::act(
                    &pool,
                    &admin.actor(),
                    scope,
                    Some(approver.id),
                    UserAction::ChangeRole(Role::HospitalAdmin),
                )
                .await?,
            );
            users::decide_request(&pool, &operator.actor(), request, Decision::Approve).await?;
            let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id = $1")
                .bind(approver.id)
                .fetch_one(&pool)
                .await?;
            assert_eq!(role, "hospital_admin");
            assert!(!session_alive(&pool, &approver, base + 200).await);
            // Demotion of an admin is two-person too (review finding 2) and
            // revokes the new session.
            let promoted = login(
                &pool,
                &approver.email,
                PASSWORD,
                &approver.secret,
                base + 240,
            )
            .await
            .expect("promoted user signs in");
            let demotion = requested(
                users::act(
                    &pool,
                    &admin.actor(),
                    scope,
                    Some(approver.id),
                    UserAction::ChangeRole(Role::HospitalApprover),
                )
                .await?,
            );
            users::decide_request(&pool, &operator.actor(), demotion, Decision::Approve).await?;
            assert!(auth::authenticate(&pool, &promoted.token, at(base + 250))
                .await?
                .is_none());
            let same = users::act(
                &pool,
                &admin.actor(),
                scope,
                Some(approver.id),
                UserAction::ChangeRole(Role::HospitalApprover),
            )
            .await;
            assert_eq!(same.err(), Some(UserError::WrongState));
            let to_operator = users::act(
                &pool,
                &operator.actor(),
                scope,
                Some(approver.id),
                UserAction::ChangeRole(Role::Operator),
            )
            .await;
            assert_eq!(to_operator.err(), Some(UserError::Forbidden));
            let actions = audit_actions(&pool, tenant_id).await;
            assert_eq!(
                actions.iter().filter(|a| *a == "user_role_changed").count(),
                2,
                "{actions:?}"
            );
            Ok(())
        })
        .await
}

#[tokio::test]
async fn request_refuse_withdraw_expire() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "decide").await;
            let scope = Some(TenantScope::new(tenant_id));
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let approver = approver(&pool, &admin, tenant_id, base + 120).await;
            let file = |label: &'static str| {
                let pool = pool.clone();
                let actor = admin.actor();
                async move {
                    requested(
                        users::act(
                            &pool,
                            &actor,
                            scope,
                            None,
                            UserAction::Create {
                                email: email(label),
                                role: Role::HospitalAdmin,
                            },
                        )
                        .await
                        .unwrap(),
                    )
                }
            };

            // Refused: by someone else, with a reason.
            let refused = file("refused").await;
            let own = users::decide_request(
                &pool,
                &admin.actor(),
                refused,
                Decision::Refuse("test-only reason".to_owned()),
            )
            .await;
            assert_eq!(own.err(), Some(UserError::Forbidden));
            let empty = users::decide_request(
                &pool,
                &approver.actor(),
                refused,
                Decision::Refuse(" ".into()),
            )
            .await;
            assert_eq!(empty.err(), Some(UserError::InvalidReason));
            let outcome = users::decide_request(
                &pool,
                &approver.actor(),
                refused,
                Decision::Refuse("test-only reason".to_owned()),
            )
            .await?;
            assert!(
                matches!(outcome, ActOutcome::Done { invite: None }),
                "{outcome:?}"
            );

            // Withdrawn: by the requester only.
            let withdrawn = file("withdrawn").await;
            assert_eq!(
                users::withdraw_request(&pool, &approver.actor(), withdrawn).await,
                Err(UserError::Forbidden)
            );
            users::withdraw_request(&pool, &admin.actor(), withdrawn).await?;

            // Expired: by the sweep, and refused at approval when the sweep
            // has not run yet.
            let expired = file("expired").await;
            let stale = file("stale").await;
            sqlx::query(
                "UPDATE user_requests SET requested_at = now() - interval '8 days' \
                 WHERE id = ANY($1)",
            )
            .bind(vec![expired, stale])
            .execute(&owner)
            .await?;
            let late =
                users::decide_request(&pool, &operator.actor(), stale, Decision::Approve).await;
            assert_eq!(late.err(), Some(UserError::Expired));
            assert_eq!(users::expire_user_requests(&pool).await?, 1);
            assert_eq!(users::expire_user_requests(&pool).await?, 0);

            for (id, status) in [
                (refused, "refused"),
                (withdrawn, "withdrawn"),
                (expired, "expired"),
                (stale, "expired"),
            ] {
                assert_eq!(request_status(&pool, "user_requests", id).await.0, status);
                let approve =
                    users::decide_request(&pool, &operator.actor(), id, Decision::Approve).await;
                assert_eq!(approve.err(), Some(UserError::Conflict), "{status}");
            }
            let actions = audit_actions(&pool, tenant_id).await;
            for action in [
                "user_request_refused",
                "user_request_withdrawn",
                "user_request_expired",
            ] {
                assert!(actions.iter().any(|a| a == action), "{action}");
            }
            // A pending create of the same address is one request.
            let address = email("dup");
            let create = || UserAction::Create {
                email: address.clone(),
                role: Role::HospitalAdmin,
            };
            users::act(&pool, &admin.actor(), scope, None, create()).await?;
            let duplicate = users::act(&pool, &admin.actor(), scope, None, create()).await;
            assert_eq!(duplicate.err(), Some(UserError::PendingExists));
            Ok(())
        })
        .await
}

#[tokio::test]
async fn break_glass_reset_audits_on_both_chains_and_raises_banner() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "glass").await;
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let approver = approver(&pool, &admin, tenant_id, base + 120).await;
            assert_eq!(users::pending_break_glass(&pool, tenant_id).await?, 0);

            // The tenant's only admin lost both factors.
            let token = users::break_glass_reset(&pool, &admin.email.to_uppercase()).await?;
            assert_eq!(state_of(&pool, admin.id).await, "invited");
            assert!(!session_alive(&pool, &admin, base + 200).await);
            assert_eq!(users::pending_break_glass(&pool, tenant_id).await?, 1);
            assert!(audit_actions(&pool, tenant_id)
                .await
                .iter()
                .any(|a| a == "user_break_glass_reset"));
            assert!(audit_actions(&pool, SYSTEM_TENANT)
                .await
                .iter()
                .any(|a| a == "user_break_glass_reset"));
            let unknown = users::break_glass_reset(&pool, &email("nobody")).await;
            assert_eq!(unknown.err(), Some(UserError::NotFound));

            let secret = users::new_totp_secret();
            users::accept_invite(
                &pool,
                token.as_str(),
                NEW_PASSWORD,
                &secret,
                &code(&secret, base + 240),
                base + 240,
            )
            .await?;
            let session = login(&pool, &admin.email, NEW_PASSWORD, &secret, base + 270)
                .await
                .expect("the reset admin signs in");
            // The reset user cannot acknowledge their own break-glass.
            let own =
                users::acknowledge_break_glass(&pool, &Actor::User(session.user), tenant_id).await;
            assert_eq!(own.err(), Some(UserError::Forbidden));
            assert_eq!(users::pending_break_glass(&pool, tenant_id).await?, 1);
            assert_eq!(
                users::acknowledge_break_glass(&pool, &approver.actor(), tenant_id).await?,
                1
            );
            assert_eq!(users::pending_break_glass(&pool, tenant_id).await?, 0);
            assert!(audit_actions(&pool, tenant_id)
                .await
                .iter()
                .any(|a| a == "user_break_glass_acknowledged"));
            assert!(audit::verify_chain(&pool, TenantScope::new(tenant_id)).await?);
            assert!(audit::verify_chain(&pool, TenantScope::new(SYSTEM_TENANT)).await?);
            assert_audit_free_of(
                &pool,
                &[
                    token.as_str(),
                    &secret,
                    &admin.secret,
                    &admin.email,
                    PASSWORD,
                    NEW_PASSWORD,
                ],
            )
            .await;
            Ok(())
        })
        .await
}

#[tokio::test]
async fn operators_single_until_two_exist() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let first = operator(&pool, base).await;
            // With one operator nobody could approve a portal request.
            let alone = users::act(
                &pool,
                &first.actor(),
                None,
                None,
                UserAction::Create {
                    email: email("op"),
                    role: Role::Operator,
                },
            )
            .await;
            assert_eq!(alone.err(), Some(UserError::NoEligibleApprover));
            // The console creates the second without an override.
            let second = second_operator(&pool, base + 60).await;
            assert_eq!(users::pending_break_glass(&pool, SYSTEM_TENANT).await?, 0);
            assert!(!audit_actions(&pool, SYSTEM_TENANT)
                .await
                .iter()
                .any(|a| a == "user_console_override"));

            // With two, a portal operator files a request...
            let request = requested(
                users::act(
                    &pool,
                    &first.actor(),
                    None,
                    None,
                    UserAction::Create {
                        email: email("op3"),
                        role: Role::Operator,
                    },
                )
                .await?,
            );
            let own =
                users::decide_request(&pool, &first.actor(), request, Decision::Approve).await;
            assert_eq!(own.err(), Some(UserError::Forbidden));
            done_invite(
                users::decide_request(&pool, &second.actor(), request, Decision::Approve).await?,
            );
            // ...and the console still works, as an override.
            let (overridden, _) =
                users::create_user(&pool, &Actor::Console, None, &email("op4"), Role::Operator)
                    .await?;
            assert!(audit_actions(&pool, SYSTEM_TENANT)
                .await
                .iter()
                .any(|a| a == "user_console_override"));
            assert_eq!(users::pending_break_glass(&pool, SYSTEM_TENANT).await?, 1);
            done_invite(
                users::act(
                    &pool,
                    &Actor::Console,
                    None,
                    None,
                    UserAction::Create {
                        email: email("op5"),
                        role: Role::Operator,
                    },
                )
                .await?,
            );
            assert_eq!(users::pending_break_glass(&pool, SYSTEM_TENANT).await?, 2);
            // A hospital user cannot acknowledge operator-level markers.
            let tenant_id = tenant(&pool, "ops").await;
            let admin = first_admin(&pool, &first, tenant_id, base + 120).await;
            let hospital =
                users::acknowledge_break_glass(&pool, &admin.actor(), SYSTEM_TENANT).await;
            assert_eq!(hospital.err(), Some(UserError::NotFound));
            assert_eq!(
                users::acknowledge_break_glass(&pool, &second.actor(), SYSTEM_TENANT).await?,
                2
            );
            assert_eq!(users::pending_break_glass(&pool, SYSTEM_TENANT).await?, 0);
            let state = state_of(&pool, overridden).await;
            assert_eq!(state, "invited");
            assert!(audit::verify_chain(&pool, TenantScope::new(SYSTEM_TENANT)).await?);
            Ok(())
        })
        .await
}

/// Task 5 review item a: one token, two concurrent acceptances, one wins.
#[tokio::test]
async fn concurrent_accept_invite_is_single_use() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "concurrent").await;
            let (_, token) = users::create_user(
                &pool,
                &operator.actor(),
                Some(TenantScope::new(tenant_id)),
                &email("admin"),
                Role::HospitalAdmin,
            )
            .await?;
            let first_secret = users::new_totp_secret();
            let second_secret = users::new_totp_secret();
            let (first_code, second_code) = (
                code(&first_secret, base + 60),
                code(&second_secret, base + 60),
            );
            let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(
                    users::accept_invite(
                        &pool,
                        token.as_str(),
                        PASSWORD,
                        &first_secret,
                        &first_code,
                        base + 60,
                    ),
                    users::accept_invite(
                        &pool,
                        token.as_str(),
                        NEW_PASSWORD,
                        &second_secret,
                        &second_code,
                        base + 60,
                    ),
                )
            })
            .await?;
            let results = [first.map(|_| ()), second.map(|_| ())];
            assert_eq!(
                results.iter().filter(|r| r.is_ok()).count(),
                1,
                "{results:?}"
            );
            assert!(
                results.contains(&Err(UserError::InvalidInvite)),
                "{results:?}"
            );
            Ok(())
        })
        .await
}

// ---------------------------------------------------------------------------
// Task 6 review, fix round 1.
// ---------------------------------------------------------------------------

/// Review finding 1 (ruling): whoever created a person's current enrolment
/// invite, or whose current enrolment invite that person created, is not
/// their second person.  Operators are exempt towards hospital users.
#[tokio::test]
async fn inviter_relationship_blocks_approval() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 2400;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "inviter").await;
            let scope = Some(TenantScope::new(tenant_id));
            let a = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let b = second_admin(&pool, &a, &operator, tenant_id, base + 120).await;
            let p = approver(&pool, &a, tenant_id, base + 180).await; // invited by A
            let q = approver(&pool, &b, tenant_id, base + 240).await; // invited by B
            sqlx::query("INSERT INTO policies (tenant_id) VALUES ($1)")
                .bind(tenant_id)
                .execute(&pool)
                .await?;
            let create = |label: &'static str| UserAction::Create {
                email: email(label),
                role: Role::HospitalAdmin,
            };

            // (i) A's requests are not P's to approve: user, certificate and
            // policy requests alike.  Refusing stays allowed.
            let a_request =
                requested(users::act(&pool, &a.actor(), scope, None, create("x")).await?);
            let by_p = users::decide_request(&pool, &p.actor(), a_request, Decision::Approve).await;
            assert_eq!(by_p.err(), Some(UserError::NotIndependent));
            let certificate_request = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO requests (id, tenant_id, requested_by, request_kind, \
                     certificate_kind, csr_der) \
                 VALUES ($1, $2, $3, 'issue', 'workstation', $4)",
            )
            .bind(certificate_request)
            .bind(tenant_id)
            .bind(a.id)
            .bind([0x30_u8, 0x00])
            .execute(&owner)
            .await?;
            // An unreachable OpenBao: a refusal must come before any call.
            let client = certsvc::openbao::OpenBaoClient::new(
                "http://127.0.0.1:9",
                "certsvc-unused-test-only",
                certsvc::config::Environment::Test,
            )?;
            let certificate = certsvc::issuance::approve(
                &pool,
                &client,
                certsvc::issuance::Actor::new(p.id, tenant_id),
                certificate_request,
            )
            .await;
            assert!(
                matches!(
                    certificate,
                    Err(certsvc::issuance::IssuanceError::NotIndependent)
                ),
                "{certificate:?}"
            );
            let started: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit WHERE tenant_id = $1 AND action LIKE 'certificate_%'",
            )
            .bind(tenant_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(started, 0, "no started row before the refusal");
            let policy_request: Uuid = sqlx::query_scalar(
                "INSERT INTO policy_requests (tenant_id, requested_by, base_policy, \
                     proposed_policy, weakened_fields) \
                 VALUES ($1, $2, '{}', '{}', ARRAY['approval_mode']) RETURNING id",
            )
            .bind(tenant_id)
            .bind(a.id)
            .fetch_one(&owner)
            .await?;
            let policy = policy::decide_request(
                &pool,
                TenantScope::new(tenant_id),
                p.id,
                policy_request,
                policy::PolicyDecision::Approve,
                None,
            )
            .await;
            assert!(
                matches!(policy, Err(policy::PolicyRequestError::NotIndependent)),
                "{policy:?}"
            );
            users::decide_request(
                &pool,
                &p.actor(),
                a_request,
                Decision::Refuse("test-only reason".to_owned()),
            )
            .await?;

            // (ii) B's request is P's to approve.
            let b_request =
                requested(users::act(&pool, &b.actor(), scope, None, create("y")).await?);
            done_invite(
                users::decide_request(&pool, &p.actor(), b_request, Decision::Approve).await?,
            );

            // (iii) B's reset of A is not P's to decide (A enrolled P: final
            // review I-1, the target rule); an operator approves it.
            let reset = requested(
                users::act(
                    &pool,
                    &b.actor(),
                    scope,
                    Some(a.id),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            let by_p = users::decide_request(&pool, &p.actor(), reset, Decision::Approve).await;
            assert_eq!(by_p.err(), Some(UserError::NotIndependent));
            let token = done_invite(
                users::decide_request(&pool, &operator.actor(), reset, Decision::Approve).await?,
            );
            let a_again = enrol(&pool, &a.email, &token, base + 300, base + 330).await;
            let later =
                requested(users::act(&pool, &a_again.actor(), scope, None, create("z")).await?);
            let by_p = users::decide_request(&pool, &p.actor(), later, Decision::Approve).await;
            assert_eq!(by_p.err(), Some(UserError::NotIndependent));
            done_invite(users::decide_request(&pool, &q.actor(), later, Decision::Approve).await?);

            // (iv) The operator who holds B's enrolment approves B's request.
            let b_again = requested(users::act(&pool, &b.actor(), scope, None, create("v")).await?);
            done_invite(
                users::decide_request(&pool, &operator.actor(), b_again, Decision::Approve).await?,
            );
            Ok(())
        })
        .await
}

/// Review finding 1 (v): between operators the rule applies too.
#[tokio::test]
async fn inviter_relationship_between_operators() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let o1 = operator(&pool, base).await;
            let o2 = second_operator(&pool, base + 60).await;
            let address = email("op3");
            let request = requested(
                users::act(
                    &pool,
                    &o1.actor(),
                    None,
                    None,
                    UserAction::Create {
                        email: address.clone(),
                        role: Role::Operator,
                    },
                )
                .await?,
            );
            // (5) Two console-created operators approve each other.
            let token = done_invite(
                users::decide_request(&pool, &o2.actor(), request, Decision::Approve).await?,
            );
            let o3 = enrol(&pool, &address, &token, base + 120, base + 150).await;
            let o3_request = requested(
                users::act(
                    &pool,
                    &o3.actor(),
                    None,
                    None,
                    UserAction::Create {
                        email: email("op4"),
                        role: Role::Operator,
                    },
                )
                .await?,
            );
            let by_o2 =
                users::decide_request(&pool, &o2.actor(), o3_request, Decision::Approve).await;
            assert_eq!(by_o2.err(), Some(UserError::NotIndependent));
            done_invite(
                users::decide_request(&pool, &o1.actor(), o3_request, Decision::Approve).await?,
            );
            Ok(())
        })
        .await
}

/// Review finding 2: demote-then-disable would defeat the admin rule.
#[tokio::test]
async fn demoting_an_admin_is_two_person() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "demote").await;
            let scope = Some(TenantScope::new(tenant_id));
            let a = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let b = second_admin(&pool, &a, &operator, tenant_id, base + 120).await;
            let outcome = users::act(
                &pool,
                &a.actor(),
                scope,
                Some(b.id),
                UserAction::ChangeRole(Role::HospitalApprover),
            )
            .await?;
            assert!(matches!(outcome, ActOutcome::Requested(_)), "{outcome:?}");
            let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id = $1")
                .bind(b.id)
                .fetch_one(&pool)
                .await?;
            assert_eq!(role, "hospital_admin");
            Ok(())
        })
        .await
}

/// Review finding 3: the only operator cannot mint a second operator
/// identity by disabling and enabling a never-enrolled invited operator.
#[tokio::test]
async fn sole_operator_cannot_enable_invited_operator() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 600;
            let operator = operator(&pool, base).await;
            let (invited, _) =
                users::create_user(&pool, &Actor::Console, None, &email("op2"), Role::Operator)
                    .await?;
            users::act(
                &pool,
                &operator.actor(),
                None,
                Some(invited),
                UserAction::Disable,
            )
            .await?;
            let enabled = users::act(
                &pool,
                &operator.actor(),
                None,
                Some(invited),
                UserAction::Enable,
            )
            .await;
            assert_eq!(enabled.err(), Some(UserError::NoEligibleApprover));
            assert_eq!(state_of(&pool, invited).await, "disabled");
            // The console may (it creates operators).
            done_invite(
                users::act(
                    &pool,
                    &Actor::Console,
                    None,
                    Some(invited),
                    UserAction::Enable,
                )
                .await?,
            );
            Ok(())
        })
        .await
}

/// Review finding 4: the last-admin trigger holds for two concurrent raw
/// transactions as the serving login, at READ COMMITTED and REPEATABLE READ.
#[tokio::test]
async fn last_admin_trigger_holds_under_concurrency() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1800;
            let operator = operator(&pool, base).await;
            for (offset, isolation) in [(60, "READ COMMITTED"), (300, "REPEATABLE READ")] {
                let tenant_id = tenant(&pool, "trigger").await;
                let a = first_admin(&pool, &operator, tenant_id, base + offset).await;
                let b = second_admin(&pool, &a, &operator, tenant_id, base + offset + 60).await;
                let mut first = pool.begin().await?;
                let mut second = pool.begin().await?;
                for (transaction, id) in [(&mut first, a.id), (&mut second, b.id)] {
                    sqlx::query(&format!("SET TRANSACTION ISOLATION LEVEL {isolation}"))
                        .execute(&mut **transaction)
                        .await?;
                    sqlx::query("UPDATE users SET state = 'disabled' WHERE id = $1")
                        .bind(id)
                        .execute(&mut **transaction)
                        .await?;
                }
                let committed = [first.commit().await.is_ok(), second.commit().await.is_ok()];
                let count = committed.iter().filter(|ok| **ok).count();
                assert!(count <= 1, "{isolation}: {committed:?}");
                if isolation == "READ COMMITTED" {
                    assert_eq!(count, 1, "{isolation}: {committed:?}");
                }
                assert!(active_admins(&pool, tenant_id).await >= 1, "{isolation}");
            }
            // Moving the last admin out of its tenant is taking it away too.
            let tenant_id = tenant(&pool, "move").await;
            let other = tenant(&pool, "move-to").await;
            let last = first_admin(&pool, &operator, tenant_id, base + 600).await;
            let moved = sqlx::query("UPDATE users SET tenant_id = $2 WHERE id = $1")
                .bind(last.id)
                .bind(other)
                .execute(&pool)
                .await;
            assert!(moved.is_err(), "the last admin cannot move tenants");
            assert_eq!(active_admins(&pool, tenant_id).await, 1);
            Ok(())
        })
        .await
}

/// Review items 5 and 6: read functions for the Task 7 pages.
#[tokio::test]
async fn list_functions_and_operator_banner() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1200;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "lists").await;
            let scope = TenantScope::new(tenant_id);
            let admin = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let approver = approver(&pool, &admin, tenant_id, base + 120).await;

            let listed = users::list_users(&pool, scope).await?;
            assert_eq!(listed.len(), 2);
            assert!(listed.iter().any(|u| u.id == admin.id
                && u.role == Role::HospitalAdmin
                && u.email == admin.email));
            assert!(!format!("{listed:?}").contains("test-only.example"));
            let operators = users::list_operators(&pool).await?;
            assert_eq!(
                operators.iter().map(|u| u.id).collect::<Vec<_>>(),
                [operator.id]
            );

            let request = requested(
                users::act(
                    &pool,
                    &admin.actor(),
                    Some(scope),
                    None,
                    UserAction::Create {
                        email: email("admin2"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let pending =
                users::list_user_requests(&pool, Some(scope), Some("pending"), 10).await?;
            assert_eq!(pending.iter().map(|r| r.id).collect::<Vec<_>>(), [request]);
            assert!(
                users::list_user_requests(&pool, Some(scope), Some("applied"), 10)
                    .await?
                    .is_empty()
            );
            assert!(users::list_user_requests(&pool, None, None, 10)
                .await?
                .is_empty());
            let one = users::get_user_request(&pool, Some(scope), request)
                .await?
                .expect("visible in its tenant");
            assert_eq!(one.requested_by, admin.id);
            assert_eq!(one.status, "pending");
            assert!(users::get_user_request(&pool, None, request)
                .await?
                .is_none());

            // A hospital break-glass shows on the operator page too.
            users::break_glass_reset(&pool, &approver.email).await?;
            assert_eq!(
                users::pending_break_glass_all(&pool).await?,
                vec![(tenant_id, 1)]
            );
            Ok(())
        })
        .await
}

/// Fix round 2 (ruling): the inviter relationship is transitive.  holder(u)
/// is whoever created u's current enrolment invite; two accounts are
/// related when one is in the other's holder chain or the chains share an
/// account.  Operators end a hospital user's chain (never an ancestor).
#[tokio::test]
async fn inviter_chains_are_transitive() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 2400;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "chain").await;
            let scope = Some(TenantScope::new(tenant_id));
            let a = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let b = second_admin(&pool, &a, &operator, tenant_id, base + 120).await;
            let create = |label: &'static str| UserAction::Create {
                email: email(label),
                role: Role::HospitalAdmin,
            };
            // B requests admin X; A approves and holds X's token.
            let x_address = email("x");
            let x_request = requested(
                users::act(
                    &pool,
                    &b.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: x_address.clone(),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let x_token = done_invite(
                users::decide_request(&pool, &a.actor(), x_request, Decision::Approve).await?,
            );
            let x = enrol(&pool, &x_address, &x_token, base + 180, base + 210).await;
            // A also creates approver P alone: holder(P) = holder(X) = A.
            let p = approver(&pool, &a, tenant_id, base + 240).await;

            // (2) Depth two: X creates approver P2 alone; A's request is not
            // P2's to approve (A holds X holds P2).
            let p2 = approver(&pool, &x, tenant_id, base + 300).await;
            let from_a = requested(users::act(&pool, &a.actor(), scope, None, create("s2")).await?);
            let by_p2 = users::decide_request(&pool, &p2.actor(), from_a, Decision::Approve).await;
            assert_eq!(by_p2.err(), Some(UserError::NotIndependent), "depth two");

            // (1) Siblings: X's request is not P's to approve.
            let from_x = requested(users::act(&pool, &x.actor(), scope, None, create("s1")).await?);
            let by_p = users::decide_request(&pool, &p.actor(), from_x, Decision::Approve).await;
            assert_eq!(by_p.err(), Some(UserError::NotIndependent), "siblings");

            // (3) A and B were both held by the operator: not related.
            done_invite(users::decide_request(&pool, &b.actor(), from_a, Decision::Approve).await?);
            // (4) An operator approves a hospital request whatever the chains.
            done_invite(
                users::decide_request(&pool, &operator.actor(), from_x, Decision::Approve).await?,
            );

            // (6) A cycle fabricated by the owner: X holds B and B holds X.
            // The query terminates and the pair reads as related.
            let invite = |user: Uuid, creator: Uuid| {
                let owner = owner.clone();
                async move {
                    let id: Uuid = sqlx::query_scalar(
                        "INSERT INTO user_invites (user_id, token_hash, purpose, created_by, \
                             expires_at, used_at, accepted_at) \
                         VALUES ($1, $2, 'invite', $3, now(), now(), now()) RETURNING id",
                    )
                    .bind(user)
                    .bind(Sha256::digest(Uuid::new_v4().as_bytes()).to_vec())
                    .bind(creator)
                    .fetch_one(&owner)
                    .await
                    .unwrap();
                    sqlx::query("UPDATE users SET enrolled_invite_id = $2 WHERE id = $1")
                        .bind(user)
                        .bind(id)
                        .execute(&owner)
                        .await
                        .unwrap();
                }
            };
            invite(b.id, x.id).await;
            invite(x.id, b.id).await;
            let from_b = requested(users::act(&pool, &b.actor(), scope, None, create("s3")).await?);
            let x_actor = x.actor();
            let cycle = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                users::decide_request(&pool, &x_actor, from_b, Decision::Approve),
            )
            .await?;
            assert_eq!(cycle.err(), Some(UserError::NotIndependent), "cycle");
            Ok(())
        })
        .await
}

// ---------------------------------------------------------------------------
// Final whole-branch review I-1 / I-2 (2026-11-27).
// ---------------------------------------------------------------------------

/// Final review I-1: an account related to the TARGET of a request decides
/// it neither way.  H1 enrols approver P himself; H2 files "disable H1"; P
/// may not refuse it (a terminal veto of H1's own removal) nor approve it.
/// An approver independent of H1, or an operator, decides it.
#[tokio::test]
async fn decider_must_be_independent_of_the_target() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 1800;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "veto").await;
            let scope = Some(TenantScope::new(tenant_id));
            let h1 = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let h2 = second_admin(&pool, &h1, &operator, tenant_id, base + 120).await;
            let p = approver(&pool, &h1, tenant_id, base + 180).await; // H1 holds P
            let q = approver(&pool, &h2, tenant_id, base + 240).await; // H2 holds Q
            let disable = requested(
                users::act(&pool, &h2.actor(), scope, Some(h1.id), UserAction::Disable).await?,
            );
            let refused = users::decide_request(
                &pool,
                &p.actor(),
                disable,
                Decision::Refuse("test-only veto".to_owned()),
            )
            .await;
            assert_eq!(refused.err(), Some(UserError::NotIndependent), "refusal");
            let approved =
                users::decide_request(&pool, &p.actor(), disable, Decision::Approve).await;
            assert_eq!(approved.err(), Some(UserError::NotIndependent), "approval");
            assert_eq!(
                request_status(&pool, "user_requests", disable).await,
                ("pending".to_owned(), None)
            );
            // Q is independent of H1 (target): Q may refuse it.
            users::decide_request(
                &pool,
                &q.actor(),
                disable,
                Decision::Refuse("test-only reason".to_owned()),
            )
            .await?;
            assert_eq!(
                request_status(&pool, "user_requests", disable).await,
                ("refused".to_owned(), Some(q.id))
            );
            // Final review S-2: the refusal reason is on the chain, as for
            // certificate refusals (`request_refused` details.reason).
            let reason: Option<String> = sqlx::query_scalar(
                "SELECT details->>'reason' FROM audit \
                 WHERE tenant_id = $1 AND action = 'user_request_refused' \
                   AND details->>'request_id' = $2::text",
            )
            .bind(tenant_id)
            .bind(disable)
            .fetch_one(&pool)
            .await?;
            assert_eq!(reason.as_deref(), Some("test-only reason"));
            // Filed again: P still decides it neither way; an operator does.
            let again = requested(
                users::act(&pool, &h2.actor(), scope, Some(h1.id), UserAction::Remove).await?,
            );
            let refused = users::decide_request(
                &pool,
                &p.actor(),
                again,
                Decision::Refuse("test-only veto".to_owned()),
            )
            .await;
            assert_eq!(refused.err(), Some(UserError::NotIndependent));
            users::decide_request(&pool, &operator.actor(), again, Decision::Approve).await?;
            assert_eq!(state_of(&pool, h1.id).await, "removed");
            Ok(())
        })
        .await
}

/// Owner-only fixture: an ACCEPTED invite of `user` created by `creator`,
/// made the account's current enrolment (what a completed reset leaves).
async fn fabricate_accepted_invite(owner: &PgPool, user: Uuid, creator: Uuid) {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO user_invites (user_id, token_hash, purpose, created_by, \
             expires_at, used_at, accepted_at) \
         VALUES ($1, $2, 'reset', $3, now(), now(), now()) RETURNING id",
    )
    .bind(user)
    .bind(Sha256::digest(Uuid::new_v4().as_bytes()).to_vec())
    .bind(creator)
    .fetch_one(owner)
    .await
    .unwrap();
    sqlx::query("UPDATE users SET enrolled_invite_id = $2 WHERE id = $1")
        .bind(user)
        .bind(id)
        .execute(owner)
        .await
        .unwrap();
}

/// Final review I-2, shedding by reset: H1 controls approver P, P holds the
/// token of admin X (an honest request of H2), then an honest two-person
/// reset re-parents P.  H1 stays in the holder chains of P and X: neither
/// approves for H1.
#[tokio::test]
async fn reset_does_not_shed_an_ancestor() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, _owner| async move {
            let base = now_secs() - 2400;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "shed-reset").await;
            let scope = Some(TenantScope::new(tenant_id));
            let h1 = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let h2 = second_admin(&pool, &h1, &operator, tenant_id, base + 120).await;
            let p = approver(&pool, &h1, tenant_id, base + 180).await;
            let x_address = email("x");
            let x_request = requested(
                users::act(
                    &pool,
                    &h2.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: x_address.clone(),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let x_token = done_invite(
                users::decide_request(&pool, &p.actor(), x_request, Decision::Approve).await?,
            );
            let x = enrol(&pool, &x_address, &x_token, base + 240, base + 270).await;
            // The honest reset of P: H2 files, an operator approves.
            let reset = requested(
                users::act(
                    &pool,
                    &h2.actor(),
                    scope,
                    Some(p.id),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            let p_token = done_invite(
                users::decide_request(&pool, &operator.actor(), reset, Decision::Approve).await?,
            );
            let p = enrol(&pool, &p.email, &p_token, base + 300, base + 330).await;
            let from_h1 = requested(
                users::act(
                    &pool,
                    &h1.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: email("y"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            for (who, account) in [("X", &x), ("P", &p)] {
                let decided =
                    users::decide_request(&pool, &account.actor(), from_h1, Decision::Approve)
                        .await;
                assert_eq!(decided.err(), Some(UserError::NotIndependent), "{who}");
            }
            assert_eq!(
                request_status(&pool, "user_requests", from_h1).await,
                ("pending".to_owned(), None)
            );
            Ok(())
        })
        .await
}

/// Final review I-2, shedding by cycle: X (held by P, held by H1) approving
/// H2's reset of P would give P <- X <- P.  The decider is related to the
/// target (I-1), and even a cycle fabricated in the database does not hide
/// H1: every accepted invite is an edge.
#[tokio::test]
async fn cycle_does_not_shed_an_ancestor() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 2400;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "shed-cycle").await;
            let scope = Some(TenantScope::new(tenant_id));
            let h1 = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let h2 = second_admin(&pool, &h1, &operator, tenant_id, base + 120).await;
            let p = approver(&pool, &h1, tenant_id, base + 180).await;
            let x_address = email("x");
            let x_request = requested(
                users::act(
                    &pool,
                    &h2.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: x_address.clone(),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            let x_token = done_invite(
                users::decide_request(&pool, &p.actor(), x_request, Decision::Approve).await?,
            );
            let x = enrol(&pool, &x_address, &x_token, base + 240, base + 270).await;
            let reset = requested(
                users::act(
                    &pool,
                    &h2.actor(),
                    scope,
                    Some(p.id),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            let by_x = users::decide_request(&pool, &x.actor(), reset, Decision::Approve).await;
            assert_eq!(
                by_x.err(),
                Some(UserError::NotIndependent),
                "X decides about P"
            );
            // The cycle anyway (a compromised service, or history from
            // before this rule): P's current enrolment held by X.
            fabricate_accepted_invite(&owner, p.id, x.id).await;
            let from_h1 = requested(
                users::act(
                    &pool,
                    &h1.actor(),
                    scope,
                    None,
                    UserAction::Create {
                        email: email("y"),
                        role: Role::HospitalAdmin,
                    },
                )
                .await?,
            );
            for (who, account) in [("X", &x), ("P", &p)] {
                let decided = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    users::decide_request(&pool, &account.actor(), from_h1, Decision::Approve),
                )
                .await?;
                assert_eq!(decided.err(), Some(UserError::NotIndependent), "{who}");
            }
            Ok(())
        })
        .await
}

/// The legitimate history behind the old "current invite only" rule: A
/// invited P, later P approved B's reset of A (possible before the target
/// rule of I-1, so fabricated here as the history it left).  A and P are
/// related both ways (correct), and each can still be decided for by an
/// independent third account or an operator.
#[tokio::test]
async fn reset_history_keeps_independent_third_parties() -> TestResult {
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let base = now_secs() - 2400;
            let operator = operator(&pool, base).await;
            let tenant_id = tenant(&pool, "history").await;
            let scope = Some(TenantScope::new(tenant_id));
            let a = first_admin(&pool, &operator, tenant_id, base + 60).await;
            let b = second_admin(&pool, &a, &operator, tenant_id, base + 120).await;
            let p = approver(&pool, &a, tenant_id, base + 180).await;
            let q = approver(&pool, &b, tenant_id, base + 240).await;
            // Today P may not decide B's reset of A (P is related to A).
            let reset = requested(
                users::act(
                    &pool,
                    &b.actor(),
                    scope,
                    Some(a.id),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            let by_p = users::decide_request(&pool, &p.actor(), reset, Decision::Approve).await;
            assert_eq!(by_p.err(), Some(UserError::NotIndependent));
            users::withdraw_request(&pool, &b.actor(), reset).await?;
            // The old history: A's enrolment held by P.
            fabricate_accepted_invite(&owner, a.id, p.id).await;
            assert_eq!(
                users::not_independent_of(&pool, a.id, &[p.id]).await?,
                [p.id]
            );
            assert_eq!(
                users::not_independent_of(&pool, p.id, &[a.id]).await?,
                [a.id]
            );
            assert!(users::tenant_has_independent_pair(&pool, TenantScope::new(tenant_id)).await?);
            let create = |label: &'static str| UserAction::Create {
                email: email(label),
                role: Role::HospitalAdmin,
            };
            // A's requests: Q (held by B) or an operator approves them.
            let first = requested(users::act(&pool, &a.actor(), scope, None, create("h1")).await?);
            let by_p = users::decide_request(&pool, &p.actor(), first, Decision::Approve).await;
            assert_eq!(by_p.err(), Some(UserError::NotIndependent));
            done_invite(users::decide_request(&pool, &q.actor(), first, Decision::Approve).await?);
            let second = requested(users::act(&pool, &a.actor(), scope, None, create("h2")).await?);
            done_invite(
                users::decide_request(&pool, &operator.actor(), second, Decision::Approve).await?,
            );
            // A request about P: Q is independent of P and of the requester A.
            let reset_p = requested(
                users::act(
                    &pool,
                    &a.actor(),
                    scope,
                    Some(p.id),
                    UserAction::ResetCredentials,
                )
                .await?,
            );
            done_invite(
                users::decide_request(&pool, &q.actor(), reset_p, Decision::Approve).await?,
            );
            Ok(())
        })
        .await
}

/// One fixture graph for [`holder_walks_agree_with_reference`]: accounts
/// (label, role; hospital accounts in one fresh tenant) and accepted-invite
/// edges (account, creator).
struct Fixture {
    name: &'static str,
    accounts: Vec<(String, Role)>,
    invites: Vec<(String, String)>,
}

fn fixture(name: &'static str, accounts: &[(&str, Role)], invites: &[(&str, &str)]) -> Fixture {
    Fixture {
        name,
        accounts: accounts
            .iter()
            .map(|(label, role)| ((*label).to_owned(), *role))
            .collect(),
        invites: invites
            .iter()
            .map(|(user, creator)| ((*user).to_owned(), (*creator).to_owned()))
            .collect(),
    }
}

/// The reference model of the inviter relationship (final review I-2):
/// holders(n) = creators of every accepted invite of n; a breadth-first
/// walk from `root` that, for a hospital root, neither counts nor passes
/// operators; nodes first reached deeper than 32 make the root "deep".
fn reference_chain(
    root: usize,
    operator: &[bool],
    holders: &[Vec<usize>],
) -> (std::collections::HashSet<usize>, bool) {
    let mut depth_of = std::collections::HashMap::new();
    let mut frontier = vec![root];
    let mut depth = 0;
    while !frontier.is_empty() && depth <= 32 {
        let mut next = Vec::new();
        for node in frontier {
            for &holder in &holders[node] {
                if !operator[root] && operator[holder] {
                    continue;
                }
                if let std::collections::hash_map::Entry::Vacant(entry) = depth_of.entry(holder) {
                    entry.insert(depth + 1);
                    next.push(holder);
                }
            }
        }
        frontier = next;
        depth += 1;
    }
    let deep = depth_of.values().any(|depth| *depth > 32);
    (depth_of.into_keys().collect(), deep)
}

/// Final review I-2 / Task 7 minor: `inviter_related` (through
/// `not_independent_of`) and `tenant_has_independent_pair` are two SQL
/// walks of one rule.  Both are pinned to the reference model on fixture
/// graphs: siblings, depth two, operator stop, a cycle, reset history,
/// re-parenting and a chain one past the depth cap.
#[tokio::test]
async fn holder_walks_agree_with_reference() -> TestResult {
    use Role::{HospitalAdmin as Admin, HospitalApprover as Approver, Operator};
    TestDb::new()
        .await
        .run(|pool, owner| async move {
            let mut long_accounts = vec![("O".to_owned(), Operator), ("B".to_owned(), Admin)];
            let mut long_invites = vec![("B".to_owned(), "O".to_owned()), ("N0".to_owned(), "O".to_owned())];
            for index in 0..34 {
                long_accounts.push((format!("N{index}"), Admin));
                if index > 0 {
                    long_invites.push((format!("N{index}"), format!("N{}", index - 1)));
                }
            }
            let fixtures = vec![
                fixture(
                    "siblings",
                    &[("O", Operator), ("A", Admin), ("B", Admin), ("P", Approver), ("Q", Approver)],
                    &[("A", "O"), ("B", "O"), ("P", "A"), ("Q", "A")],
                ),
                fixture(
                    "depth two",
                    &[("O", Operator), ("A", Admin), ("X", Admin), ("Y", Approver), ("B", Admin)],
                    &[("A", "O"), ("X", "A"), ("Y", "X"), ("B", "O")],
                ),
                fixture(
                    "operator stop",
                    &[("O1", Operator), ("O2", Operator), ("O3", Operator), ("A", Admin), ("B", Admin)],
                    &[("O2", "O1"), ("A", "O1"), ("B", "O2")],
                ),
                fixture(
                    "single root",
                    &[("O", Operator), ("A", Admin), ("P", Approver), ("R", Approver)],
                    &[("A", "O"), ("P", "A"), ("R", "A")],
                ),
                fixture(
                    "cycle",
                    &[("O", Operator), ("A", Admin), ("H", Admin), ("P", Approver), ("X", Admin)],
                    &[("A", "O"), ("H", "O"), ("P", "A"), ("X", "P"), ("P", "X")],
                ),
                fixture(
                    "reset history",
                    &[("O", Operator), ("A", Admin), ("B", Admin), ("P", Approver), ("Q", Approver)],
                    &[("A", "O"), ("A", "P"), ("P", "A"), ("B", "O"), ("Q", "B")],
                ),
                fixture(
                    "re-parenting",
                    &[("O", Operator), ("H1", Admin), ("H2", Admin), ("P", Approver), ("X", Admin)],
                    &[("H1", "O"), ("H2", "O"), ("P", "H1"), ("P", "O"), ("X", "P")],
                ),
                Fixture {
                    name: "one past the depth cap",
                    accounts: long_accounts,
                    invites: long_invites,
                },
            ];
            for fixture in fixtures {
                let tenant_id = tenant(&pool, "walk").await;
                let mut ids = Vec::new();
                for (label, role) in &fixture.accounts {
                    let id: Uuid = sqlx::query_scalar(
                        "INSERT INTO users (tenant_id, email, role, state, password_hash, totp_secret) \
                         VALUES ($1, $2, $3, 'active', 'test-only', 'test-only') RETURNING id",
                    )
                    .bind((*role != Operator).then_some(tenant_id))
                    .bind(email(&label.to_lowercase()))
                    .bind(role.as_str())
                    .fetch_one(&owner)
                    .await?;
                    ids.push(id);
                }
                let index = |label: &str| {
                    fixture
                        .accounts
                        .iter()
                        .position(|(name, _)| name == label)
                        .unwrap()
                };
                let mut holders = vec![Vec::new(); ids.len()];
                for (user, creator) in &fixture.invites {
                    fabricate_accepted_invite(&owner, ids[index(user)], ids[index(creator)]).await;
                    holders[index(user)].push(index(creator));
                }
                let operator = fixture
                    .accounts
                    .iter()
                    .map(|(_, role)| *role == Operator)
                    .collect::<Vec<_>>();
                let chains = (0..ids.len())
                    .map(|root| reference_chain(root, &operator, &holders))
                    .collect::<Vec<_>>();
                let related = |a: usize, b: usize| {
                    let ((chain_a, deep_a), (chain_b, deep_b)) = (&chains[a], &chains[b]);
                    operator[a] == operator[b]
                        && (chain_a.contains(&b)
                            || chain_b.contains(&a)
                            || !chain_a.is_disjoint(chain_b)
                            || *deep_a
                            || *deep_b)
                };
                for a in 0..ids.len() {
                    let others = (0..ids.len()).filter(|b| *b != a).collect::<Vec<_>>();
                    let others_ids = others.iter().map(|b| ids[*b]).collect::<Vec<_>>();
                    let mut actual = users::not_independent_of(&pool, ids[a], &others_ids).await?;
                    actual.sort_unstable();
                    let mut expected = others
                        .iter()
                        .filter(|b| related(a, **b))
                        .map(|b| ids[*b])
                        .collect::<Vec<_>>();
                    expected.sort_unstable();
                    assert_eq!(
                        actual, expected,
                        "{}: related to {}",
                        fixture.name, fixture.accounts[a].0
                    );
                }
                let hospital = |n: usize| !operator[n];
                let expected_pair = (0..ids.len()).any(|a| {
                    fixture.accounts[a].1 == Admin
                        && !chains[a].1
                        && (0..ids.len())
                            .any(|b| b != a && hospital(b) && !chains[b].1 && !related(a, b))
                });
                assert_eq!(
                    users::tenant_has_independent_pair(&pool, TenantScope::new(tenant_id)).await?,
                    expected_pair,
                    "{}: independent pair",
                    fixture.name
                );
            }
            Ok(())
        })
        .await
}
