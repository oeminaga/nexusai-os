//! OpenBao authentication (production gate "OpenBao hardening"; SOC 2
//! CC6.1/CC6.6/CC6.7, ISO 27001 A.5.17/A.8.24; UCF CR-008).
//!
//! Before this gate certsvc held ONE static token (the root token, in dev)
//! that never renewed and could create mounts and unwrap the ML-DSA seed.
//! Now:
//! - [`Credential::AppRole`] logs in with a role id and a secret id READ FROM
//!   A FILE on every login (rotate the secret id without a restart; it never
//!   sits in the environment or in a log line), gets a short-lived token
//!   bound to `deploy/openbao/certsvc-policy.hcl`, renews it at 2/3 of its
//!   TTL and logs in again when renewal is refused (max TTL reached, token
//!   revoked) or the token already expired.  Renewal is lazy, on use
//!   (design "Left to the builder"): an idle service simply logs in again.
//! - [`Credential::Static`] stays for dev/test (the dev stack's root token);
//!   `CERTSVC_ENV=prod` refuses it (`Config::check_openbao_production`).
//! - [`refuse_root`] is the start-up self-check: a token that carries the
//!   `root` policy is refused under the production checks, whatever the
//!   credential (an AppRole can be misconfigured with `root`).
//! - `CERTSVC_OPENBAO_CA_FILE` pins the OpenBao server CA: only the CAs in
//!   that PEM file validate (the public web PKI roots are switched off).
//!
//! Two front ends share one lease state machine: [`TokenSource`] for the
//! async `OpenBaoClient` and [`BlockingTokenSource`] for the blocking bundle
//! signer (it runs inside `spawn_blocking`; driving the async source from
//! there would need a runtime handle, which the signer must not assume).
//! Each logs in on its own, so the service holds two AppRole tokens.
//!
//! Nothing here prints or logs a token, a secret id or a role id: `Debug`
//! redacts them, header values are marked sensitive, errors are the
//! value-free [`OpenBaoError`] kinds, and log lines carry an event name and
//! an HTTP status at most.

use std::{
    fmt, fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex as StdMutex,
    },
    time::{Duration, Instant},
};

use reqwest::{header::HeaderValue, Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    config::Environment,
    openbao::{OpenBaoClient, OpenBaoError},
};

const MAX_AUTH_RESPONSE_BYTES: u64 = 64 * 1024;
const MAX_SECRET_ID_BYTES: u64 = 4096;

/// How certsvc authenticates to OpenBao.
#[derive(Clone)]
pub enum Credential {
    /// A fixed token (`CERTSVC_OPENBAO_TOKEN`): dev/test only.
    Static(String),
    /// AppRole login at `auth/<mount>/login` (`CERTSVC_OPENBAO_ROLE_ID`,
    /// `CERTSVC_OPENBAO_SECRET_ID_FILE`, `CERTSVC_OPENBAO_APPROLE_MOUNT`).
    AppRole {
        mount: String,
        role_id: String,
        secret_id_file: PathBuf,
    },
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(_) => formatter
                .debug_tuple("Static")
                .field(&"<redacted>")
                .finish(),
            Self::AppRole {
                mount,
                secret_id_file,
                ..
            } => formatter
                .debug_struct("AppRole")
                .field("mount", mount)
                .field("role_id", &"<redacted>")
                .field("secret_id_file", secret_id_file)
                .finish(),
        }
    }
}

impl Credential {
    /// Whether a refused token can be replaced by logging in again.
    pub const fn can_relogin(&self) -> bool {
        matches!(self, Self::AppRole { .. })
    }

    pub(crate) fn validate(&self) -> Result<(), OpenBaoError> {
        match self {
            Self::Static(token) => {
                sensitive_header(token)?;
            }
            Self::AppRole {
                mount,
                role_id,
                secret_id_file,
            } => {
                if !valid_mount(mount)
                    || role_id.is_empty()
                    || role_id.len() > 256
                    || role_id.chars().any(char::is_control)
                    || secret_id_file.as_os_str().is_empty()
                {
                    return Err(OpenBaoError::Configuration);
                }
            }
        }
        Ok(())
    }
}

