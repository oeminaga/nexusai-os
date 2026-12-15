use std::{
    env,
    error::Error,
    fmt,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use crate::openbao_auth::Credential;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    Dev,
    Test,
    Prod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleSignerBackend {
    OpenBao,
    File,
}

pub struct BundleServiceConfig {
    pub signer_certificate: String,
    pub root_ed25519_public: String,
    pub root_mldsa65_public: String,
    pub file_ed25519_seed: Option<String>,
    pub file_mldsa65_seed: Option<String>,
    pub transit_mount: String,
    pub transit_ed25519_key: String,
    pub transit_wrapping_key: String,
    pub transit_kv_mount: String,
    pub transit_kv_path: String,
    pub board_tls_certificate: Option<String>,
    pub board_tls_private_key: Option<String>,
    pub board_listen_addr: SocketAddr,
    pub scheduler_interval_seconds: u64,
}

impl BundleServiceConfig {
    fn from_lookup<F>(
        lookup: &mut F,
        backend: BundleSignerBackend,
    ) -> Result<Option<Self>, ConfigError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let signer = optional(lookup, "CERTSVC_BUNDLE_SIGNER_CERT");
        let root_ed = optional(lookup, "CERTSVC_BUNDLE_ROOT_ED25519_PUBLIC");
        let root_ml = optional(lookup, "CERTSVC_BUNDLE_ROOT_MLDSA65_PUBLIC");
        if signer.is_none() && root_ed.is_none() && root_ml.is_none() {
            return Ok(None);
        }
        let signer_certificate =
            signer.ok_or(ConfigError::Missing("CERTSVC_BUNDLE_SIGNER_CERT"))?;
        let root_ed25519_public =
            root_ed.ok_or(ConfigError::Missing("CERTSVC_BUNDLE_ROOT_ED25519_PUBLIC"))?;
        let root_mldsa65_public =
            root_ml.ok_or(ConfigError::Missing("CERTSVC_BUNDLE_ROOT_MLDSA65_PUBLIC"))?;
        if !root_ed25519_public.ends_with(".ed25519.pub") {
            return Err(ConfigError::invalid(
                "CERTSVC_BUNDLE_ROOT_ED25519_PUBLIC",
                "an mkbundle .ed25519.pub public-key path",
            ));
        }
        if !root_mldsa65_public.ends_with(".mldsa65.pub") {
            return Err(ConfigError::invalid(
                "CERTSVC_BUNDLE_ROOT_MLDSA65_PUBLIC",
                "an mkbundle .mldsa65.pub public-key path",
            ));
        }
        let file_ed25519_seed = optional(lookup, "CERTSVC_BUNDLE_FILE_ED25519_SEED");
        let file_mldsa65_seed = optional(lookup, "CERTSVC_BUNDLE_FILE_MLDSA65_SEED");
        if backend == BundleSignerBackend::File
            && (file_ed25519_seed.is_none() || file_mldsa65_seed.is_none())
        {
            return Err(ConfigError::invalid(
                "CERTSVC_BUNDLE_FILE_ED25519_SEED/CERTSVC_BUNDLE_FILE_MLDSA65_SEED",
                "both dev/test signer seed paths",
            ));
        }
        if backend == BundleSignerBackend::OpenBao
            && (file_ed25519_seed.is_some() || file_mldsa65_seed.is_some())
        {
            return Err(ConfigError::invalid(
                "CERTSVC_BUNDLE_FILE_ED25519_SEED/CERTSVC_BUNDLE_FILE_MLDSA65_SEED",
                "unset when CERTSVC_BUNDLE_SIGNER=openbao",
            ));
        }
        let board_tls_certificate = optional(lookup, "CERTSVC_BOARD_TLS_CERTIFICATE");
        let board_tls_private_key = optional(lookup, "CERTSVC_BOARD_TLS_PRIVATE_KEY");
        if board_tls_certificate.is_some() != board_tls_private_key.is_some() {
            return Err(ConfigError::invalid(
                "CERTSVC_BOARD_TLS_CERTIFICATE/CERTSVC_BOARD_TLS_PRIVATE_KEY",
                "both board service TLS paths",
            ));
        }
        let board_listen_addr = optional(lookup, "CERTSVC_BOARD_LISTEN_ADDR")
            .unwrap_or_else(|| "0.0.0.0:8443".to_owned())
            .parse()
            .map_err(|_| ConfigError::invalid("CERTSVC_BOARD_LISTEN_ADDR", "a socket address"))?;
        let scheduler_interval_seconds = optional(lookup, "CERTSVC_SCHEDULER_INTERVAL_SECONDS")
            .unwrap_or_else(|| "3600".to_owned())
            .parse::<u64>()
            .ok()
            .filter(|seconds| (1..=86_400).contains(seconds))
            .ok_or_else(|| {
                ConfigError::invalid(
                    "CERTSVC_SCHEDULER_INTERVAL_SECONDS",
                    "an integer from 1 to 86400",
                )
            })?;
        Ok(Some(Self {
            signer_certificate,
            root_ed25519_public,
            root_mldsa65_public,
            file_ed25519_seed,
            file_mldsa65_seed,
            transit_mount: optional(lookup, "CERTSVC_BUNDLE_TRANSIT_MOUNT")
                .unwrap_or_else(|| "transit".to_owned()),
            transit_ed25519_key: optional(lookup, "CERTSVC_BUNDLE_TRANSIT_ED25519_KEY")
                .unwrap_or_else(|| "certsvc-bundle-ed25519".to_owned()),
            transit_wrapping_key: optional(lookup, "CERTSVC_BUNDLE_TRANSIT_WRAPPING_KEY")
                .unwrap_or_else(|| "certsvc-bundle-seed-wrap".to_owned()),
            transit_kv_mount: optional(lookup, "CERTSVC_BUNDLE_TRANSIT_KV_MOUNT")
                .unwrap_or_else(|| "certsvc-bundle".to_owned()),
            transit_kv_path: optional(lookup, "CERTSVC_BUNDLE_TRANSIT_KV_PATH")
                .unwrap_or_else(|| "signer".to_owned()),
            board_tls_certificate,
            board_tls_private_key,
            board_listen_addr,
            scheduler_interval_seconds,
        }))
    }
}

