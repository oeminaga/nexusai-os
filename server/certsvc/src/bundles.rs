use std::{collections::BTreeSet, error::Error, fmt, sync::Arc, time::Duration as StdDuration};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use nxcert_bundle::{
    assemble, bundle_message, encode_body, verify, BodyFields, Kind, Pinned, RecipientIn, Refusal,
    RootKey, SignerFields, State, Version, MAX_RECIPIENTS, SIGNER_LEN,
};
use sqlx::{PgPool, Postgres, Row, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    model::TenantScope,
    signer::{BundleSigner, HybridVerifier, SignerError},
};

const MAX_SIGNER_VALIDITY_SECONDS: u64 = 366 * 86_400;
const SIGN_TIMEOUT: StdDuration = StdDuration::from_secs(35);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CeremonyRoot {
    pub ed25519: [u8; 32],
    pub mldsa65: [u8; 1952],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltBundle {
    pub seq: u64,
    pub issued_at: u64,
    pub not_after: u64,
    pub signer_key_id: u32,
    pub artifact: Vec<u8>,
}

#[derive(Debug)]
pub enum BundleError {
    Database(sqlx::Error),
    Signer(SignerError),
    InvalidSignerCertificate,
    InvalidBackendIdentity,
    InvalidTime,
    MissingPolicy,
    MissingRecovery,
    TooManyRecipients,
    /// More active zero-trust clients than the v2 format carries
    /// (`MAX_CLIENTS`); the build is refused, no client is dropped.
    TooManyClients(usize),
    /// More revoked client fingerprints than `MAX_REVOKED_FP`: refused
    /// rather than dropping a revocation (zero-trust plan, Task 7).
    TooManyRevokedFingerprints(usize),
    InvalidRevokedSerial,
    InvalidStoredBundle,
    Verification(Refusal),
    Encoding(Refusal),
    SigningTask,
    SigningTimeout,
}

impl fmt::Display for BundleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(error) => write!(formatter, "bundle database operation failed: {error}"),
            Self::Signer(error) => write!(formatter, "bundle signer failed: {error}"),
            Self::InvalidSignerCertificate => {
                formatter.write_str("offline signer certificate is invalid")
            }
            Self::InvalidBackendIdentity => {
                formatter.write_str("offline signer certificate does not match the signing backend")
            }
            Self::InvalidTime => formatter.write_str("bundle or signer validity window is invalid"),
            Self::MissingPolicy => formatter.write_str("tenant bundle policy is missing"),
            Self::MissingRecovery => {
                formatter.write_str("exactly one valid active recovery certificate is required")
            }
            Self::TooManyRecipients => {
                formatter.write_str("bundle exceeds 15 workstations plus one recovery")
            }
            Self::TooManyClients(count) => write!(
                formatter,
                "bundle group has {count} active zero-trust clients, more than the {} a bundle \
                 carries; revoke clients or split the group",
                nxcert_bundle::MAX_CLIENTS
            ),
            Self::TooManyRevokedFingerprints(count) => write!(
                formatter,
                "bundle group has {count} revoked client fingerprints, more than the {} a bundle \
                 carries; revocations are never dropped, so this group needs a new group id",
                nxcert_bundle::MAX_REVOKED_FP
            ),
            Self::InvalidRevokedSerial => formatter.write_str("revoked serial is not canonical"),
            Self::InvalidStoredBundle => formatter.write_str("stored bundle metadata is invalid"),
            Self::Verification(refusal) => {
                write!(
                    formatter,
                    "assembled bundle failed REAL verification: {}",
                    refusal.label()
                )
            }
            Self::Encoding(refusal) => {
                write!(formatter, "bundle encoding refused: {}", refusal.label())
            }
            Self::SigningTask => formatter.write_str("bundle signing task failed"),
            Self::SigningTimeout => formatter.write_str("bundle signing exceeded its bound"),
        }
    }
}

impl Error for BundleError {}

impl From<sqlx::Error> for BundleError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<SignerError> for BundleError {
    fn from(error: SignerError) -> Self {
        Self::Signer(error)
    }
}

#[derive(Clone)]
pub struct BundleBuilder {
    pool: PgPool,
    signer: Arc<dyn BundleSigner>,
    signer_certificate: Arc<Vec<u8>>,
    signer_fields: SignerFields,
    root: CeremonyRoot,
}