fn valid_mount(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

pub(crate) fn sensitive_header(token: &str) -> Result<HeaderValue, OpenBaoError> {
    if token.is_empty() {
        return Err(OpenBaoError::Configuration);
    }
    let mut value = HeaderValue::from_str(token).map_err(|_| OpenBaoError::Configuration)?;
    value.set_sensitive(true);
    Ok(value)
}

/// The shared OpenBao address rule (preserved from the static-token client):
/// a host, no credentials/query/fragment in the URL, `https` under prod.
pub(crate) fn validate_address(
    address: &str,
    environment: Environment,
) -> Result<String, OpenBaoError> {
    let url = Url::parse(address).map_err(|_| OpenBaoError::Configuration)?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || (environment == Environment::Prod && url.scheme() != "https")
        || !matches!(url.scheme(), "http" | "https")
    {
        return Err(OpenBaoError::Configuration);
    }
    Ok(address.trim_end_matches('/').to_owned())
}

/// The CAs of `CERTSVC_OPENBAO_CA_FILE` (PEM, one or more certificates).
fn pinned_roots(ca_file: &Path) -> Result<Vec<reqwest::Certificate>, OpenBaoError> {
    let pem = fs::read(ca_file).map_err(|_| OpenBaoError::Configuration)?;
    let roots =
        reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| OpenBaoError::Configuration)?;
    if roots.is_empty() {
        return Err(OpenBaoError::Configuration);
    }
    Ok(roots)
}

/// Async HTTP client for OpenBao: redirects refused (a redirect would carry
/// the token and body to wherever it points; HA standby forwarding is not
/// followed), bounded connect/request time, and with a CA file ONLY that CA.
pub(crate) fn async_http(ca_file: Option<&Path>) -> Result<reqwest::Client, OpenBaoError> {
    // reqwest is built provider-less: it uses the process default (src/tls.rs).
    crate::tls::install_default();
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .user_agent("certsvc/0.1");
    if let Some(ca_file) = ca_file {
        builder = builder.tls_built_in_root_certs(false);
        for root in pinned_roots(ca_file)? {
            builder = builder.add_root_certificate(root);
        }
    }
    builder.build().map_err(|_| OpenBaoError::Configuration)
}

/// Blocking twin of [`async_http`] for the bundle signer.
pub(crate) fn blocking_http(
    ca_file: Option<&Path>,
) -> Result<reqwest::blocking::Client, OpenBaoError> {
    crate::tls::install_default();
    let mut builder = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .user_agent("certsvc/0.1");
    if let Some(ca_file) = ca_file {
        builder = builder.tls_built_in_root_certs(false);
        for root in pinned_roots(ca_file)? {
            builder = builder.add_root_certificate(root);
        }
    }
    builder.build().map_err(|_| OpenBaoError::Configuration)
}

fn map_transport(error: &reqwest::Error) -> OpenBaoError {
    if error.is_timeout() {
        OpenBaoError::Timeout
    } else {
        OpenBaoError::Transport
    }
}

#[derive(Serialize)]
struct LoginRequest<'a> {
    role_id: &'a str,
    secret_id: &'a str,
}

#[derive(Deserialize)]
struct AuthResponse {
    auth: AuthBlock,
}

#[derive(Deserialize)]
struct AuthBlock {
    client_token: Zeroizing<String>,
    #[serde(default)]
    lease_duration: u64,
    #[serde(default)]
    renewable: bool,
}

/// One token and when to refresh it.
struct Lease {
    token: Zeroizing<String>,
    obtained: Instant,
    /// `None`: the token does not expire (TTL 0, e.g. a root token).
    ttl: Option<Duration>,
    renewable: bool,
    /// TTL of the last login; a renewal that grants less than half of it
    /// has hit the role's max TTL and is replaced by a fresh login.
    login_ttl: Duration,
}

enum Plan {
    Use(String),
    Renew(Zeroizing<String>, Duration),
    Login,
}

impl Lease {
    fn from_auth(
        block: AuthBlock,
        now: Instant,
        login_ttl: Option<Duration>,
    ) -> Result<Self, OpenBaoError> {
        sensitive_header(&block.client_token).map_err(|_| OpenBaoError::InvalidResponse)?;
        let ttl = (block.lease_duration > 0).then(|| Duration::from_secs(block.lease_duration));
        Ok(Self {
            token: block.client_token,
            obtained: now,
            ttl,
            renewable: block.renewable,
            login_ttl: login_ttl.or(ttl).unwrap_or_default(),
        })
    }

