use std::{
    collections::BTreeSet,
    error::Error,
    fmt,
    io::BufReader,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Extension, RawQuery, State},
    http::{header, HeaderValue, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls::{
    client::danger::HandshakeSignatureValid,
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, UnixTime},
    server::{
        danger::{ClientCertVerified, ClientCertVerifier},
        WebPkiClientVerifier,
    },
    CertificateError, DigitallySignedStruct, DistinguishedName, NamedGroup, RootCertStore,
    ServerConfig, SignatureScheme,
};
use sqlx::{PgConnection, PgPool, Row};
use time::OffsetDateTime;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Mutex, Semaphore},
};
use tokio_rustls::{server::TlsStream, TlsAcceptor};
use tower::Service;
use uuid::Uuid;
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::{
    audit,
    bundles::{self, BuiltBundle},
    mdm,
    model::TenantScope,
    shutdown::Shutdown,
};

const MAX_CONNECTIONS: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one load of the client trust state (every tenant's issuing CA
/// and the revoked serials) serves new connections before it is re-read
/// (Plan D Task 4 review, 2026-11-26).
///
/// Loading it per TCP connection cost two full-table SELECTs on the shared
/// database pool BEFORE the peer authenticates, so a connection flood from
/// unauthenticated peers could starve the portal.  With this cache the
/// listener reads the database at most once per TTL, whatever the
/// connection rate, and a single reload runs at a time.
///
/// Latency bound: a revocation or issuer change committed at time T is
/// enforced at the TLS handshake for every connection from T + TTL on.  The
/// per-request identity check (`map_board_identity`) still reads the
/// certificate's status, its issuer and the board from the database for
/// every authenticated request, so a revoked or retired certificate is
/// refused with 403 from the moment the change commits; the TTL only delays
/// the earlier, handshake-level refusal.  A failed reload refuses every
/// connection until the next reload attempt one TTL later (fail closed).
pub const TRUST_CACHE_TTL: Duration = Duration::from_secs(2);

/// Upper bound on one trust reload (second review M1, 2026-11-26).
///
/// The reload holds the cache lock, so every new connection waits for it.
/// Without a bound, a busy pool (sqlx's 30 s acquire timeout) or a lock on
/// `certificates`/`issuing_cas` stalled every board for up to
/// `CONNECTION_TIMEOUT` per attempt and could fill the accept semaphore.
/// The reload runs BEFORE the TLS handshake and outside `HANDSHAKE_TIMEOUT`
/// (`handle_connection`); the budget it spends is the connection's
/// `CONNECTION_TIMEOUT`, which it stays far below, so connections queued
/// behind a stalled reload still get their full handshake budget after it.
/// A timeout is a failed reload: connections are refused until the next
/// attempt one TTL later (fail closed).  This is the client-side bound
/// (pool acquire included); the database-side bound is
/// `TRUST_RELOAD_DB_TIMEOUT`.
pub const TRUST_RELOAD_TIMEOUT: Duration = Duration::from_secs(3);

/// Database-side bound on one trust reload (third review N5): the reload's
/// read-only transaction sets `lock_timeout` and `statement_timeout` to
/// this, below `TRUST_RELOAD_TIMEOUT`, so PostgreSQL itself abandons a
/// reload stuck on a lock and the pooled connection comes back idle.  A
/// client-side timeout alone dropped the future while the backend kept
/// waiting for the lock, holding one of the pool's connections (shared with
/// the portal and the scheduler) until the lock cleared.
pub const TRUST_RELOAD_DB_TIMEOUT: Duration = Duration::from_millis(2500);

#[derive(Debug)]
pub enum BoardApiError {
    Database(sqlx::Error),
    Configuration,
    Io,
    Handshake,
    Http,
    Timeout,
    /// The last trust reload failed; connections are refused until the next
    /// reload attempt (`TRUST_CACHE_TTL`).
    TrustUnavailable,
    /// The compiled-in TLS provider has no X25519MLKEM768 (the ring-free
    /// build), so no default device could connect.
    NoPostQuantum,
}

impl fmt::Display for BoardApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => {
                write!(formatter, "board API database operation failed: {error}")
            }
            Self::Configuration => formatter.write_str("invalid board mTLS configuration"),
            Self::Io => formatter.write_str("board mTLS listener I/O failed"),
            Self::Handshake => formatter.write_str("board mTLS handshake failed"),
            Self::Http => formatter.write_str("board HTTP connection failed"),
            Self::Timeout => formatter.write_str("board mTLS connection timed out"),
            Self::TrustUnavailable => {
                formatter.write_str("board trust state unavailable (last reload failed)")
            }
            Self::NoPostQuantum => formatter.write_str(
                "board listener needs X25519MLKEM768, which this build's TLS provider does not \
                 offer; use the default build (feature tls-aws-lc)",
            ),
        }
    }
}

impl Error for BoardApiError {}

impl From<sqlx::Error> for BoardApiError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Clone)]
pub struct BoardApi {
    pool: PgPool,
    identity: Arc<ServerIdentity>,
    provider: Arc<CryptoProvider>,
    revoked: Arc<RwLock<BTreeSet<(Uuid, String)>>>,
    trust: Arc<Mutex<TrustCache>>,
    trust_ttl: Duration,
}