impl BundleBuilder {
    pub fn new(
        pool: PgPool,
        signer: Arc<dyn BundleSigner>,
        signer_certificate: Vec<u8>,
        root: CeremonyRoot,
    ) -> Result<Self, BundleError> {
        let signer_fields = parse_signer_certificate(&signer_certificate)?;
        let backend = signer.public_keys()?;
        if backend.ed25519 != signer_fields.ed25519_pk
            || backend.mldsa65 != signer_fields.mldsa65_pk
        {
            return Err(BundleError::InvalidBackendIdentity);
        }
        Ok(Self {
            pool,
            signer,
            signer_certificate: Arc::new(signer_certificate),
            signer_fields,
            root,
        })
    }

    pub const fn signer_fields(&self) -> &SignerFields {
        &self.signer_fields
    }

    pub(crate) const fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub(crate) fn signer_certificate(&self) -> &[u8] {
        self.signer_certificate.as_slice()
    }

    pub(crate) fn artifact_uses_configured_signer(&self, artifact: &[u8]) -> bool {
        let start = nxcert_bundle::MAGIC.len() + 4;
        let end = start + SIGNER_LEN;
        artifact.get(start..end) == Some(self.signer_certificate.as_slice())
    }

    pub(crate) fn projected_not_after(
        &self,
        issued_at: u64,
        lifetime_days: i32,
    ) -> Result<u64, BundleError> {
        let lifetime_seconds = i64::from(lifetime_days)
            .checked_mul(86_400)
            .ok_or(BundleError::InvalidTime)?;
        let policy_not_after = issued_at
            .checked_add(u64::try_from(lifetime_seconds).map_err(|_| BundleError::InvalidTime)?)
            .ok_or(BundleError::InvalidTime)?;
        if policy_not_after <= issued_at {
            return Err(BundleError::InvalidTime);
        }
        Ok(policy_not_after.min(self.signer_fields.not_after))
    }

    pub async fn build(
        &self,
        scope: TenantScope,
        group_id: Uuid,
    ) -> Result<BuiltBundle, BundleError> {
        self.build_at(scope, group_id, OffsetDateTime::now_utc())
            .await
    }

