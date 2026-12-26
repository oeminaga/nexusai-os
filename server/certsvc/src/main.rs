use std::{env, error::Error, fmt, fs, future::IntoFuture, path::Path, sync::Arc, time::Duration};

use certsvc::model::TenantScope;
use certsvc::{
    auth,
    board_api::BoardApi,
    bundles::{BundleBuilder, CeremonyRoot},
    cli::{self, Command},
    config::{
        BundleServiceConfig, BundleSignerBackend, Config, Environment, MigrateConfig,
        ProvisionConfig,
    },
    db,
    openbao::OpenBaoClient,
    openbao_auth,
    portal::AppState,
    privilege,
    scheduler::Scheduler,
    shutdown::{Shutdown, Signals},
    signer::{BundleSigner, FileBundleSigner, InitMode, OpenBaoBundleSigner, OpenBaoSignerConfig},
};
use sqlx::PgPool;
use tokio::{net::TcpListener, task::JoinHandle};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // Before any TLS client or listener exists (src/tls.rs; 2026-11-28
    // licence removal: reqwest and sqlx take the process default).
    certsvc::tls::install_default();
    let arguments = env::args().skip(1).collect::<Vec<_>>();
    let command = cli::parse(&arguments)?;
    if command == Command::Migrate {
        return migrate().await;
    }
    if command == Command::OpenBaoProvision {
        return openbao_provision().await;
    }
    let config = Config::from_env().map_err(shown)?;
    if let Command::SignerPublicKeys(prefix) = &command {
        return write_signer_public_keys(&config, prefix).await;
    }
    if let Command::DevIssuer(tenant, selection) = &command {
        if config.environment() != Environment::Dev {
            return Err("dev-issuer --dev is forbidden outside CERTSVC_ENV=dev".into());
        }
        let pool = db::connect(config.database_url()).await?;
        db::migrate_if_stale(&pool).await?;
        let client = openbao_client(&config)?;
        let issuer = certsvc::openbao::provision_dev_issuer(
            &pool,
            &client,
            TenantScope::new(*tenant),
            selection,
            config.environment(),
        )
        .await?;
        println!("dev issuer {issuer} ready");
        return Ok(());
    }
    if let Command::IssuerRegister(tenant, selection) = &command {
        return issuer_register(&config, *tenant, selection).await;
    }
    if let Command::User(user_command) = &command {
        // Console account commands (gate I6 part 3) with the serving login:
        // the library needs nothing beyond certsvc_app.  Tokens go to stdout
        // once; errors (stderr) carry no address or token.
        let pool = db::connect(config.database_url()).await?;
        check_serving_login(&pool, config.environment()).await?;
        let result = cli::run_user(&pool, user_command, &mut std::io::stdout()).await;
        pool.close().await;
        return result;
    }
    if let Command::MdmKey {
        tenant,
        ed25519,
        mldsa65_file,
    } = &command
    {
        // Public keys only, with the serving login like the account commands.
        let pool = db::connect(config.database_url()).await?;
        check_serving_login(&pool, config.environment()).await?;
        let out = &mut std::io::stdout();
        let result = cli::run_mdm_key(&pool, *tenant, *ed25519, mldsa65_file, out).await;
        pool.close().await;
        return result;
    }
    if let Command::Audit(audit_command) = &command {
        // The console's reader of the system audit chain (final review I-3),
        // with the serving login like the account commands.
        let pool = db::connect(config.database_url()).await?;
        check_serving_login(&pool, config.environment()).await?;
        let result = cli::run_audit(&pool, audit_command, &mut std::io::stdout()).await;
        pool.close().await;
        return result;
    }
    if command == Command::Bootstrap {
        if config.environment() != Environment::Dev {
            return Err("bootstrap --dev is forbidden outside CERTSVC_ENV=dev".into());
        }
        let pool = db::connect(config.database_url()).await?;
        db::migrate_if_stale(&pool).await?;
        auth::bootstrap_dev(&pool, config.environment()).await?;
        println!("bootstrap complete");
        return Ok(());
    }

    let pool = db::connect(config.database_url()).await?;
    check_serving_login(&pool, config.environment()).await?;
    if config.environment() == Environment::Prod {
        let service = config
            .bundle_service()
            .ok_or("production requires offline bundle signer and root public-key configuration")?;
        if service.board_tls_certificate.is_none() || service.board_tls_private_key.is_none() {
            return Err("production requires the board listener TLS certificate and key".into());
        }
        // Final-fix review m1: refuse, not warn.  Without the setting every
        // client behind the documented proxy is keyed as the proxy, and 30
        // failed sign-ins lock EVERY user out (approvers in an emergency
        // revocation included).  That holds for the loopback bind the README
        // recommends too, so the decision is required whatever the bind:
        // the proxy address(es), or `none` when clients connect directly.
        // Final-fix3 review F-2: the per-address sign-in counter is keyed with
        // a deployment secret shared by every instance; the dev default is
        // public.
        if config.login_throttle_key() == Some(certsvc::auth::DEV_ACCOUNT_KEY) {
            return Err("CERTSVC_LOGIN_THROTTLE_KEY is the public development key; \
                        production needs its own random key"
                .into());
        }
        if config.login_throttle_key().is_none() {
            return Err(
                "production requires CERTSVC_LOGIN_THROTTLE_KEY (32 random bytes as 64 \
                        hex digits, the same on every instance)"
                    .into(),
            );
        }
        if !config.trusted_proxies_set() {
            return Err(
                "production requires CERTSVC_TRUSTED_PROXIES: the reverse proxy \
                        address(es), or `none` when clients connect directly (README \
                        \"Portal HTTPS\")"
                    .into(),
            );
        }
    }
    // Production gate "OpenBao hardening" (SOC 2 CC6.1/CC6.6/CC6.7, ISO
    // 27001 A.5.17/A.8.24): under prod (or CERTSVC_ENFORCE_PROD_CHECKS=1 on
    // the hardened test stack) AppRole only, https only, and the token that
    // AppRole hands out must not carry `root`.  Refuse, not warn.  The
    // lookup also proves the credential works before anything listens.
    config.check_openbao_production().map_err(shown)?;
    let openbao = openbao_client(&config)?;
    if config.openbao_prod_checks() {
        openbao_auth::refuse_root(&openbao).await.map_err(shown)?;
    }
    // Graceful shutdown (CR-008): the drain state the listeners, the
    // scheduler and the portal's detached tasks share.  The one-shot CLI
    // commands above (openbao-provision, issuer register, dev-issuer,
    // signer-public-keys) exit before this and need none.
    let shutdown = Shutdown::new();
    let grace = config.shutdown_grace();
    // Aborted at exit, never drained: the sign-in counter prune.
    let mut background = Vec::<JoinHandle<()>>::new();
    let mut board_listener = None::<JoinHandle<()>>;
    // Merge-gate M-3: sign-in counter rows (every address tried, known or
    // not) are pruned once a minute, whether or not the bundle service runs.
    {
        let pool = pool.clone();
        background.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(certsvc::auth::PRUNE_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                if let Err(error) = certsvc::auth::prune_login_throttle_sweep(&pool).await {
                    eprintln!("event=login_throttle_prune_failed error={error}");
                }
            }
        }));
    }
    if let Some(service) = config.bundle_service() {
        let builder = configure_builder(&config, service, pool.clone()).await?;
        let board = if let (Some(certificate), Some(key)) = (
            &service.board_tls_certificate,
            &service.board_tls_private_key,
        ) {
            let certificate = fs::read(certificate)?;
            let key = fs::read(key)?;
            // I4: the board listener has its own small pool, so portal or
            // OpenBao stalls on the main pool cannot refuse boards.
            let board_pool = db::connect_board(config.database_url()).await?;
            let api = BoardApi::new(board_pool, &certificate, &key).await?;
            let listener = TcpListener::bind(service.board_listen_addr).await?;
            Some((api, listener))
        } else {
            None
        };
        // On the tracker: a drain lets the group being built finish.
        let scheduler = Scheduler::new(builder);
        shutdown.tracker().spawn(scheduler.run(
            Duration::from_secs(service.scheduler_interval_seconds),
            shutdown.clone(),
        ));
        if let Some((api, listener)) = board {
            let shutdown = shutdown.clone();
            board_listener = Some(tokio::spawn(async move {
                if let Err(error) = api.serve(listener, shutdown).await {
                    eprintln!("event=board_listener_failed error={error}");
                }
            }));
        }
    } else {
        eprintln!("event=bundle_service_disabled reason=offline_ceremony_not_configured");
    }

    let listener = TcpListener::bind(config.listen_addr()).await?;
    // Connection info feeds the per-source sign-in limiter (I5).  No
    // header-read or request timeout here: the documented TLS proxy bounds
    // slow clients, and a blanket handler timeout would cancel a request in
    // the middle of an OpenBao revocation (README "Portal HTTPS").
    let state = AppState::with_openbao(pool, config.environment(), openbao)
        .with_trusted_proxies(config.trusted_proxies().to_vec())
        .with_login_throttle_key(
            config
                .login_throttle_key()
                .unwrap_or(certsvc::auth::DEV_ACCOUNT_KEY),
        )
        .with_shutdown(shutdown.clone());
    let mut portal = tokio::spawn(
        axum::serve(
            listener,
            certsvc::app_with_state(state)
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown.draining())
        .into_future(),
    );
    // Registered before the wait, and kept for the second signal (review
    // round 1): no gap in which a second SIGTERM would be swallowed.
    let mut signals = Signals::new();
    let ended_early = tokio::select! {
        () = signals.recv() => None,
        result = &mut portal => Some(result),
    };
    if let Some(result) = ended_early {
        // The portal listener failed without a signal: as before, no drain.
        for task in background {
            task.abort();
        }
        result??;
        return Err("portal listener stopped".into());
    }

    // Drain (CR-008): stop accepting on both listeners, refuse new work
    // (`/healthz` 503, `IssuanceError::ShuttingDown`), let running
    // approvals, revocations, board requests and the scheduler's current
    // group finish, all within ONE grace.  A second signal exits at once.
    tokio::spawn(async move {
        signals.recv().await;
        eprintln!("event=shutdown_forced");
        std::process::exit(1);
    });
    shutdown.begin();
    eprintln!("event=shutdown_started grace_seconds={}", grace.as_secs());
    let deadline = tokio::time::Instant::now() + grace;
    // axum's graceful shutdown waits for every open connection, so it is
    // bounded by the grace too; its requests that wait on a detached task
    // are counted by the tracker below.
    match tokio::time::timeout_at(deadline, &mut portal).await {
        Ok(Ok(Err(error))) => eprintln!("event=portal_listener_failed error={error}"),
        Ok(Err(error)) => eprintln!("event=portal_listener_failed panic={}", error.is_panic()),
        Ok(Ok(Ok(()))) => {}
        Err(_) => eprintln!("event=shutdown_listener_open listener=portal"),
    }
    if let Some(board) = board_listener {
        if tokio::time::timeout_at(deadline, board).await.is_err() {
            eprintln!("event=shutdown_listener_open listener=board");
        }
    }
    for task in background {
        task.abort();
    }
    let left = shutdown
        .wait(deadline.saturating_duration_since(tokio::time::Instant::now()))
        .await;
    eprintln!("event=shutdown_complete abandoned={left}");
    if left > 0 {
        // Those end like a process death; a revocation's trace is its
        // `certificate_revocation_started` row (README).
        return Err(format!("shutdown grace expired with {left} task(s) still running").into());
    }
    Ok(())
}

