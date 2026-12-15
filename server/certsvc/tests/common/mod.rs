//! Shared scratch-database harness (production gate "serving login",
//! SOC 2 CC6.1/CC6.3, ISO 27001 A.8.2).  The integration matrix runs through
//! the RESTRICTED serving login: the owner (`CERTSVC_TEST_DATABASE_URL`)
//! creates a scratch database and migrates it, then tests get a pool that
//! signs in as `certsvc_serve`, a member of the `certsvc_app` role from
//! migration 0005, exactly as the deployed service does.  A code path that
//! needs a privilege `certsvc_app` lacks therefore fails a test here, not in
//! production.  Tests that model a database owner (tamper simulations,
//! migration history) use `owner` explicitly.
//!
//! Every test binary includes this module, not every binary uses every
//! helper.
#![allow(dead_code)]

use std::{borrow::Cow, env, error::Error, future::Future};

use sqlx::{
    migrate::Migrator,
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use uuid::Uuid;

pub type TestResult = Result<(), Box<dyn Error>>;

/// The serving login role (docker-compose.yml, deploy/postgres/10-serve-role.sh).
pub const SERVE_ROLE: &str = "certsvc_serve";

/// Default connections of the serving pool; files with heavier concurrency
/// tests pass their own count to [`TestDb::create`].
const DEFAULT_CONNECTIONS: u32 = 16;
const OWNER_CONNECTIONS: u32 = 4;

/// Serialises role creation across test binaries and threads: every binary
/// runs its tests in parallel against one cluster, and two concurrent
/// `CREATE ROLE` calls race on `pg_authid` (unique_violation, not
/// duplicate_object).  Session-independent key, transaction-scoped lock.
const ROLE_LOCK_KEY: i64 = 0x6365_7274_7376_6301;

pub fn owner_url() -> String {
    env::var("CERTSVC_TEST_DATABASE_URL").unwrap_or_else(|_| {
        "postgres://certsvc:certsvc-dev-only@127.0.0.1:55432/certsvc".to_owned()
    })
}

/// Password of the serving login.  The Compose init script creates the role
/// with `CERTSVC_SERVE_PASSWORD` (default `certsvc-serve-dev-only`); the
/// harness only creates the role when it is absent and never changes the
/// password, so a running certsvc container keeps signing in.
pub fn serve_password() -> String {
    env::var("CERTSVC_TEST_SERVE_PASSWORD").unwrap_or_else(|_| "certsvc-serve-dev-only".to_owned())
}

/// The embedded migrator, optionally cut at `up_to` (inclusive).
pub fn migrator(up_to: Option<i64>) -> Migrator {
    let mut migrator = sqlx::migrate!("./migrations");
    if let Some(version) = up_to {
        migrator.migrations = Cow::Owned(
            migrator
                .migrations
                .iter()
                .filter(|migration| migration.version <= version)
                .cloned()
                .collect(),
        );
    }
    migrator
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migrate {
    All,
    UpTo(i64),
    None,
}

pub struct TestDb {
    /// Signed in as `certsvc_serve` (what the service runs as).
    pub pool: PgPool,
    /// Signed in as the database owner (who runs migrations).
    pub owner: PgPool,
    pub name: String,
    /// Owner connection to the maintenance database: CREATE/DROP DATABASE.
    admin: PgPool,
    serve_options: PgConnectOptions,
}

impl TestDb {
    pub async fn new() -> TestDb {
        Self::create(DEFAULT_CONNECTIONS, Migrate::All)
            .await
            .expect("scratch database")
    }

    /// Creates a scratch database migrated as `migrate` says.  On any
    /// failure after CREATE DATABASE the database is dropped again.
    pub async fn create(connections: u32, migrate: Migrate) -> Result<TestDb, Box<dyn Error>> {
        let options: PgConnectOptions = owner_url().parse()?;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await?;
        if let Err(error) = ensure_serve_role(&admin).await {
            admin.close().await;
            return Err(error.into());
        }
        let name = format!("certsvc_test_{}", Uuid::new_v4().simple());
        if let Err(error) = sqlx::query(&format!("CREATE DATABASE \"{name}\""))
            .execute(&admin)
            .await
        {
            admin.close().await;
            return Err(error.into());
        }
        let setup = async {
            sqlx::query(&format!(
                "GRANT CONNECT ON DATABASE \"{name}\" TO {SERVE_ROLE}"
            ))
            .execute(&admin)
            .await?;
            let owner = PgPoolOptions::new()
                .max_connections(OWNER_CONNECTIONS)
                .connect_with(options.clone().database(&name))
                .await?;
            let serve_options = options
                .clone()
                .database(&name)
                .username(SERVE_ROLE)
                .password(&serve_password());
            let pool = match PgPoolOptions::new()
                .max_connections(connections)
                .connect_with(serve_options.clone())
                .await
            {
                Ok(pool) => pool,
                Err(error) => {
                    owner.close().await;
                    return Err::<_, Box<dyn Error>>(error.into());
                }
            };
            Ok((pool, owner, serve_options))
        }
        .await;
        let database = match setup {
            Ok((pool, owner, serve_options)) => TestDb {
                pool,
                owner,
                name,
                admin,
                serve_options,
            },
            Err(error) => {
                let _ = drop_database(&admin, &name).await;
                admin.close().await;
                return Err(error);
            }
        };
        let up_to = match migrate {
            Migrate::All => Some(None),
            Migrate::UpTo(version) => Some(Some(version)),
            Migrate::None => None,
        };
        if let Some(up_to) = up_to {
            if let Err(error) = database.migrate(up_to).await {
                return match database.close().await {
                    Ok(()) => Err(error.into()),
                    Err(cleanup) => {
                        Err(format!("{error}; scratch cleanup failed: {cleanup}").into())
                    }
                };
            }
        }
        Ok(database)
    }

    /// Migrates as the owner, optionally only up to `up_to`.
    pub async fn migrate(&self, up_to: Option<i64>) -> Result<(), sqlx::migrate::MigrateError> {
        migrator(up_to).run(&self.owner).await
    }

    /// Serving-login URL of this database (for spawned `certsvc` processes).
    pub fn serve_url(&self) -> String {
        let host = self.serve_options.get_host();
        let port = self.serve_options.get_port();
        format!(
            "postgres://{SERVE_ROLE}:{}@{host}:{port}/{}",
            serve_password(),
            self.name
        )
    }

    /// Owner URL of this database.
    pub fn owner_database_url(&self) -> String {
        let url = owner_url();
        let (prefix, _) = url
            .rsplit_once('/')
            .expect("test database URL contains a database path");
        format!("{prefix}/{}", self.name)
    }

    /// A fresh pool signed in as `role` (LOGIN, `password`) on this database.
    pub async fn connect_as(&self, role: &str, password: &str) -> Result<PgPool, sqlx::Error> {
        PgPoolOptions::new()
            .max_connections(1)
            .connect_with(self.serve_options.clone().username(role).password(password))
            .await
    }

    /// Owner connection to the maintenance database (cluster-level DDL such
    /// as CREATE ROLE in privilege tests).
    pub fn cluster_admin(&self) -> &PgPool {
        &self.admin
    }

    pub async fn close(self) -> Result<(), sqlx::Error> {
        self.pool.close().await;
        self.owner.close().await;
        let result = drop_database(&self.admin, &self.name).await;
        self.admin.close().await;
        result
    }

    /// Runs `test(serve pool, owner pool)` and always drops the database.
    pub async fn run<F, Fut>(self, test: F) -> TestResult
    where
        F: FnOnce(PgPool, PgPool) -> Fut,
        Fut: Future<Output = TestResult>,
    {
        let result = test(self.pool.clone(), self.owner.clone()).await;
        let cleanup = self.close().await;
        match (result, cleanup) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(error.into()),
            (Err(error), Err(cleanup)) => {
                Err(format!("{error}; scratch cleanup failed: {cleanup}").into())
            }
        }
    }
}

async fn drop_database(admin: &PgPool, name: &str) -> Result<(), sqlx::Error> {
    sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .execute(admin)
        .await
        .map(|_| ())
}

/// Creates `certsvc_app` (NOLOGIN, as migration 0005 would) and the
/// `certsvc_serve` login in it when absent.  Idempotent and race-safe: an
/// advisory lock serialises the harnesses of parallel test binaries.  An
/// existing role keeps its password (see [`serve_password`]); its membership
/// is (re)asserted.
async fn ensure_serve_role(admin: &PgPool) -> Result<(), sqlx::Error> {
    let mut transaction = admin.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(ROLE_LOCK_KEY)
        .execute(&mut *transaction)
        .await?;
    let app_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'certsvc_app')")
            .fetch_one(&mut *transaction)
            .await?;
    if !app_exists {
        sqlx::query("CREATE ROLE certsvc_app NOLOGIN")
            .execute(&mut *transaction)
            .await?;
    }
    let serve_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
            .bind(SERVE_ROLE)
            .fetch_one(&mut *transaction)
            .await?;
    if !serve_exists {
        // CREATE ROLE takes no bind parameters; the password is a fixed
        // test-only literal quoted by the server's quote_literal.
        let statement: String =
            sqlx::query_scalar("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L IN ROLE certsvc_app', $1::text, $2::text)")
                .bind(SERVE_ROLE)
                .bind(serve_password())
                .fetch_one(&mut *transaction)
                .await?;
        sqlx::query(&statement).execute(&mut *transaction).await?;
    } else {
        sqlx::query(&format!("GRANT certsvc_app TO {SERVE_ROLE}"))
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await
}