    pub async fn build_at(
        &self,
        scope: TenantScope,
        group_id: Uuid,
        now: OffsetDateTime,
    ) -> Result<BuiltBundle, BundleError> {
        let issued_at = unix_seconds(now)?;
        if issued_at < self.signer_fields.not_before || issued_at >= self.signer_fields.not_after {
            return Err(BundleError::InvalidTime);
        }
        let tenant_id = scope.tenant_id();
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO bundle_groups (tenant_id, group_id) VALUES ($1, $2) \
             ON CONFLICT (tenant_id, group_id) DO NOTHING",
        )
        .bind(tenant_id)
        .bind(group_id)
        .execute(&mut *transaction)
        .await?;
        let sequence = sqlx::query_scalar::<_, i64>(
            "SELECT next_seq FROM bundle_groups \
             WHERE tenant_id = $1 AND group_id = $2 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(group_id)
        .fetch_one(&mut *transaction)
        .await?;
        let seq = u64::try_from(sequence).map_err(|_| BundleError::InvalidStoredBundle)?;
        let previous_seq = seq.checked_sub(1).ok_or(BundleError::InvalidStoredBundle)?;
        let next_sequence = sequence
            .checked_add(1)
            .ok_or(BundleError::InvalidStoredBundle)?;
        let lifetime_days = sqlx::query_scalar::<_, i32>(
            "SELECT bundle_lifetime_days FROM policies WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(BundleError::MissingPolicy)?;
        let not_after = self.projected_not_after(issued_at, lifetime_days)?;
        let not_after_time = OffsetDateTime::from_unix_timestamp(
            i64::try_from(not_after).map_err(|_| BundleError::InvalidTime)?,
        )
        .map_err(|_| BundleError::InvalidTime)?;

        let ca = load_issuing_cas(&mut transaction, tenant_id, now).await?;
        let ca_refs = ca.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let owned_recipients = load_recipients(&mut transaction, tenant_id, group_id, now).await?;
        let recipients = owned_recipients
            .iter()
            .map(|recipient| RecipientIn {
                kind: recipient.kind,
                name: &recipient.name,
                der: &recipient.der,
            })
            .collect::<Vec<_>>();
        let revoked = load_revoked(&mut transaction, tenant_id, group_id).await?;
        let revoked_refs = revoked.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let identity_rows = load_identities(&mut transaction, tenant_id, group_id, now).await?;
        let identities = identity_rows
            .iter()
            .map(|(serial, der)| (serial.as_str(), der.as_slice()))
            .collect::<Vec<_>>();
        // Zero-trust client section (v2, migration 0022).  Every bundle is
        // v2 from now on: a board that accepted v2 refuses v1.
        let zt = crate::zt_clients::bundle_policy(
            &mut transaction,
            tenant_id,
            group_id,
            now,
            lifetime_days,
        )
        .await?;
        if zt.clients.len() > nxcert_bundle::MAX_CLIENTS {
            return Err(BundleError::TooManyClients(zt.clients.len()));
        }
        if zt.revoked_fp.len() > nxcert_bundle::MAX_REVOKED_FP {
            return Err(BundleError::TooManyRevokedFingerprints(zt.revoked_fp.len()));
        }
        let body = encode_body(&BodyFields {
            version: Version::V2,
            tenant: *tenant_id.as_bytes(),
            group: *group_id.as_bytes(),
            seq,
            issued_at,
            not_after,
            ca: &ca_refs,
            recipients: &recipients,
            revoked: &revoked_refs,
            identities: &identities,
            clients: &zt.clients,
            revoked_fp: &zt.revoked_fp,
        })
        .map_err(BundleError::Encoding)?;
        let message = bundle_message(Version::V2, self.signer_fields.key_id, &body);
        let signer = self.signer.clone();
        let signing = tokio::task::spawn_blocking(move || signer.sign(&message));
        let signatures = tokio::time::timeout(SIGN_TIMEOUT, signing)
            .await
            .map_err(|_| BundleError::SigningTimeout)?
            .map_err(|_| BundleError::SigningTask)??;
        let artifact = assemble(
            Version::V2,
            &self.signer_certificate,
            &body,
            &signatures.ed25519,
            &signatures.mldsa65,
        );
        verify(
            &HybridVerifier,
            &artifact,
            &RootKey {
                ed25519: &self.root.ed25519,
                mldsa65: &self.root.mldsa65,
            },
            &Pinned {
                tenant: *tenant_id.as_bytes(),
                group: *group_id.as_bytes(),
            },
            &State {
                seq: previous_seq,
                revokes_below: self.signer_fields.revokes_below,
                // Self-check of a bundle just built: there is no board state,
                // so no downgrade floor applies.
                min_version: nxcert_bundle::Version::V1,
            },
            Some(issued_at),
        )
        .map_err(BundleError::Verification)?;

        sqlx::query(
            "INSERT INTO bundles \
             (tenant_id, group_id, seq, issued_at, not_after, signer_key_id, artifact) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(tenant_id)
        .bind(group_id)
        .bind(sequence)
        .bind(now)
        .bind(not_after_time)
        .bind(i64::from(self.signer_fields.key_id))
        .bind(&artifact)
        .execute(&mut *transaction)
        .await?;
        let updated = sqlx::query(
            "UPDATE bundle_groups SET next_seq = $3, dirty = false, last_error = NULL, \
             failure_count = 0, next_attempt_at = '-infinity', \
             updated_at = now() WHERE tenant_id = $1 AND group_id = $2 AND next_seq = $4",
        )
        .bind(tenant_id)
        .bind(group_id)
        .bind(next_sequence)
        .bind(sequence)
        .execute(&mut *transaction)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(BundleError::InvalidStoredBundle);
        }
        crate::audit::record_with_details(
            &mut *transaction,
            scope,
            "system:bundle-builder",
            "bundle_built",
            None,
            "ok",
            &serde_json::json!({
                "group_id": group_id,
                "seq": sequence,
                "signer_key_id": self.signer_fields.key_id,
                "not_after": not_after,
                "recipients": recipients.len(),
                "revoked": revoked.len(),
                "version": 2,
                "clients": zt.clients.len(),
                "revoked_fp": zt.revoked_fp.len(),
            }),
        )
        .await
        .map_err(|error| match error {
            crate::audit::AuditError::Database(error) => BundleError::from(error),
            crate::audit::AuditError::InvalidField(_) => BundleError::InvalidStoredBundle,
        })?;
        transaction.commit().await?;
        Ok(BuiltBundle {
            seq,
            issued_at,
            not_after,
            signer_key_id: self.signer_fields.key_id,
            artifact,
        })
    }
}

fn parse_signer_certificate(bytes: &[u8]) -> Result<SignerFields, BundleError> {
    if bytes.len() != SIGNER_LEN {
        return Err(BundleError::InvalidSignerCertificate);
    }
    let key_id = u32::from_le_bytes(array_at(bytes, 0)?);
    let not_before = u64::from_le_bytes(array_at(bytes, 4)?);
    let not_after = u64::from_le_bytes(array_at(bytes, 12)?);
    let revokes_below = u32::from_le_bytes(array_at(bytes, 20)?);
    if key_id == 0
        || not_before >= not_after
        || not_after
            .checked_sub(not_before)
            .is_none_or(|validity| validity > MAX_SIGNER_VALIDITY_SECONDS)
    {
        return Err(BundleError::InvalidSignerCertificate);
    }
    Ok(SignerFields {
        key_id,
        not_before,
        not_after,
        revokes_below,
        ed25519_pk: array_at(bytes, 24)?,
        mldsa65_pk: array_at(bytes, 56)?,
    })
}

fn array_at<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], BundleError> {
    bytes
        .get(offset..offset + N)
        .ok_or(BundleError::InvalidSignerCertificate)?
        .try_into()
        .map_err(|_| BundleError::InvalidSignerCertificate)
}