pub struct Config {
    database_url: String,
    openbao_addr: String,
    openbao_credential: Credential,
    openbao_ca_file: Option<PathBuf>,
    /// `CERTSVC_ENFORCE_PROD_CHECKS=1` (test only): the OpenBao-related
    /// production refusals without the unrelated prod ceremony inputs.
    enforce_prod_checks: bool,
    environment: Environment,
    bundle_signer: BundleSignerBackend,
    listen_addr: SocketAddr,
    trusted_proxies: Vec<IpAddr>,
    /// Whether `CERTSVC_TRUSTED_PROXIES` was set at all (`none` counts).
    trusted_proxies_set: bool,
    /// `CERTSVC_LOGIN_THROTTLE_KEY` (32 bytes as 64 hex digits): key of the
    /// durable per-address sign-in counter (`auth::account_key`).
    login_throttle_key: Option<[u8; 32]>,
    bundle_service: Option<BundleServiceConfig>,
    shutdown_grace_seconds: u64,
}

/// `CERTSVC_SHUTDOWN_GRACE_SECONDS` default (CR-008): above the 30 s OpenBao
/// timeout plus the 2 s started-row bound, below a typical 60 s orchestrator
/// kill (Compose `stop_grace_period: 60s`).
const DEFAULT_SHUTDOWN_GRACE_SECONDS: u64 = 45;
const SHUTDOWN_GRACE_RANGE: std::ops::RangeInclusive<u64> = 5..=300;

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    fn from_lookup<F>(mut lookup: F) -> Result<Self, ConfigError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let database_url = required(&mut lookup, "CERTSVC_DATABASE_URL")?;
        let openbao_addr = required(&mut lookup, "CERTSVC_OPENBAO_ADDR")?;
        let openbao_credential = openbao_credential(&mut lookup)?;
        let openbao_ca_file = optional(&mut lookup, "CERTSVC_OPENBAO_CA_FILE").map(PathBuf::from);
        let environment = environment(&mut lookup)?;
        // Production gate "OpenBao hardening": the switch exists so the
        // hardened test stack can prove the prod refusals without the
        // offline-ceremony and proxy inputs prod also demands.  It is a
        // startup error anywhere but test: prod has the checks anyway, and
        // dev must never look like it was hardened.
        let enforce_prod_checks =
            match optional(&mut lookup, "CERTSVC_ENFORCE_PROD_CHECKS").as_deref() {
                None | Some("0") => false,
                Some("1") if environment == Environment::Test => true,
                Some("1") => {
                    return Err(ConfigError::invalid(
                        "CERTSVC_ENFORCE_PROD_CHECKS",
                        "unset outside CERTSVC_ENV=test",
                    ))
                }
                Some(_) => {
                    return Err(ConfigError::invalid(
                        "CERTSVC_ENFORCE_PROD_CHECKS",
                        "0 or 1 (and 1 only with CERTSVC_ENV=test)",
                    ))
                }
            };
        let bundle_signer = match required(&mut lookup, "CERTSVC_BUNDLE_SIGNER")?.as_str() {
            "openbao" => BundleSignerBackend::OpenBao,
            "file" if environment == Environment::Prod => {
                return Err(ConfigError::FileSignerInProduction)
            }
            "file" => BundleSignerBackend::File,
            _ => {
                return Err(ConfigError::invalid(
                    "CERTSVC_BUNDLE_SIGNER",
                    "openbao or file",
                ))
            }
        };
        // Loopback by default (minor M8): the portal speaks plain HTTP and
        // belongs behind the TLS-terminating proxy; a container or a private
        // network bind is set explicitly (docker-compose.yml does).
        let listen_addr = lookup("CERTSVC_LISTEN_ADDR")
            .unwrap_or_else(|| "127.0.0.1:8080".to_owned())
            .parse()
            .map_err(|_| ConfigError::invalid("CERTSVC_LISTEN_ADDR", "a socket address"))?;
        // I5: the reverse proxies whose X-Forwarded-For names the client
        // for sign-in throttling.  Comma-separated IP addresses (no ranges).
        // Unset: every request is keyed by its TCP peer, so behind a proxy
        // all clients would share ONE source budget; set it there.  `none`
        // says explicitly that clients connect directly (main.rs requires a
        // decision under `prod`, final-fix review m1).
        let proxies_value = optional(&mut lookup, "CERTSVC_TRUSTED_PROXIES");
        let trusted_proxies_set = proxies_value.is_some();
        let trusted_proxies = proxies_value
            .filter(|value| value != "none")
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                    .map(|entry| entry.parse::<IpAddr>())
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()
            .map_err(|_| {
                ConfigError::invalid(
                    "CERTSVC_TRUSTED_PROXIES",
                    "a comma-separated list of IP addresses",
                )
            })?
            .unwrap_or_default();
        let login_throttle_key = optional(&mut lookup, "CERTSVC_LOGIN_THROTTLE_KEY")
            .map(|value| parse_key(&value))
            .transpose()
            .map_err(|()| {
                ConfigError::invalid(
                    "CERTSVC_LOGIN_THROTTLE_KEY",
                    "32 bytes as 64 hexadecimal digits",
                )
            })?;
        let bundle_service = BundleServiceConfig::from_lookup(&mut lookup, bundle_signer)?;
        // A value outside the range is refused, not clamped: a grace the
        // operator did not intend would silently change what a drain cuts.
        let shutdown_grace_seconds = match optional(&mut lookup, "CERTSVC_SHUTDOWN_GRACE_SECONDS") {
            None => DEFAULT_SHUTDOWN_GRACE_SECONDS,
            Some(value) => value
                .parse::<u64>()
                .ok()
                .filter(|seconds| SHUTDOWN_GRACE_RANGE.contains(seconds))
                .ok_or(ConfigError::invalid(
                    "CERTSVC_SHUTDOWN_GRACE_SECONDS",
                    "a whole number of seconds from 5 to 300",
                ))?,
        };

        Ok(Self {
            database_url,
            openbao_addr,
            openbao_credential,
            openbao_ca_file,
            enforce_prod_checks,
            environment,
            bundle_signer,
            listen_addr,
            trusted_proxies,
            trusted_proxies_set,
            login_throttle_key,
            bundle_service,
            shutdown_grace_seconds,
        })
    }

    pub fn database_url(&self) -> &str {
        &self.database_url
    }

    pub fn openbao_addr(&self) -> &str {
        &self.openbao_addr
    }

    pub const fn openbao_credential(&self) -> &Credential {
        &self.openbao_credential
    }

    pub fn openbao_ca_file(&self) -> Option<&Path> {
        self.openbao_ca_file.as_deref()
    }

    /// Whether the OpenBao production refusals apply: prod, or test with
    /// `CERTSVC_ENFORCE_PROD_CHECKS=1` (the hardened test stack).  They are
    /// [`Self::check_openbao_production`], `openbao_auth::refuse_root` at
    /// start-up, the verify-only signer and the production issuer names.
    pub const fn openbao_prod_checks(&self) -> bool {
        matches!(self.environment, Environment::Prod) || self.enforce_prod_checks
    }

    /// Production gate "OpenBao hardening" (SOC 2 CC6.1/CC6.7, ISO 27001
    /// A.5.17/A.8.24): under the production checks certsvc authenticates
    /// with AppRole only (a static token neither expires nor rotates, and
    /// in practice is the root token) and reaches OpenBao over https.
    /// Refuse, not warn; there is no fallback.
    pub fn check_openbao_production(&self) -> Result<(), ConfigError> {
        if !self.openbao_prod_checks() {
            return Ok(());
        }
        if !self.openbao_credential.can_relogin() {
            return Err(ConfigError::StaticOpenBaoToken);
        }
        if !self.openbao_addr.starts_with("https://") {
            return Err(ConfigError::invalid(
                "CERTSVC_OPENBAO_ADDR",
                "an https:// address under the production checks",
            ));
        }
        Ok(())
    }

    pub const fn environment(&self) -> Environment {
        self.environment
    }

    pub const fn bundle_signer(&self) -> BundleSignerBackend {
        self.bundle_signer
    }

    pub const fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn trusted_proxies(&self) -> &[IpAddr] {
        &self.trusted_proxies
    }

    /// The sign-in counter key, when configured (required under `prod`,
    /// main.rs; dev/test fall back to `auth::DEV_ACCOUNT_KEY`).
    pub const fn login_throttle_key(&self) -> Option<[u8; 32]> {
        self.login_throttle_key
    }

    /// Whether `CERTSVC_TRUSTED_PROXIES` was set (a list or `none`).
    pub const fn trusted_proxies_set(&self) -> bool {
        self.trusted_proxies_set
    }

    pub const fn bundle_service(&self) -> Option<&BundleServiceConfig> {
        self.bundle_service.as_ref()
    }

    /// How long a SIGTERM/SIGINT drain waits for running approvals,
    /// revocations, board requests and the scheduler before the process
    /// exits non-zero (`CERTSVC_SHUTDOWN_GRACE_SECONDS`, 5..=300, default 45).
    pub const fn shutdown_grace(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.shutdown_grace_seconds)
    }
}