/// The board-service TLS identity, kept so the server configuration can be
/// rebuilt when the client trust anchors change.
struct ServerIdentity {
    certificates: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

/// One snapshot of the client-certificate trust anchors (every tenant's
/// issuing-CA certificate) and the acceptor built from exactly those.
struct TrustState {
    anchors: Vec<Vec<u8>>,
    acceptor: TlsAcceptor,
}

/// The current trust snapshot and when it was last (re)loaded.
struct TrustCache {
    state: TrustState,
    /// Start of the last reload attempt, successful or not; `None` forces
    /// the next connection to reload (`force_trust_reload`).
    checked_at: Option<Instant>,
    /// False after a failed reload: every connection is refused until the
    /// next attempt, never served from the older snapshot.
    healthy: bool,
}

impl BoardApi {
    /// Validates the board-service identity and loads the current trust.
    ///
    /// Zero issuing CAs is not a start-up error (Plan D Task 4, 2026-11-26):
    /// the listener starts and refuses every client until a tenant issuer
    /// exists.  Trust anchors and revocations are then re-read from the
    /// database at most once per `TRUST_CACHE_TTL`, so a new tenant issuer or
    /// a CA change takes effect within that time without a restart.
    pub async fn new(
        pool: PgPool,
        server_certificate_pem: &[u8],
        server_private_key_pem: &[u8],
    ) -> Result<Self, BoardApiError> {
        let certificates = rustls_pemfile::certs(&mut BufReader::new(server_certificate_pem))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| BoardApiError::Configuration)?;
        let key = rustls_pemfile::private_key(&mut BufReader::new(server_private_key_pem))
            .map_err(|_| BoardApiError::Configuration)?
            .ok_or(BoardApiError::Configuration)?;
        if certificates.is_empty() {
            return Err(BoardApiError::Configuration);
        }
        let identity = Arc::new(ServerIdentity { certificates, key });
        // The compiled-in provider (src/tls.rs: aws-lc-rs by default, or
        // rustls-rustcrypto with the opt-in ring-free `tls-rustcrypto`).
        let provider = crate::tls::provider();
        if !offers_post_quantum(&provider) {
            return Err(BoardApiError::NoPostQuantum);
        }
        if !is_mldsa65(&identity.certificates[0]) {
            // Still served: migration devices (NEXUSAI_ALLOW_CLASSICAL) accept
            // it.  Default devices refuse the handshake, which looks like a
            // dead service from their side, so say it here.
            eprintln!(
                "event=board_listener_classical_certificate detail=\"default devices accept only \
                 an ML-DSA-65 certificate and cannot check in\""
            );
        }
        let (revoked, anchors) = load_trust(&pool).await?;
        let revoked = Arc::new(RwLock::new(revoked));
        // Builds once here so a bad certificate/key pair fails at start-up.
        let acceptor = build_acceptor(&identity, &provider, &anchors, &revoked)?;
        Ok(Self {
            pool,
            identity,
            provider,
            revoked,
            trust: Arc::new(Mutex::new(TrustCache {
                state: TrustState { anchors, acceptor },
                checked_at: Some(Instant::now()),
                healthy: true,
            })),
            trust_ttl: TRUST_CACHE_TTL,
        })
    }

    /// Replaces the trust-cache TTL (default `TRUST_CACHE_TTL`).  For tests:
    /// a long TTL plus `force_trust_reload` makes "served from the cache"
    /// and "reloaded" deterministic instead of sleep-timed (second review
    /// M7).  Production uses the default.
    #[must_use]
    pub fn with_trust_ttl(mut self, ttl: Duration) -> Self {
        self.trust_ttl = ttl;
        self
    }

    /// Makes the next connection reload the trust state, whatever the TTL.
    /// Only ever causes an earlier reload (never a stale accept).
    pub async fn force_trust_reload(&self) {
        self.trust.lock().await.checked_at = None;
    }

    /// Accepts until `shutdown` drains (CR-008), then returns `Ok` and
    /// accepts nothing more; the listener closes when it is dropped.  Open
    /// connections run on the shutdown tracker: each finishes the request
    /// it is serving, then closes instead of waiting for another
    /// (`serve_http`), all within `CONNECTION_TIMEOUT`.
    pub async fn serve(
        self,
        listener: TcpListener,
        shutdown: Shutdown,
    ) -> Result<(), BoardApiError> {
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let draining = shutdown.draining();
        tokio::pin!(draining);
        loop {
            let (stream, _) = tokio::select! {
                accepted = listener.accept() => accepted.map_err(|_| BoardApiError::Io)?,
                () = &mut draining => return Ok(()),
            };
            let permit = tokio::select! {
                permit = permits.clone().acquire_owned() => {
                    permit.map_err(|_| BoardApiError::Io)?
                }
                () = &mut draining => return Ok(()),
            };
            let api = self.clone();
            let connection_shutdown = shutdown.clone();
            shutdown.tracker().spawn(async move {
                let _permit = permit;
                match tokio::time::timeout(
                    CONNECTION_TIMEOUT,
                    api.handle_connection(stream, &connection_shutdown),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(BoardApiError::Handshake)) => {}
                    Ok(Err(error)) => eprintln!("event=board_connection_failed error={error}"),
                    Err(_) => eprintln!("event=board_connection_timeout"),
                }
            });
        }
    }

    /// Returns the acceptor for this connection from the cached trust
    /// state, re-reading revocations and trust anchors when the cache is
    /// older than the TTL (`TRUST_CACHE_TTL`), each reload bounded by
    /// `TRUST_RELOAD_TIMEOUT`.  The lock is held across the reload, so
    /// concurrent connections wait for one reload instead of each issuing
    /// their own.  Any database error refuses this connection and every
    /// other one until the next attempt (fail closed): a handshake is never
    /// accepted on trust state that could not be confirmed current within
    /// the TTL.  The acceptor is rebuilt only when the anchor set changed;
    /// each handshake runs on one consistent snapshot.
    async fn refresh_trust(&self) -> Result<TlsAcceptor, BoardApiError> {
        let mut cache = self.trust.lock().await;
        if cache
            .checked_at
            .is_some_and(|checked_at| checked_at.elapsed() < self.trust_ttl)
        {
            return if cache.healthy {
                Ok(cache.state.acceptor.clone())
            } else {
                Err(BoardApiError::TrustUnavailable)
            };
        }
        cache.checked_at = Some(Instant::now());
        cache.healthy = false;
        let (revoked, anchors) = tokio::time::timeout(TRUST_RELOAD_TIMEOUT, load_trust(&self.pool))
            .await
            .map_err(|_| BoardApiError::TrustUnavailable)??;
        *self
            .revoked
            .write()
            .map_err(|_| BoardApiError::Configuration)? = revoked;
        if cache.state.anchors != anchors {
            let acceptor = build_acceptor(&self.identity, &self.provider, &anchors, &self.revoked)?;
            cache.state = TrustState { anchors, acceptor };
        }
        cache.healthy = true;
        Ok(cache.state.acceptor.clone())
    }

    async fn handle_connection(
        &self,
        stream: TcpStream,
        shutdown: &Shutdown,
    ) -> Result<(), BoardApiError> {
        let acceptor = self.refresh_trust().await?;
        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream))
            .await
            .map_err(|_| BoardApiError::Timeout)?
            .map_err(|_| BoardApiError::Handshake)?;
        let certificate = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certificates| certificates.first())
            .map(|certificate| certificate.as_ref().to_vec())
            .ok_or(BoardApiError::Handshake)?;
        serve_http(stream, self.pool.clone(), certificate, shutdown).await
    }
}