/// `certsvc migrate`: the owner login applies the embedded migrations and
/// the process exits.  Prints the resulting version only (never the URL).
async fn migrate() -> Result<(), Box<dyn Error>> {
    let config = MigrateConfig::from_env()?;
    let pool = db::connect(config.database_url()).await?;
    db::migrate(&pool).await?;
    let version = db::schema_version(&pool).await?;
    pool.close().await;
    println!("migrate: schema at version {version}");
    Ok(())
}

/// Production gate "serving login" (SOC 2 CC6.1/CC6.3, ISO 27001 A.8.2,
/// HIPAA 164.312(b)): before anything else is configured, the serve path
/// checks its own login and the schema version.  prod never migrates and
/// refuses an over-privileged login (owner, superuser, anything that can
/// switch off the audit triggers) or a schema it was not built for.
/// dev/test keep today's convenience (migrate when stale, if the login can)
/// and print one warning line with the violation count.
async fn check_serving_login(
    pool: &PgPool,
    environment: Environment,
) -> Result<(), Box<dyn Error>> {
    if environment != Environment::Prod {
        db::migrate_if_stale(pool).await?;
    }
    let report = privilege::check(pool).await?;
    if !report.violations.is_empty() {
        if environment == Environment::Prod {
            return Err(format!(
                "serving login is over-privileged: {}; serve as a member of certsvc_app \
                 (README \"Database roles\")",
                report.violation_list()
            )
            .into());
        }
        eprintln!(
            "event=serving_privilege_warning violations={}",
            report.violations.len()
        );
    }
    let version = db::schema_version(pool).await?;
    if version != db::EXPECTED_SCHEMA_VERSION {
        return Err(format!(
            "schema version {version}, expected {}: run certsvc migrate",
            db::EXPECTED_SCHEMA_VERSION
        )
        .into());
    }
    Ok(())
}

