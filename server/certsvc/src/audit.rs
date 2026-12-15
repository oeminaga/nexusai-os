//! Per-tenant, append-only, hash-chained audit (SOC 2 CC7.2 / CC8.1,
//! ISO 27001 A.8.15, HIPAA 164.312(b)).
//!
//! The chain itself is built by the database (`migrations/0005_audit_chain.sql`):
//! a BEFORE INSERT trigger assigns `chain_seq`, `prev_hash`, `hash` and
//! `created_at`, and UPDATE/DELETE/TRUNCATE are refused by triggers and, for
//! the `certsvc_app` role, by privileges.  This module appends rows through
//! that trigger, recomputes the chain independently in Rust to verify it, and
//! exports it as spreadsheet-safe CSV ending in the chain head.
//!
//! # Lock order (whole-service review I3, 2026-11-26)
//!
//! Appending a row takes the tenant's `audit_heads` row `FOR UPDATE` (the
//! 0005 trigger) and holds it until commit.  Every transaction in this crate
//! takes its row locks in this order, and never the other way round:
//!
//! 1. the tenant's `policies` row (`issuance::lock_policy`, `policy::update`,
//!    the request decisions and the expiry sweep);
//! 2. `requests` / `policy_requests` rows, then `certificates` / `boards`
//!    rows (several certificates: `ORDER BY id`);
//! 3. `bundle_groups` rows (`scheduler::enqueue_dirty`, several groups in
//!    group-id order; the bundle builder takes its one group row first);
//! 4. the tenant audit head: the FIRST audit row is written only after every
//!    group row the transaction needs is held, and nothing is locked after
//!    it but the commit.
//!
//! Account changes (`users`, `user_requests`, gate I6) lock the tenant row
//! (`tenants`, or the system row for operator accounts) and then the
//! `users` row before any of the above, then `user_invites` /
//! `user_requests` / `break_glass_events` rows; disabling or removing an
//! account then takes the tenant's `policies` row and cancels its request
//! rows (1 and 2 above).  The deferred last-admin / last-operator triggers
//! (migration 0019) lock the same tenant row at commit.  They write every
//! audit row at the end (`users::AuditBatch`): hospital chains first, in
//! tenant-id order, the system chain last, so two such transactions take
//! the heads in one order.  Disabling or removing an OPERATOR also cancels
//! its account-change requests in other tenants under the system row lock
//! and those rows' own locks only, without the other tenants' rows
//! (`user_requests::cancel_requests_of`).
//!
//! No OpenBao HTTP call (PKI sign/revoke, transit) runs while the audit head
//! is held: issuance and revocation call OpenBao before their first audit row
//! (`issuance::execute_revocation` phase 1), the builder signs before
//! `bundle_built`.  A failure row written after a rollback
//! (`RevocationFailure::finish`) runs in its own statement with no other
//! lock held.  `tests/bundles.rs::key_scope_revocation_and_bundle_build_do_not_deadlock`
//! runs a key-scope revocation against a build of the same group.

use std::{error::Error, fmt, fmt::Write as _};

use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgExecutor, PgPool};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
use uuid::Uuid;

use crate::model::TenantScope;

/// The reserved system chain (migration 0017, design ruling 7): a real
/// `tenants` row with the nil UUID and `is_system = true`, hidden from every
/// tenant listing (`tenants_visible`).  Operator and console actions
/// (operators, the first admin of a hospital) are chained here.
pub const SYSTEM_TENANT: Uuid = Uuid::nil();
/// [`SYSTEM_TENANT`] as the scope [`record`] and [`verify`] take.
pub const SYSTEM_SCOPE: TenantScope = TenantScope::new(SYSTEM_TENANT);

/// `prev_hash` of the first row of every tenant's chain.
pub const GENESIS_HASH: [u8; 32] = [0; 32];
/// Domain-separation tag of the v1 row hash (see the migration header).
pub const HASH_DOMAIN: &[u8] = b"certsvc-audit-v1";
const MAX_FIELD_BYTES: usize = 256;
const VERIFY_PAGE: i64 = 1000;

#[derive(Debug)]
pub enum AuditError {
    /// actor/action/outcome empty, longer than 256 bytes or containing a
    /// control character (line breaks/tabs would split or poison CSV rows).
    InvalidField(&'static str),
    Database(sqlx::Error),
}

impl fmt::Display for AuditError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(formatter, "invalid audit field: {field}"),
            Self::Database(_) => formatter.write_str("audit database operation failed"),
        }
    }
}

