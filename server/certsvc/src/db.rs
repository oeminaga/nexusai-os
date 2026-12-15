use std::{borrow::Cow, time::Duration};

use sqlx::{
    migrate::Migrator,
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};

/// The embedded migrations.  `certsvc migrate` applies them with the owner
/// login; the serving login only reads `_sqlx_migrations` (SELECT, 0005).
static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Schema version this binary was built for: the last embedded migration.
/// The prod serve path refuses any other version ("run certsvc migrate")
/// rather than serving against a schema it does not know (production gate
/// "serving login", design section 1).
pub const EXPECTED_SCHEMA_VERSION: i64 = match &MIGRATOR.migrations {
    Cow::Borrowed(migrations) => migrations[migrations.len() - 1].version,
    Cow::Owned(_) => panic!("sqlx::migrate! embeds a borrowed migration list"),
};

/// `application_name` of every certsvc connection, so an operator (and
/// scripts/test.sh) can see in `pg_stat_activity` which login the service
/// really holds.
pub const APPLICATION_NAME: &str = "certsvc";

fn options(database_url: &str) -> Result<PgConnectOptions, sqlx::Error> {
    // Our patched sqlx-core takes the process-default rustls provider for a
    // TLS database link (third_party/sqlx-core, 2026-11-28).
    crate::tls::install_default();
    Ok(database_url
        .parse::<PgConnectOptions>()?
        .application_name(APPLICATION_NAME))
}

/// Connections of the main pool: the portal, the scheduler and the CLI
/// commands (whole-service review I4).  A portal issuance, renewal or
/// revocation holds one connection across its OpenBao call (up to the 30 s
/// client timeout) and the scheduler holds one across a bundle signature
/// (up to 35 s), so the old 5-connection pool shared with the board
/// listener let a slow OpenBao refuse every board.  Ten leaves room for
/// several stalled OpenBao-bound requests plus sign-in and page reads.
pub const MAIN_POOL_CONNECTIONS: u32 = 10;

/// Connections of the board listener's own pool (I4).  Every board query is
/// a short indexed statement (identity mapping, latest bundle, check-in
/// state and its audit row, the 2 s trust reload) with no external call, so
/// four serve the 64-connection listener; a portal or OpenBao stall can no
/// longer take them, and a board flood cannot take the portal's.  Both
/// pools together (14) stay far below PostgreSQL's default 100.
pub const BOARD_POOL_CONNECTIONS: u32 = 4;

/// How long a board request waits for a pooled connection before failing
/// (the board retries on its next poll); below the trust reload's 3 s bound.
const BOARD_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(2);

pub async fn connect(database_url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(MAIN_POOL_CONNECTIONS)
        .connect_with(options(database_url)?)
        .await
}

/// The board listener's pool (`BOARD_POOL_CONNECTIONS`).
/// Every board-pool statement waits at most this long for a row lock
/// (final-fix review m2).  A main-pool transaction can hold a row a board
/// statement needs (the certificate of a revocation across its OpenBao
/// call, for example); without this bound four such boards would pin all
/// four connections for the 30 s OpenBao timeout and the trust reload, and
/// with it every board, would be refused.  Such a board now gets an error
/// after one second and retries on its next poll.
const BOARD_LOCK_TIMEOUT: &str = "1s";
/// Upper bound for any board-pool statement.
const BOARD_STATEMENT_TIMEOUT: &str = "5s";

pub async fn connect_board(database_url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(BOARD_POOL_CONNECTIONS)
        .acquire_timeout(BOARD_ACQUIRE_TIMEOUT)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::query(
                    "SELECT set_config('lock_timeout', $1, false), \
                            set_config('statement_timeout', $2, false)",
                )
                .bind(BOARD_LOCK_TIMEOUT)
                .bind(BOARD_STATEMENT_TIMEOUT)
                .execute(connection)
                .await
                .map(|_| ())
            })
        })
        .connect_with(options(database_url)?)
        .await
}

pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::migrate::MigrateError> {
    MIGRATOR.run(pool).await
}

/// The highest successfully applied migration, 0 on an empty database.
/// Readable by the serving login (SELECT on `_sqlx_migrations`, 0005).
pub async fn schema_version(pool: &PgPool) -> Result<i64, sqlx::Error> {
    // Two statements: a reference to a missing table fails at parse time,
    // whatever CASE branch it sits in.
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(pool)
            .await?;
    if !exists {
        return Ok(0);
    }
    sqlx::query_scalar(
        "SELECT COALESCE(max(version), 0) FROM public._sqlx_migrations WHERE success",
    )
    .fetch_one(pool)
    .await
}

/// Dev/test and the dev-only CLI commands: migrate when the schema is not at
/// [`EXPECTED_SCHEMA_VERSION`].  A current schema is left alone, so a
/// serving login (no CREATE on the schema; sqlx's `CREATE TABLE IF NOT
/// EXISTS _sqlx_migrations` alone would be refused) starts against a
/// database `certsvc migrate` already brought up to date.
pub async fn migrate_if_stale(pool: &PgPool) -> Result<(), Box<dyn std::error::Error>> {
    if schema_version(pool).await? != EXPECTED_SCHEMA_VERSION {
        migrate(pool).await?;
    }
    Ok(())
}

pub async fn healthcheck(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(pool)
        .await?;
    Ok(())
}