async fn configure_builder(
    config: &Config,
    service: &BundleServiceConfig,
    pool: PgPool,
) -> Result<BundleBuilder, Box<dyn Error>> {
    let signer_certificate = fs::read(&service.signer_certificate)?;
    let root = CeremonyRoot {
        ed25519: read_public_array(&service.root_ed25519_public)?,
        mldsa65: read_public_array(&service.root_mldsa65_public)?,
    };
    let signer: Arc<dyn BundleSigner> = match config.bundle_signer() {
        BundleSignerBackend::File => {
            let ed25519 = service
                .file_ed25519_seed
                .as_deref()
                .ok_or("file signer Ed25519 seed path is missing")?;
            let mldsa65 = service
                .file_mldsa65_seed
                .as_deref()
                .ok_or("file signer ML-DSA seed path is missing")?;
            Arc::new(FileBundleSigner::from_files(
                config.environment(),
                ed25519,
                mldsa65,
            )?)
        }
        BundleSignerBackend::OpenBao => {
            let config_mode = config.openbao_prod_checks();
            let configuration = OpenBaoSignerConfig {
                address: config.openbao_addr().to_owned(),
                credential: config.openbao_credential().clone(),
                ca_file: config.openbao_ca_file().map(Path::to_path_buf),
                environment: config.environment(),
                transit_mount: service.transit_mount.clone(),
                ed25519_key: service.transit_ed25519_key.clone(),
                wrapping_key: service.transit_wrapping_key.clone(),
                kv_mount: service.transit_kv_mount.clone(),
                kv_path: service.transit_kv_path.clone(),
            };
            Arc::new(
                tokio::task::spawn_blocking(move || {
                    OpenBaoBundleSigner::initialize(configuration, signer_mode(config_mode))
                })
                .await?
                .map_err(shown)?,
            )
        }
    };
    Ok(tokio::task::spawn_blocking(move || {
        BundleBuilder::new(pool, signer, signer_certificate, root)
    })
    .await??)
}