impl Error for AuditError {}

impl From<sqlx::Error> for AuditError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Where an appended row landed in its tenant's chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditEntry {
    pub chain_seq: i64,
    pub hash: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainHead {
    /// Number of entries (0 for an empty chain).
    pub seq: i64,
    pub hash: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainStatus {
    Valid(ChainHead),
    Broken { at_seq: i64, reason: &'static str },
}

impl ChainStatus {
    pub const fn is_valid(&self) -> bool {
        matches!(self, Self::Valid(_))
    }
}

/// Appends one row to `scope`'s chain.  Pass a transaction to make the audit
/// row atomic with the change it describes.
pub async fn record<'e, E>(
    executor: E,
    scope: TenantScope,
    actor: &str,
    action: &str,
    serial: Option<&str>,
    outcome: &str,
) -> Result<AuditEntry, AuditError>
where
    E: PgExecutor<'e>,
{
    record_with_details(
        executor,
        scope,
        actor,
        action,
        serial,
        outcome,
        &Value::Object(serde_json::Map::new()),
    )
    .await
}

/// As [`record`], with structured non-secret details (ids, sequence numbers).
/// Never pass key material, CSR/certificate bytes or credentials here.
pub async fn record_with_details<'e, E>(
    executor: E,
    scope: TenantScope,
    actor: &str,
    action: &str,
    serial: Option<&str>,
    outcome: &str,
    details: &Value,
) -> Result<AuditEntry, AuditError>
where
    E: PgExecutor<'e>,
{
    check_field("actor", actor)?;
    check_field("action", action)?;
    check_field("outcome", outcome)?;
    let (chain_seq, hash) = sqlx::query_as::<_, (i64, Vec<u8>)>(
        "INSERT INTO audit (tenant_id, actor, action, certificate_serial, outcome, details) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING chain_seq, hash",
    )
    .bind(scope.tenant_id())
    .bind(actor)
    .bind(action)
    .bind(serial)
    .bind(outcome)
    .bind(details)
    .fetch_one(executor)
    .await?;
    let hash = hash
        .try_into()
        .map_err(|_| AuditError::InvalidField("hash"))?;
    Ok(AuditEntry { chain_seq, hash })
}

fn check_field(name: &'static str, value: &str) -> Result<(), AuditError> {
    if value.is_empty() || value.len() > MAX_FIELD_BYTES || value.chars().any(char::is_control) {
        Err(AuditError::InvalidField(name))
    } else {
        Ok(())
    }
}

/// The v1 row hash, bit-identical to `audit_entry_hash()` in migration 0005.
#[allow(clippy::too_many_arguments)]
pub fn entry_hash(
    tenant_id: Uuid,
    chain_seq: i64,
    created_at_us: i64,
    actor: &str,
    action: &str,
    serial: Option<&str>,
    outcome: &str,
    details_sha256: &[u8; 32],
    prev_hash: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(HASH_DOMAIN);
    hasher.update(tenant_id.as_bytes());
    hasher.update(chain_seq.to_be_bytes());
    hasher.update(created_at_us.to_be_bytes());
    length_prefixed(&mut hasher, actor);
    length_prefixed(&mut hasher, action);
    match serial {
        None => hasher.update([0]),
        Some(serial) => {
            hasher.update([1]);
            length_prefixed(&mut hasher, serial);
        }
    }
    length_prefixed(&mut hasher, outcome);
    hasher.update(details_sha256);
    hasher.update(prev_hash);
    hasher.finalize().into()
}

fn length_prefixed(hasher: &mut Sha256, value: &str) {
    // Fields are bounded by the database row size, far below u32::MAX.
    let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
    hasher.update(length.to_be_bytes());
    hasher.update(value.as_bytes());
}

#[derive(Debug, FromRow)]
struct ChainRow {
    chain_seq: i64,
    created_at: OffsetDateTime,
    actor: String,
    action: String,
    certificate_serial: Option<String>,
    outcome: String,
    details: String,
    prev_hash: Vec<u8>,
    hash: Vec<u8>,
}

impl ChainRow {
    fn created_at_us(&self) -> Option<i64> {
        i64::try_from(self.created_at.unix_timestamp_nanos() / 1000).ok()
    }