    fn plan(lease: Option<&Self>, now: Instant) -> Plan {
        let Some(lease) = lease else {
            return Plan::Login;
        };
        let Some(ttl) = lease.ttl else {
            return Plan::Use(lease.token.to_string());
        };
        let age = now.saturating_duration_since(lease.obtained);
        if age < ttl * 2 / 3 {
            Plan::Use(lease.token.to_string())
        } else if age < ttl && lease.renewable {
            Plan::Renew(lease.token.clone(), lease.login_ttl)
        } else {
            Plan::Login
        }
    }

    /// A renewal is kept only while it still grants a useful TTL.
    fn renewal_useful(&self) -> bool {
        self.ttl
            .is_some_and(|ttl| ttl.saturating_mul(2) >= self.login_ttl)
    }
}

fn read_secret_id(path: &Path) -> Result<Zeroizing<String>, OpenBaoError> {
    let mut file = fs::File::open(path).map_err(|_| OpenBaoError::Configuration)?;
    let mut contents = Zeroizing::new(String::new());
    file.by_ref()
        .take(MAX_SECRET_ID_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(|_| OpenBaoError::Configuration)?;
    let trimmed = Zeroizing::new(contents.trim().to_owned());
    if trimmed.is_empty()
        || contents.len() as u64 > MAX_SECRET_ID_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(OpenBaoError::Configuration);
    }
    Ok(trimmed)
}

fn login_body(role_id: &str, secret_id_file: &Path) -> Result<Zeroizing<Vec<u8>>, OpenBaoError> {
    let secret_id = read_secret_id(secret_id_file)?;
    serde_json::to_vec(&LoginRequest {
        role_id,
        secret_id: &secret_id,
    })
    .map(Zeroizing::new)
    .map_err(|_| OpenBaoError::Configuration)
}

fn parse_auth(bytes: &[u8]) -> Result<AuthBlock, OpenBaoError> {
    serde_json::from_slice::<AuthResponse>(bytes)
        .map(|response| response.auth)
        .map_err(|_| OpenBaoError::InvalidResponse)
}

/// Test clock skew (milliseconds), so the renewal schedule can be tested
/// without sleeping.  Always zero outside `#[cfg(test)]`.
#[derive(Default)]
struct Clock(AtomicU64);

impl Clock {
    fn now(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.0.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    fn advance(&self, by: Duration) {
        let millis = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        self.0.fetch_add(millis, Ordering::Relaxed);
    }
}

/// Token supplier of the async [`OpenBaoClient`].
pub struct TokenSource {
    http: reqwest::Client,
    address: String,
    credential: Credential,
    lease: tokio::sync::Mutex<Option<Lease>>,
    clock: Clock,
}

impl fmt::Debug for TokenSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TokenSource")
            .field("address", &self.address)
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

impl TokenSource {
    pub fn new(
        address: &str,
        credential: Credential,
        ca_file: Option<&Path>,
        environment: Environment,
    ) -> Result<Self, OpenBaoError> {
        let address = validate_address(address, environment)?;
        Self::with_http(async_http(ca_file)?, address, credential)
    }

    pub(crate) fn with_http(
        http: reqwest::Client,
        address: String,
        credential: Credential,
    ) -> Result<Self, OpenBaoError> {
        credential.validate()?;
        Ok(Self {
            http,
            address,
            credential,
            lease: tokio::sync::Mutex::new(None),
            clock: Clock::default(),
        })
    }

    pub const fn can_relogin(&self) -> bool {
        self.credential.can_relogin()
    }