/// Exactly one OpenBao credential: a static token (dev/test) or an AppRole
/// (role id + secret-id FILE; the secret id itself is never an environment
/// value).  Neither set reports the token as missing, as before AppRole.
fn openbao_credential<F>(lookup: &mut F) -> Result<Credential, ConfigError>
where
    F: FnMut(&str) -> Option<String>,
{
    let token = optional(lookup, "CERTSVC_OPENBAO_TOKEN");
    let role_id = optional(lookup, "CERTSVC_OPENBAO_ROLE_ID");
    let secret_id_file = optional(lookup, "CERTSVC_OPENBAO_SECRET_ID_FILE");
    let mount =
        optional(lookup, "CERTSVC_OPENBAO_APPROLE_MOUNT").unwrap_or_else(|| "approle".to_owned());
    match (token, role_id) {
        (Some(_), Some(_)) => Err(ConfigError::invalid(
            "CERTSVC_OPENBAO_TOKEN/CERTSVC_OPENBAO_ROLE_ID",
            "exactly one OpenBao credential (a static token or an AppRole)",
        )),
        (None, Some(role_id)) => Ok(Credential::AppRole {
            mount,
            role_id,
            secret_id_file: PathBuf::from(
                secret_id_file.ok_or(ConfigError::Missing("CERTSVC_OPENBAO_SECRET_ID_FILE"))?,
            ),
        }),
        (Some(_), None) if secret_id_file.is_some() => Err(ConfigError::invalid(
            "CERTSVC_OPENBAO_SECRET_ID_FILE",
            "unset unless CERTSVC_OPENBAO_ROLE_ID is set",
        )),
        (Some(token), None) => Ok(Credential::Static(token)),
        (None, None) => Err(ConfigError::Missing("CERTSVC_OPENBAO_TOKEN")),
    }
}