/// Ruling 1: under the production checks the serving process (and
/// `signer-public-keys`) only VERIFIES the signer objects that
/// `certsvc openbao-provision` created; dev/test keep the automatic path.
const fn signer_mode(production_checks: bool) -> InitMode {
    if production_checks {
        InitMode::VerifyOnly
    } else {
        InitMode::Provision
    }
}

/// `main` prints a returned error with `Debug`; the enum errors of this
/// gate carry their operator text (which object is missing, which variable
/// is refused) in `Display`, so they are converted at these sites.  None of
/// them contains a token or secret.
fn shown(error: impl fmt::Display) -> Box<dyn Error> {
    error.to_string().into()
}

fn openbao_client(config: &Config) -> Result<OpenBaoClient, Box<dyn Error>> {
    OpenBaoClient::with_credential(
        config.openbao_addr(),
        config.openbao_credential().clone(),
        config.openbao_ca_file(),
        config.environment(),
    )
    .map_err(shown)
}

/// `certsvc openbao-provision`: the privileged, one-time step of ruling 1.
/// Creates the transit and KV v2 mounts, the Ed25519 signing key, the
/// wrapping key and the wrapped ML-DSA seed (idempotent: present objects
/// are kept) with `CERTSVC_OPENBAO_PROVISION_TOKEN`, which is read for this
/// command only and never stored.  Prints object names, never values.
async fn openbao_provision() -> Result<(), Box<dyn Error>> {
    let config = ProvisionConfig::from_env().map_err(shown)?;
    let names = config.signer.clone();
    let configuration = OpenBaoSignerConfig {
        address: config.address().to_owned(),
        credential: config.credential(),
        ca_file: config.ca_file().map(Path::to_path_buf),
        environment: config.environment(),
        transit_mount: names.transit_mount.clone(),
        ed25519_key: names.ed25519_key.clone(),
        wrapping_key: names.wrapping_key.clone(),
        kv_mount: names.kv_mount.clone(),
        kv_path: names.kv_path.clone(),
    };
    drop(config);
    tokio::task::spawn_blocking(move || {
        OpenBaoBundleSigner::initialize(configuration, InitMode::Provision)
    })
    .await?
    .map_err(shown)?;
    println!(
        "openbao-provision: transit mount {}, keys {} and {}, wrapped seed {}/data/{} present",
        names.transit_mount, names.ed25519_key, names.wrapping_key, names.kv_mount, names.kv_path
    );
    Ok(())
}