    /// The current token: logs in on first use, renews at 2/3 of the TTL,
    /// logs in again when renewal is refused or the token expired.  Logins
    /// are serialised (one login however many requests wait).
    pub async fn token(&self) -> Result<String, OpenBaoError> {
        let (mount, role_id, secret_id_file) = match &self.credential {
            Credential::Static(token) => return Ok(token.clone()),
            Credential::AppRole {
                mount,
                role_id,
                secret_id_file,
            } => (mount, role_id, secret_id_file),
        };
        let mut lease = self.lease.lock().await;
        match Lease::plan(lease.as_ref(), self.clock.now()) {
            Plan::Use(token) => return Ok(token),
            Plan::Renew(token, login_ttl) => match self.renew(&token, login_ttl).await {
                Ok(renewed) if renewed.renewal_useful() => {
                    let token = renewed.token.to_string();
                    *lease = Some(renewed);
                    return Ok(token);
                }
                Ok(_) => eprintln!("event=openbao_relogin reason=max_ttl"),
                Err(OpenBaoError::HttpStatus(status)) => {
                    eprintln!("event=openbao_relogin reason=renew_refused status={status}");
                }
                Err(_) => eprintln!("event=openbao_relogin reason=renew_failed"),
            },
            Plan::Login => {}
        }
        *lease = None;
        let fresh = self.login(mount, role_id, secret_id_file).await?;
        let token = fresh.token.to_string();
        *lease = Some(fresh);
        Ok(token)
    }

    /// Drops the cached token; the next [`Self::token`] logs in again.
    pub async fn invalidate(&self) {
        *self.lease.lock().await = None;
    }

    /// Compare-and-invalidate (review fix round 1, login stampede): drops
    /// the lease only while it still holds `refused`.  N requests refused
    /// with the same old token then share ONE re-login: the first clears
    /// the lease and logs in, the others find the fresh token and reuse it
    /// instead of discarding it.
    pub async fn invalidate_if(&self, refused: &str) {
        let mut lease = self.lease.lock().await;
        if lease
            .as_ref()
            .is_some_and(|current| current.token.as_str() == refused)
        {
            *lease = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    async fn post(
        &self,
        path: &str,
        token: Option<&str>,
        body: Zeroizing<Vec<u8>>,
    ) -> Result<Zeroizing<Vec<u8>>, OpenBaoError> {
        let mut request = self
            .http
            .request(Method::POST, format!("{}/v1/{path}", self.address))
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header("X-Vault-Token", sensitive_header(token)?);
        }
        // `Body::from(Vec)` takes the allocation; the zeroizing original is
        // a copy we wipe on drop.  reqwest's own buffers are outside the
        // erasure guarantee (as for the signer's encrypt body).
        let mut response = request
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| map_transport(&error))?;
        if !response.status().is_success() {
            return Err(OpenBaoError::HttpStatus(response.status().as_u16()));
        }
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| map_transport(&error))?
        {
            if (bytes.len() + chunk.len()) as u64 > MAX_AUTH_RESPONSE_BYTES {
                return Err(OpenBaoError::ResponseTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    async fn login(
        &self,
        mount: &str,
        role_id: &str,
        secret_id_file: &Path,
    ) -> Result<Lease, OpenBaoError> {
        let body = login_body(role_id, secret_id_file)?;
        let bytes = self
            .post(&format!("auth/{mount}/login"), None, body)
            .await?;
        Lease::from_auth(parse_auth(&bytes)?, self.clock.now(), None)
    }

    async fn renew(&self, token: &str, login_ttl: Duration) -> Result<Lease, OpenBaoError> {
        let bytes = self
            .post(
                "auth/token/renew-self",
                Some(token),
                Zeroizing::new(b"{}".to_vec()),
            )
            .await?;
        Lease::from_auth(parse_auth(&bytes)?, self.clock.now(), Some(login_ttl))
    }
}

/// Token supplier of the blocking bundle signer; same rules as
/// [`TokenSource`].
pub struct BlockingTokenSource {
    http: reqwest::blocking::Client,
    address: String,
    credential: Credential,
    lease: StdMutex<Option<Lease>>,
    clock: Clock,
}

impl fmt::Debug for BlockingTokenSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BlockingTokenSource")
            .field("address", &self.address)
            .field("credential", &self.credential)
            .finish_non_exhaustive()
    }
}

impl BlockingTokenSource {
    pub(crate) fn with_http(
        http: reqwest::blocking::Client,
        address: String,
        credential: Credential,
    ) -> Result<Self, OpenBaoError> {
        credential.validate()?;
        Ok(Self {
            http,
            address,
            credential,
            lease: StdMutex::new(None),
            clock: Clock::default(),
        })
    }

