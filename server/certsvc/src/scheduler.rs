use std::{collections::BTreeSet, time::Duration as StdDuration};

use sqlx::{PgConnection, PgPool, Row};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{bundles::BundleBuilder, shutdown::Shutdown};

// Two independent per-tick budgets (re-review R2-1, 2026-11-26).  Dirty
// retries used to fill a single 32-slot batch before refresh/rotation work
// got the leftovers, so 32 permanently failing groups in ANY tenant (a new
// tenant without recovery, a recovery-less board group, a 0004 backfill row)
// kept every tenant from receiving a new signer key or an expiry refresh.
// Refresh/rotation candidates are never dirty, and a candidate whose build
// fails moves to the dirty queue, so the refresh budget always drains.
const DIRTY_LIMIT: usize = 32;
const REFRESH_LIMIT: usize = 32;
const REMINDER_LIMIT: usize = 64;
const EXPIRY_LIMIT: i64 = 256;
const RETRY_BASE: Duration = Duration::minutes(1);
const RETRY_MAX: Duration = Duration::hours(6);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedulerReport {
    pub attempted: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub reminders: usize,
    /// Pending certificate, policy and account-change requests marked
    /// `expired` this tick (`issuance::PENDING_REQUEST_TTL_DAYS`).
    pub expired: usize,
}

#[derive(Clone)]
pub struct Scheduler {
    builder: BundleBuilder,
    refresh_window: Duration,
}

impl Scheduler {
    pub fn new(builder: BundleBuilder) -> Self {
        Self {
            builder,
            refresh_window: Duration::days(7),
        }
    }

    pub fn with_refresh_window(mut self, refresh_window: Duration) -> Self {
        if refresh_window >= Duration::ZERO && refresh_window <= Duration::days(30) {
            self.refresh_window = refresh_window;
        }
        self
    }