/// Revoked serials and trust anchors from ONE read-only snapshot (third
/// review N5): repeatable read, so the two sets are consistent with each
/// other, and bounded at the database by `TRUST_RELOAD_DB_TIMEOUT`
/// (`lock_timeout` and `statement_timeout`, transaction-local) so a stalled
/// reload frees its pooled connection instead of waiting for the lock.
async fn load_trust(
    pool: &PgPool,
) -> Result<(BTreeSet<(Uuid, String)>, Vec<Vec<u8>>), sqlx::Error> {
    // `statement_timeout` is per statement and the reload runs two data
    // statements (`load_revoked`, `load_anchors`), so each gets half of the
    // database bound: together they stay under `TRUST_RELOAD_DB_TIMEOUT`,
    // below the 3 s client bound (scoped review m5).
    let bound = format!("{}ms", TRUST_RELOAD_DB_TIMEOUT.as_millis() / 2);
    let mut transaction = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *transaction)
        .await?;
    sqlx::query(
        "SELECT set_config('lock_timeout', $1, true), set_config('statement_timeout', $1, true)",
    )
    .bind(&bound)
    .execute(&mut *transaction)
    .await?;
    let revoked = load_revoked(&mut transaction).await?;
    let anchors = load_anchors(&mut transaction).await?;
    transaction.commit().await?;
    Ok((revoked, anchors))
}

/// Every tenant's issuing-CA certificate, in a stable order so two loads of
/// the same set compare equal.  WebPKI path validation against this union is
/// only the first gate; the tenant is decided afterwards by the exact stored
/// certificate DER and that tenant's own issuer (`map_board_identity`).
async fn load_anchors(connection: &mut PgConnection) -> Result<Vec<Vec<u8>>, sqlx::Error> {
    sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT DISTINCT certificate_der FROM issuing_cas ORDER BY certificate_der",
    )
    .fetch_all(&mut *connection)
    .await
}

/// The one key exchange a default device offers (kernel `tls_client.rs`,
/// 2026-12-03; NIST FIPS 203).
fn offers_post_quantum(provider: &CryptoProvider) -> bool {
    provider
        .kx_groups
        .iter()
        .any(|group| group.name() == NamedGroup::X25519MLKEM768)
}

/// The leaf's public key is ML-DSA-65 (id-ml-dsa-65, FIPS 204).
fn is_mldsa65(certificate: &CertificateDer<'_>) -> bool {
    X509Certificate::from_der(certificate.as_ref()).is_ok_and(|(_, leaf)| {
        leaf.public_key().algorithm.algorithm.to_id_string() == "2.16.840.1.101.3.4.3.18"
    })
}

fn build_acceptor(
    identity: &ServerIdentity,
    provider: &Arc<CryptoProvider>,
    anchors: &[Vec<u8>],
    revoked: &Arc<RwLock<BTreeSet<(Uuid, String)>>>,
) -> Result<TlsAcceptor, BoardApiError> {
    let mut roots = RootCertStore::empty();
    // An unparsable anchor (database integrity problem) is skipped, not
    // fatal: only that issuer's boards are refused, the others keep working.
    let (_, ignored) = roots.add_parsable_certificates(
        anchors
            .iter()
            .map(|der| CertificateDer::from(der.as_slice())),
    );
    if ignored > 0 {
        eprintln!("event=board_trust_anchor_ignored count={ignored}");
    }
    let inner = if roots.is_empty() {
        None
    } else {
        Some(
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|_| BoardApiError::Configuration)?,
        )
    };
    let verifier = Arc::new(ServiceClientVerifier {
        inner,
        revoked: revoked.clone(),
        schemes: provider
            .signature_verification_algorithms
            .supported_schemes(),
    });
    let configuration = ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| BoardApiError::Configuration)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(identity.certificates.clone(), identity.key.clone_key())
        .map_err(|_| BoardApiError::Configuration)?;
    Ok(TlsAcceptor::from(Arc::new(configuration)))
}

