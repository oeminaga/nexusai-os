//! Service supervisor: stall detection, restart hooks, quarantine and
//! escalation (rewritten 2026-09-29, FAULT workstream).
//!
//! What it can and cannot see (review [core-kernel-v01],
//! [audit-logging-observability-10], [reliability-resilience-04/v03],
//! APPX platform-boot-time-power-v04):
//!   * It runs INSIDE core 0's cooperative loop, so it cannot detect a hung
//!     core 0 — that is the hardware watchdog's job (`drivers::wdt`, petted by
//!     `kernel::fault` only while the main loop makes progress).  When the
//!     loop itself was blocked (a foreground Python script, a long CLI
//!     command) `tick()` sees a BLACKOUT and rebases every heartbeat instead
//!     of blaming services it could not observe.
//!   * Heartbeats come from the code that did the work — never from the
//!     supervisor (the old `task_supervisor` self-heartbeated `OtaManager` and
//!     Telemetry, so neither could ever be seen stalled).
//!   * "Restart" means calling a registered `RestartHook`.  A service with no
//!     hook is never "restarted" by relabelling it (the old Faulted ->
//!     Starting flip): it goes to Quarantined, and a CRITICAL service in
//!     Quarantined escalates — main.rs `task_supervisor` turns that into
//!     `kernel::fault::safe_reset_with(SupervisorEscalation)`.
//!   * Secondaries report per-core liveness through `core_heartbeat()`, never
//!     through the `CoreScheduler` id core 0 uses (review
//!     reliability-resilience-v03; only reachable with smp-secondary-tasks).
//!
//! Pure atomics, no `crate::` imports: host-mounted by `tests/kernel_unit_tests.rs`.

use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ServiceId {
    CoreScheduler = 0,
    NpuRuntime = 1,
    Telemetry = 2,
    OtaManager = 3,
    LlmRuntime = 4,
    AgentControl = 5,
    /// `task_service_io`: net, DHCP, sshd, gRPC, HTTPS/FHIR, MLLP, DICOM, 11073.
    ServiceIo = 6,
    /// `task_console_io`: UART + USB/virtio console input.
    ConsoleIo = 7,
}

pub const SERVICE_COUNT: usize = 8;
pub const ALL_SERVICES: [ServiceId; SERVICE_COUNT] = [
    ServiceId::CoreScheduler,
    ServiceId::NpuRuntime,
    ServiceId::Telemetry,
    ServiceId::OtaManager,
    ServiceId::LlmRuntime,
    ServiceId::AgentControl,
    ServiceId::ServiceIo,
    ServiceId::ConsoleIo,
];

impl ServiceId {
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn bit(self) -> u32 {
        1u32 << (self as u32)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CoreScheduler => "core-scheduler",
            Self::NpuRuntime => "npu-runtime",
            Self::Telemetry => "telemetry",
            Self::OtaManager => "ota-manager",
            Self::LlmRuntime => "llm-runtime",
            Self::AgentControl => "agent-control",
            Self::ServiceIo => "service-io",
            Self::ConsoleIo => "console-io",
        }
    }
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ServiceState {
    Stopped = 0,
    Starting = 1,
    Running = 2,
    Faulted = 3,
    Quarantined = 4,
}

