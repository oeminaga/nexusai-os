// src/kernel/ota_health.rs — pure OTA probation health-gate evaluator
// (OTA-5a)
//
// RFC 0002 Phase 4 / design-and-contracts.md §D3 (2026-09-29, gap-ota-real
// media): replacing "we reached kmain" as the signal for confirming an OTA
// candidate boot-successful. This module defines what the health criteria
// MEAN and how they are evaluated into a confirm/reject verdict; it does
// not read, poll, or report any real signal — that glue (wiring
// `fs::storage_backend()`, `supervisor::state`, `sshd::init()`, the
// medical listeners, FAULT's watchdog query, etc. into `Criterion` bits)
// is `ota_probation.rs` (OTA-5b), and the per-build required-mask
// composition is `ota_required_mask.rs`. Like
// `ota_boot_reconcile.rs` and `block_dev.rs`, this is deliberately a pure,
// dependency-light, host-testable module: no `crate::` imports, no
// allocation, no I/O, no panics, all time values passed in explicitly as
// monotonic milliseconds (never read here).
#![allow(dead_code)]

/// A bitmask of boot/runtime health criteria a probationary boot must
/// satisfy before OTA-5b will auto-confirm it. Plain bit constants + a
/// thin wrapper, following the taxonomy this codebase already uses for
/// small fixed sets of flags (no `bitflags` dependency pulled in just for
/// nine bits).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub struct Criterion(u16);

impl Criterion {
    pub const FS_PERSISTENT: Criterion = Criterion(1 << 0);
    pub const OTA_STATE_PERSISTED: Criterion = Criterion(1 << 1);
    pub const SUPERVISOR_CLEAN: Criterion = Criterion(1 << 2);
    pub const WATCHDOG_ARMED: Criterion = Criterion(1 << 3);
    pub const SERVICE_PUMP_LIVE: Criterion = Criterion(1 << 4);
    pub const SSHD_LISTENING: Criterion = Criterion(1 << 5);
    pub const NET_DRIVER_UP: Criterion = Criterion(1 << 6);
    pub const MEDICAL_LISTENERS_BOUND: Criterion = Criterion(1 << 7);
    pub const AUDIT_PERSIST_READY: Criterion = Criterion(1 << 8);

    #[must_use]
    pub const fn empty() -> Self {
        Criterion(0)
    }

    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    #[must_use]
    pub const fn union(self, other: Criterion) -> Criterion {
        Criterion(self.0 | other.0)
    }

    /// Sets `other`'s bits in `self`.
    #[must_use]
    pub const fn set(self, other: Criterion) -> Criterion {
        self.union(other)
    }

    /// Clears `other`'s bits from `self`.
    #[must_use]
    pub const fn clear(self, other: Criterion) -> Criterion {
        Criterion(self.0 & !other.0)
    }

    /// True iff every bit set in `other` is also set in `self`.
    #[must_use]
    pub const fn contains(self, other: Criterion) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True iff `self` and `other` share at least one set bit.
    #[must_use]
    pub const fn intersects(self, other: Criterion) -> bool {
        (self.0 & other.0) != 0
    }
}

impl core::ops::BitOr for Criterion {
    type Output = Criterion;
    fn bitor(self, rhs: Criterion) -> Criterion {
        self.union(rhs)
    }
}

impl core::ops::BitAnd for Criterion {
    type Output = Criterion;
    fn bitand(self, rhs: Criterion) -> Criterion {
        Criterion(self.0 & rhs.0)
    }
}

impl core::ops::Not for Criterion {
    type Output = Criterion;
    fn not(self) -> Criterion {
        Criterion(!self.0)
    }
}

/// The criteria every probationary boot can satisfy regardless of how the
/// image was built or provisioned: the filesystem and the OTA state blob
/// are persistent, no supervised service is faulted, the service pump is
/// alive, and audit persistence is ready. These are the only bits that are
/// unconditionally required.
///
/// C1 (final whole-branch review, 2026-10-10): the capability-backed bits
/// (`WATCHDOG_ARMED`, `NET_DRIVER_UP`, `SSHD_LISTENING`,
/// `MEDICAL_LISTENERS_BOUND`) used to be required unconditionally via
/// [`REQUIRED_MASK_BASE`]. `fault::watchdog_armed()` is false on every build
/// without `hw-watchdog` (all four Orange Pi 5B image targets and plain
/// QEMU), `NET_DRIVER_UP` is false on RK3588 builds without
/// `net-gmac-rk3588`, and `SSHD_LISTENING` is false whenever the SSH key
/// policy gates the listener. So on a default build no probation could ever
/// confirm: every one timed out at the deadline and rolled back a healthy
/// image. `ota_required_mask.rs` now adds each capability-backed bit only
/// when the capability is compiled in and expected to be live.
pub const REQUIRED_MASK_ALWAYS: Criterion = Criterion(
    Criterion::FS_PERSISTENT.0
        | Criterion::OTA_STATE_PERSISTED.0
        | Criterion::SUPERVISOR_CLEAN.0
        | Criterion::SERVICE_PUMP_LIVE.0
        | Criterion::AUDIT_PERSIST_READY.0,
);