    /// Ticks until `shutdown` drains (CR-008).  A drain never aborts a
    /// bundle signature in the middle: the group being built finishes (or
    /// fails on its own bounds) and the tick stops before the next group.
    /// main.rs runs this on the shutdown tracker, so the drain waits for it.
    pub async fn run(self, interval: StdDuration, shutdown: Shutdown) {
        let interval = if interval.is_zero() {
            StdDuration::from_secs(3600)
        } else {
            interval.min(StdDuration::from_secs(86_400))
        };
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let draining = shutdown.draining();
        tokio::pin!(draining);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                () = &mut draining => return,
            }
            self.tick(OffsetDateTime::now_utc(), Some(&shutdown)).await;
            if shutdown.is_draining() {
                return;
            }
        }
    }

    pub async fn run_once(&self, now: OffsetDateTime) -> SchedulerReport {
        self.tick(now, None).await
    }

    /// One tick; with `shutdown`, stops between groups once it drains (the
    /// reminder and expiry sweeps are skipped too: the next process runs
    /// them, nothing is lost).
    async fn tick(&self, now: OffsetDateTime, shutdown: Option<&Shutdown>) -> SchedulerReport {
        let draining = || shutdown.is_some_and(Shutdown::is_draining);
        let pool = self.builder_pool();
        let mut work = Vec::new();
        let mut queued = BTreeSet::new();
        let refresh_before = now + self.refresh_window;
        let signer_not_after = OffsetDateTime::from_unix_timestamp(
            i64::try_from(self.builder.signer_fields().not_after).unwrap_or(i64::MAX),
        )
        .unwrap_or(now);
        // Candidates are pre-filtered in SQL to a tight superset of
        // `refresh_required`, so rows that Rust would discard (bundles already
        // capped to a signer that expires inside the window) cannot fill the
        // LIMIT ahead of real work.  Priority: signer mismatch (rotation or
        // revocation floor) first, then overlong bundles from before the
        // signer cap, then expiry refresh; inside each class, one group per
        // tenant before any tenant gets a second.
        match sqlx::query(
            "WITH candidates AS ( \
                 SELECT bg.tenant_id, bg.group_id, p.bundle_lifetime_days, \
                        latest.not_after, latest.signer_key_id, latest.artifact, \
                        CASE WHEN latest.signer_key_id <> $2 \
                                  OR substring(latest.artifact FROM 13 FOR $3) <> $4 THEN 0 \
                             WHEN latest.not_after > $5 THEN 1 \
                             ELSE 2 END AS priority \
                 FROM bundle_groups bg \
                 JOIN tenants_visible t ON t.id = bg.tenant_id \
                 JOIN policies p ON p.tenant_id = bg.tenant_id \
                 JOIN LATERAL ( \
                     SELECT b.not_after, b.signer_key_id, b.artifact FROM bundles b \
                     WHERE b.tenant_id = bg.tenant_id AND b.group_id = bg.group_id \
                     ORDER BY b.seq DESC LIMIT 1 \
                 ) latest ON TRUE \
                 WHERE NOT bg.dirty AND ( \
                     latest.signer_key_id <> $2 \
                     OR substring(latest.artifact FROM 13 FOR $3) <> $4 \
                     OR (latest.not_after > $5 AND $5 > $7) \
                     OR (latest.not_after <= $1 \
                         AND LEAST($7 + p.bundle_lifetime_days * interval '1 day', $5) \
                             > latest.not_after) \
                 ) \
             ), ranked AS ( \
                 SELECT candidates.*, row_number() OVER ( \
                     PARTITION BY tenant_id, priority ORDER BY not_after, group_id \
                 ) AS tenant_rank \
                 FROM candidates \
             ) \
             SELECT tenant_id, group_id, bundle_lifetime_days, not_after, signer_key_id, artifact \
             FROM ranked \
             ORDER BY priority, tenant_rank, not_after, tenant_id, group_id LIMIT $6",
        )
        .bind(refresh_before)
        .bind(i64::from(self.builder.signer_fields().key_id))
        .bind(i32::try_from(nxcert_bundle::SIGNER_LEN).unwrap_or(i32::MAX))
        .bind(self.builder.signer_certificate())
        .bind(signer_not_after)
        .bind(i64::try_from(REFRESH_LIMIT).unwrap_or(i64::MAX))
        .bind(now)
        .fetch_all(pool)
        .await
        {
            Ok(rows) => {
                for row in rows {
                    if self.refresh_required(&row, now, refresh_before) {
                        let key = (
                            row.get::<Uuid, _>("tenant_id"),
                            row.get::<Uuid, _>("group_id"),
                        );
                        if queued.insert(key) {
                            work.push(key);
                        }
                    }
                }
            }
            Err(error) => eprintln!("event=scheduler_refresh_query_failed error={error}"),
        }

        // Zero-trust clients whose certificate expired after the latest
        // bundle was built: queue a rebuild that drops them (fix round 1).
        if let Err(error) = crate::zt_clients::enqueue_expired_clients(pool, now).await {
            eprintln!("event=scheduler_zt_expiry_query_failed error={error}");
        }

        // Dirty work that is due.  A failed build backs off exponentially
        // (`mark_retryable`), so failing groups thin out instead of being
        // re-attempted every tick, but they are always retried within
        // RETRY_MAX.  Fairness: rank 1 of every tenant before any rank 2,
        // never-attempted groups before retries at the same rank, and the
        // longest-waiting first, so N failing groups delay another tenant's
        // first build by at most ceil(tenants with due work / DIRTY_LIMIT)
        // ticks and never forever.
        match due_dirty_groups(pool, now, i64::try_from(DIRTY_LIMIT).unwrap_or(i64::MAX)).await {
            Ok(rows) => {
                for key in rows {
                    if queued.insert(key) {
                        work.push(key);
                    }
                }
            }
            Err(error) => eprintln!("event=scheduler_dirty_query_failed error={error}"),
        }

        let mut report = SchedulerReport::default();
        for (tenant_id, group_id) in work {
            if draining() {
                eprintln!(
                    "event=scheduler_stopped_for_shutdown built={}",
                    report.attempted
                );
                return report;
            }
            report.attempted += 1;
            match self
                .builder
                .build_at(crate::model::TenantScope::new(tenant_id), group_id, now)
                .await
            {
                Ok(_) => report.succeeded += 1,
                Err(error) => {
                    report.failed += 1;
                    eprintln!(
                        "event=bundle_build_failed tenant_id={tenant_id} group_id={group_id} error={error}"
                    );
                    if let Err(database) = mark_retryable(pool, tenant_id, group_id, now).await {
                        eprintln!(
                            "event=scheduler_retry_mark_failed tenant_id={tenant_id} group_id={group_id} error={database}"
                        );
                    }
                }
            }
        }
        if draining() {
            return report;
        }
        report.reminders = self.emit_due_reminders(now).await;
        // Whole-service review I2: a request nobody decided expires (with an
        // audit row) instead of staying approvable for ever.  Approval also
        // re-checks the age, so a request is never executed late even when
        // this sweep has not run yet.
        match crate::issuance::expire_stale_requests(pool, EXPIRY_LIMIT).await {
            Ok(expired) => report.expired += expired,
            Err(error) => eprintln!("event=request_expiry_failed error={error}"),
        }
        match crate::policy::expire_stale_requests(pool).await {
            Ok(expired) => report.expired += expired,
            Err(error) => eprintln!("event=policy_request_expiry_failed error={error}"),
        }
        // Account-change requests (gate I6): bounded to 256 short
        // transactions per tick, no OpenBao call, so it never holds up a
        // drain; a tick that started draining returned above.
        match crate::users::expire_user_requests(pool).await {
            Ok(expired) => {
                report.expired += usize::try_from(expired).unwrap_or(usize::MAX);
            }
            Err(error) => eprintln!("event=user_request_expiry_failed error={error}"),
        }
        // Sign-in counter rows are pruned on their own timer in main.rs
        // (merge-gate M-3), not here.
        report
    }

    fn builder_pool(&self) -> &PgPool {
        self.builder.pool()
    }

    fn refresh_required(
        &self,
        row: &sqlx::postgres::PgRow,
        now: OffsetDateTime,
        refresh_before: OffsetDateTime,
    ) -> bool {
        let artifact = row.get::<Vec<u8>, _>("artifact");
        if !self.builder.artifact_uses_configured_signer(&artifact) {
            return true;
        }
        let stored_not_after = row.get::<OffsetDateTime, _>("not_after");
        let stored_not_after = u64::try_from(stored_not_after.unix_timestamp()).unwrap_or(0);
        let configured_not_after = self.builder.signer_fields().not_after;
        let now_seconds = u64::try_from(now.unix_timestamp()).unwrap_or(0);
        if stored_not_after > configured_not_after && configured_not_after > now_seconds {
            return true;
        }
        let stored_signer_not_after = nxcert_bundle::parse(&artifact)
            .map(|parsed| parsed.signer.not_after)
            .unwrap_or(0);
        let effective_expiry = stored_not_after.min(stored_signer_not_after);
        let refresh_before = u64::try_from(refresh_before.unix_timestamp()).unwrap_or(0);
        if effective_expiry > refresh_before {
            return false;
        }
        let projected = self
            .builder
            .projected_not_after(now_seconds, row.get::<i32, _>("bundle_lifetime_days"))
            .unwrap_or(0);
        projected > stored_not_after
    }

    async fn emit_due_reminders(&self, now: OffsetDateTime) -> usize {
        let rows = match sqlx::query(
            "SELECT c.tenant_id, c.id, c.not_after FROM certificates c \
             JOIN policies p ON p.tenant_id = c.tenant_id \
             WHERE c.status = 'issued' AND c.not_after > $1 \
               AND c.not_after <= $1 + (p.renewal_reminder_days * interval '1 day') \
             ORDER BY c.not_after, c.tenant_id, c.id LIMIT $2",
        )
        .bind(now)
        .bind(i64::try_from(REMINDER_LIMIT).unwrap_or(i64::MAX))
        .fetch_all(self.builder_pool())
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                eprintln!("event=scheduler_reminder_query_failed error={error}");
                return 0;
            }
        };
        let mut emitted = 0;
        for row in rows {
            let tenant_id = row.get::<Uuid, _>("tenant_id");
            let certificate_id = row.get::<Uuid, _>("id");
            let not_after = row.get::<OffsetDateTime, _>("not_after");
            match sqlx::query(
                "INSERT INTO renewal_reminders \
                 (tenant_id, certificate_id, certificate_not_after) VALUES ($1, $2, $3) \
                 ON CONFLICT (tenant_id, certificate_id) DO NOTHING",
            )
            .bind(tenant_id)
            .bind(certificate_id)
            .bind(not_after)
            .execute(self.builder_pool())
            .await
            {
                Ok(result) if result.rows_affected() == 1 => {
                    emitted += 1;
                    eprintln!(
                        "event=renewal_reminder tenant_id={tenant_id} certificate_id={certificate_id} not_after={not_after}"
                    );
                }
                Ok(_) => {}
                Err(error) => eprintln!(
                    "event=scheduler_reminder_insert_failed tenant_id={tenant_id} certificate_id={certificate_id} error={error}"
                ),
            }
        }
        emitted
    }
}