    fn details_sha256(&self) -> [u8; 32] {
        Sha256::digest(self.details.as_bytes()).into()
    }
}

const CHAIN_COLUMNS: &str = "chain_seq, created_at, actor, action, certificate_serial, outcome, \
     details::text AS details, prev_hash, hash";

/// Walks one consistent snapshot of `scope`'s chain and its head, calling
/// `visit` for every row that checked out.
async fn walk<F>(
    pool: &PgPool,
    scope: TenantScope,
    mut visit: F,
) -> Result<ChainStatus, sqlx::Error>
where
    F: FnMut(&ChainRow),
{
    let mut transaction = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *transaction)
        .await?;
    let stored_head = sqlx::query_as::<_, (i64, Vec<u8>)>(
        "SELECT seq, head FROM audit_heads WHERE tenant_id = $1",
    )
    .bind(scope.tenant_id())
    .fetch_optional(&mut *transaction)
    .await?;
    let mut expected_seq = 1_i64;
    let mut previous = GENESIS_HASH;
    loop {
        let rows = sqlx::query_as::<_, ChainRow>(&format!(
            "SELECT {CHAIN_COLUMNS} FROM audit \
             WHERE tenant_id = $1 AND chain_seq >= $2 ORDER BY chain_seq LIMIT $3"
        ))
        .bind(scope.tenant_id())
        .bind(expected_seq)
        .bind(VERIFY_PAGE)
        .fetch_all(&mut *transaction)
        .await?;
        let page_len = rows.len();
        for row in &rows {
            if row.chain_seq != expected_seq {
                return Ok(broken(expected_seq, "missing or reordered entry"));
            }
            if row.prev_hash != previous {
                return Ok(broken(row.chain_seq, "prev_hash does not link"));
            }
            let Some(created_at_us) = row.created_at_us() else {
                return Ok(broken(row.chain_seq, "created_at out of range"));
            };
            let computed = entry_hash(
                scope.tenant_id(),
                row.chain_seq,
                created_at_us,
                &row.actor,
                &row.action,
                row.certificate_serial.as_deref(),
                &row.outcome,
                &row.details_sha256(),
                &previous,
            );
            if row.hash != computed {
                return Ok(broken(row.chain_seq, "hash does not match row content"));
            }
            visit(row);
            previous = computed;
            expected_seq += 1;
        }
        if i64::try_from(page_len).unwrap_or(i64::MAX) < VERIFY_PAGE {
            break;
        }
    }
    transaction.commit().await?;
    let count = expected_seq - 1;
    match stored_head {
        None if count == 0 => Ok(ChainStatus::Valid(ChainHead {
            seq: 0,
            hash: GENESIS_HASH,
        })),
        None => Ok(broken(1, "entries without a chain head")),
        Some((seq, head)) if seq == count && head == previous => {
            Ok(ChainStatus::Valid(ChainHead {
                seq,
                hash: previous,
            }))
        }
        Some(_) => Ok(broken(
            expected_seq,
            "chain head does not match the last entry",
        )),
    }
}

const fn broken(at_seq: i64, reason: &'static str) -> ChainStatus {
    ChainStatus::Broken { at_seq, reason }
}

/// Verifies `scope`'s chain: contiguous sequence from 1, every `prev_hash`
/// links, every `hash` matches its row's content, and the stored head equals
/// the last row (detects a truncated tail).
pub async fn verify(pool: &PgPool, scope: TenantScope) -> Result<ChainStatus, sqlx::Error> {
    walk(pool, scope, |_| {}).await
}

pub async fn verify_chain(pool: &PgPool, scope: TenantScope) -> Result<bool, sqlx::Error> {
    Ok(verify(pool, scope).await?.is_valid())
}

pub const CSV_HEADER: [&str; 12] = [
    "record_type",
    "tenant_id",
    "chain_seq",
    "created_at",
    "created_at_us",
    "actor",
    "action",
    "certificate_serial",
    "outcome",
    "details_sha256",
    "prev_hash",
    "hash",
];

