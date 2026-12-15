//! SP1 asymmetric-MP (AMP) role decision for secondary cores.
//!
//! SP1 invariant: a secondary core may run ONLY the lock-free `llm_workers`
//! mailbox, the lock-free demo-stream worker (core 1; seqlock-published,
//! zero-heap — ungated 2026-10-28, see the call-site comment in
//! `kmain_secondary`), or idle in `wfe`. The boot-video-autoplay /
//! cooperative-scheduler (service / agent) roles are single-core-only and
//! are compiled out unless the `smp-secondary-tasks` feature is enabled (SP2
//! re-enables them once per-core interpreter state + scheduler-queue locking
//! land). This module isolates the pure decision so it is host-testable;
//! `kmain_secondary` consumes it.
//!
//! Crate-free / no MMIO: safe to mount in host tests via `#[path]`.

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum SecondaryRole {
    /// Work the lock-free parallel-matvec mailbox (already SMP-safe).
    LlmWorker,
    /// Park in `wfe`; touch no shared kernel state.
    Park,
}

/// Decide what a released secondary core does.
///
/// With `smp_tasks_enabled == false` (SP1 default) the gated role flags
/// (`is_boot_video_core` / `is_service_core` / `is_agent_core`) are ignored
/// entirely — the only choice is mailbox-vs-park, enforcing the SP1 invariant
/// by construction. The gated roles are reserved for SP2 and are not yet
/// represented in the returned enum; this function never selects them.
// 2026-10-29 (IEC 62304 §5.5.2): the SP1-gated role flags are documented
// above; a params struct would churn the PSCI bring-up call sites for no
// safety gain.
#[allow(clippy::fn_params_excessive_bools)]
pub fn secondary_role(
    smp_tasks_enabled: bool,
    is_boot_video_core: bool,
    is_service_core: bool,
    is_agent_core: bool,
    llm_assigned: bool,
) -> SecondaryRole {
    // SP1: gated roles are not selectable. They exist behind the feature for
    // SP2; until then, the lock-free mailbox is the only work a secondary may
    // do. The parameters are accepted now so the call site (and SP2) need no
    // signature change when the gated roles return.
    let _ = (
        smp_tasks_enabled,
        is_boot_video_core,
        is_service_core,
        is_agent_core,
    );
    if llm_assigned {
        SecondaryRole::LlmWorker
    } else {
        SecondaryRole::Park
    }
}

/// Secondary bring-up outcome, compared at boot after the release barrier
/// (review platform-boot-time-power-17: a core that PSCI accepted but that
/// never reached Rust used to go unnoticed).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct SmpHealth {
    /// PSCI `CPU_ON` calls that returned success.
    pub started: u32,
    /// Secondaries that reached `kmain_secondary` after MMU-on.
    pub entered: u32,
    pub workers_expected: u32,
    pub workers_online: u32,
}

impl SmpHealth {
    pub fn degraded(&self) -> bool {
        self.entered < self.started || self.workers_online < self.workers_expected
    }
}
