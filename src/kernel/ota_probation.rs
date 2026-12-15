//! OTA-5b — health-gated confirm glue: the I/O layer around the pure
//! `ota_health.rs` evaluator (OTA-5a).
//!
//! `ota_health.rs` defines WHAT the criteria mean and HOW a `HealthState`
//! evaluates to `Pending`/`Confirm`/`Reject`; this module is the only place
//! that reads real kernel signals into `Criterion` bits, holds the mutable
//! probation state across boot, and drives the confirm/reject side effects
//! (BCB write, `/ota/state.bin` persist, audit, reset). It replaced OTA-4b's
//! interim unconditional auto-confirm of a `Probation` boot in `main.rs`.
//!
//! Design decisions. The design is §D3 of
//! `docs/superpowers/plans/2026-09-29-gap-ota-real-media.md`, and the
//! required-mask policy is `ota_required_mask.rs`'s module doc.
//!
//! - `operator_mode` is read from a signed `/etc/nexusai/ota.conf`
//!   (`KeyRole::ConfigVerify`, 0xD607 — the general device-policy-config
//!   role `signed_conf.rs` already documents as distinct from
//!   `PinManifestVerify`). No file present, an unparsable body, or any
//!   `SignedConfError` (missing signature, unprovisioned key, revoked key,
//!   rollback) all fall back to `operator_mode = false` (auto-confirm) —
//!   "ship works out of the box" without an operator having to provision a
//!   signed conf before the FIRST OTA cycle can ever complete.
//! - `AuditPersistReady` is treated as always-present. No cheap "the audit
//!   subsystem itself is up and persisting" accessor exists yet
//!   (`audit.rs` exposes `verify_chain`/`persist_dropped_count`, which
//!   answer "is the chain NOT corrupt" / "how many records were dropped",
//!   not "is persistence armed" — standing up that signal is a different
//!   workstream's job, not OTA-5b's). Documented simplification, per the
//!   OTA-5b brief's explicit allowance.
//! - Reject mechanism, verbatim from D3: BCB `abandon()` (`tries_remaining`
//!   = 0), then flush, then persist `/ota/state.bin`, then audit, then
//!   `fault::safe_reset(ResetReason::OtaRollback)`. The abandon goes
//!   through `ota_doorbell::abandon_pending_bcb`, the same guarded,
//!   flushing `ota_bcb_io` path the confirm and stage writes use (I2,
//!   final whole-branch review, 2026-10-10). It is refused when the OTA
//!   window overlaps the mounted EFS2 region, and it writes nothing when
//!   both copies are unreadable. The kernel's own `OtaStage` deliberately
//!   stays `PendingBoot`. The NEXT boot's `ota_boot_reconcile::reconcile()`
//!   sees kernel = `PendingBoot` while the skeleton's `choose()` has cleared
//!   the abandoned pending slot. It produces `BootVerdict::RolledBack`,
//!   which drives `ota::trigger_rollback()` on that boot. Confirming flips
//!   kernel state, so its persist must land before the BCB write (the
//!   atomic-switch contract in `ota.rs`'s header). Rejecting does not touch
//!   kernel state at all, only the BCB. A crash between the two writes
//!   therefore has nothing new to lose, and D3's BCB-first order is used
//!   as written.
//! - Audit (I4, same review): every record's `data_hash` is
//!   `ota_health::ProbationAuditEvent::audit_code()`. Automatic records
//!   are attributed to `u32::MAX` (kernel-initiated, the `prompts.rs`
//!   convention). `ota confirm` / `ota reject` records carry the invoking
//!   CLI session's principal (`cli::CliState::audit_principal`: 0 on the
//!   local root console, the peer-pinned SSH user id on an SSH session).

use core::sync::atomic::{AtomicBool, Ordering};

use spin::Mutex;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::ota_health::{
    self, Criterion, HealthState, ProbationAuditEvent, RejectReason, Verdict,
};
use crate::kernel::security::KeyRole;
use crate::kernel::{fault, fault_policy, fs, ota, ota_doorbell, signed_conf, svc};

