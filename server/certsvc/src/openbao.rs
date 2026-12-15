use std::{error::Error, fmt, path::Path, sync::Arc};

use reqwest::Method;
use serde_json::{json, Value};
use sqlx::{PgExecutor, PgPool};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;
use x509_parser::{
    pem::parse_x509_pem,
    prelude::{FromDer, X509Certificate},
};

use crate::{
    audit,
    config::Environment,
    csr,
    model::{CertificateKind, TenantScope},
    openbao_auth::{self, Credential, TokenSource},
};

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// The redirect-refusing builder the redirect tests swap in with their own
/// root; production clients come from `openbao_auth::async_http`, which
/// applies the same rules plus the optional pinned CA.
#[cfg(test)]
fn openbao_http_builder() -> reqwest::ClientBuilder {
    crate::tls::install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("certsvc/0.1")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenBaoError {
    Configuration,
    Transport,
    Timeout,
    HttpStatus(u16),
    InvalidResponse,
    ResponseTooLarge,
    DevelopmentOnly,
    Database,
    /// The serving token carries the `root` policy (`openbao_auth::refuse_root`).
    RootToken,
}

impl fmt::Display for OpenBaoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration => formatter.write_str("invalid OpenBao client configuration"),
            Self::Transport => formatter.write_str("OpenBao transport failed"),
            Self::Timeout => formatter.write_str("OpenBao request timed out"),
            Self::HttpStatus(status) => write!(formatter, "OpenBao returned HTTP {status}"),
            Self::InvalidResponse => formatter.write_str("OpenBao response failed validation"),
            Self::ResponseTooLarge => formatter.write_str("OpenBao response exceeded its bound"),
            Self::DevelopmentOnly => {
                formatter.write_str("PKI generation is restricted to dev/test")
            }
            Self::Database => formatter.write_str("issuing-CA metadata database operation failed"),
            Self::RootToken => formatter.write_str(
                "the OpenBao token carries the root policy; serve with the certsvc AppRole \
                 (README \"OpenBao hardening\")",
            ),
        }
    }
}

impl Error for OpenBaoError {}

impl From<sqlx::Error> for OpenBaoError {
    fn from(_: sqlx::Error) -> Self {
        Self::Database
    }
}

#[derive(Clone)]
pub struct OpenBaoClient {
    http: reqwest::Client,
    address: String,
    auth: Arc<TokenSource>,
    environment: Environment,
}

impl fmt::Debug for OpenBaoClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenBaoClient")
            .field("address", &self.address)
            .field("token", &"<redacted>")
            .field("environment", &self.environment)
            .finish()
    }
}

impl OpenBaoClient {
    /// Static-token client (dev/test; prod refuses the static token in
    /// `main.rs`, production gate "OpenBao hardening").
    pub fn new(address: &str, token: &str, environment: Environment) -> Result<Self, OpenBaoError> {
        Self::with_credential(
            address,
            Credential::Static(token.to_owned()),
            None,
            environment,
        )
    }

    /// Client with any credential and an optional pinned server CA
    /// (`CERTSVC_OPENBAO_CA_FILE`, PEM).  The address rule is unchanged:
    /// `https` under prod, no redirects followed.
    pub fn with_credential(
        address: &str,
        credential: Credential,
        ca_file: Option<&Path>,
        environment: Environment,
    ) -> Result<Self, OpenBaoError> {
        let address = openbao_auth::validate_address(address, environment)?;
        let http = openbao_auth::async_http(ca_file)?;
        let auth = TokenSource::with_http(http.clone(), address.clone(), credential)?;
        Ok(Self {
            http,
            address,
            auth: Arc::new(auth),
            environment,
        })
    }

    /// The token supplier (AppRole lease or the static token).
    pub fn token_source(&self) -> &TokenSource {
        &self.auth
    }

    /// One request; on `403` with a credential that can log in again, the
    /// token is dropped, a fresh one obtained and the request sent ONCE more
    /// (a revoked or expired token must not need a restart; a real
    /// permission refusal stays a `403` after that one retry, never a loop).
    /// Every body here is a `serde_json::Value`, so the retry replays the
    /// identical request; sign and revoke are idempotent at OpenBao for a
    /// refused first attempt (a `403` is decided before the handler runs).
    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Vec<u8>, OpenBaoError> {
        let token = self.auth.token().await?;
        match self
            .send_once(method.clone(), path, body.as_ref(), &token)
            .await
        {
            Err(OpenBaoError::HttpStatus(403)) if self.auth.can_relogin() => {
                eprintln!("event=openbao_relogin reason=forbidden");
                // Only the refused token is dropped: concurrent 403s on the
                // same token share one re-login (review fix round 1).
                self.auth.invalidate_if(&token).await;
                let token = self.auth.token().await?;
                self.send_once(method, path, body.as_ref(), &token).await
            }
            other => other,
        }
    }