impl ServiceState {
    fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::Starting,
            2 => Self::Running,
            3 => Self::Faulted,
            4 => Self::Quarantined,
            _ => Self::Stopped,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Faulted => "faulted",
            Self::Quarantined => "quarantined",
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct ServicePolicy {
    /// 0 = not stall-monitored (event-driven service).
    pub stall_secs: u64,
    pub backoff_ms: u64,
    pub max_restarts: u32,
    /// Quarantine of a critical service escalates to a system reset.
    pub critical: bool,
}

/// Indexed by `ServiceId`.  Every non-zero stall budget exceeds `BLACKOUT_SECS`
/// (host test `supervisor_policy_stall_budgets_exceed_blackout`).
pub const POLICY: [ServicePolicy; SERVICE_COUNT] = [
    // CoreScheduler: pulsed every main-loop dispatch + the 4 Hz heartbeat
    // task.  No hook: core 0 cannot restart itself.
    ServicePolicy {
        stall_secs: 30,
        backoff_ms: 1_000,
        max_restarts: 0,
        critical: true,
    },
    // NpuRuntime: 1 Hz task.
    ServicePolicy {
        stall_secs: 20,
        backoff_ms: 5_000,
        max_restarts: 3,
        critical: false,
    },
    // Telemetry: heartbeat after metrics::record_snapshot (4 Hz).
    ServicePolicy {
        stall_secs: 20,
        backoff_ms: 1_000,
        max_restarts: 4,
        critical: false,
    },
    // OtaManager: boot-time restore/confirm only; state, never stall-checked.
    ServicePolicy {
        stall_secs: 0,
        backoff_ms: 2_000,
        max_restarts: 2,
        critical: false,
    },
    // LlmRuntime: inference legally takes 12-15 s.
    ServicePolicy {
        stall_secs: 120,
        backoff_ms: 3_000,
        max_restarts: 3,
        critical: false,
    },
    // AgentControl: 1 Hz task.
    ServicePolicy {
        stall_secs: 20,
        backoff_ms: 3_000,
        max_restarts: 3,
        critical: false,
    },
    // ServiceIo: 20 Hz; every listener lives here.  Critical.
    ServicePolicy {
        stall_secs: 10,
        backoff_ms: 1_000,
        max_restarts: 0,
        critical: true,
    },
    // ConsoleIo: 500 Hz; the local operator's only access.  Critical.
    ServicePolicy {
        stall_secs: 10,
        backoff_ms: 1_000,
        max_restarts: 0,
        critical: true,
    },
];

/// A supervisor tick later than this after the previous one means core 0's
/// loop was blocked: rebase instead of blaming services.
pub const BLACKOUT_SECS: u64 = 5;
/// Secondary-core scheduler silence that marks the core stalled.
pub const CORE_STALL_SECS: u64 = 30;
pub const MAX_CORES: usize = 8;

/// Re-initialise the service; `true` = it started (it must still heartbeat
/// to reach Running).
pub type RestartHook = fn(u64) -> bool;

#[derive(Debug, Default)]
pub struct SupervisorSummary {
    pub running: u32,
    pub faulted: u32,
    pub restarted: u32,
    pub quarantined: u32,
    pub escalation: bool,
    pub stalls_detected: u32,
    pub restart_mask: u32,
    pub newly_quarantined_mask: u32,
    pub escalation_mask: u32,
    pub blackout_ticks: u64,
    pub stalled_core_mask: u32,
}

// 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
#[allow(clippy::declare_interior_mutable_const)]
const STOPPED: AtomicU8 = AtomicU8::new(ServiceState::Stopped as u8);
// 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
#[allow(clippy::declare_interior_mutable_const)]
const ZERO_U64: AtomicU64 = AtomicU64::new(0);
// 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
#[allow(clippy::declare_interior_mutable_const)]
const ZERO_U32: AtomicU32 = AtomicU32::new(0);
// 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
#[allow(clippy::declare_interior_mutable_const)]
const FALSE: AtomicBool = AtomicBool::new(false);
// 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
#[allow(clippy::declare_interior_mutable_const)]
const NO_HOOK: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

static SERVICE_STATE: [AtomicU8; SERVICE_COUNT] = [STOPPED; SERVICE_COUNT];
static LAST_HEARTBEAT_TICKS: [AtomicU64; SERVICE_COUNT] = [ZERO_U64; SERVICE_COUNT];
static LAST_START_TICKS: [AtomicU64; SERVICE_COUNT] = [ZERO_U64; SERVICE_COUNT];
static RESTART_COUNT: [AtomicU32; SERVICE_COUNT] = [ZERO_U32; SERVICE_COUNT];
static STALL_EXEMPT: [AtomicBool; SERVICE_COUNT] = [FALSE; SERVICE_COUNT];
static HOOKS: [AtomicPtr<()>; SERVICE_COUNT] = [NO_HOOK; SERVICE_COUNT];
static LAST_TICK_TICKS: AtomicU64 = AtomicU64::new(0);
static CORE_LAST_HEARTBEAT: [AtomicU64; MAX_CORES] = [ZERO_U64; MAX_CORES];
static CORE_EXPECTED_MASK: AtomicU32 = AtomicU32::new(0);

pub fn init(now_ticks: u64) {
    for i in 0..SERVICE_COUNT {
        SERVICE_STATE[i].store(ServiceState::Stopped as u8, Ordering::Release);
        LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
        LAST_START_TICKS[i].store(0, Ordering::Release);
        RESTART_COUNT[i].store(0, Ordering::Release);
        STALL_EXEMPT[i].store(false, Ordering::Release);
        HOOKS[i].store(core::ptr::null_mut(), Ordering::Release);
    }
    for item in CORE_LAST_HEARTBEAT.iter().take(MAX_CORES) {
        (*item).store(now_ticks, Ordering::Release);
    }
    CORE_EXPECTED_MASK.store(0, Ordering::Release);
    LAST_TICK_TICKS.store(0, Ordering::Release);
}

/// Every service -> Starting; each reaches Running on its first heartbeat.
pub fn start_boot_services(now_ticks: u64) {
    for service in ALL_SERVICES {
        let i = service.index();
        SERVICE_STATE[i].store(ServiceState::Starting as u8, Ordering::Release);
        LAST_START_TICKS[i].store(now_ticks, Ordering::Release);
        LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
    }
}

/// Call from the code that did the work, AFTER the work.
pub fn heartbeat(service: ServiceId, now_ticks: u64) {
    let i = service.index();
    LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
    let _ = SERVICE_STATE[i].compare_exchange(
        ServiceState::Starting as u8,
        ServiceState::Running as u8,
        Ordering::AcqRel,
        Ordering::Relaxed,
    );
}

pub fn report_fault(service: ServiceId) {
    SERVICE_STATE[service.index()].store(ServiceState::Faulted as u8, Ordering::Release);
}

pub fn set_state(service: ServiceId, state: ServiceState) {
    SERVICE_STATE[service.index()].store(state as u8, Ordering::Release);
}

pub fn state(service: ServiceId) -> ServiceState {
    ServiceState::from_raw(SERVICE_STATE[service.index()].load(Ordering::Acquire))
}

pub fn restart_count(service: ServiceId) -> u32 {
    RESTART_COUNT[service.index()].load(Ordering::Acquire)
}

pub fn register_restart_hook(service: ServiceId, hook: RestartHook) {
    HOOKS[service.index()].store(hook as *mut (), Ordering::Release);
}

pub fn restart_hook(service: ServiceId) -> Option<RestartHook> {
    let p = HOOKS[service.index()].load(Ordering::Acquire);
    if p.is_null() {
        None
    } else {
        // SAFETY: the only non-null values ever stored are `RestartHook`
        // function pointers cast by register_restart_hook; fn pointers and
        // data pointers have the same size on every target we build.
        Some(unsafe { core::mem::transmute::<*mut (), RestartHook>(p) })
    }
}

/// A service that is deliberately idle (gated while Python/GUI owns the
/// machine) says so here instead of going silent.
pub fn set_stall_exempt(service: ServiceId, exempt: bool) {
    STALL_EXEMPT[service.index()].store(exempt, Ordering::Release);
}

pub fn stall_exempt(service: ServiceId) -> bool {
    STALL_EXEMPT[service.index()].load(Ordering::Acquire)
}

pub fn expect_core_heartbeat(core: usize, now_ticks: u64) {
    if core < MAX_CORES {
        CORE_LAST_HEARTBEAT[core].store(now_ticks, Ordering::Release);
        CORE_EXPECTED_MASK.fetch_or(1u32 << core, Ordering::AcqRel);
    }
}

pub fn core_heartbeat(core: usize, now_ticks: u64) {
    if core < MAX_CORES {
        CORE_LAST_HEARTBEAT[core].store(now_ticks, Ordering::Release);
    }
}

/// Test hook only (review core-kernel-v05: never compiled into shipped
/// images; `fault inject escalate` uses it under `fault-injection`).
#[cfg(any(test, feature = "fault-injection"))]
pub fn inject_fault(service: ServiceId, now_ticks: u64) -> bool {
    let i = service.index();
    match state(service) {
        ServiceState::Running | ServiceState::Starting => {
            LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
            LAST_START_TICKS[i].store(now_ticks, Ordering::Release);
            SERVICE_STATE[i].store(ServiceState::Faulted as u8, Ordering::Release);
            true
        }
        _ => false,
    }
}

pub fn tick(now_ticks: u64, freq_hz: u64) -> SupervisorSummary {
    let mut s = SupervisorSummary::default();
    let prev_tick = LAST_TICK_TICKS.swap(now_ticks, Ordering::AcqRel);
    if freq_hz > 0 && prev_tick != 0 {
        let gap = now_ticks.saturating_sub(prev_tick);
        if gap >= BLACKOUT_SECS.saturating_mul(freq_hz) {
            s.blackout_ticks = gap;
            for item in LAST_HEARTBEAT_TICKS.iter().take(SERVICE_COUNT) {
                (*item).store(now_ticks, Ordering::Release);
            }
            for item in CORE_LAST_HEARTBEAT.iter().take(MAX_CORES) {
                (*item).store(now_ticks, Ordering::Release);
            }
        }
    }

    for service in ALL_SERVICES {
        let i = service.index();
        let policy = POLICY[i];
        match ServiceState::from_raw(SERVICE_STATE[i].load(Ordering::Acquire)) {
            ServiceState::Running => {
                if STALL_EXEMPT[i].load(Ordering::Acquire) {
                    LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
                    s.running += 1;
                    continue;
                }
                if policy.stall_secs > 0 && freq_hz > 0 {
                    let last = LAST_HEARTBEAT_TICKS[i].load(Ordering::Acquire);
                    if now_ticks.saturating_sub(last) >= policy.stall_secs.saturating_mul(freq_hz) {
                        SERVICE_STATE[i].store(ServiceState::Faulted as u8, Ordering::Release);
                        LAST_START_TICKS[i].store(now_ticks, Ordering::Release);
                        s.stalls_detected += 1;
                        s.faulted += 1;
                        continue;
                    }
                }
                s.running += 1;
            }
            ServiceState::Faulted => {
                let restarts = RESTART_COUNT[i].load(Ordering::Acquire);
                if restart_hook(service).is_some() && restarts < policy.max_restarts {
                    let backoff = policy.backoff_ms.saturating_mul(freq_hz) / 1000;
                    let since =
                        now_ticks.saturating_sub(LAST_START_TICKS[i].load(Ordering::Acquire));
                    if since >= backoff {
                        SERVICE_STATE[i].store(ServiceState::Starting as u8, Ordering::Release);
                        LAST_START_TICKS[i].store(now_ticks, Ordering::Release);
                        LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
                        RESTART_COUNT[i].fetch_add(1, Ordering::AcqRel);
                        s.restarted += 1;
                        s.restart_mask |= service.bit();
                    } else {
                        s.faulted += 1;
                    }
                } else {
                    SERVICE_STATE[i].store(ServiceState::Quarantined as u8, Ordering::Release);
                    s.quarantined += 1;
                    s.newly_quarantined_mask |= service.bit();
                    if policy.critical {
                        s.escalation = true;
                        s.escalation_mask |= service.bit();
                    }
                }
            }
            ServiceState::Quarantined => {
                s.quarantined += 1;
                if policy.critical {
                    s.escalation = true;
                    s.escalation_mask |= service.bit();
                }
            }
            ServiceState::Starting | ServiceState::Stopped => {}
        }
    }

    if freq_hz > 0 {
        let expected = CORE_EXPECTED_MASK.load(Ordering::Acquire);
        for (c, item) in CORE_LAST_HEARTBEAT.iter().enumerate().take(MAX_CORES) {
            if expected & (1u32 << c) != 0 {
                let last = (*item).load(Ordering::Acquire);
                if now_ticks.saturating_sub(last) >= CORE_STALL_SECS.saturating_mul(freq_hz) {
                    s.stalled_core_mask |= 1u32 << c;
                }
            }
        }
    }
    s
}