/// `user_id` for records the kernel itself initiates (health-gate confirm,
/// deadline reject, probation start), the `prompts.rs` convention.
const KERNEL_PRINCIPAL: u32 = u32::MAX;

const AUDIT_RESOURCE: &str = "ota/probation";
const OTA_CONF_PATH: &str = "/etc/nexusai/ota.conf";
const OTA_STATE_PATH: &str = "/ota/state.bin";

/// Defaults per D3 (120 s stable window / 600 s probation deadline),
/// overridable at build time via `NEXUSAI_OTA_PROBATION_{STABLE,DEADLINE}_S`
/// (`build.rs` passthrough, seconds -> ms here).
const DEFAULT_STABLE_WINDOW_MS: u64 = 120_000;
const DEFAULT_DEADLINE_MS: u64 = 600_000;

fn stable_window_ms() -> u64 {
    option_env!("NEXUSAI_OTA_PROBATION_STABLE_S")
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(DEFAULT_STABLE_WINDOW_MS, |s| s.saturating_mul(1000))
}

fn deadline_ms() -> u64 {
    option_env!("NEXUSAI_OTA_PROBATION_DEADLINE_S")
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(DEFAULT_DEADLINE_MS, |s| s.saturating_mul(1000))
}

/// `None` until `start()` runs this boot; `Some(_)` for the rest of the
/// boot (even once a terminal verdict is reached — `probation_active()` is
/// the gate other code reads, not this `Option` itself, which stays
/// `Some` so `tick()`/CLI status reads keep working after Confirm/Reject
/// for diagnostics).
static STATE: Mutex<Option<HealthState>> = Mutex::new(None);
/// True from `start()` until a terminal verdict (`Confirm`/`Reject`) is
/// reached. Read by `ota_doorbell::deliver`/`fetch_and_deliver` (refuse to
/// stage a new candidate mid-probation) and, in the future, by AGENT/
/// CONSOLE to refuse risky verbs — not this task's callers to wire.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// `ota-test-hooks` only: forces the next `report()` for the named
/// criterion to observe `present=false` regardless of the real signal,
/// and a flag `tick()` checks to halt right after a persist (simulating a
/// power cut for QEMU scenarios without waiting on wall-clock minutes).
#[cfg(feature = "ota-test-hooks")]
static FORCE_ABSENT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
#[cfg(feature = "ota-test-hooks")]
static STOP_AFTER_PERSIST: AtomicBool = AtomicBool::new(false);

/// Composes the required mask for this boot profile from
/// `ota_health::REQUIRED_MASK_ALWAYS` plus only the capability-backed bits
/// this build (and, for sshd, the SSH key policy) can actually satisfy —
/// see `ota_required_mask.rs`'s module doc (C1, final whole-branch review,
/// 2026-10-10).
//
// Moved to `ota_required_mask.rs` (review, 2026-10-10): kept pure (zero
// `crate::` imports, like `ota_health.rs`) so the feature-cfg composition
// is directly host-testable under different Cargo feature combinations
// without dragging in this module's `fs`/`supervisor`/`svc`/`sshd`/
// `block_dev` dependencies, which cannot compile for the host target.
use crate::kernel::ota_required_mask::required_mask;

/// Reads `operator_mode` from a signed `/etc/nexusai/ota.conf`. The body
/// format is a single ASCII line: `operator_mode=true` or
/// `operator_mode=false` (whitespace-trimmed, case-insensitive). Any
/// failure to load/verify/parse defaults to `false` (auto-confirm) — see
/// the module doc comment for why that default, not fail-closed, is
/// correct here.
fn read_operator_mode() -> bool {
    let Ok(body) = signed_conf::load_verified(OTA_CONF_PATH, KeyRole::ConfigVerify) else {
        return false;
    };
    let Ok(text) = core::str::from_utf8(&body) else {
        return false;
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line
            .strip_prefix("operator_mode=")
            .or_else(|| line.strip_prefix("operator_mode ="))
        {
            let value = value.trim().to_ascii_lowercase();
            return value == "true" || value == "1" || value == "yes" || value == "on";
        }
    }
    false
}