fn unix_seconds(time: OffsetDateTime) -> Result<u64, BundleError> {
    u64::try_from(time.unix_timestamp()).map_err(|_| BundleError::InvalidTime)
}

async fn load_issuing_cas(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    now: OffsetDateTime,
) -> Result<Vec<Vec<u8>>, BundleError> {
    sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT DISTINCT ca.certificate_der FROM issuing_cas ca \
         JOIN certificates c ON c.tenant_id = ca.tenant_id AND c.issuing_ca_id = ca.id \
         WHERE ca.tenant_id = $1 AND c.status = 'issued' \
           AND c.not_before <= $2 AND c.not_after > $2 \
         ORDER BY ca.certificate_der",
    )
    .bind(tenant_id)
    .bind(now)
    .fetch_all(&mut **transaction)
    .await
    .map_err(Into::into)
}

struct OwnedRecipient {
    kind: Kind,
    name: String,
    der: Vec<u8>,
}

async fn load_recipients(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    group_id: Uuid,
    now: OffsetDateTime,
) -> Result<Vec<OwnedRecipient>, BundleError> {
    let rows = sqlx::query(
        "SELECT id, kind, certificate_der FROM certificates \
         WHERE tenant_id = $1 AND group_id = $2 \
           AND kind IN ('workstation', 'recovery') AND status = 'issued' \
           AND not_before <= $3 AND not_after > $3 \
         ORDER BY kind, id",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(now)
    .fetch_all(&mut **transaction)
    .await?;
    let recovery_count = rows
        .iter()
        .filter(|row| row.get::<String, _>("kind") == "recovery")
        .count();
    if recovery_count != 1 {
        return Err(BundleError::MissingRecovery);
    }
    if rows.len() > MAX_RECIPIENTS || rows.len().saturating_sub(recovery_count) > 15 {
        return Err(BundleError::TooManyRecipients);
    }
    let mut recipients = rows
        .into_iter()
        .map(|row| {
            let id = row.get::<Uuid, _>("id");
            let kind = row.get::<String, _>("kind");
            let (wire_kind, prefix) = if kind == "recovery" {
                (Kind::Recovery, "r")
            } else {
                (Kind::Workstation, "w")
            };
            OwnedRecipient {
                kind: wire_kind,
                name: format!("{prefix}-{}", URL_SAFE_NO_PAD.encode(id.as_bytes())),
                der: row.get::<Vec<u8>, _>("certificate_der"),
            }
        })
        .collect::<Vec<_>>();
    recipients.sort_by(|left, right| left.name.cmp(&right.name));
    let unique = recipients
        .iter()
        .map(|recipient| recipient.name.as_str())
        .collect::<BTreeSet<_>>();
    if unique.len() != recipients.len() {
        return Err(BundleError::Encoding(Refusal::DuplicateName));
    }
    Ok(recipients)
}

async fn load_revoked(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    group_id: Uuid,
) -> Result<Vec<Vec<u8>>, BundleError> {
    let serials = sqlx::query_scalar::<_, String>(
        "SELECT serial FROM certificates \
         WHERE tenant_id = $1 AND group_id = $2 AND status = 'revoked' ORDER BY serial",
    )
    .bind(tenant_id)
    .bind(group_id)
    .fetch_all(&mut **transaction)
    .await?;
    let serials = serials
        .iter()
        .map(|serial| canonical_serial_bytes(serial))
        .collect::<Result<BTreeSet<_>, _>>()?;
    Ok(serials.into_iter().collect())
}

pub fn canonical_serial_bytes(serial: &str) -> Result<Vec<u8>, BundleError> {
    if serial.is_empty()
        || serial == "0"
        || serial.starts_with('0')
        || !serial
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(BundleError::InvalidRevokedSerial);
    }
    let mut bytes = Vec::with_capacity(serial.len().div_ceil(2));
    let mut index = 0;
    if serial.len() % 2 == 1 {
        bytes.push(hex_nibble(serial.as_bytes()[0])?);
        index = 1;
    }
    while index < serial.len() {
        let high = hex_nibble(serial.as_bytes()[index])?;
        let low = hex_nibble(serial.as_bytes()[index + 1])?;
        bytes.push((high << 4) | low);
        index += 2;
    }
    if bytes.is_empty() || bytes.len() > nxcert_bundle::MAX_SERIAL || bytes[0] == 0 {
        return Err(BundleError::InvalidRevokedSerial);
    }
    Ok(bytes)
}