    pub const fn can_relogin(&self) -> bool {
        self.credential.can_relogin()
    }

    pub fn token(&self) -> Result<String, OpenBaoError> {
        let (mount, role_id, secret_id_file) = match &self.credential {
            Credential::Static(token) => return Ok(token.clone()),
            Credential::AppRole {
                mount,
                role_id,
                secret_id_file,
            } => (mount, role_id, secret_id_file),
        };
        let mut lease = self.lease.lock().map_err(|_| OpenBaoError::Configuration)?;
        match Lease::plan(lease.as_ref(), self.clock.now()) {
            Plan::Use(token) => return Ok(token),
            Plan::Renew(token, login_ttl) => match self.renew(&token, login_ttl) {
                Ok(renewed) if renewed.renewal_useful() => {
                    let token = renewed.token.to_string();
                    *lease = Some(renewed);
                    return Ok(token);
                }
                Ok(_) => eprintln!("event=openbao_relogin reason=max_ttl client=signer"),
                Err(OpenBaoError::HttpStatus(status)) => eprintln!(
                    "event=openbao_relogin reason=renew_refused status={status} client=signer"
                ),
                Err(_) => eprintln!("event=openbao_relogin reason=renew_failed client=signer"),
            },
            Plan::Login => {}
        }
        *lease = None;
        let fresh = self.login(mount, role_id, secret_id_file)?;
        let token = fresh.token.to_string();
        *lease = Some(fresh);
        Ok(token)
    }

    pub fn invalidate(&self) {
        if let Ok(mut lease) = self.lease.lock() {
            *lease = None;
        }
    }

    /// Compare-and-invalidate, as [`TokenSource::invalidate_if`].
    pub fn invalidate_if(&self, refused: &str) {
        if let Ok(mut lease) = self.lease.lock() {
            if lease
                .as_ref()
                .is_some_and(|current| current.token.as_str() == refused)
            {
                *lease = None;
            }
        }
    }

    fn post(
        &self,
        path: &str,
        token: Option<&str>,
        body: Zeroizing<Vec<u8>>,
    ) -> Result<Zeroizing<Vec<u8>>, OpenBaoError> {
        let mut request = self
            .http
            .request(Method::POST, format!("{}/v1/{path}", self.address))
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header("X-Vault-Token", sensitive_header(token)?);
        }
        let response = request
            .body(body.to_vec())
            .send()
            .map_err(|error| map_transport(&error))?;
        if !response.status().is_success() {
            return Err(OpenBaoError::HttpStatus(response.status().as_u16()));
        }
        let mut bytes = Zeroizing::new(Vec::new());
        response
            .take(MAX_AUTH_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| OpenBaoError::Transport)?;
        if bytes.len() as u64 > MAX_AUTH_RESPONSE_BYTES {
            return Err(OpenBaoError::ResponseTooLarge);
        }
        Ok(bytes)
    }

    fn login(
        &self,
        mount: &str,
        role_id: &str,
        secret_id_file: &Path,
    ) -> Result<Lease, OpenBaoError> {
        let body = login_body(role_id, secret_id_file)?;
        let bytes = self.post(&format!("auth/{mount}/login"), None, body)?;
        Lease::from_auth(parse_auth(&bytes)?, self.clock.now(), None)
    }