/// Called once, from `main.rs`, when boot reconciliation produces
/// `BootVerdict::Probation { slot, version, tries_left }`. `slot`/
/// `version`/`tries_left` are accepted for the caller's logging/audit
/// convenience and are not otherwise consumed here — this module tracks
/// health against the REQUIRED criteria mask, not the BCB tries counter
/// (that remains the skeleton/BCB's job, per `ota.rs`'s header comment).
pub fn start(slot: u8, version: u32, tries_left: u8) {
    let now_ms = crate::kernel::wallclock::monotonic_ms();
    let operator_mode = read_operator_mode();
    // `ssh::transport_policy_ready()` is the same predicate `sshd::init()`
    // (later in boot) uses to open or gate port 22, and the policy is
    // loaded from the FS well before this point (`main.rs`,
    // `ssh::load_policy_from_fs`) — so it predicts whether
    // `SSHD_LISTENING` can ever be reported present this boot (C1).
    let sshd_listener_expected = crate::kernel::ssh::transport_policy_ready();
    let state = HealthState::new(required_mask(sshd_listener_expected), now_ms, operator_mode);
    *STATE.lock() = Some(state);
    ACTIVE.store(true, Ordering::Release);
    // FIX (review, 2026-10-10): `main.rs` reports `FS_PERSISTENT` right
    // after FS-backend selection, which runs well BEFORE `start()` is
    // called (backend selection happens early in the boot sequence;
    // `start()` only runs once `BootVerdict::Probation` is reconciled,
    // over a thousand lines later). `report()` is a no-op while `STATE` is
    // `None`, so that early call was silently lost, and FS_PERSISTENT —
    // part of `REQUIRED_MASK_BASE` — could never be satisfied, making
    // `Verdict::Confirm` unreachable for the rest of the boot. By the time
    // `start()` runs, FS-backend selection has already completed, so just
    // ask `fs::storage_backend()` directly here instead of relying on a
    // report that predates this state's existence.
    //
    // Tightened (final whole-branch review, 2026-10-10, minor finding): D3
    // says `FsPersistent` means the backend is neither `Ram` nor
    // `PersistentStub` — the stub accepts writes it never makes durable —
    // and a backend query that itself fails is not evidence of
    // persistence either. The old `!matches!(.., Ok(Ram))` counted both
    // as persistent (in practice masked: a stub-backed boot cannot hold
    // the `PendingBoot` that leads here, so it reconciles to
    // `PendingUnknownToKernel` first).
    let fs_persistent = matches!(
        fs::storage_backend(),
        Ok(kind) if !matches!(
            kind,
            crate::kernel::fs::StorageBackendKind::Ram
                | crate::kernel::fs::StorageBackendKind::PersistentStub
        )
    );
    report(Criterion::FS_PERSISTENT, fs_persistent);
    audit(
        KERNEL_PRINCIPAL,
        AuditResult::Success,
        ProbationAuditEvent::Started {
            slot,
            version,
            tries_left,
        },
    );
}

/// True once `start()` has run this boot and a terminal verdict
/// (`Confirm`/`Reject`) has not yet been reached. Contract read by
/// `ota_doorbell::deliver`/`fetch_and_deliver` (refuse a new OTA cycle
/// mid-probation) and future AGENT/CONSOLE call sites.
pub fn probation_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Thin wrapper: reads the current monotonic time, applies
/// `ota_health::report`, and stores the result. No-op when probation
/// isn't active (nothing to update).
pub fn report(criterion: Criterion, present: bool) {
    #[cfg(feature = "ota-test-hooks")]
    let present = if FORCE_ABSENT.load(Ordering::Relaxed) & criterion.bits() != 0 {
        false
    } else {
        present
    };
    let now_ms = crate::kernel::wallclock::monotonic_ms();
    let mut guard = STATE.lock();
    if let Some(state) = guard.as_mut() {
        *state = ota_health::report(*state, criterion, present, now_ms);
    }
}