/// Exports `scope`'s chain as RFC 4180 CSV (CRLF rows, every cell quoted,
/// formula cells escaped by [`escape_cell`]).  `details` is omitted (the
/// portal never shows it) but its SHA-256 is included, so every row hash can
/// be recomputed from the file alone.  The last row is the chain head:
/// `record_type=chain_head`, `chain_seq` = entry count, `hash` = head, and
/// `outcome` = `verified` or `broken at <seq>: <reason>`.  Rows are exported
/// only up to the first broken entry.
pub async fn export_csv(pool: &PgPool, scope: TenantScope) -> Result<String, sqlx::Error> {
    let tenant = scope.tenant_id().to_string();
    let mut out = String::new();
    push_row(&mut out, CSV_HEADER.iter().copied());
    let mut last = GENESIS_HASH;
    let status = walk(pool, scope, |row| {
        let created_at = row
            .created_at
            .format(&Rfc3339)
            .unwrap_or_else(|_| String::new());
        let created_at_us = row
            .created_at_us()
            .map(|value| value.to_string())
            .unwrap_or_default();
        let seq = row.chain_seq.to_string();
        let details = hex(&row.details_sha256());
        let prev = hex(&row.prev_hash);
        let hash = hex(&row.hash);
        push_row(
            &mut out,
            [
                "entry",
                tenant.as_str(),
                seq.as_str(),
                created_at.as_str(),
                created_at_us.as_str(),
                row.actor.as_str(),
                row.action.as_str(),
                row.certificate_serial.as_deref().unwrap_or(""),
                row.outcome.as_str(),
                details.as_str(),
                prev.as_str(),
                hash.as_str(),
            ],
        );
        if let Ok(hash) = row.hash.as_slice().try_into() {
            last = hash;
        }
    })
    .await?;
    let (seq, head, verdict) = match status {
        ChainStatus::Valid(head) => (head.seq, head.hash, "verified".to_owned()),
        ChainStatus::Broken { at_seq, reason } => {
            (at_seq - 1, last, format!("broken at {at_seq}: {reason}"))
        }
    };
    let seq = seq.to_string();
    let head = hex(&head);
    let exported_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| String::new());
    push_row(
        &mut out,
        [
            "chain_head",
            tenant.as_str(),
            seq.as_str(),
            exported_at.as_str(),
            "",
            "",
            "",
            "",
            verdict.as_str(),
            "",
            "",
            head.as_str(),
        ],
    );
    Ok(out)
}

fn push_row<'a>(out: &mut String, cells: impl IntoIterator<Item = &'a str>) {
    for (index, cell) in cells.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&escape_cell(cell).replace('"', "\"\""));
        out.push('"');
    }
    out.push_str("\r\n");
}

/// CSV formula-injection guard (OWASP): a cell whose first non-blank
/// character could start a spreadsheet formula (`= + - @`, their full-width
/// forms, tab, CR, LF) gets a leading `'`.  A cell that already starts with
/// `'` gets one too, so the rule is reversible: strip exactly one leading `'`
/// to recover the stored value.
pub fn escape_cell(value: &str) -> String {
    let first = value.trim_start_matches(' ').chars().next();
    let starts_dangerous = matches!(
        first,
        Some(
            '=' | '+'
                | '-'
                | '@'
                | '\t'
                | '\r'
                | '\n'
                | '\u{ff1d}'
                | '\u{ff0b}'
                | '\u{ff0d}'
                | '\u{ff20}'
        )
    );
    if starts_dangerous || value.starts_with('\'') {
        format!("'{value}")
    } else {
        value.to_owned()
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_is_reversible_and_neutralises_formulas() {
        for value in ["=1+1", "+1", "-1", "@x", " =1", "\u{ff1d}1", "'q", "\tx"] {
            let escaped = escape_cell(value);
            assert!(escaped.starts_with('\''), "{value:?}");
            assert_eq!(&escaped[1..], value);
        }
        for value in ["user:1", "1aa", "", "a=b"] {
            assert_eq!(escape_cell(value), value);
        }
    }

    #[test]
    fn hash_separates_fields_and_absent_serial() {
        let tenant = Uuid::nil();
        let details = [0_u8; 32];
        let base = entry_hash(tenant, 1, 0, "ab", "c", None, "ok", &details, &GENESIS_HASH);
        assert_ne!(
            base,
            entry_hash(tenant, 1, 0, "a", "bc", None, "ok", &details, &GENESIS_HASH)
        );
        assert_ne!(
            base,
            entry_hash(
                tenant,
                1,
                0,
                "ab",
                "c",
                Some(""),
                "ok",
                &details,
                &GENESIS_HASH
            )
        );
        assert_ne!(
            base,
            entry_hash(tenant, 2, 0, "ab", "c", None, "ok", &details, &GENESIS_HASH)
        );
    }
}