/// Revoked serials for the handshake gate.  Expired certificates are left
/// out (second review M2): the WebPKI verifier rejects a certificate past
/// its notAfter before this list is consulted, and `map_board_identity`
/// re-checks both the certificate's own validity and the stored status per
/// request.  The one-day margin covers clock skew between the database and
/// this host, so the list only drops a serial once both agree it expired.
/// Without the filter the set (and the per-reload scan) grew forever.
async fn load_revoked(
    connection: &mut PgConnection,
) -> Result<BTreeSet<(Uuid, String)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT tenant_id, serial FROM certificates \
         WHERE status = 'revoked' AND not_after > now() - interval '1 day' \
         ORDER BY tenant_id, serial",
    )
    .fetch_all(&mut *connection)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get::<Uuid, _>("tenant_id"),
                row.get::<String, _>("serial"),
            )
        })
        .collect())
}

async fn serve_http(
    stream: TlsStream<TcpStream>,
    pool: PgPool,
    certificate: Vec<u8>,
    shutdown: &Shutdown,
) -> Result<(), BoardApiError> {
    let app = router(pool);
    let service = service_fn(move |mut request: Request<hyper::body::Incoming>| {
        request
            .extensions_mut()
            .insert(VerifiedClientCertificate(certificate.clone()));
        let mut app = app.clone();
        async move { app.call(request).await }
    });
    let connection = http1::Builder::new().serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let draining = shutdown.draining();
    tokio::pin!(draining);
    let result = tokio::select! {
        result = connection.as_mut() => result,
        () = &mut draining => {
            // hyper finishes the request in flight, then closes a keep-alive
            // connection instead of reading another request (CR-008).
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    result.map_err(|_| BoardApiError::Http)
}

#[derive(Clone)]
struct VerifiedClientCertificate(Vec<u8>);

fn router(pool: PgPool) -> Router {
    Router::new()
        .route("/v1/boards/self/bundle", get(board_bundle))
        .route("/v1/boards/self/profile", get(board_profile))
        .route(
            nxmdm::sync::REPORT_PATH,
            post(board_report).layer(DefaultBodyLimit::max(nxmdm::sync::MAX_REPORT)),
        )
        .with_state(pool)
}

async fn board_bundle(
    State(pool): State<PgPool>,
    Extension(certificate): Extension<VerifiedClientCertificate>,
    RawQuery(query): RawQuery,
) -> Response {
    let after = match parse_after(query.as_deref()) {
        Ok(after) => after,
        Err(()) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "after must be one unsigned sequence",
            )
        }
    };
    let identity = match identify(&pool, &certificate.0).await {
        Ok(identity) => identity,
        Err(refusal) => return refusal,
    };
    let scope = TenantScope::new(identity.tenant_id);
    let latest = match bundles::latest(&pool, scope, identity.group_id).await {
        Ok(Some(bundle)) => bundle,
        Ok(None) => {
            record_checkin(&pool, &identity, CheckinOutcome::NoBundle).await;
            return error_response(StatusCode::NOT_FOUND, "no current bundle");
        }
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "bundle unavailable"),
    };
    if after > latest.seq {
        return error_response(
            StatusCode::BAD_REQUEST,
            "after is ahead of the latest sequence",
        );
    }
    if let Err(refusal) = seen(&pool, &identity).await {
        return refusal;
    }
    if after == latest.seq {
        record_checkin(
            &pool,
            &identity,
            CheckinOutcome::Current { seq: latest.seq },
        )
        .await;
        no_content()
    } else {
        record_checkin(&pool, &identity, CheckinOutcome::Served { seq: latest.seq }).await;
        download_response(latest)
    }
}

/// The profile the hospital approved for this board (`nxmdm 2`).
async fn board_profile(
    State(pool): State<PgPool>,
    Extension(certificate): Extension<VerifiedClientCertificate>,
    RawQuery(query): RawQuery,
) -> Response {
    let Ok(after) = parse_after(query.as_deref()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "after must be one unsigned sequence",
        );
    };
    let identity = match identify(&pool, &certificate.0).await {
        Ok(identity) => identity,
        Err(refusal) => return refusal,
    };
    if let Err(refusal) = seen(&pool, &identity).await {
        return refusal;
    }
    let board = identity.managed();
    let offer = match mdm::offered(&pool, &board).await {
        Ok(Some(offer)) => offer,
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "no profile"),
        Err(error) => {
            eprintln!("event=mdm_offer_failed error={error}");
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "profile unavailable");
        }
    };
    // Also when `after` is higher: the newer one may have been withdrawn.
    if after >= offer.seq || !offer.is_open() {
        return no_content();
    }
    let Some(body) = nxmdm::sync::pack(&offer.profile, &offer.signature) else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "profile unavailable");
    };
    // Never without its row: the next request comes with this `seq` and gets
    // nothing, so the page would say "not fetched" for good.  The device asks
    // again after an error.
    if let Err(error) = mdm::mark_fetched(&pool, &board, &offer).await {
        eprintln!("event=mdm_fetch_audit_failed error={error}");
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "profile unavailable");
    }
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn board_report(
    State(pool): State<PgPool>,
    Extension(certificate): Extension<VerifiedClientCertificate>,
    body: Bytes,
) -> Response {
    let identity = match identify(&pool, &certificate.0).await {
        Ok(identity) => identity,
        Err(refusal) => return refusal,
    };
    let Some((text, report)) = std::str::from_utf8(&body)
        .ok()
        .and_then(|text| Some((text, nxmdm::report::parse(text)?)))
    else {
        return error_response(StatusCode::BAD_REQUEST, "not a report");
    };
    if let Err(refusal) = seen(&pool, &identity).await {
        return refusal;
    }
    match mdm::store_report(&pool, &identity.managed(), text, &report).await {
        Ok(()) => no_content(),
        Err(mdm::ReportError::NotManaged) => {
            error_response(StatusCode::NOT_FOUND, "board is not managed")
        }
        Err(mdm::ReportError::OtherDevice) => {
            error_response(StatusCode::BAD_REQUEST, "report of another device")
        }
        Err(mdm::ReportError::Store(error)) => {
            eprintln!("event=mdm_report_failed error={error}");
            error_response(StatusCode::SERVICE_UNAVAILABLE, "report not stored")
        }
    }
}