/// `ota-test-hooks` only: force `criterion` to report `present=false` on
/// every subsequent `report()` call, regardless of the real signal — lets
/// a QEMU scenario simulate a specific fault without faking the whole
/// boot path.
#[cfg(feature = "ota-test-hooks")]
pub fn test_force_fail(criterion: Criterion) {
    FORCE_ABSENT.fetch_or(criterion.bits(), Ordering::Relaxed);
    // Immediately reflect the forced failure in the live state, matching
    // what the next tick would observe, so the CLI test verb's effect is
    // visible without waiting for the next tick.
    report(criterion, false);
}

/// `ota-test-hooks` only: halt the probation flow right after the next
/// successful persist (confirm or reject), before the BCB write — a
/// power-cut rehearsal hook for QEMU scenarios. A no-op if probation isn't
/// active.
#[cfg(feature = "ota-test-hooks")]
pub fn test_stop_after_persist() {
    STOP_AFTER_PERSIST.store(true, Ordering::Relaxed);
}

/// `ota-test-hooks` only: stub for a future QEMU scenario exercising a
/// corrupted candidate slot under probation. The real behavior (refusing
/// or rolling back a slot whose image fails a post-stage integrity check)
/// is OTA-8/OTA-15 scope, not this task's — this verb exists so the CLI
/// surface is in place now; it currently only logs.
#[cfg(feature = "ota-test-hooks")]
pub fn test_corrupt_slot() {
    // TODO(OTA-8/OTA-15): wire an actual slot-corruption rehearsal once
    // the board-rehearsal harness (OTA-15) exists to drive it.
}

/// Any service currently `Faulted`/`Quarantined` — the `SupervisorClean`
/// criterion is the ABSENCE of that, re-checked every tick rather than
/// reported once at boot (a mid-probation fault must retract the
/// criterion, restarting the stability clock per `ota_health::report`'s
/// documented fault-restarts-window behavior).
fn supervisor_clean() -> bool {
    use crate::kernel::supervisor::{self, ServiceState};
    for service in supervisor::ALL_SERVICES {
        match supervisor::state(service) {
            ServiceState::Faulted | ServiceState::Quarantined => return false,
            _ => {}
        }
    }
    true
}

/// `ServicePumpLive`: the service pump has stamped a timestamp within the
/// last 5 seconds. 5s is generous relative to the pump's own expected
/// cadence (sub-second under normal load) while tolerating a single
/// missed scheduler slot under heavy contention without flapping the
/// criterion.
const SERVICE_PUMP_LIVE_WINDOW_MS: u64 = 5_000;

fn service_pump_live(now_ms: u64) -> bool {
    let last = svc::last_pump_ms();
    last != 0 && now_ms.saturating_sub(last) <= SERVICE_PUMP_LIVE_WINDOW_MS
}

/// Periodic scheduler task body (`TaskFn` shape). Registered ungated, next
/// to `task_supervisor`, at roughly a 1 Hz period. Re-checks the criteria
/// that can only be known continuously (`SupervisorClean`,
/// `ServicePumpLive`, `WatchdogArmed`), evaluates the verdict, drives
/// confirm/reject, and issues the `OtaManager` heartbeat every tick —
/// replacing the old one-shot boot heartbeat in `main.rs`.
pub fn tick(context: &mut crate::kernel::scheduler::TaskContext) {
    let now_ticks = context.now_ticks;
    crate::kernel::supervisor::heartbeat(
        crate::kernel::supervisor::ServiceId::OtaManager,
        now_ticks,
    );
    if !probation_active() {
        return;
    }
    let now_ms = crate::kernel::wallclock::monotonic_ms();
    report(Criterion::SUPERVISOR_CLEAN, supervisor_clean());
    report(Criterion::SERVICE_PUMP_LIVE, service_pump_live(now_ms));
    report(Criterion::WATCHDOG_ARMED, fault::watchdog_armed());
    // AuditPersistReady: documented simplification (module doc comment) —
    // always present; no cheap "audit persistence armed" accessor exists
    // yet.
    report(Criterion::AUDIT_PERSIST_READY, true);

    let verdict = {
        let guard = STATE.lock();
        match guard.as_ref() {
            Some(state) => ota_health::evaluate(state, now_ms, stable_window_ms(), deadline_ms()),
            None => return,
        }
    };

    match verdict {
        Verdict::Pending => {}
        Verdict::Confirm => do_confirm(KERNEL_PRINCIPAL),
        Verdict::Reject(reason) => do_reject(reason),
    }
}