/// Names of the bundle signer's OpenBao objects (configured identifiers,
/// not secrets).  The defaults match `deploy/openbao/certsvc-policy.hcl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerNames {
    pub transit_mount: String,
    pub ed25519_key: String,
    pub wrapping_key: String,
    pub kv_mount: String,
    pub kv_path: String,
}

impl SignerNames {
    fn from_lookup<F>(lookup: &mut F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut name =
            |key: &str, default: &str| optional(lookup, key).unwrap_or_else(|| default.to_owned());
        Self {
            transit_mount: name("CERTSVC_BUNDLE_TRANSIT_MOUNT", "transit"),
            ed25519_key: name(
                "CERTSVC_BUNDLE_TRANSIT_ED25519_KEY",
                "certsvc-bundle-ed25519",
            ),
            wrapping_key: name(
                "CERTSVC_BUNDLE_TRANSIT_WRAPPING_KEY",
                "certsvc-bundle-seed-wrap",
            ),
            kv_mount: name("CERTSVC_BUNDLE_TRANSIT_KV_MOUNT", "certsvc-bundle"),
            kv_path: name("CERTSVC_BUNDLE_TRANSIT_KV_PATH", "signer"),
        }
    }
}

/// Configuration of `certsvc openbao-provision` (ruling 1: provisioning is a
/// separate privileged step).  The privileged token comes from
/// `CERTSVC_OPENBAO_PROVISION_TOKEN`, is read for this command only and is
/// never stored or logged; serving never reads that variable.  Needs no
/// database.
pub struct ProvisionConfig {
    environment: Environment,
    address: String,
    ca_file: Option<PathBuf>,
    token: String,
    pub signer: SignerNames,
}

impl ProvisionConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    fn from_lookup<F>(mut lookup: F) -> Result<Self, ConfigError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let environment = environment(&mut lookup)?;
        let address = required(&mut lookup, "CERTSVC_OPENBAO_ADDR")?;
        if environment == Environment::Prod && !address.starts_with("https://") {
            return Err(ConfigError::invalid(
                "CERTSVC_OPENBAO_ADDR",
                "an https:// address under CERTSVC_ENV=prod",
            ));
        }
        let token = required(&mut lookup, "CERTSVC_OPENBAO_PROVISION_TOKEN")?;
        let ca_file = optional(&mut lookup, "CERTSVC_OPENBAO_CA_FILE").map(PathBuf::from);
        let signer = SignerNames::from_lookup(&mut lookup);
        Ok(Self {
            environment,
            address,
            ca_file,
            token,
            signer,
        })
    }

    pub const fn environment(&self) -> Environment {
        self.environment
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn ca_file(&self) -> Option<&Path> {
        self.ca_file.as_deref()
    }

    /// The provisioning credential (a static, privileged token).
    pub fn credential(&self) -> Credential {
        Credential::Static(self.token.clone())
    }
}

impl fmt::Debug for ProvisionConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProvisionConfig")
            .field("environment", &self.environment)
            .field("address", &self.address)
            .field("ca_file", &self.ca_file)
            .field("token", &"<redacted>")
            .field("signer", &self.signer)
            .finish()
    }
}

/// Configuration of `certsvc migrate` (production gate "serving login").
/// Migrations need the schema owner, the service must not serve as it, so
/// the two logins have separate variables: `CERTSVC_MIGRATE_DATABASE_URL`
/// (owner) and `CERTSVC_DATABASE_URL` (serving login).  dev/test fall back
/// to `CERTSVC_DATABASE_URL`; prod requires the migrate variable, so a
/// production migration never runs as whatever login the service happens
/// to be configured with.  Needs nothing else (no OpenBao, no signer).
pub struct MigrateConfig {
    database_url: String,
    environment: Environment,
}