/// The board behind the client certificate, or the answer that refuses it.
async fn identify(pool: &PgPool, certificate: &[u8]) -> Result<BoardIdentity, Response> {
    match map_board_identity(pool, certificate).await {
        Ok(identity) => Ok(identity),
        Err(MappingError::Unauthenticated(status)) => {
            Err(error_response(status, "board identity refused"))
        }
        Err(MappingError::Unavailable) => Err(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "board unavailable",
        )),
        Err(MappingError::Refused(identity, reason)) => {
            record_checkin(pool, &identity, CheckinOutcome::Refused(reason)).await;
            Err(error_response(
                StatusCode::FORBIDDEN,
                "board identity refused",
            ))
        }
    }
}

async fn seen(pool: &PgPool, identity: &BoardIdentity) -> Result<(), Response> {
    sqlx::query(
        "UPDATE boards SET last_seen_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND group_id = $3 AND is_active",
    )
    .bind(identity.tenant_id)
    .bind(identity.board_id)
    .bind(identity.group_id)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| {
        eprintln!("event=board_last_seen_failed error={error}");
        error_response(StatusCode::SERVICE_UNAVAILABLE, "board unavailable")
    })
}

fn no_content() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn parse_after(query: Option<&str>) -> Result<u64, ()> {
    let Some(query) = query else {
        return Err(());
    };
    let mut fields = query.split('&');
    let field = fields.next().ok_or(())?;
    if fields.next().is_some() {
        return Err(());
    }
    let value = field.strip_prefix("after=").ok_or(())?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    let after = value.parse::<u64>().map_err(|_| ())?;
    if after > i64::MAX as u64 {
        return Err(());
    }
    Ok(after)
}

struct BoardIdentity {
    tenant_id: Uuid,
    group_id: Uuid,
    board_id: Uuid,
    /// Canonical serial of the presented (and stored) board certificate.
    serial: String,
}

impl BoardIdentity {
    fn managed(&self) -> mdm::Board<'_> {
        mdm::Board {
            tenant: self.tenant_id,
            id: self.board_id,
            serial: &self.serial,
        }
    }
}