/// OTA-13: hook point for a future persisted-format migration's *write*
/// side. Currently a no-op — there is no v4 state blob, no `NXOTAPL2`
/// artifact payload, and no BCB/handoff version beyond what
/// `boot/rk3588-skeleton/src/bootctl.rs` and
/// `boot/rk3588-skeleton/src/measurement.rs` already read/write (see
/// `docs/architecture/persisted-formats.md` for the full registry).
///
/// Why this exists and why it is called ONLY from `do_confirm()` (i.e.
/// only after `ota_health`'s gate has already produced `Verdict::Confirm`,
/// never speculatively while probation is still `Pending`): a candidate on
/// probation must keep every persisted format it touches readable by the
/// slot it might still roll back to (D8,
/// `docs/superpowers/plans/2026-09-29-gap-ota-real-media.md`).
/// If a format upgrade step ran during probation — before the health gate
/// confirms the candidate is actually staying — and the candidate then got
/// rolled back, the OLD kernel it rolled back to could be left looking at
/// a format it predates and cannot parse. Running any upgrade step only
/// here, after confirmation is final and rollback is no longer possible,
/// closes that hole.
///
/// When a registry entry's `format_version` next bumps, its migration step
/// (the part of the bump that is a *write*, not just a reader accepting
/// N-1) belongs here. As of OTA-13 none of the following need one yet —
/// this list exists so the next person to bump one of them finds this
/// function instead of reinventing the hook:
/// - OTA state blob v3 -> v4 (`src/kernel/ota.rs`,
///   `export_persistent_state`/`import_persistent_state`,
///   `/ota/state.bin`) — the only entry in the registry with a hard
///   equality check and no reader-side N-1 path today.
/// - OTA signed-artifact payload `NXOTAPL1` -> `NXOTAPL2`
///   (`src/kernel/ota_artifact.rs`) — not yet implemented anywhere in this
///   tree; planned in the design doc only.
/// - BCB v2 -> a future v3 (`boot/rk3588-skeleton/src/bootctl.rs`) and the
///   measured-boot handoff v2 -> a future v3
///   (`boot/rk3588-skeleton/src/measurement.rs`) — both already have a
///   real N-1 reader; a future bump of either would still want its write
///   side (if any on-kernel-side rewrite is needed) gated here the same
///   way.
/// - EFS2 on-disk format v5 -> v6 (`src/kernel/fs.rs`, R1, 2026-11-26) —
///   the FIRST real user of this hook.  A probation boot keeps a v5 volume
///   v5 (`fs::V6MigrationGate`, decided before the mount from the BCB);
///   here the slot is final, so the deferral is lifted and an audit row
///   says the volume migrates at the next boot.  The migration is NOT run
///   online: it rewrites every log slot and is only power-cut tested as the
///   mount step, before any other writer exists — the next boot's mount
///   runs exactly that path.
pub fn on_confirmed() {
    if crate::kernel::fs::note_running_image_confirmed() {
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id: 0,
            action: AuditAction::ConfigChange,
            resource: "fs/on_disk_format_migration_at_next_boot:slot_confirmed",
            result: AuditResult::Success,
            data_hash: 5u32 << 24 | 6u32 << 16,
            prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
        });
    }
}

/// efs2 gate review M-1 (2026-11-27): the confirm did not reach the BCB.  A
/// deferred v5 volume stays deferred; one Failure row says why (ids and
/// counts only).
fn on_confirmed_bcb_not_written() {
    if crate::kernel::fs::migration_deferral().is_some() {
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id: 0,
            action: AuditAction::ConfigChange,
            resource: "fs/on_disk_format_migration_still_deferred:bcb_confirm_not_written",
            result: AuditResult::Failure,
            data_hash: 5u32 << 24,
            prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
        });
    }
}