    async fn send_once(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        token: &str,
    ) -> Result<Vec<u8>, OpenBaoError> {
        let request = self
            .http
            .request(method, format!("{}/v1/{path}", self.address))
            .header("X-Vault-Token", openbao_auth::sensitive_header(token)?);
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        let mut response = request.send().await.map_err(map_transport)?;
        if !response.status().is_success() {
            return Err(OpenBaoError::HttpStatus(response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err(OpenBaoError::ResponseTooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map_transport)? {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(OpenBaoError::ResponseTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub(crate) async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, OpenBaoError> {
        let bytes = self.send(method, path, body).await?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|_| OpenBaoError::InvalidResponse)
    }

    pub(crate) async fn sign(
        &self,
        instruction: &SignInstruction<'_>,
    ) -> Result<SignedCertificate, OpenBaoError> {
        let path = format!("{}/sign/{}", instruction.mount, instruction.role);
        let ttl = format!("{}h", i64::from(instruction.validity_days) * 24);
        let response = self
            .json(
                Method::POST,
                &path,
                Some(json!({
                    "csr": instruction.csr_pem,
                    "common_name": instruction.assigned_name,
                    "ttl": ttl,
                    "exclude_cn_from_sans": true,
                })),
            )
            .await?;
        let data = response.get("data").ok_or(OpenBaoError::InvalidResponse)?;
        let certificate_pem = data
            .get("certificate")
            .and_then(Value::as_str)
            .ok_or(OpenBaoError::InvalidResponse)?;
        let issuing_ca_pem = data
            .get("issuing_ca")
            .and_then(Value::as_str)
            .ok_or(OpenBaoError::InvalidResponse)?;
        let certificate_der = certificate_from_pem(certificate_pem)?;
        let returned_ca_der = certificate_from_pem(issuing_ca_pem)?;
        if returned_ca_der != instruction.issuing_ca_der {
            return Err(OpenBaoError::InvalidResponse);
        }
        validate_leaf(
            &certificate_der,
            instruction.expected_public_key_der,
            instruction.assigned_name,
            instruction.tenant_id,
            instruction.kind,
            instruction.validity_days,
            instruction.issuing_ca_der,
        )
    }

    pub(crate) async fn revoke(
        &self,
        mount: &str,
        canonical_serial: &str,
    ) -> Result<(), OpenBaoError> {
        let display_serial = display_serial(canonical_serial)?;
        self.json(
            Method::POST,
            &format!("{mount}/revoke"),
            Some(json!({ "serial_number": display_serial })),
        )
        .await
        .map(|_| ())
    }
}

fn map_transport(error: reqwest::Error) -> OpenBaoError {
    if error.is_timeout() {
        OpenBaoError::Timeout
    } else {
        OpenBaoError::Transport
    }
}

pub(crate) struct SignInstruction<'a> {
    pub mount: &'a str,
    pub role: &'a str,
    pub csr_pem: &'a str,
    pub assigned_name: &'a str,
    pub tenant_id: Uuid,
    pub kind: CertificateKind,
    pub validity_days: i32,
    pub expected_public_key_der: &'a [u8],
    pub issuing_ca_der: &'a [u8],
}

#[derive(Debug, Clone)]
pub(crate) struct SignedCertificate {
    pub certificate_der: Vec<u8>,
    pub serial: String,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
}

fn validate_leaf(
    der: &[u8],
    expected_public_key_der: &[u8],
    assigned_name: &str,
    tenant_id: Uuid,
    kind: CertificateKind,
    validity_days: i32,
    issuing_ca_der: &[u8],
) -> Result<SignedCertificate, OpenBaoError> {
    let (remainder, certificate) =
        X509Certificate::from_der(der).map_err(|_| OpenBaoError::InvalidResponse)?;
    if !remainder.is_empty() {
        return Err(OpenBaoError::InvalidResponse);
    }
    validate_positive_serial(der)?;
    let actual_spki = csr::canonical_spki(&certificate.tbs_certificate.subject_pki)
        .map_err(|_| OpenBaoError::InvalidResponse)?;
    if actual_spki != expected_public_key_der {
        return Err(OpenBaoError::InvalidResponse);
    }
    let serial = certificate.tbs_certificate.serial.to_str_radix(16);
    if serial == "0" {
        return Err(OpenBaoError::InvalidResponse);
    }
    let subject = certificate.subject();
    if subject.iter().count() != 3
        || !single_attribute(subject.iter_common_name(), assigned_name)
        || !single_attribute(subject.iter_organization(), &tenant_id.to_string())
        || !single_attribute(subject.iter_organizational_unit(), kind.as_str())
    {
        return Err(OpenBaoError::InvalidResponse);
    }
    if certificate
        .subject_alternative_name()
        .map_err(|_| OpenBaoError::InvalidResponse)?
        .is_some()
        || certificate
            .basic_constraints()
            .map_err(|_| OpenBaoError::InvalidResponse)?
            .is_some_and(|constraints| constraints.value.ca)
    {
        return Err(OpenBaoError::InvalidResponse);
    }
    // Minor M6 (whole-service review): the leaf must really be signed by the
    // tenant's issuing CA (not only accompanied by it), must not be usable
    // as a TLS server, code-signing, OCSP or timestamping certificate (an
    // externally provisioned role with `server_flag` would otherwise issue
    // serverAuth leaves unnoticed), and must not sign certificates or CRLs.
    // OpenBao roles configured here set clientAuth only.
    let (_, issuer) =
        X509Certificate::from_der(issuing_ca_der).map_err(|_| OpenBaoError::InvalidResponse)?;
    // Signature check through the active rustls provider (src/tls.rs;
    // x509-parser's `verify` feature pulled ring, 2026-11-28).
    if !crate::tls::verify_issued_by(der, &issuer) {
        return Err(OpenBaoError::InvalidResponse);
    }
    if let Some(usage) = certificate
        .extended_key_usage()
        .map_err(|_| OpenBaoError::InvalidResponse)?
    {
        let usage = usage.value;
        if usage.any
            || usage.server_auth
            || usage.code_signing
            || usage.ocsp_signing
            || usage.time_stamping
            || !usage.client_auth
        {
            return Err(OpenBaoError::InvalidResponse);
        }
    }
    if let Some(usage) = certificate
        .key_usage()
        .map_err(|_| OpenBaoError::InvalidResponse)?
    {
        if usage.value.key_cert_sign() || usage.value.crl_sign() {
            return Err(OpenBaoError::InvalidResponse);
        }
    }
    let not_before = certificate.validity().not_before.to_datetime();
    let not_after = certificate.validity().not_after.to_datetime();
    let now = OffsetDateTime::now_utc();
    let maximum = Duration::days(i64::from(validity_days)) + Duration::minutes(5);
    if not_after <= not_before
        || not_after - not_before > maximum
        || not_before > now + Duration::minutes(5)
        || not_after > now + maximum
        || not_after <= now
    {
        return Err(OpenBaoError::InvalidResponse);
    }
    Ok(SignedCertificate {
        certificate_der: der.to_vec(),
        serial,
        not_before,
        not_after,
    })
}

fn validate_positive_serial(der: &[u8]) -> Result<(), OpenBaoError> {
    use x509_parser::der_parser::asn1_rs::{Any, Tag};

    let (_, certificate) = Any::from_der(der).map_err(|_| OpenBaoError::InvalidResponse)?;
    let (_, tbs) = Any::from_der(certificate.data).map_err(|_| OpenBaoError::InvalidResponse)?;
    let (remaining, first) = Any::from_der(tbs.data).map_err(|_| OpenBaoError::InvalidResponse)?;
    let serial = if first.tag() == Tag(0) {
        Any::from_der(remaining)
            .map_err(|_| OpenBaoError::InvalidResponse)?
            .1
    } else {
        first
    };
    let bytes = serial.data;
    if serial.tag() != Tag::Integer
        || bytes.is_empty()
        || bytes[0] & 0x80 != 0
        || (bytes.len() > 1 && bytes[0] == 0 && bytes[1] & 0x80 == 0)
    {
        return Err(OpenBaoError::InvalidResponse);
    }
    Ok(())
}

fn single_attribute<'a>(
    mut attributes: impl Iterator<Item = &'a x509_parser::x509::AttributeTypeAndValue<'a>>,
    expected: &str,
) -> bool {
    attributes
        .next()
        .and_then(|attribute| attribute.as_str().ok())
        == Some(expected)
        && attributes.next().is_none()
}

fn certificate_from_pem(input: &str) -> Result<Vec<u8>, OpenBaoError> {
    let trimmed = input.trim();
    if !trimmed.starts_with("-----BEGIN CERTIFICATE-----") {
        return Err(OpenBaoError::InvalidResponse);
    }
    let (remainder, pem) =
        parse_x509_pem(trimmed.as_bytes()).map_err(|_| OpenBaoError::InvalidResponse)?;
    if pem.label != "CERTIFICATE" || !remainder.trim_ascii().is_empty() {
        return Err(OpenBaoError::InvalidResponse);
    }
    let (remaining, _) =
        X509Certificate::from_der(&pem.contents).map_err(|_| OpenBaoError::InvalidResponse)?;
    if !remaining.is_empty() {
        return Err(OpenBaoError::InvalidResponse);
    }
    Ok(pem.contents)
}

fn validate_ca(der: &[u8]) -> Result<(), OpenBaoError> {
    let (remainder, certificate) =
        X509Certificate::from_der(der).map_err(|_| OpenBaoError::InvalidResponse)?;
    if !remainder.is_empty()
        || !certificate
            .basic_constraints()
            .map_err(|_| OpenBaoError::InvalidResponse)?
            .is_some_and(|constraints| constraints.value.ca)
    {
        return Err(OpenBaoError::InvalidResponse);
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct RoleNames {
    pub board: String,
    pub workstation: String,
    pub recovery: String,
}

impl RoleNames {
    pub fn new(board: String, workstation: String, recovery: String) -> Self {
        Self {
            board,
            workstation,
            recovery,
        }
    }

    fn for_tenant(tenant_id: Uuid) -> Self {
        let prefix = format!("t{}", tenant_id.simple());
        Self {
            board: format!("{prefix}-board"),
            workstation: format!("{prefix}-workstation"),
            recovery: format!("{prefix}-recovery"),
        }
    }

    fn validate(&self) -> Result<(), OpenBaoError> {
        if valid_identifier(&self.board)
            && valid_identifier(&self.workstation)
            && valid_identifier(&self.recovery)
        {
            Ok(())
        } else {
            Err(OpenBaoError::Configuration)
        }
    }

    fn get(&self, kind: CertificateKind) -> &str {
        match kind {
            CertificateKind::Board => &self.board,
            CertificateKind::Workstation => &self.workstation,
            CertificateKind::Recovery => &self.recovery,
        }
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !value.starts_with('-')
}

/// Mount prefix of the per-tenant sub-CAs.  The mount is NESTED,
/// `pki-tenant/<tenant uuid, simple form>` (review fix round 1): OpenBao's
/// ACL `+` matches a WHOLE path segment only, so the earlier flat
/// `pki-tenant-<uuid>` was matched by no `pki-tenant-+/...` policy path and
/// every sub-CA sign/revoke would have been refused (proven on OpenBao
/// 2.4.0: 403 flat, allowed nested).  With the tenant id as its own segment
/// the static policy `pki-tenant/+/...` covers every tenant.
const SUB_CA_MOUNT_PREFIX: &str = "pki-tenant/";

fn sub_ca_mount(tenant_id: Uuid) -> String {
    format!("{SUB_CA_MOUNT_PREFIX}{}", tenant_id.simple())
}

/// A mount name: an identifier, or exactly the nested sub-CA shape
/// `pki-tenant/<32 lowercase hex>`.  No other mount (and no role name)
/// may contain a `/`.  Mirrors the `issuing_cas.mount` CHECK (0018).
fn valid_mount(value: &str) -> bool {
    valid_identifier(value)
        || value.strip_prefix(SUB_CA_MOUNT_PREFIX).is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// The production mount of a selection: `pki-shared` or
/// `pki-tenant/<uuid, simple form>`.  The static serving policy grants
/// sign/revoke on exactly `pki-shared/...` and `pki-tenant/+/...`.
pub fn production_mount(tenant_id: Uuid, selection: &str) -> Result<String, OpenBaoError> {
    match selection {
        "shared" => Ok("pki-shared".to_owned()),
        "sub-ca" => Ok(sub_ca_mount(tenant_id)),
        _ => Err(OpenBaoError::Configuration),
    }
}

/// Ruling 2 (production gates design): under prod an issuer must use the
/// production mount of its selection and the roles
/// `t<tenant>-{board,workstation,recovery}`, so no tenant can be pointed at
/// another tenant's sub-CA or at a role the policy was not written for.
fn check_production_names(
    tenant_id: Uuid,
    selection: &str,
    mount: &str,
    roles: &RoleNames,
) -> Result<(), OpenBaoError> {
    let expected = RoleNames::for_tenant(tenant_id);
    if production_mount(tenant_id, selection)? != mount
        || roles.board != expected.board
        || roles.workstation != expected.workstation
        || roles.recovery != expected.recovery
    {
        return Err(OpenBaoError::Configuration);
    }
    Ok(())
}

pub async fn register_external_issuer(
    pool: &PgPool,
    client: &OpenBaoClient,
    scope: TenantScope,
    selection: &str,
    mount: &str,
    roles: RoleNames,
    ca_certificate_der: &[u8],
) -> Result<Uuid, OpenBaoError> {
    if !matches!(selection, "shared" | "sub-ca") || !valid_mount(mount) {
        return Err(OpenBaoError::Configuration);
    }
    roles.validate()?;
    if client.environment == Environment::Prod {
        check_production_names(scope.tenant_id(), selection, mount, &roles)?;
    }
    validate_ca(ca_certificate_der)?;
    insert_issuer(
        pool,
        scope.tenant_id(),
        selection,
        mount,
        &roles,
        ca_certificate_der,
        true,
    )
    .await
    .map(|(id, _)| id)
}

/// Result of [`register_issuer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredIssuer {
    pub id: Uuid,
    pub mount: String,
    /// An issuer of the same tenant and selection existed and was replaced.
    pub replaced: bool,
}

/// `certsvc issuer register <tenant> <shared|sub-ca>` (ruling 2): records
/// an issuer the administrator ALREADY created in OpenBao under the
/// production names.  It creates nothing there: it reads `<mount>/ca/pem`
/// with the serving credential (so the policy's CA read is proven too),
/// checks it is a CA, stores it and writes `issuer_registered` on the
/// tenant chain and on the system chain in the same transaction (registration and replacement were
/// unaudited before, README "Production gates").  `actor` names who ran it.
pub async fn register_issuer(
    pool: &PgPool,
    client: &OpenBaoClient,
    scope: TenantScope,
    selection: &str,
    actor: &str,
) -> Result<RegisteredIssuer, OpenBaoError> {
    let tenant_id = scope.tenant_id();
    let mount = production_mount(tenant_id, selection)?;
    let roles = RoleNames::for_tenant(tenant_id);
    check_production_names(tenant_id, selection, &mount, &roles)?;
    let pem = client
        .send(Method::GET, &format!("{mount}/ca/pem"), None)
        .await?;
    let text = String::from_utf8(pem).map_err(|_| OpenBaoError::InvalidResponse)?;
    let ca_certificate_der = certificate_from_pem(&text)?;
    validate_ca(&ca_certificate_der)?;
    let mut transaction = pool.begin().await?;
    let (id, replaced) = insert_issuer(
        &mut *transaction,
        tenant_id,
        selection,
        &mount,
        &roles,
        &ca_certificate_der,
        true,
    )
    .await?;
    // Track C left this as a TODO(system chain); wired at the merge with
    // gate I6 (users.rs `SYSTEM_TENANT`, migration 0017): an issuer change is
    // an operator action, so it goes on the tenant chain AND on the system
    // chain (the system row also names the tenant), in this one transaction,
    // like `users::record_account_audit`.  Lock order (audit.rs): the
    // issuer row, then the tenant audit head, then the system audit head.
    let details = json!({
        "issuer_id": id,
        "selection": selection,
        "mount": mount,
        "replaced": replaced,
    });
    audit::record_with_details(
        &mut *transaction,
        scope,
        actor,
        "issuer_registered",
        None,
        "success",
        &details,
    )
    .await
    .map_err(|_| OpenBaoError::Database)?;
    let mut system_details = details;
    if let serde_json::Value::Object(map) = &mut system_details {
        map.insert("tenant_id".to_owned(), json!(tenant_id));
    }
    audit::record_with_details(
        &mut *transaction,
        audit::SYSTEM_SCOPE,
        actor,
        "issuer_registered",
        None,
        "success",
        &system_details,
    )
    .await
    .map_err(|_| OpenBaoError::Database)?;
    transaction.commit().await?;
    Ok(RegisteredIssuer {
        id,
        mount,
        replaced,
    })
}

pub async fn provision_dev_issuer(
    pool: &PgPool,
    client: &OpenBaoClient,
    scope: TenantScope,
    selection: &str,
    environment: Environment,
) -> Result<Uuid, OpenBaoError> {
    if environment == Environment::Prod || client.environment == Environment::Prod {
        return Err(OpenBaoError::DevelopmentOnly);
    }
    if !matches!(selection, "shared" | "sub-ca") {
        return Err(OpenBaoError::Configuration);
    }
    let shared_ca = ensure_shared_ca(client).await?;
    let (mount, ca_certificate_der) = match selection {
        "shared" => ("pki-shared".to_owned(), shared_ca),
        "sub-ca" => ensure_sub_ca(client, scope.tenant_id(), &shared_ca).await?,
        _ => return Err(OpenBaoError::Configuration),
    };
    let roles = RoleNames::for_tenant(scope.tenant_id());
    for kind in [
        CertificateKind::Board,
        CertificateKind::Workstation,
        CertificateKind::Recovery,
    ] {
        configure_role(client, &mount, roles.get(kind), scope.tenant_id(), kind).await?;
    }
    insert_issuer(
        pool,
        scope.tenant_id(),
        selection,
        &mount,
        &roles,
        &ca_certificate_der,
        false,
    )
    .await
    .map(|(id, _)| id)
}

/// Upsert of the tenant's issuer for `selection`; returns its id and
/// whether an existing row was replaced (non-zero `xmax` on the upsert).
async fn insert_issuer<'e, E>(
    executor: E,
    tenant_id: Uuid,
    selection: &str,
    mount: &str,
    roles: &RoleNames,
    ca_certificate_der: &[u8],
    externally_provisioned: bool,
) -> Result<(Uuid, bool), OpenBaoError>
where
    E: PgExecutor<'e>,
{
    sqlx::query_as::<_, (Uuid, bool)>(
        "INSERT INTO issuing_cas \
         (tenant_id, selection, mount, role_board, role_workstation, role_recovery, \
          certificate_der, externally_provisioned) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (tenant_id, selection) DO UPDATE SET \
           mount = EXCLUDED.mount, role_board = EXCLUDED.role_board, \
           role_workstation = EXCLUDED.role_workstation, role_recovery = EXCLUDED.role_recovery, \
           certificate_der = EXCLUDED.certificate_der, \
           externally_provisioned = EXCLUDED.externally_provisioned \
         RETURNING id, (xmax::text <> '0') AS replaced",
    )
    .bind(tenant_id)
    .bind(selection)
    .bind(mount)
    .bind(&roles.board)
    .bind(&roles.workstation)
    .bind(&roles.recovery)
    .bind(ca_certificate_der)
    .bind(externally_provisioned)
    .fetch_one(executor)
    .await
    .map_err(Into::into)
}

async fn ensure_shared_ca(client: &OpenBaoClient) -> Result<Vec<u8>, OpenBaoError> {
    ensure_mount(client, "pki-shared").await?;
    match client.send(Method::GET, "pki-shared/ca/pem", None).await {
        Ok(pem) if !pem.is_empty() => {
            let text = String::from_utf8(pem).map_err(|_| OpenBaoError::InvalidResponse)?;
            let der = certificate_from_pem(&text)?;
            validate_ca(&der)?;
            return Ok(der);
        }
        Ok(_) | Err(OpenBaoError::HttpStatus(404)) => {}
        Err(error) => return Err(error),
    }
    let response = client
        .json(
            Method::POST,
            "pki-shared/root/generate/internal",
            Some(json!({
                "common_name": "NexusAI disposable shared issuing CA",
                "ttl": "87600h",
                "key_type": "rsa",
                "key_bits": 3072,
                "exclude_cn_from_sans": true,
            })),
        )
        .await?;
    let certificate = response["data"]["certificate"]
        .as_str()
        .ok_or(OpenBaoError::InvalidResponse)?;
    let der = certificate_from_pem(certificate)?;
    validate_ca(&der)?;
    Ok(der)
}

async fn ensure_sub_ca(
    client: &OpenBaoClient,
    tenant_id: Uuid,
    _shared_ca: &[u8],
) -> Result<(String, Vec<u8>), OpenBaoError> {
    let mount = sub_ca_mount(tenant_id);
    ensure_mount(client, &mount).await?;
    match client
        .send(Method::GET, &format!("{mount}/ca/pem"), None)
        .await
    {
        Ok(pem) if !pem.is_empty() => {
            let text = String::from_utf8(pem).map_err(|_| OpenBaoError::InvalidResponse)?;
            let der = certificate_from_pem(&text)?;
            validate_ca(&der)?;
            return Ok((mount, der));
        }
        Ok(_) | Err(OpenBaoError::HttpStatus(404)) => {}
        Err(error) => return Err(error),
    }
    let common_name = format!("NexusAI disposable tenant {tenant_id} sub-CA");
    let generated = client
        .json(
            Method::POST,
            &format!("{mount}/intermediate/generate/internal"),
            Some(json!({
                "common_name": common_name,
                "key_type": "ec",
                "key_bits": 256,
                "exclude_cn_from_sans": true,
            })),
        )
        .await?;
    let csr = generated["data"]["csr"]
        .as_str()
        .ok_or(OpenBaoError::InvalidResponse)?;
    let signed = client
        .json(
            Method::POST,
            "pki-shared/root/sign-intermediate",
            Some(json!({
                "csr": csr,
                "common_name": common_name,
                "ttl": "43800h",
                "exclude_cn_from_sans": true,
            })),
        )
        .await?;
    let certificate = signed["data"]["certificate"]
        .as_str()
        .ok_or(OpenBaoError::InvalidResponse)?;
    client
        .json(
            Method::POST,
            &format!("{mount}/intermediate/set-signed"),
            Some(json!({ "certificate": certificate })),
        )
        .await?;
    let der = certificate_from_pem(certificate)?;
    validate_ca(&der)?;
    Ok((mount, der))
}

async fn ensure_mount(client: &OpenBaoClient, mount: &str) -> Result<(), OpenBaoError> {
    match client
        .json(
            Method::POST,
            &format!("sys/mounts/{mount}"),
            Some(json!({
                "type": "pki",
                "config": { "max_lease_ttl": "87600h" },
            })),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(OpenBaoError::HttpStatus(400)) => Ok(()),
        Err(error) => Err(error),
    }
}

async fn configure_role(
    client: &OpenBaoClient,
    mount: &str,
    role: &str,
    tenant_id: Uuid,
    kind: CertificateKind,
) -> Result<(), OpenBaoError> {
    client
        .json(
            Method::POST,
            &format!("{mount}/roles/{role}"),
            Some(json!({
                "allow_any_name": true,
                "enforce_hostnames": false,
                "allow_ip_sans": false,
                "allow_uri_sans": false,
                "allow_localhost": false,
                "allow_bare_domains": false,
                "allow_subdomains": false,
                "allow_glob_domains": false,
                "allow_wildcard_certificates": false,
                "use_csr_common_name": false,
                "use_csr_sans": false,
                "exclude_cn_from_sans": true,
                "require_cn": true,
                "organization": [tenant_id.to_string()],
                "ou": [kind.as_str()],
                "max_ttl": "87600h",
                "key_type": "any",
                "key_bits": 0,
                "signature_bits": 256,
                "client_flag": true,
                "server_flag": false,
                "no_store": false,
            })),
        )
        .await
        .map(|_| ())
}

fn display_serial(canonical: &str) -> Result<String, OpenBaoError> {
    if canonical.is_empty()
        || canonical == "0"
        || canonical.starts_with('0')
        || !canonical
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(OpenBaoError::InvalidResponse);
    }
    let padded = if canonical.len().is_multiple_of(2) {
        canonical.to_owned()
    } else {
        format!("0{canonical}")
    };
    let mut output = String::with_capacity(padded.len() + padded.len() / 2);
    for (index, pair) in padded.as_bytes().chunks(2).enumerate() {
        if index != 0 {
            output.push(':');
        }
        let pair = std::str::from_utf8(pair).map_err(|_| OpenBaoError::InvalidResponse)?;
        output.push_str(pair);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::{display_serial, validate_positive_serial, OpenBaoError};

    fn certificate_with_serial(serial: &[u8]) -> Vec<u8> {
        yasna::construct_der(|writer| {
            writer.write_sequence(|writer| {
                writer.next().write_sequence(|writer| {
                    writer
                        .next()
                        .write_tagged(yasna::Tag::context(0), |writer| {
                            writer.write_u32(2);
                        });
                    writer.next().write_der(serial);
                });
            });
        })
    }

    #[test]
    fn serial_der_must_be_positive_and_minimal() {
        for valid in [
            yasna::construct_der(|writer| writer.write_u32(1)),
            yasna::construct_der(|writer| writer.write_der(&[2, 2, 0, 0x80])),
        ] {
            assert!(validate_positive_serial(&certificate_with_serial(&valid)).is_ok());
        }
        for invalid in [
            yasna::construct_der(|writer| writer.write_i32(-1)),
            yasna::construct_der(|writer| writer.write_der(&[2, 2, 0, 1])),
            yasna::construct_der(|writer| writer.write_der(&[2, 0])),
        ] {
            assert_eq!(
                validate_positive_serial(&certificate_with_serial(&invalid)),
                Err(OpenBaoError::InvalidResponse)
            );
        }
    }

    #[test]
    fn openbao_display_serial_never_changes_canonical_storage_form() {
        assert_eq!(display_serial("1aa").unwrap(), "01:aa");
        assert_eq!(display_serial("a1b2").unwrap(), "a1:b2");
        for invalid in ["", "0", "01", "AA", "a1:b2", "-1"] {
            assert!(display_serial(invalid).is_err());
        }
    }
}

#[cfg(test)]
mod redirect_tests {
    use std::{net::SocketAddr, sync::Arc, time::Duration};

    use reqwest::Method;
    use serde_json::{json, Value};
    use tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        net::TcpListener,
        sync::oneshot,
        task::JoinHandle,
        time::timeout,
    };
    use tokio_rustls::{
        rustls::{
            pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
            ServerConfig,
        },
        TlsAcceptor,
    };

    use crate::config::Environment;

    use super::{openbao_http_builder, OpenBaoClient, OpenBaoError};

    const TOKEN: &str = "independent-redirect-token-sentinel";

    fn request_body() -> Value {
        json!({"config":{"max_lease_ttl":"87600h"},"type":"pki"})
    }

    fn expected_request_len(bytes: &[u8]) -> Option<usize> {
        let header_end = bytes.windows(4).position(|window| window == b"\r\n\r\n")? + 4;
        let headers = std::str::from_utf8(&bytes[..header_end]).ok()?;
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        Some(header_end + content_length)
    }

    async fn read_request<S>(stream: &mut S) -> String
    where
        S: AsyncRead + Unpin,
    {
        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 2048];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            assert!(
                bytes.len() <= 64 * 1024,
                "request fixture exceeds its bound"
            );
            if expected_request_len(&bytes).is_some_and(|expected| bytes.len() >= expected) {
                break;
            }
        }
        String::from_utf8(bytes).unwrap()
    }

    async fn serve_redirect<S>(mut stream: S, status: u16, location: &str) -> String
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let request = read_request(&mut stream).await;
        let location = if status == 200 {
            String::new()
        } else {
            format!("Location: {location}\r\n")
        };
        let body = if status == 200 { "{}" } else { "" };
        let response = format!(
            "HTTP/1.1 {status} Test\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        request
    }

    async fn spawn_origin(
        status: u16,
        location: String,
        tls: Option<TlsAcceptor>,
    ) -> (SocketAddr, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            if let Some(acceptor) = tls {
                let stream = acceptor.accept(stream).await.unwrap();
                serve_redirect(stream, status, &location).await
            } else {
                serve_redirect(stream, status, &location).await
            }
        });
        (address, handle)
    }