enum MappingError {
    /// No board is authenticated: unparsable or out-of-window certificate,
    /// no stored certificate with exactly these bytes in the claimed tenant,
    /// or not signed by that tenant's issuer.  Never audited per tenant —
    /// the tenant named in the certificate is not trustworthy here (the
    /// WebPKI gate accepts any tenant's issuer).
    Unauthenticated(StatusCode),
    Unavailable,
    /// The exact stored certificate of a known board, signed by its own
    /// tenant's issuer, refused by state (inactive board, retired/revoked
    /// certificate, outside its stored validity).  Audited.
    Refused(BoardIdentity, &'static str),
}

async fn map_board_identity(pool: &PgPool, der: &[u8]) -> Result<BoardIdentity, MappingError> {
    let forbidden = MappingError::Unauthenticated(StatusCode::FORBIDDEN);
    let Ok((_, certificate)) = X509Certificate::from_der(der) else {
        return Err(forbidden);
    };
    if !certificate.validity().is_valid() {
        return Err(forbidden);
    }
    let mut organizations = certificate.subject().iter_organization();
    let Some(tenant) = organizations
        .next()
        .and_then(|attribute| attribute.as_str().ok())
        .and_then(|value| Uuid::parse_str(value).ok())
    else {
        return Err(forbidden);
    };
    if organizations.next().is_some()
        || certificate.subject().iter_organizational_unit().count() != 1
        || certificate
            .subject()
            .iter_organizational_unit()
            .next()
            .and_then(|attribute| attribute.as_str().ok())
            != Some("board")
    {
        return Err(forbidden);
    }
    let serial = certificate.tbs_certificate.serial.to_str_radix(16);
    // The hand-off predicate is issuance::HANDOFF_OPEN_SQL, the one
    // definition shared with the portal and the renewal refusal; it ties the
    // successor to the same board and group (second review M4).
    let row = sqlx::query(&format!(
        "SELECT c.id, c.group_id, c.board_id, c.certificate_der, c.status, c.not_before, \
                c.not_after, c.first_checkin_at IS NULL AS never_checked_in, \
                ca.certificate_der AS ca_der, b.is_active, \
                {} AS handoff_open \
         FROM certificates c \
         JOIN boards b ON b.tenant_id = c.tenant_id AND b.id = c.board_id AND b.group_id = c.group_id \
         JOIN issuing_cas ca ON ca.tenant_id = c.tenant_id AND ca.id = c.issuing_ca_id \
         WHERE c.tenant_id = $1 AND c.serial = $2 AND c.kind = 'board'",
        crate::issuance::HANDOFF_OPEN_SQL
    ))
    .bind(tenant)
    .bind(&serial)
    .fetch_optional(pool)
    .await
    .map_err(|_| MappingError::Unavailable)?;
    // Unknown mapping: 403, like every other refusal of an identity
    // (Plan D Task 4; was 404, which the board reads as "no bundle yet").
    let Some(row) = row else {
        return Err(forbidden);
    };
    let stored_der = row.get::<Vec<u8>, _>("certificate_der");
    let ca_der = row.get::<Vec<u8>, _>("ca_der");
    let Ok((_, issuer)) = X509Certificate::from_der(&ca_der) else {
        return Err(forbidden);
    };
    if stored_der != der
        || certificate.issuer() != issuer.subject()
        || !crate::tls::verify_issued_by(der, &issuer)
    {
        return Err(forbidden);
    }
    let Some(board_id) = row.get::<Option<Uuid>, _>("board_id") else {
        return Err(forbidden);
    };
    let identity = BoardIdentity {
        tenant_id: tenant,
        group_id: row.get::<Uuid, _>("group_id"),
        board_id,
        serial,
    };
    let now = OffsetDateTime::now_utc();
    let refusal = match row.get::<String, _>("status").as_str() {
        "issued" => None,
        // Renewal hand-off (migrations 0008/0009): the predecessor still
        // fetches the bundle that carries its successor until the successor
        // itself has checked in once — but only before its
        // handoff_expires_at (issuance::RENEWAL_HANDOFF_DAYS after the
        // renewal) and only while the successor is issued.  Revoking either
        // certificate therefore closes it at once (the predecessor becomes
        // 'revoked'; a revoked successor fails `s.status = 'issued'`).
        // Closing the hand-off is not distrusting the key: the successor
        // carries the same key (issuance::RevocationScope::Key).
        // The predecessor receives the same group bundle as any board: the
        // bundle is signed per group, so there is nothing narrower to serve.
        "retired" if row.get::<bool, _>("handoff_open") => None,
        "retired" => Some("certificate_retired"),
        "revoked" => Some("certificate_revoked"),
        _ => Some("certificate_not_issued"),
    }
    .or_else(|| (!row.get::<bool, _>("is_active")).then_some("board_inactive"))
    .or_else(|| {
        (row.get::<OffsetDateTime, _>("not_before") > now
            || row.get::<OffsetDateTime, _>("not_after") <= now)
            .then_some("certificate_outside_validity")
    });
    if let Some(reason) = refusal {
        return Err(MappingError::Refused(identity, reason));
    }
    // First successful check-in of an ISSUED certificate: record it once
    // (closes its predecessor's renewal hand-off).  One indexed UPDATE per
    // certificate lifetime, never per poll.  A failure only leaves the
    // hand-off open until the next poll, so it is logged, not fatal.
    if row.get::<String, _>("status") == "issued" && row.get::<bool, _>("never_checked_in") {
        let marked = sqlx::query(
            "UPDATE certificates SET first_checkin_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND first_checkin_at IS NULL",
        )
        .bind(tenant)
        .bind(row.get::<Uuid, _>("id"))
        .execute(pool)
        .await;
        if let Err(error) = marked {
            eprintln!("event=board_first_checkin_mark_failed tenant={tenant} error={error}");
        }
    }
    Ok(identity)
}

/// One check-in outcome of an authenticated board.
#[derive(Debug, Clone, Copy)]
enum CheckinOutcome {
    /// 204: the board already holds `seq`.
    Current { seq: u64 },
    /// 200: bundle `seq` was served.
    Served { seq: u64 },
    /// 404: no bundle exists for the board's group yet.
    NoBundle,
    /// 403 for a known board, with the reason.
    Refused(&'static str),
}

impl CheckinOutcome {
    /// What `board_checkin_state.last_outcome` stores.  200 and 204 for the
    /// same sequence are one state ("the board holds seq N"), so the 204 that
    /// follows every download, and every later 6-hourly 204, writes nothing.
    fn state_key(self) -> String {
        match self {
            Self::Current { seq } | Self::Served { seq } => format!("ok:{seq}"),
            Self::NoBundle => "no_bundle".to_owned(),
            Self::Refused(reason) => format!("refused:{reason}"),
        }
    }

    const fn http_status(self) -> u16 {
        match self {
            Self::Current { .. } => 204,
            Self::Served { .. } => 200,
            Self::NoBundle => 404,
            Self::Refused(_) => 403,
        }
    }

    /// The audit row's `outcome`, given the previously audited state.
    const fn label(self, first: bool) -> &'static str {
        match self {
            Self::Refused(_) => "refused",
            _ if first => "first_seen",
            Self::Served { .. } => "bundle_served",
            Self::Current { .. } => "up_to_date",
            Self::NoBundle => "no_bundle",
        }
    }