/// `principal` is the audit `user_id`: `KERNEL_PRINCIPAL` for the health
/// gate's own confirm, the CLI session's principal for `ota confirm`.
fn do_confirm(principal: u32) {
    match ota_doorbell::confirm_pending_boot() {
        ota_doorbell::ConfirmOutcome::Confirmed => {
            ACTIVE.store(false, Ordering::Release);
            on_confirmed();
            audit(
                principal,
                AuditResult::Success,
                ProbationAuditEvent::Confirmed,
            );
        }
        ota_doorbell::ConfirmOutcome::ConfirmedBcbNotWritten => {
            // efs2 gate review M-1 (2026-11-27): the kernel's own state is
            // confirmed, but the BCB still shows probation — the first stage
            // may still fall back, and the next boot's migration gate
            // defers.  So the EFS2 deferral is NOT lifted (no "migrates at
            // the next boot" row, a format this boot stays v5); the failure
            // is audited instead.
            ACTIVE.store(false, Ordering::Release);
            on_confirmed_bcb_not_written();
            audit(
                principal,
                AuditResult::Success,
                ProbationAuditEvent::Confirmed,
            );
        }
        ota_doorbell::ConfirmOutcome::NotPending => {
            // Nothing pending (e.g. a previous tick already confirmed, or
            // the stage was flipped by another path) — treat as done.
            ACTIVE.store(false, Ordering::Release);
        }
        outcome @ (ota_doorbell::ConfirmOutcome::Rejected
        | ota_doorbell::ConfirmOutcome::PersistFailed) => {
            // Confirm itself failed at the `ota::confirm_boot_success`/
            // persist layer — surface as a supervisor fault and leave
            // probation active so the next tick retries (deadline still
            // governs how long that can go on).
            crate::kernel::supervisor::report_fault(
                crate::kernel::supervisor::ServiceId::OtaManager,
            );
            let reason = if outcome == ota_doorbell::ConfirmOutcome::Rejected {
                1
            } else {
                2
            };
            audit(
                principal,
                AuditResult::Failure,
                ProbationAuditEvent::ConfirmFailed { reason },
            );
        }
    }
}

/// Manual confirm path for `ota confirm` (operator-mode console verb).
/// Shares `do_confirm`'s side effects; refuses when probation isn't
/// active. `principal` is the invoking CLI session's audit principal (I4).
pub fn force_confirm(principal: u32) -> Result<(), &'static str> {
    if !probation_active() {
        return Err("ota confirm: no probation in progress");
    }
    do_confirm(principal);
    Ok(())
}

/// Which reject path fired; the audit event is built from this plus the
/// BCB abandon outcome, which is only known after the write.
#[derive(Copy, Clone)]
enum RejectKind {
    Deadline { missing: Criterion },
    OperatorTimeout,
    Operator,
}

/// Automatic `Reject(reason)` path from `tick()`. See `reject_and_reset`.
fn do_reject(reason: RejectReason) {
    let kind = match reason {
        RejectReason::DeadlineExceeded { missing } => RejectKind::Deadline { missing },
        RejectReason::OperatorMode => RejectKind::OperatorTimeout,
    };
    reject_and_reset(kind, KERNEL_PRINCIPAL);
}

/// Manual reject entry point for the `ota reject` CLI verb. `principal`
/// is the invoking CLI session's audit principal (I4). Never returns
/// `Ok` — a reject resets the board.
pub fn force_reject(principal: u32) -> Result<(), &'static str> {
    if !probation_active() {
        return Err("ota reject: no probation in progress");
    }
    reject_and_reset(RejectKind::Operator, principal);
}