fn hex_nibble(byte: u8) -> Result<u8, BundleError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(BundleError::InvalidRevokedSerial),
    }
}

async fn load_identities(
    transaction: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    group_id: Uuid,
    now: OffsetDateTime,
) -> Result<Vec<(String, Vec<u8>)>, BundleError> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (c.board_id) b.board_serial, c.certificate_der \
         FROM certificates c JOIN boards b \
           ON b.tenant_id = c.tenant_id AND b.id = c.board_id AND b.group_id = c.group_id \
         WHERE c.tenant_id = $1 AND c.group_id = $2 AND c.kind = 'board' \
           AND c.status = 'issued' AND c.not_before <= $3 AND c.not_after > $3 \
           AND b.is_active \
         ORDER BY c.board_id, c.created_at DESC, c.id DESC, c.not_after DESC",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(now)
    .fetch_all(&mut **transaction)
    .await?;
    let mut identities = rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("board_serial"),
                row.get::<Vec<u8>, _>("certificate_der"),
            )
        })
        .collect::<Vec<_>>();
    identities.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(identities)
}

pub async fn latest(
    pool: &PgPool,
    scope: TenantScope,
    group_id: Uuid,
) -> Result<Option<BuiltBundle>, BundleError> {
    let row = sqlx::query(
        "SELECT seq, issued_at, not_after, signer_key_id, artifact FROM bundles \
         WHERE tenant_id = $1 AND group_id = $2 ORDER BY seq DESC LIMIT 1",
    )
    .bind(scope.tenant_id())
    .bind(group_id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        let seq = u64::try_from(row.get::<i64, _>("seq"))
            .map_err(|_| BundleError::InvalidStoredBundle)?;
        let signer_key_id = u32::try_from(row.get::<i64, _>("signer_key_id"))
            .map_err(|_| BundleError::InvalidStoredBundle)?;
        let issued_at = unix_seconds(row.get::<OffsetDateTime, _>("issued_at"))?;
        let not_after = unix_seconds(row.get::<OffsetDateTime, _>("not_after"))?;
        if seq == 0 || signer_key_id == 0 || not_after <= issued_at {
            return Err(BundleError::InvalidStoredBundle);
        }
        Ok(BuiltBundle {
            seq,
            issued_at,
            not_after,
            signer_key_id,
            artifact: row.get::<Vec<u8>, _>("artifact"),
        })
    })
    .transpose()
}