/// Every criterion except `MEDICAL_LISTENERS_BOUND`: the largest
/// non-medical mask, for a build where the watchdog, a NIC driver and an
/// SSH listener are all compiled in and expected to come up. It is NOT the
/// live required mask. `ota_required_mask::required_mask` composes that
/// from [`REQUIRED_MASK_ALWAYS`] plus only the capability-backed bits the
/// build and the SSH key policy actually provide (see that constant's C1
/// note). This module stays `core`-only and has no `#[cfg(feature = ...)]`
/// of its own. The evaluator tests use this constant as a representative
/// full mask.
pub const REQUIRED_MASK_BASE: Criterion = Criterion(
    Criterion::FS_PERSISTENT.0
        | Criterion::OTA_STATE_PERSISTED.0
        | Criterion::SUPERVISOR_CLEAN.0
        | Criterion::WATCHDOG_ARMED.0
        | Criterion::SERVICE_PUMP_LIVE.0
        | Criterion::SSHD_LISTENING.0
        | Criterion::NET_DRIVER_UP.0
        | Criterion::AUDIT_PERSIST_READY.0,
);

/// State the caller (OTA-5b) builds when probation starts and updates via
/// `report()` as criteria are observed. All timestamps are monotonic
/// milliseconds, supplied by the caller — this module never reads a
/// clock.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct HealthState {
    /// Bits observed present at least once since probation started (and
    /// not since observed to have dropped — see `report()`).
    pub reported: Criterion,
    /// The mask this boot profile needs, as composed by
    /// `ota_required_mask::required_mask`: `REQUIRED_MASK_ALWAYS` plus the
    /// capability-backed bits this build and its SSH key policy provide.
    pub required: Criterion,
    /// Monotonic ms when probation began.
    pub probation_start_ms: u64,
    /// Monotonic ms when `reported` first contained all of `required`,
    /// continuously since. Reset to `None` whenever a previously-reported
    /// required bit is observed to drop (e.g. a mid-probation supervisor
    /// fault clearing `SUPERVISOR_CLEAN`), which restarts the stability
    /// clock — `health_fault_restarts_window`.
    pub stable_since_ms: Option<u64>,
    /// When true, `evaluate()` never returns `Confirm` regardless of
    /// criteria — an operator must confirm/reject explicitly via a CLI
    /// verb OTA-5b adds. That verb is not this module's concern.
    pub operator_mode: bool,
}

impl HealthState {
    #[must_use]
    pub const fn new(required: Criterion, probation_start_ms: u64, operator_mode: bool) -> Self {
        HealthState {
            reported: Criterion::empty(),
            required,
            probation_start_ms,
            stable_since_ms: None,
            operator_mode,
        }
    }
}

/// The result of evaluating a `HealthState` at a point in time.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pending,
    Confirm,
    Reject(RejectReason),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum RejectReason {
    /// The probation deadline passed without `required` being fully and
    /// continuously reported for `stable_window_ms`. `missing` is the
    /// subset of `required` never observed present (bits of `required`
    /// currently absent from `reported`) at the moment of rejection.
    DeadlineExceeded { missing: Criterion },
    /// `operator_mode` was set and the deadline passed with no explicit
    /// operator confirm/reject.
    OperatorMode,
}

/// Pure state-transition: the caller invokes this each time it observes a
/// criterion go present or absent. `now_ms` is the monotonic time of the
/// observation.
///
/// - `present == true`: ORs the bit into `reported`; if `reported` now
///   contains all of `required` and `stable_since_ms` is `None`, sets
///   `stable_since_ms = Some(now_ms)` (the stability clock starts).
/// - `present == false`: AND-NOTs the bit out of `reported`; if this means
///   `reported` no longer contains all of `required`, resets
///   `stable_since_ms` to `None` (the stability clock restarts the next
///   time `required` becomes fully satisfied again).
#[must_use]
pub fn report(
    mut state: HealthState,
    criterion: Criterion,
    present: bool,
    now_ms: u64,
) -> HealthState {
    if present {
        state.reported = state.reported.set(criterion);
        if state.reported.contains(state.required) && state.stable_since_ms.is_none() {
            state.stable_since_ms = Some(now_ms);
        }
    } else {
        state.reported = state.reported.clear(criterion);
        if !state.reported.contains(state.required) {
            state.stable_since_ms = None;
        }
    }
    state
}