    fn details(self, identity: &BoardIdentity) -> serde_json::Value {
        let mut details = serde_json::json!({
            "board_id": identity.board_id,
            "group_id": identity.group_id,
            "http_status": self.http_status(),
        });
        match self {
            Self::Current { seq } | Self::Served { seq } => {
                details["seq"] = serde_json::Value::from(seq);
            }
            Self::Refused(reason) => {
                details["reason"] = serde_json::Value::from(reason);
            }
            Self::NoBundle => {}
        }
        details
    }
}

/// Audits a check-in when its outcome differs from the last audited one.
///
/// FAIL-OPEN, deliberately, for this read-only endpoint: if the audit write
/// fails, the response the board was going to get (the tenant's already
/// signed bundle, a 204 or a 403) is still sent, and the failure is logged.
/// The state row and the audit row commit together or not at all, so after
/// an audit outage the outcome is still "unaudited" and the next poll writes
/// it — evidence is delayed, never falsified.  Failing closed instead would
/// turn an audit-path fault into every board in every tenant failing its
/// check-in and retrying, and would stop revocations and renewed identities
/// from reaching boards — a worse security outcome than a delayed row for an
/// action that changes nothing on the server (a 403 refusal stays a 403
/// either way).  Cost if wrong: a check-in during an audit outage is
/// missing from the chain until the board's next poll (up to 6 h).
async fn record_checkin(pool: &PgPool, identity: &BoardIdentity, outcome: CheckinOutcome) {
    if let Err(error) = try_record_checkin(pool, identity, outcome).await {
        eprintln!(
            "event=board_checkin_audit_failed tenant={} board={} outcome={} error={error}",
            identity.tenant_id,
            identity.board_id,
            outcome.state_key()
        );
    }
}

async fn try_record_checkin(
    pool: &PgPool,
    identity: &BoardIdentity,
    outcome: CheckinOutcome,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let key = outcome.state_key();
    // Fast path: the steady-state poll is one indexed read and no write.
    let stored = sqlx::query_scalar::<_, Option<String>>(
        "SELECT last_outcome FROM board_checkin_state WHERE tenant_id = $1 AND board_id = $2",
    )
    .bind(identity.tenant_id)
    .bind(identity.board_id)
    .fetch_optional(pool)
    .await?;
    if stored.flatten().as_deref() == Some(key.as_str()) {
        return Ok(());
    }
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "INSERT INTO board_checkin_state (tenant_id, board_id) VALUES ($1, $2) \
         ON CONFLICT (tenant_id, board_id) DO NOTHING",
    )
    .bind(identity.tenant_id)
    .bind(identity.board_id)
    .execute(&mut *transaction)
    .await?;
    let previous = sqlx::query_scalar::<_, Option<String>>(
        "SELECT last_outcome FROM board_checkin_state \
         WHERE tenant_id = $1 AND board_id = $2 FOR UPDATE",
    )
    .bind(identity.tenant_id)
    .bind(identity.board_id)
    .fetch_one(&mut *transaction)
    .await?;
    if previous.as_deref() == Some(key.as_str()) {
        // A concurrent check-in of the same board recorded it first.
        transaction.commit().await?;
        return Ok(());
    }
    sqlx::query(
        "UPDATE board_checkin_state SET last_outcome = $3, updated_at = now() \
         WHERE tenant_id = $1 AND board_id = $2",
    )
    .bind(identity.tenant_id)
    .bind(identity.board_id)
    .bind(&key)
    .execute(&mut *transaction)
    .await?;
    audit::record_with_details(
        &mut *transaction,
        TenantScope::new(identity.tenant_id),
        &format!("board:{}", identity.board_id),
        "board_checkin",
        Some(&identity.serial),
        outcome.label(previous.is_none()),
        &outcome.details(identity),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

pub fn download_response(bundle: BuiltBundle) -> Response {
    let mut response = Response::new(Body::from(bundle.artifact));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(&bundle.seq.to_string()) {
        headers.insert("x-nxcb-seq", value);
    }
    if let Ok(value) = HeaderValue::from_str(&bundle.not_after.to_string()) {
        headers.insert("x-nxcb-not-after", value);
    }
    let disposition = format!("attachment; filename=\"bundle-{}.nxcb\"", bundle.seq);
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

pub fn error_response(status: StatusCode, message: &'static str) -> Response {
    let mut response = (status, message).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Debug)]
struct ServiceClientVerifier {
    /// WebPKI verification against the current anchors; `None` when no
    /// tenant issuer exists, which refuses every client certificate.
    inner: Option<Arc<dyn ClientCertVerifier>>,
    revoked: Arc<RwLock<BTreeSet<(Uuid, String)>>>,
    schemes: Vec<SignatureScheme>,
}

impl ClientCertVerifier for ServiceClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.inner
            .as_ref()
            .map_or(&[], |inner| inner.root_hint_subjects())
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        let Some(inner) = &self.inner else {
            return Err(rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        };
        let verified = inner.verify_client_cert(end_entity, intermediates, now)?;
        let (_, certificate) = X509Certificate::from_der(end_entity.as_ref())
            .map_err(|_| rustls::Error::InvalidCertificate(CertificateError::BadEncoding))?;
        let mut organizations = certificate.subject().iter_organization();
        let tenant = organizations
            .next()
            .and_then(|attribute| attribute.as_str().ok())
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or_else(|| rustls::Error::General("client identity rejected".to_owned()))?;
        if organizations.next().is_some() {
            return Err(rustls::Error::General(
                "client identity rejected".to_owned(),
            ));
        }
        let serial = certificate.tbs_certificate.serial.to_str_radix(16);
        let revoked = self
            .revoked
            .read()
            .map_err(|_| rustls::Error::General("revocation state unavailable".to_owned()))?;
        if revoked.contains(&(tenant, serial)) {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Revoked));
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        match &self.inner {
            Some(inner) => inner.verify_tls12_signature(message, cert, dss),
            None => Err(rustls::Error::General("no client trust anchors".to_owned())),
        }
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        match &self.inner {
            Some(inner) => inner.verify_tls13_signature(message, cert, dss),
            None => Err(rustls::Error::General("no client trust anchors".to_owned())),
        }
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.as_ref().map_or_else(
            || self.schemes.clone(),
            |inner| inner.supported_verify_schemes(),
        )
    }
}