// Retry backoff: RETRY_BASE * 2^(failures so far), capped at RETRY_MAX, from
// the tick's own clock.  The base is one minute so an operator fix (or a
// transient OpenBao/database error) is picked up on the next ticks; the cap
// keeps every failing group retried at least every six hours.  The last good
// artifact is untouched and the group stays dirty (fail-closed).
async fn mark_retryable(
    pool: &PgPool,
    tenant_id: Uuid,
    group_id: Uuid,
    now: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE bundle_groups SET dirty = true, last_error = 'bundle build failed', \
         failure_count = LEAST(failure_count, 1000000) + 1, \
         next_attempt_at = $3 + LEAST( \
             make_interval(secs => $4) * power(2, LEAST(failure_count, 20)), \
             make_interval(secs => $5)), \
         updated_at = now() WHERE tenant_id = $1 AND group_id = $2",
    )
    .bind(tenant_id)
    .bind(group_id)
    .bind(now)
    .bind(RETRY_BASE.as_seconds_f64())
    .bind(RETRY_MAX.as_seconds_f64())
    .execute(pool)
    .await
    .map(|_| ())
}

/// Dirty bundle groups due at `now`, at most `limit`, in the fairness order
/// described in [`Scheduler::run_once`].  Joins `tenants_visible`
/// (migration 0017): the reserved system tenant is never enumerated.
pub async fn due_dirty_groups(
    pool: &PgPool,
    now: OffsetDateTime,
    limit: i64,
) -> Result<Vec<(Uuid, Uuid)>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT tenant_id, group_id FROM ( \
             SELECT bg.tenant_id, bg.group_id, bg.failure_count, bg.next_attempt_at, \
                    bg.updated_at, \
                    row_number() OVER ( \
                        PARTITION BY bg.tenant_id \
                        ORDER BY bg.failure_count > 0, bg.next_attempt_at, bg.updated_at, \
                                 bg.group_id \
                    ) AS tenant_rank \
             FROM bundle_groups bg \
             JOIN tenants_visible t ON t.id = bg.tenant_id \
             WHERE bg.dirty AND bg.next_attempt_at <= $1 \
         ) due \
         ORDER BY tenant_rank, failure_count > 0, next_attempt_at, updated_at, \
                  tenant_id, group_id \
         LIMIT $2",
    )
    .bind(now)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get::<Uuid, _>("tenant_id"),
                row.get::<Uuid, _>("group_id"),
            )
        })
        .collect())
}