/// Pure evaluation of a `HealthState` at `now_ms`, against the stability
/// window and the probation deadline.
///
/// - `operator_mode`: never `Confirm`. `Pending` until `now_ms -
///   probation_start_ms >= deadline_ms`, then `Reject(OperatorMode)`.
/// - Otherwise: `Confirm` once `reported` has contained all of `required`
///   continuously for at least `stable_window_ms` (i.e. `stable_since_ms`
///   is set and `now_ms - stable_since_ms >= stable_window_ms`).
/// - Otherwise: `Reject(DeadlineExceeded { missing })` once `now_ms -
///   probation_start_ms >= deadline_ms`, where `missing = required &
///   !reported`.
/// - Otherwise: `Pending`.
///
/// All subtraction uses `saturating_sub` so an out-of-order or
/// before-the-epoch `now_ms` (e.g. `now_ms < probation_start_ms`) cannot
/// panic or wrap; it simply reads as "no time has elapsed yet".
#[must_use]
pub fn evaluate(
    state: &HealthState,
    now_ms: u64,
    stable_window_ms: u64,
    deadline_ms: u64,
) -> Verdict {
    let elapsed_ms = now_ms.saturating_sub(state.probation_start_ms);
    let deadline_passed = elapsed_ms >= deadline_ms;

    if state.operator_mode {
        return if deadline_passed {
            Verdict::Reject(RejectReason::OperatorMode)
        } else {
            Verdict::Pending
        };
    }

    if let Some(stable_since) = state.stable_since_ms {
        let stable_elapsed_ms = now_ms.saturating_sub(stable_since);
        if stable_elapsed_ms >= stable_window_ms {
            return Verdict::Confirm;
        }
    }

    if deadline_passed {
        let missing = state.required & !state.reported;
        return Verdict::Reject(RejectReason::DeadlineExceeded { missing });
    }

    Verdict::Pending
}

/// One `ota/probation` audit record's event (I4, final whole-branch review,
/// 2026-10-10). Before this, the records carried ad-hoc `data_hash` values
/// that collided. A confirm logged `1`, and a deadline reject whose only
/// missing criterion was `FS_PERSISTENT` (bit 0) also logged `1`. Operator
/// rejects (`0xDEAD_BEEF`) and operator-mode timeouts (`0xFFFF_FFFF`) used
/// two unrelated sentinels. The chain could not say what happened.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ProbationAuditEvent {
    /// `ota_probation::start()`: the health gate began for this candidate.
    Started {
        slot: u8,
        version: u32,
        tries_left: u8,
    },
    /// Confirm landed. The record's `user_id` says who: the operator's id
    /// for `ota confirm`, `u32::MAX` for the automatic health gate.
    Confirmed,
    /// `ota_doorbell::confirm_pending_boot()` did not confirm. `reason`: 1 =
    /// `Rejected`, 2 = `PersistFailed`. Probation stays active.
    ConfirmFailed { reason: u8 },
    /// The deadline passed with `missing` required criteria absent.
    /// `bcb` is the abandon write's `BcbUpdateOutcome::audit_nibble()`.
    RejectedDeadline { missing: Criterion, bcb: u8 },
    /// Operator mode: the deadline passed with no operator decision.
    RejectedOperatorTimeout { bcb: u8 },
    /// `ota reject` at the console.
    RejectedByOperator { bcb: u8 },
}

impl ProbationAuditEvent {
    /// `data_hash` layout (u32, append-only; never renumber a tag):
    ///
    /// | bits  | field                                                   |
    /// |-------|---------------------------------------------------------|
    /// | 31:28 | tag: 1 Started, 2 Confirmed, 3 ConfirmFailed,           |
    /// |       | 4 RejectedDeadline, 5 RejectedOperatorTimeout,          |
    /// |       | 6 RejectedByOperator                                    |
    /// | 27:24 | rejects: BCB abandon outcome nibble; 0 otherwise        |
    /// | 23:20 | Started: slot; ConfirmFailed: reason; 0 otherwise       |
    /// | 19:16 | Started: tries_left; 0 otherwise                        |
    /// | 15:0  | Started: version low 16 bits; RejectedDeadline: the     |
    /// |       | missing criteria bits; 0 otherwise                      |
    #[must_use]
    pub const fn audit_code(self) -> u32 {
        let (tag, bcb, hi, mid, low): (u32, u8, u8, u8, u32) = match self {
            ProbationAuditEvent::Started {
                slot,
                version,
                tries_left,
            } => (1, 0, slot, tries_left, version),
            ProbationAuditEvent::Confirmed => (2, 0, 0, 0, 0),
            ProbationAuditEvent::ConfirmFailed { reason } => (3, 0, reason, 0, 0),
            ProbationAuditEvent::RejectedDeadline { missing, bcb } => {
                (4, bcb, 0, 0, missing.bits() as u32)
            }
            ProbationAuditEvent::RejectedOperatorTimeout { bcb } => (5, bcb, 0, 0, 0),
            ProbationAuditEvent::RejectedByOperator { bcb } => (6, bcb, 0, 0, 0),
        };
        (tag << 28)
            | (((bcb & 0xF) as u32) << 24)
            | (((hi & 0xF) as u32) << 20)
            | (((mid & 0xF) as u32) << 16)
            | (low & 0xFFFF)
    }
}