/// Post-quantum handshake of the listener configuration (2026-12-25): what a
/// default device offers must complete, without a database.
#[cfg(all(test, feature = "tls-aws-lc"))]
mod tests {
    use super::*;
    use ml_dsa::{signature::Keypair, MlDsa65, SigningKey};
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair};
    use rustls::{
        client::danger::{ServerCertVerified, ServerCertVerifier},
        pki_types::{PrivatePkcs8KeyDer, ServerName},
        ClientConfig,
    };
    use tokio_rustls::TlsConnector;

    const MLDSA65: &[u64] = &[2, 16, 840, 1, 101, 3, 4, 3, 18];

    /// Self-signed ML-DSA-65 leaf and its seed-form PKCS#8 key (rcgen 0.13
    /// has no ML-DSA).  The signature is filler: a device pins the leaf and
    /// never checks it; the handshake proves the key.
    fn mldsa_identity() -> ServerIdentity {
        let seed = [7u8; 32];
        let key = SigningKey::<MlDsa65>::from_seed(&seed.into());
        let public = key.verifying_key().encode();
        let oid = yasna::models::ObjectIdentifier::from_slice(MLDSA65);
        let name = |w: yasna::DERWriter<'_>| w.write_sequence(|_| ());
        let time = |w: yasna::DERWriter<'_>, year: &str| {
            w.write_tagged_implicit(yasna::tags::TAG_UTCTIME, |w| {
                w.write_bytes(format!("{year}0101000000Z").as_bytes());
            });
        };
        let certificate = yasna::construct_der(|w| {
            w.write_sequence(|w| {
                w.next().write_sequence(|w| {
                    w.next()
                        .write_tagged(yasna::Tag::context(0), |w| w.write_u8(2));
                    w.next().write_u8(1);
                    w.next().write_sequence(|w| w.next().write_oid(&oid));
                    name(w.next());
                    w.next().write_sequence(|w| {
                        time(w.next(), "26");
                        time(w.next(), "46");
                    });
                    name(w.next());
                    w.next().write_sequence(|w| {
                        w.next().write_sequence(|w| w.next().write_oid(&oid));
                        w.next().write_bitvec_bytes(&public, public.len() * 8);
                    });
                });
                w.next().write_sequence(|w| w.next().write_oid(&oid));
                w.next().write_bitvec_bytes(&[0u8; 3309], 3309 * 8);
            });
        });
        let inner = yasna::construct_der(|w| {
            w.write_tagged_implicit(yasna::Tag::context(0), |w| w.write_bytes(&seed));
        });
        let pkcs8 = yasna::construct_der(|w| {
            w.write_sequence(|w| {
                w.next().write_u8(0);
                w.next().write_sequence(|w| w.next().write_oid(&oid));
                w.next().write_bytes(&inner);
            });
        });
        ServerIdentity {
            certificates: vec![CertificateDer::from(certificate)],
            key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8)),
        }
    }

    /// Like a device: the leaf must be the pinned one, the handshake
    /// signature must verify with ML-DSA-65.
    #[derive(Debug)]
    struct Pinned(CertificateDer<'static>, Arc<CryptoProvider>);

    impl ServerCertVerifier for Pinned {
        fn verify_server_cert(
            &self,
            leaf: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            assert_eq!(leaf.as_ref(), self.0.as_ref());
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            unreachable!("TLS 1.3 only")
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.1.signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ML_DSA_65]
        }
    }

    /// Key exchange group of a mutual handshake with a client that offers
    /// only `group`.
    async fn negotiated(group: NamedGroup) -> NamedGroup {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca.self_signed(&ca_key).unwrap();
        let board_key = KeyPair::generate().unwrap();
        let mut board = CertificateParams::new(Vec::<String>::new()).unwrap();
        board
            .distinguished_name
            .push(DnType::OrganizationName, Uuid::from_u128(1).to_string());
        board.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
        let board = board.signed_by(&board_key, &ca, &ca_key).unwrap();

        let identity = mldsa_identity();
        let provider = crate::tls::provider();
        let acceptor = build_acceptor(
            &identity,
            &provider,
            &[ca.der().to_vec()],
            &Arc::new(RwLock::new(BTreeSet::new())),
        )
        .unwrap();

        let mut device = (*provider).clone();
        device.kx_groups.retain(|g| g.name() == group);
        let device = Arc::new(device);
        let client = ClientConfig::builder_with_provider(device.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned(
                identity.certificates[0].clone(),
                device,
            )))
            .with_client_auth_cert(
                vec![board.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(board_key.serialize_der())),
            )
            .unwrap();

        let (near, far) = tokio::io::duplex(64 * 1024);
        let name = ServerName::try_from("localhost").unwrap();
        let (server, client) = tokio::join!(
            acceptor.accept(near),
            TlsConnector::from(Arc::new(client)).connect(name, far)
        );
        client.unwrap();
        let server = server.unwrap();
        let used = server.get_ref().1.negotiated_key_exchange_group();
        used.unwrap().name()
    }

    #[tokio::test]
    async fn a_default_device_completes_the_mutual_handshake() {
        let group = NamedGroup::X25519MLKEM768;
        assert_eq!(negotiated(group).await, group);
    }

    #[tokio::test]
    async fn a_classical_key_exchange_still_works_for_migration_devices() {
        assert_eq!(negotiated(NamedGroup::X25519).await, NamedGroup::X25519);
    }

    #[test]
    fn the_classical_leaf_is_told_apart() {
        let key = KeyPair::generate().unwrap();
        let classical = CertificateParams::new(Vec::<String>::new())
            .unwrap()
            .self_signed(&key)
            .unwrap();
        assert!(!is_mldsa65(classical.der()));
        assert!(is_mldsa65(&mldsa_identity().certificates[0]));
    }
}