impl MigrateConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    fn from_lookup<F>(mut lookup: F) -> Result<Self, ConfigError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        let environment = environment(&mut lookup)?;
        let database_url = match optional(&mut lookup, "CERTSVC_MIGRATE_DATABASE_URL") {
            Some(url) => url,
            None if environment == Environment::Prod => {
                return Err(ConfigError::Missing("CERTSVC_MIGRATE_DATABASE_URL"))
            }
            None => required(&mut lookup, "CERTSVC_DATABASE_URL")
                .map_err(|_| ConfigError::Missing("CERTSVC_MIGRATE_DATABASE_URL"))?,
        };
        Ok(Self {
            database_url,
            environment,
        })
    }

    pub fn database_url(&self) -> &str {
        &self.database_url
    }

    pub const fn environment(&self) -> Environment {
        self.environment
    }
}

impl fmt::Debug for MigrateConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MigrateConfig")
            .field("database_url", &"<redacted>")
            .field("environment", &self.environment)
            .finish()
    }
}

fn environment<F>(lookup: &mut F) -> Result<Environment, ConfigError>
where
    F: FnMut(&str) -> Option<String>,
{
    match required(lookup, "CERTSVC_ENV")?.as_str() {
        "dev" => Ok(Environment::Dev),
        "test" => Ok(Environment::Test),
        "prod" => Ok(Environment::Prod),
        _ => Err(ConfigError::invalid("CERTSVC_ENV", "dev, test, or prod")),
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field("database_url", &"<redacted>")
            .field("openbao_addr", &self.openbao_addr)
            .field("openbao_credential", &self.openbao_credential)
            .field("openbao_ca_file", &self.openbao_ca_file)
            .field("enforce_prod_checks", &self.enforce_prod_checks)
            .field("environment", &self.environment)
            .field("bundle_signer", &self.bundle_signer)
            .field("listen_addr", &self.listen_addr)
            .field(
                "bundle_service",
                &self.bundle_service.as_ref().map(|_| "configured"),
            )
            .finish()
    }
}

