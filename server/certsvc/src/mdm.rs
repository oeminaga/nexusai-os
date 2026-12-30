//! Device management (`nxmdm 2`, 2026-12-26): signed profiles for boards and
//! their reports.  SOC 2 CC6.1 / CC8.1, ISO 27001 A.8.9 / A.8.32, HIPAA
//! 164.312(b).
//!
//! Formats come from `crates/nxmdm`, the crate the device uses.  The service
//! is not trusted with the content: a profile is signed by the hospital and
//! checked by the device, so a changed one is refused there.

use nxmdm::report::Report;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::{
    audit::{self, AuditError},
    model::TenantScope,
};

/// The board that signed in with its certificate.
#[derive(Debug, Clone, Copy)]
pub struct Board<'a> {
    pub tenant: Uuid,
    pub id: Uuid,
    /// Of the certificate it used.
    pub serial: &'a str,
}

impl Board<'_> {
    fn actor(&self) -> String {
        format!("board:{}", self.id)
    }
}

#[derive(Debug)]
pub struct Offer {
    pub seq: u64,
    pub profile: Vec<u8>,
    pub signature: Vec<u8>,
    id: Uuid,
    fetched: bool,
    withdrawn: bool,
    /// UTC minutes since 1970; `None`: not readable here, the device decides.
    expires: Option<u64>,
}

impl Offer {
    /// False: withdrawn, or run out, which every device would refuse.  An
    /// older one is not offered instead: this one replaced it.
    pub fn is_open(&self) -> bool {
        let now = time::OffsetDateTime::now_utc().unix_timestamp() / 60;
        !self.withdrawn
            && self
                .expires
                .is_none_or(|end| end > u64::try_from(now).unwrap_or(0))
    }
}

/// Profiles a second person approved, also those taken back since.  Only the
/// newest of them counts: withdrawing it must not bring back the one before,
/// or one person alone could undo what two decided.
pub(crate) const EVER_APPROVED: &str =
    "(p.status = 'approved' OR (p.status = 'withdrawn' AND p.decided_by IS NOT NULL))";

/// The newest profile that was ever approved; `Offer::is_open` says whether it
/// is handed out.
pub async fn offered(pool: &PgPool, board: &Board<'_>) -> Result<Option<Offer>, sqlx::Error> {
    let row = sqlx::query(&format!(
        "SELECT p.id, p.seq, p.status, p.body, p.signature, p.fetched_at IS NOT NULL AS fetched \
         FROM mdm_profiles p \
         JOIN mdm_boards b ON b.tenant_id = p.tenant_id AND b.board_id = p.board_id \
              AND b.device_id = p.device_id \
         WHERE p.tenant_id = $1 AND p.board_id = $2 AND {EVER_APPROVED} \
         ORDER BY p.seq DESC LIMIT 1"
    ))
    .bind(board.tenant)
    .bind(board.id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| {
        let profile: Vec<u8> = row.get("body");
        Offer {
            // CHECK (seq > 0).
            seq: row.get::<i64, _>("seq").unsigned_abs(),
            expires: std::str::from_utf8(&profile)
                .ok()
                .and_then(|text| nxmdm::profile::parse(text).ok())
                .map(|parsed| parsed.expires),
            profile,
            signature: row.get("signature"),
            id: row.get("id"),
            fetched: row.get("fetched"),
            withdrawn: row.get::<&str, _>("status") != "approved",
        }
    }))
}

/// Record the first time the board fetches this profile.
pub async fn mark_fetched(
    pool: &PgPool,
    board: &Board<'_>,
    offer: &Offer,
) -> Result<(), AuditError> {
    if offer.fetched {
        return Ok(());
    }
    let mut transaction = pool.begin().await?;
    let first = sqlx::query(
        "UPDATE mdm_profiles SET fetched_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND fetched_at IS NULL",
    )
    .bind(board.tenant)
    .bind(offer.id)
    .execute(&mut *transaction)
    .await?
    .rows_affected();
    if first == 1 {
        audit::record_with_details(
            &mut *transaction,
            TenantScope::new(board.tenant),
            &board.actor(),
            "mdm_profile_fetched",
            Some(board.serial),
            "success",
            &serde_json::json!({ "board_id": board.id, "seq": offer.seq }),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// What of a report counts as a change: everything but the list of apps.
pub fn outcome(report: &Report) -> String {
    use std::fmt::Write as _;
    let mut out = format!(
        "seq {}; lock {}; compliant {}",
        report.seq,
        report.lock.word(),
        if report.compliant { "yes" } else { "no" }
    );
    if let Some(refused) = report.refused {
        let _ = write!(out, "; refused {} {}", refused.code(), refused.word());
    }
    // Only from a device with a policy: the others show no change.
    if let Some(policy) = &report.bluetooth {
        let _ = write!(out, "; bluetooth {}", policy.text());
    }
    for entry in &report.commands {
        let _ = write!(
            out,
            "; command {} {} {}",
            entry.command.id,
            entry.command.action.text(),
            entry.status.word()
        );
    }
    out
}

#[derive(Debug)]
pub enum ReportError {
    /// No device id is set for the board.
    NotManaged,
    /// The report names another device.
    OtherDevice,
    Store(AuditError),
}

impl<E: Into<AuditError>> From<E> for ReportError {
    fn from(error: E) -> Self {
        Self::Store(error.into())
    }
}

/// Keep `text` as the board's last report; a changed outcome is one line of
/// history and one audit row.
pub async fn store_report(
    pool: &PgPool,
    board: &Board<'_>,
    text: &str,
    report: &Report,
) -> Result<(), ReportError> {
    let mut transaction = pool.begin().await?;
    // The lock keeps two reports of one board in order.
    let device = sqlx::query_scalar::<_, String>(
        "SELECT device_id FROM mdm_boards WHERE tenant_id = $1 AND board_id = $2 FOR UPDATE",
    )
    .bind(board.tenant)
    .bind(board.id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or(ReportError::NotManaged)?;
    if device != report.device {
        return Err(ReportError::OtherDevice);
    }
    let previous = sqlx::query_scalar::<_, String>(
        "SELECT outcome FROM mdm_reports WHERE tenant_id = $1 AND board_id = $2",
    )
    .bind(board.tenant)
    .bind(board.id)
    .fetch_optional(&mut *transaction)
    .await?;
    let outcome = outcome(report);
    sqlx::query(
        "INSERT INTO mdm_reports (tenant_id, board_id, body, outcome) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (tenant_id, board_id) DO UPDATE \
         SET body = EXCLUDED.body, outcome = EXCLUDED.outcome, received_at = now()",
    )
    .bind(board.tenant)
    .bind(board.id)
    .bind(text)
    .bind(&outcome)
    .execute(&mut *transaction)
    .await?;
    if previous.as_deref() != Some(outcome.as_str()) {
        sqlx::query(
            "INSERT INTO mdm_report_history (tenant_id, board_id, outcome) VALUES ($1, $2, $3)",
        )
        .bind(board.tenant)
        .bind(board.id)
        .bind(&outcome)
        .execute(&mut *transaction)
        .await?;
        audit::record_with_details(
            &mut *transaction,
            TenantScope::new(board.tenant),
            &board.actor(),
            "mdm_report",
            Some(board.serial),
            if report.refused.is_some() {
                "profile_refused"
            } else {
                "changed"
            },
            &serde_json::json!({ "board_id": board.id, "device": device, "state": outcome }),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}