    fn renew(&self, token: &str, login_ttl: Duration) -> Result<Lease, OpenBaoError> {
        let bytes = self.post(
            "auth/token/renew-self",
            Some(token),
            Zeroizing::new(b"{}".to_vec()),
        )?;
        Lease::from_auth(parse_auth(&bytes)?, self.clock.now(), Some(login_ttl))
    }
}

/// Start-up self-check under the production checks: `auth/token/lookup-self`
/// and refuse a token that carries the `root` policy.  Run with the serving
/// credential, so it also proves the token works (a dead AppRole fails the
/// start, not the first request).
pub async fn refuse_root(client: &OpenBaoClient) -> Result<(), OpenBaoError> {
    let response = client
        .json(Method::GET, "auth/token/lookup-self", None)
        .await?;
    let policies = response
        .get("data")
        .and_then(|data| data.get("policies"))
        .and_then(Value::as_array)
        .ok_or(OpenBaoError::InvalidResponse)?;
    if policies
        .iter()
        .any(|policy| policy.as_str() == Some("root"))
    {
        return Err(OpenBaoError::RootToken);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/stub_openbao.rs"]
pub(crate) mod stub;

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        time::Duration,
    };

    use reqwest::Method;
    use serde_json::json;
    use uuid::Uuid;

    use super::{refuse_root, stub::Stub, Credential, TokenSource};
    use crate::{
        config::Environment,
        openbao::{OpenBaoClient, OpenBaoError},
    };

    const ROLE_ID: &str = "role-id-test-only";
    const LOGIN: &str = "auth/approle/login";
    const RENEW: &str = "auth/token/renew-self";

    fn secret_file(contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("certsvc-secret-id-{}", Uuid::new_v4()));
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn approle(path: PathBuf) -> Credential {
        Credential::AppRole {
            mount: "approle".to_owned(),
            role_id: ROLE_ID.to_owned(),
            secret_id_file: path,
        }
    }

    fn auth_body(token: &str, ttl: u64) -> String {
        json!({"auth": {
            "client_token": token,
            "lease_duration": ttl,
            "renewable": true,
            "policies": ["certsvc"],
        }})
        .to_string()
    }

    #[tokio::test]
    async fn approle_login_then_request_uses_client_token() {
        let stub = Stub::start(|request| match request.path.as_str() {
            LOGIN => (200, auth_body("client-token-test-only", 60)),
            _ => (200, "{}".to_owned()),
        });
        let client = OpenBaoClient::with_credential(
            &stub.url(),
            approle(secret_file("secret-id-test-only\n")),
            None,
            Environment::Test,
        )
        .unwrap();
        client
            .send(Method::POST, "pki-shared/revoke", Some(json!({})))
            .await
            .unwrap();
        let requests = stub.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, LOGIN);
        assert_eq!(requests[0].token, None, "login carries no token");
        let login: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        assert_eq!(login["role_id"], ROLE_ID);
        assert_eq!(login["secret_id"], "secret-id-test-only", "trimmed file");
        assert_eq!(requests[1].path, "pki-shared/revoke");
        assert_eq!(requests[1].token.as_deref(), Some("client-token-test-only"));
    }