fn required<F>(lookup: &mut F, key: &'static str) -> Result<String, ConfigError>
where
    F: FnMut(&str) -> Option<String>,
{
    match lookup(key).map(|value| value.trim().to_owned()) {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(ConfigError::Missing(key)),
    }
}

fn parse_key(value: &str) -> Result<[u8; 32], ()> {
    let bytes = value.as_bytes();
    if bytes.len() != 64 {
        return Err(());
    }
    let mut key = [0_u8; 32];
    for (index, pair) in bytes.chunks(2).enumerate() {
        let text = std::str::from_utf8(pair).map_err(|_| ())?;
        key[index] = u8::from_str_radix(text, 16).map_err(|_| ())?;
    }
    Ok(key)
}

fn optional<F>(lookup: &mut F, key: &str) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    lookup(key).and_then(|value| {
        let value = value.trim().to_owned();
        (!value.is_empty()).then_some(value)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    Invalid {
        key: &'static str,
        expected: &'static str,
    },
    FileSignerInProduction,
    /// A static `CERTSVC_OPENBAO_TOKEN` under the production checks.
    StaticOpenBaoToken,
}

impl ConfigError {
    const fn invalid(key: &'static str, expected: &'static str) -> Self {
        Self::Invalid { key, expected }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(key) => write!(formatter, "{key} is required and must not be empty"),
            Self::Invalid { key, expected } => write!(formatter, "{key} must be {expected}"),
            Self::FileSignerInProduction => {
                formatter.write_str("CERTSVC_BUNDLE_SIGNER=file is forbidden when CERTSVC_ENV=prod")
            }
            Self::StaticOpenBaoToken => formatter.write_str(
                "CERTSVC_OPENBAO_TOKEN is refused under the production checks: configure the \
                 AppRole (CERTSVC_OPENBAO_ROLE_ID and CERTSVC_OPENBAO_SECRET_ID_FILE; README \
                 \"OpenBao hardening\")",
            ),
        }
    }
}

impl Error for ConfigError {}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use std::path::PathBuf;

    use super::{
        BundleSignerBackend, Config, ConfigError, Environment, MigrateConfig, ProvisionConfig,
    };
    use crate::openbao_auth::Credential;

    fn migrate_config(values: &[(&str, &str)]) -> Result<MigrateConfig, ConfigError> {
        let values = values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<HashMap<_, _>>();
        MigrateConfig::from_lookup(|key| values.get(key).cloned())
    }

    /// Production gate "serving login": prod never falls back from the
    /// migrate URL to the serving URL; dev/test do.
    #[test]
    fn migrate_url_fallback_is_dev_and_test_only() {
        let serve = ("CERTSVC_DATABASE_URL", "postgres://serve@postgres/certsvc");
        let owner = (
            "CERTSVC_MIGRATE_DATABASE_URL",
            "postgres://owner@postgres/certsvc",
        );
        assert_eq!(
            migrate_config(&[("CERTSVC_ENV", "prod"), serve]).unwrap_err(),
            ConfigError::Missing("CERTSVC_MIGRATE_DATABASE_URL")
        );
        let prod = migrate_config(&[("CERTSVC_ENV", "prod"), serve, owner]).unwrap();
        assert_eq!(prod.database_url(), owner.1);
        assert_eq!(prod.environment(), Environment::Prod);
        for environment in ["dev", "test"] {
            let fallback = migrate_config(&[("CERTSVC_ENV", environment), serve]).unwrap();
            assert_eq!(fallback.database_url(), serve.1);
            let explicit = migrate_config(&[("CERTSVC_ENV", environment), serve, owner]).unwrap();
            assert_eq!(explicit.database_url(), owner.1);
        }
        assert_eq!(
            migrate_config(&[("CERTSVC_ENV", "dev")]).unwrap_err(),
            ConfigError::Missing("CERTSVC_MIGRATE_DATABASE_URL")
        );
        assert!(!format!("{:?}", prod).contains("owner@"));
    }

    fn config(environment: &str, signer: &str) -> Result<Config, ConfigError> {
        let values = HashMap::from([
            (
                "CERTSVC_DATABASE_URL",
                "postgres://certsvc:disposable@postgres/certsvc".to_owned(),
            ),
            ("CERTSVC_OPENBAO_ADDR", "http://openbao:8200".to_owned()),
            ("CERTSVC_OPENBAO_TOKEN", "disposable-test-token".to_owned()),
            ("CERTSVC_ENV", environment.to_owned()),
            ("CERTSVC_BUNDLE_SIGNER", signer.to_owned()),
        ]);
        Config::from_lookup(|key| values.get(key).cloned())
    }

    fn config_with(extra: &[(&'static str, &str)]) -> Result<Config, ConfigError> {
        let mut values = HashMap::from([
            (
                "CERTSVC_DATABASE_URL",
                "postgres://certsvc:disposable@postgres/certsvc".to_owned(),
            ),
            ("CERTSVC_OPENBAO_ADDR", "http://openbao:8200".to_owned()),
            ("CERTSVC_OPENBAO_TOKEN", "disposable-test-token".to_owned()),
            ("CERTSVC_ENV", "prod".to_owned()),
            ("CERTSVC_BUNDLE_SIGNER", "openbao".to_owned()),
        ]);
        for (key, value) in extra {
            values.insert(key, (*value).to_owned());
        }
        Config::from_lookup(|key| values.get(key).cloned())
    }

    /// Final-fix review m1 / M8: the portal binds loopback by default, and
    /// the trusted-proxy decision is recorded (`none` is a decision; main.rs
    /// refuses to serve `prod` without one).
    #[test]
    fn trusted_proxies_and_listen_default() {
        let unset = config_with(&[]).unwrap();
        assert!(!unset.trusted_proxies_set());
        assert!(unset.listen_addr().ip().is_loopback());
        let none = config_with(&[("CERTSVC_TRUSTED_PROXIES", "none")]).unwrap();
        assert!(none.trusted_proxies_set() && none.trusted_proxies().is_empty());
        let list = config_with(&[("CERTSVC_TRUSTED_PROXIES", "10.0.0.5, ::1")]).unwrap();
        assert_eq!(list.trusted_proxies().len(), 2);
        assert!(config_with(&[("CERTSVC_TRUSTED_PROXIES", "10.0.0.0/8")]).is_err());
        assert!(unset.login_throttle_key().is_none());
        let key = config_with(&[("CERTSVC_LOGIN_THROTTLE_KEY", &"ab".repeat(32))]).unwrap();
        assert_eq!(key.login_throttle_key(), Some([0xab; 32]));
        assert!(config_with(&[("CERTSVC_LOGIN_THROTTLE_KEY", "abcd")]).is_err());
    }

    /// CR-008: default 45 s, 5..=300 accepted, anything else refused.
    #[test]
    fn shutdown_grace_default_and_range() {
        let seconds = |value: &str| {
            config_with(&[("CERTSVC_SHUTDOWN_GRACE_SECONDS", value)])
                .map(|config| config.shutdown_grace().as_secs())
        };
        assert_eq!(config_with(&[]).unwrap().shutdown_grace().as_secs(), 45);
        assert_eq!(seconds("5"), Ok(5));
        assert_eq!(seconds("300"), Ok(300));
        for refused in ["4", "301", "0", "-1", "45s", "1e3"] {
            assert!(
                matches!(
                    seconds(refused),
                    Err(ConfigError::Invalid {
                        key: "CERTSVC_SHUTDOWN_GRACE_SECONDS",
                        ..
                    })
                ),
                "{refused}"
            );
        }
    }

    #[test]
    fn file_backend_refused_under_prod() {
        assert_eq!(
            config("prod", "file").unwrap_err(),
            ConfigError::FileSignerInProduction
        );
    }

    #[test]
    fn file_backend_accepted_under_dev_and_test() {
        for environment in ["dev", "test"] {
            let parsed = config(environment, "file").unwrap();
            assert_eq!(parsed.bundle_signer(), BundleSignerBackend::File);
        }
    }

    #[test]
    fn openbao_backend_accepts_every_environment() {
        for (name, expected) in [
            ("dev", Environment::Dev),
            ("test", Environment::Test),
            ("prod", Environment::Prod),
        ] {
            let parsed = config(name, "openbao").unwrap();
            assert_eq!(parsed.environment(), expected);
            assert_eq!(parsed.bundle_signer(), BundleSignerBackend::OpenBao);
        }
    }

    #[test]
    fn missing_required_values_are_refused() {
        let required = [
            "CERTSVC_DATABASE_URL",
            "CERTSVC_OPENBAO_ADDR",
            "CERTSVC_OPENBAO_TOKEN",
            "CERTSVC_ENV",
            "CERTSVC_BUNDLE_SIGNER",
        ];
        for key in required {
            let error = Config::from_lookup(|requested| {
                (requested != key && required.contains(&requested)).then(|| "dev".to_owned())
            })
            .unwrap_err();
            assert_eq!(error, ConfigError::Missing(key));
        }
    }

    fn openbao_config(values: &[(&'static str, &str)]) -> Result<Config, ConfigError> {
        let mut map = HashMap::from([
            (
                "CERTSVC_DATABASE_URL",
                "postgres://certsvc:disposable@postgres/certsvc".to_owned(),
            ),
            ("CERTSVC_OPENBAO_ADDR", "https://openbao:8200".to_owned()),
            ("CERTSVC_BUNDLE_SIGNER", "openbao".to_owned()),
        ]);
        for (key, value) in values {
            map.insert(key, (*value).to_owned());
        }
        Config::from_lookup(|key| map.get(key).cloned())
    }

    const STATIC: (&str, &str) = ("CERTSVC_OPENBAO_TOKEN", "static-token-test-only");
    const ROLE: (&str, &str) = ("CERTSVC_OPENBAO_ROLE_ID", "role-id-test-only");
    const SECRET: (&str, &str) = ("CERTSVC_OPENBAO_SECRET_ID_FILE", "/run/certsvc/secret-id");

    /// Production gate "OpenBao hardening" (SOC 2 CC6.1, ISO 27001 A.5.17):
    /// prod (and test with CERTSVC_ENFORCE_PROD_CHECKS=1) refuses a static
    /// token and a plain-http address; dev/test keep the static dev token.
    #[test]
    fn static_token_refused_in_prod_config() {
        let prod_static = openbao_config(&[("CERTSVC_ENV", "prod"), STATIC]).unwrap();
        assert_eq!(
            prod_static.check_openbao_production().unwrap_err(),
            ConfigError::StaticOpenBaoToken
        );
        assert!(!prod_static
            .check_openbao_production()
            .unwrap_err()
            .to_string()
            .contains("static-token-test-only"));
        let prod_approle = openbao_config(&[("CERTSVC_ENV", "prod"), ROLE, SECRET]).unwrap();
        prod_approle.check_openbao_production().unwrap();
        assert!(prod_approle.openbao_prod_checks());
        match prod_approle.openbao_credential() {
            Credential::AppRole {
                mount,
                role_id,
                secret_id_file,
            } => {
                assert_eq!(mount, "approle");
                assert_eq!(role_id, ROLE.1);
                assert_eq!(secret_id_file, &PathBuf::from(SECRET.1));
            }
            Credential::Static(_) => panic!("AppRole expected"),
        }
        assert!(!format!("{prod_approle:?}").contains(ROLE.1));
        let prod_http = openbao_config(&[
            ("CERTSVC_ENV", "prod"),
            ("CERTSVC_OPENBAO_ADDR", "http://openbao:8200"),
            ROLE,
            SECRET,
        ])
        .unwrap();
        assert!(matches!(
            prod_http.check_openbao_production(),
            Err(ConfigError::Invalid {
                key: "CERTSVC_OPENBAO_ADDR",
                ..
            })
        ));
        for environment in ["dev", "test"] {
            let relaxed = openbao_config(&[("CERTSVC_ENV", environment), STATIC]).unwrap();
            relaxed.check_openbao_production().unwrap();
            assert!(!relaxed.openbao_prod_checks());
        }
        let enforced = openbao_config(&[
            ("CERTSVC_ENV", "test"),
            ("CERTSVC_ENFORCE_PROD_CHECKS", "1"),
            STATIC,
        ])
        .unwrap();
        assert!(enforced.openbao_prod_checks());
        assert_eq!(
            enforced.check_openbao_production().unwrap_err(),
            ConfigError::StaticOpenBaoToken
        );
        let custom_mount = openbao_config(&[
            ("CERTSVC_ENV", "test"),
            ("CERTSVC_OPENBAO_APPROLE_MOUNT", "certsvc-approle"),
            ("CERTSVC_OPENBAO_CA_FILE", "/run/certsvc/openbao-ca.pem"),
            ROLE,
            SECRET,
        ])
        .unwrap();
        assert!(matches!(
            custom_mount.openbao_credential(),
            Credential::AppRole { mount, .. } if mount == "certsvc-approle"
        ));
        assert_eq!(
            custom_mount.openbao_ca_file(),
            Some(std::path::Path::new("/run/certsvc/openbao-ca.pem"))
        );
    }

    /// The enforcement switch exists for the hardened test stack only.
    #[test]
    fn enforce_prod_checks_is_test_only() {
        for environment in ["dev", "prod"] {
            assert!(matches!(
                openbao_config(&[
                    ("CERTSVC_ENV", environment),
                    ("CERTSVC_ENFORCE_PROD_CHECKS", "1"),
                    ROLE,
                    SECRET,
                ]),
                Err(ConfigError::Invalid {
                    key: "CERTSVC_ENFORCE_PROD_CHECKS",
                    ..
                })
            ));
        }
        assert!(matches!(
            openbao_config(&[
                ("CERTSVC_ENV", "test"),
                ("CERTSVC_ENFORCE_PROD_CHECKS", "yes"),
                STATIC,
            ]),
            Err(ConfigError::Invalid {
                key: "CERTSVC_ENFORCE_PROD_CHECKS",
                ..
            })
        ));
        let off = openbao_config(&[
            ("CERTSVC_ENV", "test"),
            ("CERTSVC_ENFORCE_PROD_CHECKS", "0"),
            STATIC,
        ])
        .unwrap();
        assert!(!off.openbao_prod_checks());
    }

    #[test]
    fn exactly_one_openbao_credential() {
        assert!(matches!(
            openbao_config(&[("CERTSVC_ENV", "test"), STATIC, ROLE, SECRET]),
            Err(ConfigError::Invalid {
                key: "CERTSVC_OPENBAO_TOKEN/CERTSVC_OPENBAO_ROLE_ID",
                ..
            })
        ));
        assert_eq!(
            openbao_config(&[("CERTSVC_ENV", "test"), ROLE]).unwrap_err(),
            ConfigError::Missing("CERTSVC_OPENBAO_SECRET_ID_FILE")
        );
        assert!(matches!(
            openbao_config(&[("CERTSVC_ENV", "test"), STATIC, SECRET]),
            Err(ConfigError::Invalid {
                key: "CERTSVC_OPENBAO_SECRET_ID_FILE",
                ..
            })
        ));
        assert_eq!(
            openbao_config(&[("CERTSVC_ENV", "test")]).unwrap_err(),
            ConfigError::Missing("CERTSVC_OPENBAO_TOKEN")
        );
    }

    #[test]
    fn provision_config_reads_the_privileged_token_only() {
        let lookup = |values: &[(&'static str, &str)]| {
            let map = values
                .iter()
                .map(|(key, value)| (*key, (*value).to_owned()))
                .collect::<HashMap<_, _>>();
            ProvisionConfig::from_lookup(|key| map.get(key).cloned())
        };
        assert_eq!(
            lookup(&[
                ("CERTSVC_ENV", "prod"),
                ("CERTSVC_OPENBAO_ADDR", "https://openbao:8200"),
                STATIC,
            ])
            .unwrap_err(),
            ConfigError::Missing("CERTSVC_OPENBAO_PROVISION_TOKEN")
        );
        let config = lookup(&[
            ("CERTSVC_ENV", "prod"),
            ("CERTSVC_OPENBAO_ADDR", "https://openbao:8200"),
            (
                "CERTSVC_OPENBAO_PROVISION_TOKEN",
                "provision-token-test-only",
            ),
        ])
        .unwrap();
        assert_eq!(config.signer.transit_mount, "transit");
        assert_eq!(config.signer.ed25519_key, "certsvc-bundle-ed25519");
        assert_eq!(config.signer.wrapping_key, "certsvc-bundle-seed-wrap");
        assert_eq!(config.signer.kv_mount, "certsvc-bundle");
        assert_eq!(config.signer.kv_path, "signer");
        assert!(!format!("{:?}", config.signer).contains("provision-token-test-only"));
        assert!(matches!(
            lookup(&[
                ("CERTSVC_ENV", "prod"),
                ("CERTSVC_OPENBAO_ADDR", "http://openbao:8200"),
                (
                    "CERTSVC_OPENBAO_PROVISION_TOKEN",
                    "provision-token-test-only"
                ),
            ]),
            Err(ConfigError::Invalid {
                key: "CERTSVC_OPENBAO_ADDR",
                ..
            })
        ));
    }

    #[test]
    fn blank_required_values_are_refused() {
        let error = Config::from_lookup(|requested| match requested {
            "CERTSVC_DATABASE_URL" => Some("postgres://postgres/certsvc".to_owned()),
            "CERTSVC_OPENBAO_ADDR" => Some("http://openbao:8200".to_owned()),
            "CERTSVC_OPENBAO_TOKEN" => Some(" \t".to_owned()),
            "CERTSVC_ENV" => Some("dev".to_owned()),
            "CERTSVC_BUNDLE_SIGNER" => Some("openbao".to_owned()),
            _ => None,
        })
        .unwrap_err();
        assert_eq!(error, ConfigError::Missing("CERTSVC_OPENBAO_TOKEN"));
    }

    #[test]
    fn unknown_environment_and_signer_are_refused() {
        assert!(matches!(
            config("staging", "openbao"),
            Err(ConfigError::Invalid {
                key: "CERTSVC_ENV",
                ..
            })
        ));
        assert!(matches!(
            config("dev", "filesystem"),
            Err(ConfigError::Invalid {
                key: "CERTSVC_BUNDLE_SIGNER",
                ..
            })
        ));
    }
}