pub async fn enqueue_dirty(
    connection: &mut PgConnection,
    tenant_id: Uuid,
    group_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO bundle_groups (tenant_id, group_id, dirty) VALUES ($1, $2, true) \
         ON CONFLICT (tenant_id, group_id) DO UPDATE \
         SET dirty = true, last_error = NULL, failure_count = 0, \
             next_attempt_at = '-infinity', updated_at = now()",
    )
    .bind(tenant_id)
    .bind(group_id)
    .execute(connection)
    .await
    .map(|_| ())
}

pub async fn enqueue_all_groups(
    connection: &mut PgConnection,
    tenant_id: Uuid,
) -> Result<(), sqlx::Error> {
    let rows = sqlx::query(
        "SELECT group_id FROM boards WHERE tenant_id = $1 \
         UNION SELECT group_id FROM certificates WHERE tenant_id = $1 \
         UNION SELECT group_id FROM bundle_groups WHERE tenant_id = $1",
    )
    .bind(tenant_id)
    .fetch_all(&mut *connection)
    .await?;
    let mut groups = rows
        .into_iter()
        .map(|row| row.get::<Uuid, _>("group_id"))
        .collect::<BTreeSet<_>>();
    groups.insert(tenant_id);
    for group_id in groups {
        enqueue_dirty(&mut *connection, tenant_id, group_id).await?;
    }
    Ok(())
}