    #[tokio::test]
    async fn token_is_renewed_before_expiry() {
        let renewals = Arc::new(AtomicUsize::new(0));
        let seen = renewals.clone();
        let stub = Stub::start(move |request| match request.path.as_str() {
            LOGIN => (200, auth_body("token-a-test-only", 60)),
            // First renewal succeeds; the second is refused (max TTL hit,
            // token revoked): the source must log in again, not fail.
            RENEW if seen.fetch_add(1, Ordering::SeqCst) == 0 => {
                (200, auth_body("token-a-test-only", 60))
            }
            RENEW => (403, r#"{"errors":["permission denied"]}"#.to_owned()),
            _ => (404, "{}".to_owned()),
        });
        let source = TokenSource::new(
            &stub.url(),
            approle(secret_file("secret-id-test-only")),
            None,
            Environment::Test,
        )
        .unwrap();
        assert_eq!(source.token().await.unwrap(), "token-a-test-only");
        source.advance(Duration::from_secs(30));
        source.token().await.unwrap();
        assert_eq!(
            (stub.count(LOGIN), stub.count(RENEW)),
            (1, 0),
            "not due yet"
        );
        source.advance(Duration::from_secs(11));
        source.token().await.unwrap();
        assert_eq!(
            (stub.count(LOGIN), stub.count(RENEW)),
            (1, 1),
            "renewed at 2/3"
        );
        let renew = stub
            .requests()
            .into_iter()
            .find(|request| request.path == RENEW)
            .unwrap();
        assert_eq!(renew.token.as_deref(), Some("token-a-test-only"));
        source.advance(Duration::from_secs(41));
        source.token().await.unwrap();
        assert_eq!(
            (stub.count(LOGIN), stub.count(RENEW)),
            (2, 2),
            "a refused renewal falls back to a fresh login"
        );
        // Past the whole TTL nothing is renewed: straight to a new login.
        source.advance(Duration::from_secs(61));
        source.token().await.unwrap();
        assert_eq!((stub.count(LOGIN), stub.count(RENEW)), (3, 2));
    }

    #[tokio::test]
    async fn root_policy_token_is_refused() {
        let root = Stub::start(|request| match request.path.as_str() {
            "auth/token/lookup-self" => (200, r#"{"data":{"policies":["root"]}}"#.to_owned()),
            _ => (404, "{}".to_owned()),
        });
        let client =
            OpenBaoClient::new(&root.url(), "root-token-test-only", Environment::Test).unwrap();
        let error = refuse_root(&client).await.unwrap_err();
        assert_eq!(error, OpenBaoError::RootToken);
        assert!(!error.to_string().contains("root-token-test-only"));
        assert_eq!(root.requests()[0].method, "GET");

        let scoped = Stub::start(|request| match request.path.as_str() {
            "auth/token/lookup-self" => (200, r#"{"data":{"policies":["certsvc"]}}"#.to_owned()),
            _ => (404, "{}".to_owned()),
        });
        let client =
            OpenBaoClient::new(&scoped.url(), "scoped-token-test-only", Environment::Test).unwrap();
        refuse_root(&client).await.unwrap();
    }

    /// Review Focus 5: one invalidate + re-login + retry on 403, never a loop.
    #[tokio::test]
    async fn one_relogin_on_403_then_real_failure() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let once = Stub::start(move |request| match request.path.as_str() {
            LOGIN => (200, auth_body("token-test-only", 60)),
            _ if seen.fetch_add(1, Ordering::SeqCst) == 0 => (403, "{}".to_owned()),
            _ => (200, "{}".to_owned()),
        });
        let client = OpenBaoClient::with_credential(
            &once.url(),
            approle(secret_file("secret-id-test-only")),
            None,
            Environment::Test,
        )
        .unwrap();
        client
            .send(
                Method::POST,
                "pki-shared/sign/role",
                Some(json!({"csr": "x"})),
            )
            .await
            .unwrap();
        assert_eq!(once.count(LOGIN), 2, "exactly one re-login");
        assert_eq!(once.count("pki-shared/sign/role"), 2);
        let retried = once.requests().pop().unwrap();
        assert_eq!(retried.body, r#"{"csr":"x"}"#, "the same body is replayed");

        let always = Stub::start(|request| match request.path.as_str() {
            LOGIN => (200, auth_body("token-test-only", 60)),
            _ => (403, "{}".to_owned()),
        });
        let client = OpenBaoClient::with_credential(
            &always.url(),
            approle(secret_file("secret-id-test-only")),
            None,
            Environment::Test,
        )
        .unwrap();
        assert_eq!(
            client
                .send(Method::POST, "pki-shared/revoke", Some(json!({})))
                .await,
            Err(OpenBaoError::HttpStatus(403))
        );
        assert_eq!(always.count(LOGIN), 2);
        assert_eq!(always.count("pki-shared/revoke"), 2, "one retry only");

        // A static token cannot be refreshed: its 403 is final at once.
        let fixed = Stub::start(|_| (403, "{}".to_owned()));
        let client =
            OpenBaoClient::new(&fixed.url(), "static-token-test-only", Environment::Test).unwrap();
        assert_eq!(
            client.send(Method::POST, "pki-shared/revoke", None).await,
            Err(OpenBaoError::HttpStatus(403))
        );
        assert_eq!(fixed.requests().len(), 1);
    }

    /// Review fix round 1 (login stampede): N requests refused with the SAME
    /// old token must share ONE re-login.  A refused token only clears the
    /// lease while the lease still holds it, so a later 403 never throws
    /// away the fresh token an earlier one just obtained.
    #[tokio::test]
    async fn concurrent_403s_share_one_relogin() {
        let logins = Arc::new(AtomicUsize::new(0));
        let issued = logins.clone();
        let stub = Stub::start(move |request| match request.path.as_str() {
            LOGIN => {
                let n = issued.fetch_add(1, Ordering::SeqCst) + 1;
                (200, auth_body(&format!("token-{n}-test-only"), 60))
            }
            _ if request.token.as_deref() == Some("token-1-test-only") => {
                (403, r#"{"errors":["permission denied"]}"#.to_owned())
            }
            _ => (200, "{}".to_owned()),
        });
        let client = OpenBaoClient::with_credential(
            &stub.url(),
            approle(secret_file("secret-id-test-only")),
            None,
            Environment::Test,
        )
        .unwrap();
        // Warm the lease with token-1 (the stub refuses it from now on).
        client.token_source().token().await.unwrap();
        let requests = (0..8).map(|index| {
            let client = client.clone();
            tokio::spawn(async move {
                client
                    .send(Method::POST, &format!("pki-shared/revoke-{index}"), None)
                    .await
            })
        });
        for result in futures_util::future::join_all(requests).await {
            result.unwrap().unwrap();
        }
        assert_eq!(stub.count(LOGIN), 2, "{:?}", stub.requests());
    }

    /// Secret-id rotation without a restart: every login re-reads the file.
    #[tokio::test]
    async fn secret_id_file_is_reread_on_relogin() {
        let stub = Stub::start(|request| match request.path.as_str() {
            LOGIN => (200, auth_body("token-test-only", 60)),
            _ => (404, "{}".to_owned()),
        });
        let path = secret_file("secret-one-test-only");
        let source =
            TokenSource::new(&stub.url(), approle(path.clone()), None, Environment::Test).unwrap();
        source.token().await.unwrap();
        std::fs::write(&path, "secret-two-test-only\n").unwrap();
        source.invalidate().await;
        source.token().await.unwrap();
        let logins = stub.requests();
        assert_eq!(logins.len(), 2);
        assert!(logins[0].body.contains("secret-one-test-only"));
        assert!(logins[1].body.contains("secret-two-test-only"));
        std::fs::remove_file(&path).unwrap();
        source.invalidate().await;
        assert_eq!(
            source.token().await,
            Err(OpenBaoError::Configuration),
            "an unreadable secret-id file is a configuration error"
        );
    }

    #[test]
    fn credential_debug_redacts() {
        let static_token = format!("{:?}", Credential::Static("static-token-test-only".into()));
        assert!(
            !static_token.contains("static-token-test-only"),
            "{static_token}"
        );
        assert!(static_token.contains("<redacted>"));
        let role = format!("{:?}", approle(PathBuf::from("/run/certsvc/secret-id")));
        assert!(!role.contains(ROLE_ID), "{role}");
        assert!(role.contains("<redacted>"));
        assert!(role.contains("approle"));
        let source = TokenSource::new(
            "http://127.0.0.1:9",
            Credential::Static("static-token-test-only".into()),
            None,
            Environment::Test,
        )
        .unwrap();
        assert!(!format!("{source:?}").contains("static-token-test-only"));
    }

    #[test]
    fn invalid_credentials_and_ca_files_are_refused() {
        for credential in [
            Credential::Static(String::new()),
            Credential::Static("bad\ntoken".into()),
            Credential::AppRole {
                mount: "App Role".into(),
                role_id: ROLE_ID.into(),
                secret_id_file: PathBuf::from("/x"),
            },
            Credential::AppRole {
                mount: "approle".into(),
                role_id: String::new(),
                secret_id_file: PathBuf::from("/x"),
            },
        ] {
            assert!(
                TokenSource::new("http://127.0.0.1:9", credential, None, Environment::Test)
                    .is_err()
            );
        }
        let missing = std::env::temp_dir().join(format!("certsvc-no-ca-{}", Uuid::new_v4()));
        assert!(OpenBaoClient::with_credential(
            "https://127.0.0.1:9",
            Credential::Static("token-test-only".into()),
            Some(&missing),
            Environment::Prod,
        )
        .is_err());
        let not_pem = secret_file("not a certificate");
        assert!(OpenBaoClient::with_credential(
            "https://127.0.0.1:9",
            Credential::Static("token-test-only".into()),
            Some(&not_pem),
            Environment::Prod,
        )
        .is_err());
        assert!(OpenBaoClient::with_credential(
            "http://127.0.0.1:9",
            approle(PathBuf::from("/x")),
            None,
            Environment::Prod,
        )
        .is_err());
    }
}