/// `certsvc issuer register <tenant> <shared|sub-ca>` (ruling 2): records an
/// issuer that already exists in OpenBao under the production names, with
/// the serving credential and the same refusals as serving.
async fn issuer_register(
    config: &Config,
    tenant: uuid::Uuid,
    selection: &str,
) -> Result<(), Box<dyn Error>> {
    config.check_openbao_production().map_err(shown)?;
    let pool = db::connect(config.database_url()).await?;
    check_serving_login(&pool, config.environment()).await?;
    let client = openbao_client(config)?;
    if config.openbao_prod_checks() {
        openbao_auth::refuse_root(&client).await.map_err(shown)?;
    }
    let issuer = certsvc::openbao::register_issuer(
        &pool,
        &client,
        TenantScope::new(tenant),
        selection,
        "cli",
    )
    .await
    .map_err(shown)?;
    pool.close().await;
    println!(
        "issuer {} registered: tenant {tenant} selection {selection} mount {} replaced={}",
        issuer.id, issuer.mount, issuer.replaced
    );
    Ok(())
}

/// Ceremony input: the signer's PUBLIC keys in mkbundle's raw layout, so
/// `mkbundle signer --key <prefix>` can sign them offline with the root.  For
/// the openbao backend in dev/test this creates the transit key / wrapped
/// ML-DSA seed on first use; under the production checks it only reads
/// what `openbao-provision` created.  Nothing private is written or printed.
async fn write_signer_public_keys(config: &Config, prefix: &str) -> Result<(), Box<dyn Error>> {
    config.check_openbao_production().map_err(shown)?;
    let signer: Arc<dyn BundleSigner> = match config.bundle_signer() {
        BundleSignerBackend::File => {
            let ed25519 = env::var("CERTSVC_BUNDLE_FILE_ED25519_SEED")
                .map_err(|_| "CERTSVC_BUNDLE_FILE_ED25519_SEED is required")?;
            let mldsa65 = env::var("CERTSVC_BUNDLE_FILE_MLDSA65_SEED")
                .map_err(|_| "CERTSVC_BUNDLE_FILE_MLDSA65_SEED is required")?;
            Arc::new(FileBundleSigner::from_files(
                config.environment(),
                &ed25519,
                &mldsa65,
            )?)
        }
        BundleSignerBackend::OpenBao => {
            let config_mode = config.openbao_prod_checks();
            let configuration = OpenBaoSignerConfig {
                address: config.openbao_addr().to_owned(),
                credential: config.openbao_credential().clone(),
                ca_file: config.openbao_ca_file().map(Path::to_path_buf),
                environment: config.environment(),
                transit_mount: env_or("CERTSVC_BUNDLE_TRANSIT_MOUNT", "transit"),
                ed25519_key: env_or(
                    "CERTSVC_BUNDLE_TRANSIT_ED25519_KEY",
                    "certsvc-bundle-ed25519",
                ),
                wrapping_key: env_or(
                    "CERTSVC_BUNDLE_TRANSIT_WRAPPING_KEY",
                    "certsvc-bundle-seed-wrap",
                ),
                kv_mount: env_or("CERTSVC_BUNDLE_TRANSIT_KV_MOUNT", "certsvc-bundle"),
                kv_path: env_or("CERTSVC_BUNDLE_TRANSIT_KV_PATH", "signer"),
            };
            Arc::new(
                tokio::task::spawn_blocking(move || {
                    OpenBaoBundleSigner::initialize(configuration, signer_mode(config_mode))
                })
                .await?
                .map_err(shown)?,
            )
        }
    };
    let keys = tokio::task::spawn_blocking(move || signer.public_keys()).await??;
    fs::write(format!("{prefix}.ed25519.pub"), keys.ed25519)?;
    fs::write(format!("{prefix}.mldsa65.pub"), keys.mldsa65)?;
    println!("wrote {prefix}.ed25519.pub and {prefix}.mldsa65.pub");
    Ok(())
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn read_public_array<const N: usize>(path: &str) -> Result<[u8; N], Box<dyn Error>> {
    let bytes = fs::read(path)?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| format!("public key must contain exactly {N} bytes").into())
}