    async fn spawn_capture() -> (SocketAddr, oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
            let _ = sender.send(request);
        });
        (address, receiver)
    }

    async fn assert_redirect_blocked(
        client: &OpenBaoClient,
        status: u16,
        origin: JoinHandle<String>,
        capture: oneshot::Receiver<String>,
    ) {
        let result = client
            .send(Method::POST, "sys/mounts/pki-shared", Some(request_body()))
            .await;
        let forwarded = timeout(Duration::from_millis(300), capture)
            .await
            .ok()
            .and_then(Result::ok);
        let origin_request = origin.await.unwrap();
        assert!(origin_request
            .to_ascii_lowercase()
            .contains("x-vault-token"));
        assert!(origin_request.contains(TOKEN));
        assert!(origin_request.contains("max_lease_ttl"));
        if let Some(request) = &forwarded {
            eprintln!(
                "REDIRECT_FORWARDED_REQUEST_BEGIN\n{request}\nREDIRECT_FORWARDED_REQUEST_END"
            );
        }
        assert!(
            forwarded.is_none(),
            "HTTP {status} forwarded a request to the capture origin"
        );
        assert!(
            matches!(result, Err(OpenBaoError::HttpStatus(actual)) if actual == status),
            "redirect must become its safe HTTP status error: {result:?}"
        );
        let error = format!("{result:?}");
        assert!(!error.contains(TOKEN));
        assert!(!error.contains("max_lease_ttl"));
    }

    #[tokio::test]
    async fn cross_origin_redirects_never_forward_token_or_body() {
        for status in [307, 308, 301, 302, 303] {
            let (capture_address, capture) = spawn_capture().await;
            let target = format!("http://{capture_address}/captured");
            let (origin_address, origin) = spawn_origin(status, target, None).await;
            let client = OpenBaoClient::new(
                &format!("http://{origin_address}"),
                TOKEN,
                Environment::Test,
            )
            .unwrap();
            assert_redirect_blocked(&client, status, origin, capture).await;
        }
    }

    fn tls_acceptor() -> (TlsAcceptor, reqwest::Certificate) {
        let ca_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_certificate = ca_params.self_signed(&ca_key).unwrap();
        let ca_der = ca_certificate.der().to_vec();

        let server_key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut server_params =
            rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        server_params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let server_certificate = server_params
            .signed_by(&server_key, &ca_certificate, &ca_key)
            .unwrap();
        let server_der = server_certificate.der().to_vec();
        let root = reqwest::Certificate::from_der(&ca_der).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der()));
        let configuration = ServerConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(server_der),
                    CertificateDer::from(ca_der),
                ],
                key,
            )
            .unwrap();
        (TlsAcceptor::from(Arc::new(configuration)), root)
    }

    #[tokio::test]
    async fn https_downgrade_redirects_never_forward_token_or_body() {
        for status in [307, 308] {
            let (acceptor, root) = tls_acceptor();
            let (capture_address, capture) = spawn_capture().await;
            let target = format!("http://{capture_address}/captured");
            let (origin_address, origin) = spawn_origin(status, target, Some(acceptor)).await;
            let mut client =
                OpenBaoClient::new("https://localhost", TOKEN, Environment::Prod).unwrap();
            client.address = format!("https://localhost:{}", origin_address.port());
            client.http = openbao_http_builder()
                .add_root_certificate(root)
                .build()
                .unwrap();
            assert_redirect_blocked(&client, status, origin, capture).await;
        }
    }

    #[tokio::test]
    async fn non_redirect_pki_response_is_unchanged() {
        let (origin_address, origin) = spawn_origin(200, String::new(), None).await;
        let client = OpenBaoClient::new(
            &format!("http://{origin_address}"),
            TOKEN,
            Environment::Test,
        )
        .unwrap();
        let response = client
            .send(Method::POST, "sys/mounts/pki-shared", Some(request_body()))
            .await
            .unwrap();
        assert_eq!(response, b"{}");
        let origin_request = origin.await.unwrap();
        assert!(origin_request.contains(TOKEN));
        assert!(origin_request.contains("max_lease_ttl"));
    }
}