/// D3 reject, in D3's order: BCB `abandon()` → flush → persist
/// `/ota/state.bin` → flush → audit → `safe_reset(OtaRollback)`.
fn reject_and_reset(kind: RejectKind, principal: u32) -> ! {
    // The authoritative signal the skeleton's `choose()` sees next boot.
    // `abandon_pending_bcb` writes durably (stale copy + `flush()`) and
    // refuses on an EFS2 overlap / unreadable pair (I2). Any non-`Written`
    // outcome still proceeds to the reset: the BCB then keeps its
    // remaining tries, the skeleton re-runs probation, and the bounded
    // tries counter still ends in a rollback — the outcome is in the audit
    // record below either way.
    let bcb = ota_doorbell::abandon_pending_bcb().audit_nibble();
    // Unlike confirm's persist-before-BCB ordering, this persist does not
    // change `OtaStage` (it stays `PendingBoot` by design, so the next
    // boot's reconcile sees the BCB/kernel mismatch and derives
    // `RolledBack` itself) — it exists only to ensure the on-disk blob
    // matches current RAM state defensively, so there is no
    // atomic-switch-contract ordering hazard in writing it after the BCB.
    let blob = ota::export_persistent_state();
    let _ = fs::create_dir_path("/ota");
    let _ = fs::upsert_file_path(OTA_STATE_PATH, &blob);
    // That persist went through EFS2 on the same boot medium; drain it
    // before the reset (I2 — `flush()` previously had no production
    // caller on this path). This matters on the 5B: `safe_reset`'s
    // `blk_dwmmc::try_prepare_for_reboot` power-cycles a 1.8 V card back
    // to 3.3 V (vmmc off 150 ms) without first waiting out the card's
    // busy/programming state, so an undrained write could be cut.
    let _ = ota_doorbell::flush_boot_medium();
    let event = match kind {
        RejectKind::Deadline { missing } => ProbationAuditEvent::RejectedDeadline { missing, bcb },
        RejectKind::OperatorTimeout => ProbationAuditEvent::RejectedOperatorTimeout { bcb },
        RejectKind::Operator => ProbationAuditEvent::RejectedByOperator { bcb },
    };
    #[cfg(feature = "ota-test-hooks")]
    if STOP_AFTER_PERSIST.swap(false, Ordering::Relaxed) {
        // Rehearsal hook: stop here, before the reset, to let a QEMU
        // scenario inspect post-persist/pre-reset state.
        audit(principal, AuditResult::Success, event);
        ACTIVE.store(false, Ordering::Release);
        loop {
            crate::arch::aarch64::wait_for_event();
        }
    }
    audit(principal, AuditResult::Success, event);
    ACTIVE.store(false, Ordering::Release);
    fault::safe_reset(fault_policy::ResetReason::OtaRollback);
}

fn audit(principal: u32, result: AuditResult, event: ProbationAuditEvent) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: principal,
        action: AuditAction::ConfigChange,
        resource: AUDIT_RESOURCE,
        result,
        data_hash: event.audit_code(),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

/// CLI status line data for `ota probation`. Returns `None` if probation
/// has never started this boot.
pub struct ProbationStatus {
    pub required: Criterion,
    pub reported: Criterion,
    pub operator_mode: bool,
    pub elapsed_ms: u64,
    pub active: bool,
}

pub fn status() -> Option<ProbationStatus> {
    let now_ms = crate::kernel::wallclock::monotonic_ms();
    let guard = STATE.lock();
    guard.as_ref().map(|state| ProbationStatus {
        required: state.required,
        reported: state.reported,
        operator_mode: state.operator_mode,
        elapsed_ms: now_ms.saturating_sub(state.probation_start_ms),
        active: probation_active(),
    })
}

/// Human-readable criterion names, in bit order, for the CLI status
/// printer.
pub fn criterion_names() -> [(&'static str, Criterion); 9] {
    [
        ("fs_persistent", Criterion::FS_PERSISTENT),
        ("ota_state_persisted", Criterion::OTA_STATE_PERSISTED),
        ("supervisor_clean", Criterion::SUPERVISOR_CLEAN),
        ("watchdog_armed", Criterion::WATCHDOG_ARMED),
        ("service_pump_live", Criterion::SERVICE_PUMP_LIVE),
        ("sshd_listening", Criterion::SSHD_LISTENING),
        ("net_driver_up", Criterion::NET_DRIVER_UP),
        (
            "medical_listeners_bound",
            Criterion::MEDICAL_LISTENERS_BOUND,
        ),
        ("audit_persist_ready", Criterion::AUDIT_PERSIST_READY),
    ]
}
