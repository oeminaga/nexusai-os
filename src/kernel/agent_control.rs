use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::str;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use sha2::{Digest, Sha256};

use crate::kernel::{
    audit, cli, firewall, fs, llm_engine, llm_remote, llm_runtime, logging, screensaver,
    sshd_throttle::{Guessing, LoginGuard},
};

pub const DEFAULT_REGISTERED_AGENTS: u32 = 5;
pub const DEFAULT_PLANNING_BUDGET_MS: u32 = 40;
pub const CONFIG_DIR: &str = "/etc/agentic";
pub const CONFIG_PATH: &str = "/etc/agentic/agent.conf";
pub const INTEGRITY_BASELINE_PATH: &str = "/etc/agentic/integrity.baseline";
pub const ACTION_JOURNAL_PATH: &str = "/var/log/agent-actions.log";

const CONFIG_READ_MAX: usize = 256;
const RECENT_EVENT_BATCH_MAX: usize = 16;
const MAX_RECENT_EVENTS_PER_TICK: u64 = 128;
const PRESSURE_DECAY_STEP: u32 = 1;
const AUTH_PRESSURE_THRESHOLD: u32 = 3;
const SECURITY_PRESSURE_THRESHOLD: u32 = 4;
const DEFAULT_AGENT_ENABLED: bool = true;
// 2026-12-17: any RK3588 board image that carries the models (5B full, and
// now the 5 Plus full image too), not only the 5B - the two cards share one
// model layout and should start the agent the same way.
const FORCE_BOOT_ACTIVE: bool = cfg!(all(feature = "soc-rk3588", feature = "board-local-llm"));
const AVOID_INLINE_TICK_ON_CONSOLE_CORE: bool = cfg!(all(
    feature = "soc-rk3588",
    feature = "board-local-llm",
    feature = "single_core"
));
const DEFAULT_DROP_RULE_PRIORITY: u16 = 1;
const AGENT_DEFAULT_DROP_COMMENT: &[u8] = b"agent-default-drop";
const PLANNER_RECENT_EVENT_MAX: usize = 4;
const PLANNER_OUTPUT_MAX: usize = 96;
const PLANNER_MIN_TOKENS: usize = 4;
const PLANNER_MAX_TOKENS: usize = 12;
const WORKFLOW_SCAN_MAX_DEPTH: usize = 2;
const WORKFLOW_SCAN_MAX_ENTRIES: usize = 24;
const WORKFLOW_SCAN_MAX_FILE_BYTES: usize = 256;
// Full threat scan performs integrity-baseline hashing over monitored trees.
// On images with large model artifacts this can block core 0 for minutes and
// stall UART responsiveness. Keep threat scan available for manual/on-demand
// runs, but disable periodic automatic execution in the foreground scheduler.
const AUTO_THREAT_SCAN_ENABLED: bool = false;
const INTEGRITY_ROOTS: [&str; 2] = ["/etc", "/models"];
const INTEGRITY_SCAN_MAX_DEPTH: usize = 4;
const INTEGRITY_SCAN_MAX_ENTRIES: usize = 64;
const INTEGRITY_READ_CHUNK_BYTES: usize = 512;
const INTERACTION_DEFER_SECS: u64 = 10;
const MANUAL_ASYNC_DEFER_SECS: u64 = 5;
/// Minimum seconds between consecutive LLM-driven remediation calls.
/// LLM inference blocks the cooperative kernel thread; rate-limiting prevents
/// it from dominating core 0 when security/auth pressure is continuously high.
const REMEDIATE_MIN_INTERVAL_SECS: u64 = 30;
// Automatic remediation invokes llm_engine::infer() from the foreground
// agent tick, which can block core 0 and stall UART responsiveness.
// Keep remediation enabled, but run the LLM planner on the dedicated agent
// worker core and only apply decisions on core 0.
const AUTO_REMEDIATION_ENABLED: bool = true;

const FEATURE_AVAILABLE: bool = cfg!(feature = "agent-control");

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AutonomyMode {
    Off = 0,
    Advisory = 1,
    Staged = 2,
    Full = 3,
}

impl AutonomyMode {
    fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::Advisory,
            2 => Self::Staged,
            3 => Self::Full,
            _ => Self::Off,
        }
    }
}

const DEFAULT_AUTONOMY_MODE: AutonomyMode = AutonomyMode::Staged;

/// Autonomy mode as the world model's `agent.autonomy` symbol (2026-12-02).
/// A plain atomic read: unlike `status()` it refreshes nothing.
pub fn current_autonomy_label() -> &'static str {
    autonomy_label(AutonomyMode::from_raw(
        AUTONOMY_MODE.load(Ordering::Acquire),
    ))
}

/// The agent's own lockdown rules are in force (world model fact
/// `firewall.lockdown`).  Plain atomic reads, nothing refreshed.
pub fn lockdown_active() -> bool {
    ssh_block_active() || DEFAULT_DROP_ACTIVE.load(Ordering::Acquire)
}

/// SSH is closed by the agent, for an address or for everyone.
fn ssh_block_active() -> bool {
    SSH_LOCKDOWN_ACTIVE.load(Ordering::Acquire) || SSH_ADDRESS_BLOCKED.load(Ordering::Acquire)
}

/// The agent service is on (world model fact `agent.enabled`).
pub fn is_enabled() -> bool {
    FEATURE_AVAILABLE && INITIALIZED.load(Ordering::Acquire) && ENABLED.load(Ordering::Acquire)
}

/// A background job is queued or running, so a workflow step would be
/// refused as `Busy` (world model fact `agent.worker`).
pub fn worker_busy() -> bool {
    matches!(
        BackgroundJobState::from_raw(BACKGROUND_JOB_STATE.load(Ordering::Acquire)),
        BackgroundJobState::Queued | BackgroundJobState::Running
    )
}

/// THE writer of `AUTONOMY_MODE` (security review 2026-11-27): every store
/// goes through `persistence_policy::clamp_autonomy_level`, so while
/// persistence is OFF no path raises autonomy above Advisory.  `value` is
/// the raw mode byte.
fn store_autonomy(value: u8) {
    let level = crate::kernel::persistence_policy::clamp_autonomy_level(value, fs::persist_state());
    AUTONOMY_MODE.store(level, Ordering::Release);
}

#[derive(Copy, Clone)]
pub struct AgentControlStatus {
    pub available: bool,
    pub initialized: bool,
    pub enabled: bool,
    pub autonomy_mode: AutonomyMode,
    pub registered_agents: u32,
    pub planning_budget_ms: u32,
    pub queued_actions: u32,
    pub executed_actions: u64,
    pub denied_actions: u64,
    pub journal_ready: bool,
    pub service_loops: u64,
    pub idle_loops: u64,
    pub last_tick: u64,
    pub observed_log_events: u64,
    pub ssh_lockdown_active: bool,
    pub default_drop_active: bool,
    pub last_policy_tick: u64,
    pub llm_planner_ready: bool,
    pub llm_planner_decisions: u64,
    pub llm_planner_fallbacks: u64,
    pub last_llm_plan_tick: u64,
    pub workflow_runs: u64,
    pub threat_scan_findings: u32,
    pub last_log_review_tick: u64,
    pub last_firewall_audit_tick: u64,
    pub last_threat_scan_tick: u64,
    pub last_error_triage_tick: u64,
    pub integrity_baseline_ready: bool,
    pub integrity_entries: u32,
    pub integrity_mismatches: u32,
    pub last_integrity_refresh_tick: u64,
    pub llm_reload_remediations: u64,
    pub last_remediation_tick: u64,
    pub background_job_kind: BackgroundJobKind,
    pub background_job_state: BackgroundJobState,
    pub background_job_queued_tick: u64,
    pub background_job_started_tick: u64,
    pub background_job_finished_tick: u64,
    pub tool_registry_ready: bool,
    pub tool_count: u32,
    pub tool_invocations: u64,
    pub tool_invocations_succeeded: u64,
    pub tool_invocations_denied: u64,
    pub last_time_sync_tick: u64,
    pub time_sync_count: u64,
    pub time_sync_succeeded: u64,
    pub last_weather_update_tick: u64,
    pub weather_update_count: u64,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum AgentSignal {
    None,
    AuthPressure,
    AuthRecovery,
    SecurityPressure,
    SecurityRecovery,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum PlannerDecision {
    QueueSshLockdown,
    ApplySshLockdown,
    QueueDefaultDrop,
    ApplyDefaultDrop,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum WorkflowKind {
    LogReview,
    FirewallAudit,
    ThreatScan,
    ErrorTriage,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum BackgroundJobKind {
    None = 0,
    WorkflowLog = 1,
    WorkflowFirewall = 2,
    WorkflowScan = 3,
    WorkflowTriage = 4,
    WorkflowAll = 5,
    BaselineRefresh = 6,
    TimeSync = 7,
    WeatherCache = 8,
    MedicalDevice = 9,
}

impl BackgroundJobKind {
    fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::WorkflowLog,
            2 => Self::WorkflowFirewall,
            3 => Self::WorkflowScan,
            4 => Self::WorkflowTriage,
            5 => Self::WorkflowAll,
            6 => Self::BaselineRefresh,
            7 => Self::TimeSync,
            8 => Self::WeatherCache,
            9 => Self::MedicalDevice,
            _ => Self::None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::WorkflowLog => "log",
            Self::WorkflowFirewall => "firewall",
            Self::WorkflowScan => "scan",
            Self::WorkflowTriage => "triage",
            Self::WorkflowAll => "all",
            Self::BaselineRefresh => "baseline-refresh",
            Self::TimeSync => "time-sync",
            Self::WeatherCache => "weather-cache",
            Self::MedicalDevice => "medical-device",
        }
    }

    fn action_label(self) -> &'static str {
        match self {
            Self::BaselineRefresh => "agent-baseline-refresh",
            Self::TimeSync => "agent-time-sync",
            Self::WeatherCache => "agent-weather-cache",
            Self::MedicalDevice => "agent-medical-device",
            Self::None
            | Self::WorkflowLog
            | Self::WorkflowFirewall
            | Self::WorkflowScan
            | Self::WorkflowTriage
            | Self::WorkflowAll => "agent-workflow-run",
        }
    }
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum BackgroundJobState {
    Idle = 0,
    Queued = 1,
    Running = 2,
    Succeeded = 3,
    Failed = 4,
}

impl BackgroundJobState {
    fn from_raw(value: u8) -> Self {
        match value {
            1 => Self::Queued,
            2 => Self::Running,
            3 => Self::Succeeded,
            4 => Self::Failed,
            _ => Self::Idle,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum BackgroundJobQueueResult {
    Queued,
    Busy,
    Rejected,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum SolutionDecision {
    Observe,
    AuditCredentials,
    InspectFirewall,
    ScanStorage,
    ReloadSelectedModel,
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static AUTONOMY_MODE: AtomicU8 = AtomicU8::new(AutonomyMode::Off as u8);
static PLANNING_BUDGET_MS: AtomicU32 = AtomicU32::new(DEFAULT_PLANNING_BUDGET_MS);
static QUEUED_ACTIONS: AtomicU32 = AtomicU32::new(0);
static EXECUTED_ACTIONS: AtomicU64 = AtomicU64::new(0);
static DENIED_ACTIONS: AtomicU64 = AtomicU64::new(0);
static SERVICE_LOOPS: AtomicU64 = AtomicU64::new(0);
static IDLE_LOOPS: AtomicU64 = AtomicU64::new(0);
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static JOURNAL_READY: AtomicBool = AtomicBool::new(false);
static OBSERVED_LOG_EVENTS: AtomicU64 = AtomicU64::new(0);
/// Refused logins of every service: what the triage and the log review see.
static AUTH_PRESSURE: AtomicU32 = AtomicU32::new(0);
static SECURITY_PRESSURE: AtomicU32 = AtomicU32::new(0);
/// When each of the agent's SSH blocks has had its time.
static SSH_BLOCK_CLOCKS: spin::Mutex<firewall::AgentSshBlockClocks> =
    spin::Mutex::new(firewall::AgentSshBlockClocks::new());
/// Wrong SSH logins by address: the only count that closes SSH.
static LOGIN_GUARD: spin::Mutex<LoginGuard> = spin::Mutex::new(LoginGuard::new());
static SSH_LOCKDOWN_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The same for single addresses.
static SSH_ADDRESS_BLOCKED: AtomicBool = AtomicBool::new(false);
static DEFAULT_DROP_ACTIVE: AtomicBool = AtomicBool::new(false);
static SSH_LOCKDOWN_PROPOSED: AtomicBool = AtomicBool::new(false);
static DEFAULT_DROP_PROPOSED: AtomicBool = AtomicBool::new(false);
static LAST_POLICY_TICK: AtomicU64 = AtomicU64::new(0);
static LLM_PLANNER_DECISIONS: AtomicU64 = AtomicU64::new(0);
static LLM_PLANNER_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static LAST_LLM_PLAN_TICK: AtomicU64 = AtomicU64::new(0);
static WORKFLOW_RUNS: AtomicU64 = AtomicU64::new(0);
static THREAT_SCAN_FINDINGS: AtomicU32 = AtomicU32::new(0);
static LAST_LOG_REVIEW_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_FIREWALL_AUDIT_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_THREAT_SCAN_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_ERROR_TRIAGE_TICK: AtomicU64 = AtomicU64::new(0);
static INTEGRITY_BASELINE_READY: AtomicBool = AtomicBool::new(false);
static INTEGRITY_ENTRY_COUNT: AtomicU32 = AtomicU32::new(0);
static INTEGRITY_MISMATCHES: AtomicU32 = AtomicU32::new(0);
static LAST_INTEGRITY_REFRESH_TICK: AtomicU64 = AtomicU64::new(0);
static LLM_RELOAD_REMEDIATIONS: AtomicU64 = AtomicU64::new(0);
static LAST_REMEDIATION_TICK: AtomicU64 = AtomicU64::new(0);
static BACKGROUND_JOB_KIND: AtomicU8 = AtomicU8::new(BackgroundJobKind::None as u8);
static BACKGROUND_JOB_STATE: AtomicU8 = AtomicU8::new(BackgroundJobState::Idle as u8);
static BACKGROUND_JOB_QUEUED_TICK: AtomicU64 = AtomicU64::new(0);
static BACKGROUND_JOB_STARTED_TICK: AtomicU64 = AtomicU64::new(0);
static BACKGROUND_JOB_FINISHED_TICK: AtomicU64 = AtomicU64::new(0);
/// Per-boot monotonic background-job sequence, surfaced as the task id in
/// the <task-notification> completion block (2026-08-28).
static BACKGROUND_JOB_SEQ: AtomicU64 = AtomicU64::new(0);
/// Seq of the currently queued/running job (captured at queue time).
static BACKGROUND_JOB_TASK_SEQ: AtomicU64 = AtomicU64::new(0);
/// When true, a dedicated agent worker core is running `poll_background_job()`
/// and core 0's `tick()` skips background job processing.
static AGENT_WORKER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Tool registry state tracking
static TOOL_REGISTRY_READY: AtomicBool = AtomicBool::new(false);
static TOOL_COUNT: AtomicU32 = AtomicU32::new(0);
static TOOL_INVOCATIONS: AtomicU64 = AtomicU64::new(0);
static TOOL_INVOCATIONS_SUCCEEDED: AtomicU64 = AtomicU64::new(0);
static TOOL_INVOCATIONS_DENIED: AtomicU64 = AtomicU64::new(0);

/// Time sync tracking (automatic NTP synchronization)
static LAST_TIME_SYNC_TICK: AtomicU64 = AtomicU64::new(0);
static TIME_SYNC_COUNT: AtomicU64 = AtomicU64::new(0);
static TIME_SYNC_SUCCEEDED: AtomicU64 = AtomicU64::new(0);

/// Weather cache tracking (periodic weather data refresh)
static LAST_WEATHER_UPDATE_TICK: AtomicU64 = AtomicU64::new(0);
static WEATHER_UPDATE_COUNT: AtomicU64 = AtomicU64::new(0);

const ASYNC_REMEDIATE_IDLE: u8 = 0;
const ASYNC_REMEDIATE_QUEUED: u8 = 1;
const ASYNC_REMEDIATE_RUNNING: u8 = 2;
const ASYNC_REMEDIATE_DONE: u8 = 3;

const ASYNC_RESULT_NONE: u8 = 0;
const ASYNC_RESULT_QUEUE_SSH: u8 = 1;
const ASYNC_RESULT_APPLY_SSH: u8 = 2;
const ASYNC_RESULT_QUEUE_DROP: u8 = 3;
const ASYNC_RESULT_APPLY_DROP: u8 = 4;
/// 2026-10-27: the worker's candidate predicates found NOTHING to put
/// before the LLM (pressures below threshold, or the guard already
/// active) — a no-work probe, not a failed decision.  Kept distinct from
/// `ASYNC_RESULT_NONE` (candidates existed, the LLM answered nothing
/// allowed) so `consume_async_remediation` can skip journaling the
/// `fallback worker-no-decision` rows that used to spam the action
/// journal — and its flash file — every `REMEDIATE_MIN_INTERVAL_SECS` on
/// an idle device.
const ASYNC_RESULT_NO_CANDIDATES: u8 = 5;

static ASYNC_REMEDIATE_STATE: AtomicU8 = AtomicU8::new(ASYNC_REMEDIATE_IDLE);
static ASYNC_REMEDIATE_RESULT: AtomicU8 = AtomicU8::new(ASYNC_RESULT_NONE);
static ASYNC_REMEDIATE_MODE: AtomicU8 = AtomicU8::new(AutonomyMode::Off as u8);
static ASYNC_REMEDIATE_AUTH_PRESSURE: AtomicU32 = AtomicU32::new(0);
static ASYNC_REMEDIATE_SECURITY_PRESSURE: AtomicU32 = AtomicU32::new(0);

/// Pending tick: Core 0 sets this so the agent worker (Core 3) runs `tick()`
/// instead of blocking Core 0's console/IO loop.
static AGENT_TICK_PENDING: AtomicBool = AtomicBool::new(false);

/// `tick()` may run on the core-3 agent worker while `tick_pressure_only()` runs
/// on core 0 inside a nested service pump; both drain logging's recent-event
/// ring and update the pressure atomics.  Mutual exclusion (2026-09-29, SVC /
/// agent-control-plane-v02).
static TICK_RUNNING: AtomicBool = AtomicBool::new(false);
static LAST_PRESSURE_TICK: AtomicU64 = AtomicU64::new(0);
static PRESSURE_ONLY_TICKS: AtomicU64 = AtomicU64::new(0);
static PRESSURE_ONLY_ACTIONS: AtomicU64 = AtomicU64::new(0);

struct TickRunningGuard;

impl TickRunningGuard {
    fn try_take() -> Option<Self> {
        TICK_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| TickRunningGuard)
    }
}

impl Drop for TickRunningGuard {
    fn drop(&mut self) {
        TICK_RUNNING.store(false, Ordering::Release);
    }
}
/// The `now_ticks` value to use for the pending tick.
static AGENT_TICK_NOW: AtomicU64 = AtomicU64::new(0);

/// True while the agent is mid-work that can reach the local models: a
/// control-plane tick is executing (on the worker core in SMP images) or a
/// background workflow job is running.  Console removal verbs (`llm
/// unload [all]`, `llm planner unload`, the `llm open` room-maker) consult
/// it so they warn instead of pulling a model out from under the agent
/// (2026-11-14).  Queued-but-not-started jobs do not count: they re-check
/// model availability when they start.
pub fn model_work_in_flight() -> bool {
    TICK_RUNNING.load(Ordering::Acquire)
        || matches!(background_job_state(), BackgroundJobState::Running)
}

/// Tell `agent_control` that a dedicated worker core is handling background jobs.
pub fn set_agent_worker_active(active: bool) {
    AGENT_WORKER_ACTIVE.store(active, Ordering::Release);
}

/// Called from Core 0's scheduler task instead of calling `tick()` directly.
/// Stores `now_ticks` and sets a flag so the dedicated agent worker (Core 3)
/// picks up and runs the full `tick()` on its own core, keeping Core 0 free for
/// console I/O.  If no agent worker is active, falls back to running `tick()`
/// inline so single-core builds are unaffected.
pub fn request_tick(now_ticks: u64) {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    if super::python::interpreter_busy() || super::python::foreground_gui_session_active() {
        return;
    }
    if AGENT_WORKER_ACTIVE.load(Ordering::Acquire) {
        // Hand off to Core 3: store the timestamp, raise the flag, wake the worker.
        AGENT_TICK_NOW.store(now_ticks, Ordering::Release);
        AGENT_TICK_PENDING.store(true, Ordering::Release);
        crate::arch::aarch64::signal_event();
    } else if AVOID_INLINE_TICK_ON_CONSOLE_CORE {
        // 2026-08-28: this used to be a no-op (update LAST_TICK only), which
        // made the whole agent loop DEAD on the single-core board image —
        // no workflows, no background jobs, no remediation, ever (board
        // evidence: zero loops/tick counters after minutes of uptime).
        // Running tick() inline is safe here: background jobs execute on
        // core 0 even in SMP builds (the worker is only a SEV relay), the
        // scheduled workflows are bounded scans, AUTO_THREAT_SCAN stays
        // off, and tick's user-activity defer protects typing.  The only
        // SMP-only piece is LLM remediation — queue_async_remediation is
        // gated on a live worker for that reason.
        tick(now_ticks);
    } else {
        // No dedicated worker — run inline (fallback for single-core / test builds).
        tick(now_ticks);
    }
}

/// Pause queued agent background work while a foreground GUI session is active.
/// This clears pending tick handoffs and queued/running background job state so
/// GUI event loops do not race with agent workflows on another core.
pub fn suspend_for_foreground_gui() {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    AGENT_TICK_PENDING.store(false, Ordering::Release);
    BACKGROUND_JOB_KIND.store(BackgroundJobKind::None as u8, Ordering::Release);
    BACKGROUND_JOB_STATE.store(BackgroundJobState::Idle as u8, Ordering::Release);
    BACKGROUND_JOB_QUEUED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_STARTED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_FINISHED_TICK.store(0, Ordering::Release);
    ASYNC_REMEDIATE_STATE.store(ASYNC_REMEDIATE_IDLE, Ordering::Release);
    ASYNC_REMEDIATE_RESULT.store(ASYNC_RESULT_NONE, Ordering::Release);
}

fn autonomy_label(mode: AutonomyMode) -> &'static str {
    match mode {
        AutonomyMode::Off => "off",
        AutonomyMode::Advisory => "advisory",
        AutonomyMode::Staged => "staged",
        AutonomyMode::Full => "full",
    }
}

fn parse_autonomy(value: &str) -> Option<AutonomyMode> {
    match value.trim() {
        "off" => Some(AutonomyMode::Off),
        "advisory" => Some(AutonomyMode::Advisory),
        "staged" => Some(AutonomyMode::Staged),
        "full" => Some(AutonomyMode::Full),
        _ => None,
    }
}

fn planner_token(decision: PlannerDecision) -> &'static str {
    match decision {
        PlannerDecision::QueueSshLockdown => "QUEUE_SSH",
        PlannerDecision::ApplySshLockdown => "APPLY_SSH",
        PlannerDecision::QueueDefaultDrop => "QUEUE_DROP",
        PlannerDecision::ApplyDefaultDrop => "APPLY_DROP",
    }
}

fn planner_reason(decision: PlannerDecision) -> &'static str {
    match decision {
        PlannerDecision::QueueSshLockdown => "llm-queue-ssh-lockdown",
        PlannerDecision::ApplySshLockdown => "llm-apply-ssh-lockdown",
        PlannerDecision::QueueDefaultDrop => "llm-queue-default-drop",
        PlannerDecision::ApplyDefaultDrop => "llm-apply-default-drop",
    }
}

fn decision_to_async_result(decision: PlannerDecision) -> u8 {
    match decision {
        PlannerDecision::QueueSshLockdown => ASYNC_RESULT_QUEUE_SSH,
        PlannerDecision::ApplySshLockdown => ASYNC_RESULT_APPLY_SSH,
        PlannerDecision::QueueDefaultDrop => ASYNC_RESULT_QUEUE_DROP,
        PlannerDecision::ApplyDefaultDrop => ASYNC_RESULT_APPLY_DROP,
    }
}

fn async_result_to_decision(value: u8) -> Option<PlannerDecision> {
    match value {
        ASYNC_RESULT_QUEUE_SSH => Some(PlannerDecision::QueueSshLockdown),
        ASYNC_RESULT_APPLY_SSH => Some(PlannerDecision::ApplySshLockdown),
        ASYNC_RESULT_QUEUE_DROP => Some(PlannerDecision::QueueDefaultDrop),
        ASYNC_RESULT_APPLY_DROP => Some(PlannerDecision::ApplyDefaultDrop),
        _ => None,
    }
}

fn workflow_label(kind: WorkflowKind) -> &'static str {
    match kind {
        WorkflowKind::LogReview => "agent-workflow-log-review",
        WorkflowKind::FirewallAudit => "agent-workflow-firewall-audit",
        WorkflowKind::ThreatScan => "agent-workflow-threat-scan",
        WorkflowKind::ErrorTriage => "agent-workflow-error-triage",
    }
}

fn solution_reason(decision: SolutionDecision) -> &'static str {
    match decision {
        SolutionDecision::Observe => "observe-steady-state",
        SolutionDecision::AuditCredentials => "audit-credentials-and-auth-rate",
        SolutionDecision::InspectFirewall => "inspect-firewall-policy-and-rule-state",
        SolutionDecision::ScanStorage => "scan-storage-for-suspicious-artifacts",
        SolutionDecision::ReloadSelectedModel => "reload-selected-llm-model",
    }
}

fn workflow_interval_ticks(kind: WorkflowKind) -> u64 {
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let seconds = match kind {
        WorkflowKind::LogReview => 15,
        WorkflowKind::FirewallAudit => 30,
        WorkflowKind::ThreatScan => 60,
        WorkflowKind::ErrorTriage => 20,
    };
    hz.saturating_mul(seconds)
}

fn workflow_due(last_tick: u64, now_ticks: u64, kind: WorkflowKind) -> bool {
    last_tick == 0 || now_ticks.saturating_sub(last_tick) >= workflow_interval_ticks(kind)
}

fn user_recently_active(now_ticks: u64) -> bool {
    let hz = crate::arch::aarch64::counter_frequency_hz();
    if hz == 0 {
        return false;
    }
    screensaver::recently_active(now_ticks, hz.saturating_mul(INTERACTION_DEFER_SECS))
}

fn seed_workflow_timestamps(now_ticks: u64) {
    LAST_LOG_REVIEW_TICK.store(now_ticks, Ordering::Release);
    LAST_FIREWALL_AUDIT_TICK.store(now_ticks, Ordering::Release);
    LAST_THREAT_SCAN_TICK.store(now_ticks, Ordering::Release);
    LAST_ERROR_TRIAGE_TICK.store(now_ticks, Ordering::Release);
    LAST_TIME_SYNC_TICK.store(now_ticks, Ordering::Release);
    LAST_WEATHER_UPDATE_TICK.store(now_ticks, Ordering::Release);
}

fn mark_workflow_run(kind: WorkflowKind, now_ticks: u64) {
    WORKFLOW_RUNS.fetch_add(1, Ordering::AcqRel);
    match kind {
        WorkflowKind::LogReview => LAST_LOG_REVIEW_TICK.store(now_ticks, Ordering::Release),
        WorkflowKind::FirewallAudit => LAST_FIREWALL_AUDIT_TICK.store(now_ticks, Ordering::Release),
        WorkflowKind::ThreatScan => LAST_THREAT_SCAN_TICK.store(now_ticks, Ordering::Release),
        WorkflowKind::ErrorTriage => LAST_ERROR_TRIAGE_TICK.store(now_ticks, Ordering::Release),
    }
}

/// Time sync interval: 1 hour (3600 seconds)
fn time_sync_interval_ticks() -> u64 {
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    hz.saturating_mul(3600)
}

/// Weather cache interval: 2 hours (7200 seconds)
fn weather_cache_interval_ticks() -> u64 {
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    hz.saturating_mul(7200)
}

/// Check if time sync is due
fn time_sync_due(now_ticks: u64) -> bool {
    let last = LAST_TIME_SYNC_TICK.load(Ordering::Acquire);
    last == 0 || now_ticks.saturating_sub(last) >= time_sync_interval_ticks()
}

/// Check if weather cache is due
fn weather_cache_due(now_ticks: u64) -> bool {
    let last = LAST_WEATHER_UPDATE_TICK.load(Ordering::Acquire);
    last == 0 || now_ticks.saturating_sub(last) >= weather_cache_interval_ticks()
}

fn lower_ascii(byte: u8) -> u8 {
    if byte.is_ascii_uppercase() {
        byte + 32
    } else {
        byte
    }
}

fn contains_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }

    haystack.windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle.iter())
            .all(|(left, right)| lower_ascii(*left) == lower_ascii(*right))
    })
}

fn suspicious_name(name: &[u8]) -> bool {
    const TOKENS: [&[u8]; 6] = [b"virus", b"trojan", b"worm", b"mal", b"payload", b"autorun"];
    TOKENS.iter().any(|token| contains_ascii_case(name, token))
}

fn suspicious_text(data: &[u8]) -> bool {
    const MARKERS: [&[u8]; 7] = [
        b"curl ",
        b"wget ",
        b"nc ",
        b"chmod +x",
        b"base64 -d",
        b"powershell",
        b"/bin/sh",
    ];
    MARKERS
        .iter()
        .any(|marker| contains_ascii_case(data, marker))
}

#[derive(Default)]
struct ThreatScanSummary {
    dirs_scanned: u32,
    files_scanned: u32,
    suspicious_findings: u32,
    integrity_entries: u32,
    integrity_mismatches: u32,
    first_match: Option<String>,
}

fn record_threat_match(summary: &mut ThreatScanSummary, path: &str) {
    summary.suspicious_findings = summary.suspicious_findings.saturating_add(1);
    if summary.first_match.is_none() {
        summary.first_match = Some(String::from(path));
    }
}

fn record_integrity_mismatch(summary: &mut ThreatScanSummary, path: &str, count: u32) {
    summary.integrity_mismatches = summary.integrity_mismatches.saturating_add(count);
    if summary.first_match.is_none() {
        summary.first_match = Some(String::from(path));
    }
}

fn integrity_ignore_path(path: &str) -> bool {
    path == INTEGRITY_BASELINE_PATH
}

fn digest_hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn hash_file_sha256(inode_id: u16, size: u64) -> Result<String, fs::FsError> {
    let mut hasher = Sha256::new();
    let mut offset = 0usize;
    let mut buf = [0u8; INTEGRITY_READ_CHUNK_BYTES];

    while offset < size as usize {
        let len = fs::read_file_chunk(inode_id, offset, &mut buf)?;
        if len == 0 {
            break;
        }
        hasher.update(&buf[..len]);
        offset = offset.saturating_add(len);
    }

    Ok(digest_hex(hasher.finalize().as_slice()))
}

fn collect_integrity_snapshot_entry(
    path: &str,
    inode_id: u16,
    node_type: fs::NodeType,
    depth: usize,
    out: &mut Vec<String>,
    entry_count: &mut u32,
) -> Result<(), fs::FsError> {
    if integrity_ignore_path(path) {
        return Ok(());
    }

    match node_type {
        fs::NodeType::Directory => {
            out.push(format!("D|{path}"));
            *entry_count = entry_count.saturating_add(1);
            if depth == 0 {
                return Ok(());
            }

            let mut entries = [fs::DirListEntry::empty(); INTEGRITY_SCAN_MAX_ENTRIES];
            let count = fs::list_dir(inode_id, &mut entries)?;
            for entry in entries.iter().take(count) {
                let Ok(name) = str::from_utf8(&entry.name[..entry.name_len as usize]) else {
                    continue;
                };
                let child_path = if path == "/" {
                    let mut child = String::from("/");
                    child.push_str(name);
                    child
                } else {
                    let mut child = String::from(path);
                    child.push('/');
                    child.push_str(name);
                    child
                };
                collect_integrity_snapshot_entry(
                    child_path.as_str(),
                    entry.inode_id,
                    entry.node_type,
                    depth - 1,
                    out,
                    entry_count,
                )?;
            }
        }
        fs::NodeType::File => {
            let (_, size) = fs::stat_inode(inode_id)?;
            let digest = hash_file_sha256(inode_id, size)?;
            out.push(format!("F|{path}|{size}|{digest}"));
            *entry_count = entry_count.saturating_add(1);
        }
    }

    Ok(())
}

fn build_integrity_snapshot() -> Result<(Vec<String>, u32), fs::FsError> {
    let mut lines = Vec::new();
    let mut entry_count = 0u32;

    for root in INTEGRITY_ROOTS {
        let Ok(inode_id) = fs::create_dir_path(root) else {
            continue;
        };
        collect_integrity_snapshot_entry(
            root,
            inode_id,
            fs::NodeType::Directory,
            INTEGRITY_SCAN_MAX_DEPTH,
            &mut lines,
            &mut entry_count,
        )?;
    }

    lines.sort_unstable();
    Ok((lines, entry_count))
}

fn serialize_integrity_snapshot(lines: &[String]) -> String {
    let estimated_bytes = lines
        .iter()
        .fold(0usize, |acc, line| acc.saturating_add(line.len() + 1));
    let mut body = String::with_capacity(estimated_bytes);
    for line in lines {
        body.push_str(line.as_str());
        body.push('\n');
    }
    body
}

fn load_integrity_baseline_lines() -> Result<Option<Vec<String>>, fs::FsError> {
    if fs::resolve_path(INTEGRITY_BASELINE_PATH)?.is_none() {
        return Ok(None);
    }

    let (_, size) = fs::stat_path(INTEGRITY_BASELINE_PATH)?;
    let mut raw = alloc::vec![0; size as usize];
    let len = fs::read_file_path(INTEGRITY_BASELINE_PATH, raw.as_mut_slice())?;
    let text = str::from_utf8(&raw[..len]).map_err(|_| fs::FsError::Corrupted)?;
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            lines.push(String::from(trimmed));
        }
    }
    lines.sort_unstable();
    Ok(Some(lines))
}

fn integrity_line_path(line: &str) -> &str {
    let mut parts = line.split('|');
    let _ = parts.next();
    parts.next().unwrap_or("?")
}

fn persist_integrity_baseline(now_ticks: u64, reason: &str) -> bool {
    let Ok((lines, entry_count)) = build_integrity_snapshot() else {
        let _ = append_journal_entry(
            now_ticks,
            "agent-integrity-baseline",
            "failure",
            "snapshot-failed",
        );
        return false;
    };

    if fs::upsert_file_path(
        INTEGRITY_BASELINE_PATH,
        serialize_integrity_snapshot(&lines).as_bytes(),
    )
    .is_err()
    {
        let _ = append_journal_entry(
            now_ticks,
            "agent-integrity-baseline",
            "failure",
            "baseline-write-failed",
        );
        return false;
    }

    INTEGRITY_BASELINE_READY.store(true, Ordering::Release);
    INTEGRITY_ENTRY_COUNT.store(entry_count, Ordering::Release);
    INTEGRITY_MISMATCHES.store(0, Ordering::Release);
    LAST_INTEGRITY_REFRESH_TICK.store(now_ticks, Ordering::Release);

    let mut detail = String::new();
    let _ = write!(&mut detail, "reason={reason} entries={entry_count}");
    let _ = append_journal_entry(
        now_ticks,
        "agent-integrity-baseline",
        "success",
        detail.as_str(),
    );
    logging::log_security(
        now_ticks,
        "agent",
        "agent-integrity-baseline",
        "storage",
        logging::LogOutcome::Success,
        reason,
    );
    true
}

fn compare_integrity_baseline(now_ticks: u64, summary: &mut ThreatScanSummary) {
    let Ok((current_lines, entry_count)) = build_integrity_snapshot() else {
        INTEGRITY_BASELINE_READY.store(false, Ordering::Release);
        let _ = append_journal_entry(
            now_ticks,
            workflow_label(WorkflowKind::ThreatScan),
            "failure",
            "integrity-snapshot-failed",
        );
        return;
    };

    summary.integrity_entries = entry_count;
    INTEGRITY_ENTRY_COUNT.store(entry_count, Ordering::Release);

    let Ok(expected_lines) = load_integrity_baseline_lines() else {
        INTEGRITY_BASELINE_READY.store(false, Ordering::Release);
        return;
    };

    let Some(expected_lines) = expected_lines else {
        let _ = persist_integrity_baseline(now_ticks, "auto-init");
        return;
    };

    INTEGRITY_BASELINE_READY.store(true, Ordering::Release);
    let mut expected_index = 0usize;
    let mut current_index = 0usize;
    let mut mismatches = 0u32;
    let mut first_path: Option<&str> = None;

    while expected_index < expected_lines.len() || current_index < current_lines.len() {
        match (
            expected_lines.get(expected_index),
            current_lines.get(current_index),
        ) {
            (Some(expected), Some(current)) if expected == current => {
                expected_index += 1;
                current_index += 1;
            }
            (Some(expected), Some(current)) if expected < current => {
                mismatches = mismatches.saturating_add(1);
                if first_path.is_none() {
                    first_path = Some(integrity_line_path(expected.as_str()));
                }
                expected_index += 1;
            }
            (Some(_expected), Some(current)) => {
                mismatches = mismatches.saturating_add(1);
                if first_path.is_none() {
                    first_path = Some(integrity_line_path(current.as_str()));
                }
                current_index += 1;
            }
            (Some(expected), None) => {
                mismatches = mismatches.saturating_add(1);
                if first_path.is_none() {
                    first_path = Some(integrity_line_path(expected.as_str()));
                }
                expected_index += 1;
            }
            (None, Some(current)) => {
                mismatches = mismatches.saturating_add(1);
                if first_path.is_none() {
                    first_path = Some(integrity_line_path(current.as_str()));
                }
                current_index += 1;
            }
            (None, None) => break,
        }
    }

    summary.integrity_mismatches = mismatches;
    INTEGRITY_MISMATCHES.store(mismatches, Ordering::Release);
    if mismatches > 0 {
        if let Some(path) = first_path {
            record_integrity_mismatch(summary, path, mismatches);
        }
        logging::log_security(
            now_ticks,
            "agent",
            workflow_label(WorkflowKind::ThreatScan),
            "integrity",
            logging::LogOutcome::Failure,
            "integrity-mismatch",
        );
    } else {
        logging::log_security(
            now_ticks,
            "agent",
            workflow_label(WorkflowKind::ThreatScan),
            "integrity",
            logging::LogOutcome::Success,
            "integrity-clean",
        );
    }
}

fn triage_needed(auth_pressure: u32, security_pressure: u32) -> bool {
    auth_pressure > 0
        || security_pressure > 0
        || THREAT_SCAN_FINDINGS.load(Ordering::Acquire) > 0
        || fs::capacity_warning()
        || llm_engine::last_error() != llm_engine::EngineErrorCode::None
}

fn remediate_reload_selected_model(now_ticks: u64, mode: AutonomyMode) {
    match mode {
        AutonomyMode::Off => {}
        AutonomyMode::Advisory => {
            let _ = append_journal_entry(now_ticks, "agent-llm-reload", "queued", "advisory-only");
        }
        AutonomyMode::Staged | AutonomyMode::Full => {
            if !llm_runtime::should_eager_load_selected_model() {
                LAST_REMEDIATION_TICK.store(now_ticks, Ordering::Release);
                let _ = record_action(
                    now_ticks,
                    "agent-llm-reload",
                    true,
                    "selected-model-deferred-no-autoboot",
                );
                let _ = append_journal_entry(
                    now_ticks,
                    "agent-llm-reload",
                    "deferred",
                    "selected-model-deferred-no-autoboot",
                );
                logging::log_system(
                    now_ticks,
                    "agent-llm-reload",
                    logging::LogOutcome::Info,
                    "selected-model-deferred-no-autoboot",
                );
                return;
            }
            // Operator policy 2026-09-26: NEVER unload+reload a resident
            // model from the remediation tick.  The reload costs minutes on
            // board (SD re-read + dequant + NPU re-staging) and destroys the
            // KV prefix cache every chat/plan turn depends on — and the
            // trigger was usually a single TRANSIENT error (timeout, Ctrl-C
            // cancel) latched in `last_error`, not a wedged engine.  A
            // resident model is kept; the latched error is soft-cleared so
            // triage does not refire on every tick (the next real failure
            // sets it again).  An operator who genuinely wants a reload
            // still has `llm open selected`.
            if llm_engine::is_loaded() {
                llm_engine::clear_last_error();
                LAST_REMEDIATION_TICK.store(now_ticks, Ordering::Release);
                let _ = record_action(now_ticks, "agent-llm-reload", true, "resident-model-kept");
                let _ = append_journal_entry(
                    now_ticks,
                    "agent-llm-reload",
                    "skipped",
                    "resident-model-kept",
                );
                logging::log_system(
                    now_ticks,
                    "agent-llm-reload",
                    logging::LogOutcome::Info,
                    "resident-model-kept",
                );
                return;
            }
            // Nothing resident: a plain load is the recovery (no unload —
            // there is nothing to drop).
            match llm_engine::load_selected_model(now_ticks) {
                Ok(()) => {
                    LLM_RELOAD_REMEDIATIONS.fetch_add(1, Ordering::AcqRel);
                    LAST_REMEDIATION_TICK.store(now_ticks, Ordering::Release);
                    let _ = record_action(
                        now_ticks,
                        "agent-llm-reload",
                        true,
                        "selected-model-reloaded",
                    );
                    // record_action deliberately skips journal persistence
                    // (see its head comment), so the remediation result must
                    // be journaled explicitly — `agent journal` is the
                    // operator's evidence trail for autonomous remediation.
                    let _ = append_journal_entry(
                        now_ticks,
                        "agent-llm-reload",
                        "success",
                        "selected-model-reloaded",
                    );
                    logging::log_system(
                        now_ticks,
                        "agent-llm-reload",
                        logging::LogOutcome::Success,
                        "selected-model-reloaded",
                    );
                }
                Err(error) => {
                    LAST_REMEDIATION_TICK.store(now_ticks, Ordering::Release);
                    let _ = record_action(now_ticks, "agent-llm-reload", false, error.label());
                    let _ = append_journal_entry(
                        now_ticks,
                        "agent-llm-reload",
                        "failure",
                        error.label(),
                    );
                    logging::log_system(
                        now_ticks,
                        "agent-llm-reload",
                        logging::LogOutcome::Failure,
                        error.label(),
                    );
                }
            }
        }
    }
}

fn threat_scan_dir(path: &str, inode_id: u16, depth: usize, summary: &mut ThreatScanSummary) {
    let mut entries = [fs::DirListEntry::empty(); WORKFLOW_SCAN_MAX_ENTRIES];
    let Ok(count) = fs::list_dir(inode_id, &mut entries) else {
        return;
    };

    summary.dirs_scanned = summary.dirs_scanned.saturating_add(1);
    for entry in entries.iter().take(count) {
        let Ok(name) = str::from_utf8(&entry.name[..entry.name_len as usize]) else {
            continue;
        };
        let child_path = if path == "/" {
            let mut out = String::from("/");
            out.push_str(name);
            out
        } else {
            let mut out = String::from(path);
            out.push('/');
            out.push_str(name);
            out
        };

        if suspicious_name(name.as_bytes()) {
            record_threat_match(summary, child_path.as_str());
        }

        match entry.node_type {
            fs::NodeType::Directory if depth > 0 => {
                // Cooperative yield before descending into each sub-directory
                // so the UART console stays responsive during deep scans.
                if crate::arch::aarch64::get_core_id() == 0 {
                    crate::kernel::cli::poll();
                    crate::drivers::virtio_input::poll();
                }
                threat_scan_dir(child_path.as_str(), entry.inode_id, depth - 1, summary);
            }
            fs::NodeType::File => {
                summary.files_scanned = summary.files_scanned.saturating_add(1);
                if let Ok((_, size)) = fs::stat_inode(entry.inode_id) {
                    if size as usize <= WORKFLOW_SCAN_MAX_FILE_BYTES {
                        let mut buf = [0u8; WORKFLOW_SCAN_MAX_FILE_BYTES];
                        if let Ok(len) = fs::read_file_chunk(entry.inode_id, 0, &mut buf) {
                            if suspicious_text(&buf[..len]) {
                                record_threat_match(summary, child_path.as_str());
                            }
                        }
                    }
                }
            }
            fs::NodeType::Directory => {}
        }
    }
}

fn execute_log_review(
    now_ticks: u64,
    auth_pressure: u32,
    security_pressure: u32,
    recent_events: &[logging::RecentEvent],
) {
    mark_workflow_run(WorkflowKind::LogReview, now_ticks);
    let mut reason = String::with_capacity(96);
    let _ = write!(
        &mut reason,
        "recent={} auth_pressure={} security_pressure={}",
        recent_events.len(),
        auth_pressure,
        security_pressure,
    );
    if let Some(last) = recent_events.last() {
        let _ = write!(
            &mut reason,
            " last={}",
            planner_event_field(last.action_bytes())
        );
    }
    let _ = append_journal_entry(
        now_ticks,
        workflow_label(WorkflowKind::LogReview),
        "success",
        reason.as_str(),
    );
    logging::log_system(
        now_ticks,
        workflow_label(WorkflowKind::LogReview),
        logging::LogOutcome::Info,
        "reviewed",
    );
}

fn execute_firewall_audit(now_ticks: u64, security_pressure: &mut u32) {
    mark_workflow_run(WorkflowKind::FirewallAudit, now_ticks);
    let enabled = firewall::is_enabled();
    let rules = firewall::rule_count();
    let mut reason = String::with_capacity(64);
    let _ = write!(
        &mut reason,
        "enabled={} rules={}",
        i32::from(enabled),
        rules
    );
    if enabled {
        let _ = append_journal_entry(
            now_ticks,
            workflow_label(WorkflowKind::FirewallAudit),
            "success",
            reason.as_str(),
        );
        logging::log_security(
            now_ticks,
            "agent",
            workflow_label(WorkflowKind::FirewallAudit),
            "firewall",
            logging::LogOutcome::Success,
            "firewall-audited",
        );
    } else {
        *security_pressure = security_pressure.saturating_add(1);
        let _ = append_journal_entry(
            now_ticks,
            workflow_label(WorkflowKind::FirewallAudit),
            "denied",
            reason.as_str(),
        );
        logging::log_security(
            now_ticks,
            "agent",
            workflow_label(WorkflowKind::FirewallAudit),
            "firewall",
            logging::LogOutcome::Denied,
            "firewall-disabled",
        );
    }
}

fn execute_threat_scan(now_ticks: u64, security_pressure: &mut u32) {
    mark_workflow_run(WorkflowKind::ThreatScan, now_ticks);
    let mut summary = ThreatScanSummary::default();
    for root in ["/etc", "/var", "/models"] {
        let Ok(inode_id) = fs::create_dir_path(root) else {
            continue;
        };
        threat_scan_dir(root, inode_id, WORKFLOW_SCAN_MAX_DEPTH, &mut summary);
    }

    compare_integrity_baseline(now_ticks, &mut summary);

    let total_findings = summary
        .suspicious_findings
        .saturating_add(summary.integrity_mismatches);
    THREAT_SCAN_FINDINGS.store(total_findings, Ordering::Release);
    if total_findings > 0 {
        *security_pressure = security_pressure.saturating_add(total_findings.max(1));
    }

    let mut reason = String::with_capacity(160);
    let _ = write!(
        &mut reason,
        "dirs={} files={} heuristics={} integrity_entries={} integrity_mismatches={} findings={}",
        summary.dirs_scanned,
        summary.files_scanned,
        summary.suspicious_findings,
        summary.integrity_entries,
        summary.integrity_mismatches,
        total_findings,
    );
    if let Some(first_match) = summary.first_match.as_deref() {
        // The reason is readable in the journal: a closed folder keeps its names.
        let shown = if super::fs_acl::read_allowed(first_match) {
            first_match
        } else {
            "(closed)"
        };
        let _ = write!(&mut reason, " sample={shown}");
    }

    let outcome = if total_findings > 0 {
        logging::LogOutcome::Failure
    } else {
        logging::LogOutcome::Success
    };
    let journal_outcome = if total_findings > 0 {
        "failure"
    } else {
        "success"
    };
    let _ = append_journal_entry(
        now_ticks,
        workflow_label(WorkflowKind::ThreatScan),
        journal_outcome,
        reason.as_str(),
    );
    logging::log_security(
        now_ticks,
        "agent",
        workflow_label(WorkflowKind::ThreatScan),
        "storage",
        outcome,
        if total_findings > 0 {
            "threat-or-integrity-hit"
        } else {
            "clean"
        },
    );
}

fn default_solution(
    auth_pressure: u32,
    security_pressure: u32,
    threat_findings: u32,
    storage_warning: bool,
    llm_error: llm_engine::EngineErrorCode,
    firewall_enabled: bool,
) -> SolutionDecision {
    if auth_pressure >= AUTH_PRESSURE_THRESHOLD {
        SolutionDecision::AuditCredentials
    } else if !firewall_enabled || security_pressure >= SECURITY_PRESSURE_THRESHOLD {
        SolutionDecision::InspectFirewall
    } else if threat_findings > 0 || storage_warning {
        SolutionDecision::ScanStorage
    } else if llm_error != llm_engine::EngineErrorCode::None {
        SolutionDecision::ReloadSelectedModel
    } else {
        SolutionDecision::Observe
    }
}

fn execute_error_triage(now_ticks: u64, auth_pressure: u32, security_pressure: u32) {
    mark_workflow_run(WorkflowKind::ErrorTriage, now_ticks);
    let threat_findings = THREAT_SCAN_FINDINGS.load(Ordering::Acquire);
    let storage_warning = fs::capacity_warning();
    let llm_error = llm_engine::last_error();
    let firewall_enabled = firewall::is_enabled();
    let mode = AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire));
    let decision = default_solution(
        auth_pressure,
        security_pressure,
        threat_findings,
        storage_warning,
        llm_error,
        firewall_enabled,
    );

    let mut reason = String::with_capacity(128);
    let _ = write!(
        &mut reason,
        "solution={} auth_pressure={} security_pressure={} findings={} storage_warning={} llm_error={}",
        solution_reason(decision),
        auth_pressure,
        security_pressure,
        threat_findings,
        i32::from(storage_warning),
        llm_error.label(),
    );
    let _ = append_journal_entry(
        now_ticks,
        workflow_label(WorkflowKind::ErrorTriage),
        "success",
        reason.as_str(),
    );
    logging::log_system(
        now_ticks,
        workflow_label(WorkflowKind::ErrorTriage),
        logging::LogOutcome::Info,
        solution_reason(decision),
    );

    if decision == SolutionDecision::ReloadSelectedModel {
        remediate_reload_selected_model(now_ticks, mode);
    }
}

fn run_scheduled_workflows(
    now_ticks: u64,
    auth_pressure: &mut u32,
    security_pressure: &mut u32,
    recent_events: &[logging::RecentEvent],
) {
    // Don't queue new background jobs too soon after the last one finished
    let last_finished = BACKGROUND_JOB_FINISHED_TICK.load(Ordering::Acquire);
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let cooldown_ticks = hz.saturating_mul(5); // 5 second cooldown between background jobs

    if last_finished > 0 && now_ticks.saturating_sub(last_finished) < cooldown_ticks {
        // Too soon after last job, skip scheduling new ones
        return;
    }

    // NOTE: TimeSync is not scheduled here: kernel::time_service::poll()
    // (main.rs task_service_io) owns periodic SNTP with backoff (UCF
    // TIME-001).  The on-demand agent job below still calls ntp::sync_time().
    // WeatherCache stays on-demand (`weather <loc>`): dns::resolve() spins.

    // Best-practice: execute AT MOST ONE workflow per tick.
    //
    // Running all due workflows in a single call meant that when multiple
    // workflows became due simultaneously (e.g. after boot or after a long idle)
    // log-review + firewall-audit + threat-scan (filesystem I/O) + error-triage
    // all ran back-to-back, blocking core 0 for several seconds.  Dispatching
    // one workflow per tick spreads the load evenly across successive agent
    // ticks (spaced AGENT_TICK_INTERVAL_SECS apart).  Priority order:
    //   1. LogReview     (lightest — pure in-memory, 15-second interval)
    //   2. FirewallAudit (rule-count only, 30-second interval)
    //   3. ThreatScan    (filesystem I/O, 60-second interval — run last)
    //   4. ErrorTriage   (only when pressure is elevated, 20-second interval)
    if workflow_due(
        LAST_LOG_REVIEW_TICK.load(Ordering::Acquire),
        now_ticks,
        WorkflowKind::LogReview,
    ) {
        execute_log_review(now_ticks, *auth_pressure, *security_pressure, recent_events);
        return;
    }
    if workflow_due(
        LAST_FIREWALL_AUDIT_TICK.load(Ordering::Acquire),
        now_ticks,
        WorkflowKind::FirewallAudit,
    ) {
        let before = *security_pressure;
        execute_firewall_audit(now_ticks, security_pressure);
        notify_scheduled_workflow(
            WorkflowKind::FirewallAudit,
            now_ticks,
            *security_pressure > before,
            *auth_pressure,
            *security_pressure,
        );
        return;
    }
    if AUTO_THREAT_SCAN_ENABLED
        && workflow_due(
            LAST_THREAT_SCAN_TICK.load(Ordering::Acquire),
            now_ticks,
            WorkflowKind::ThreatScan,
        )
    {
        let before = *security_pressure;
        execute_threat_scan(now_ticks, security_pressure);
        notify_scheduled_workflow(
            WorkflowKind::ThreatScan,
            now_ticks,
            *security_pressure > before,
            *auth_pressure,
            *security_pressure,
        );
        return;
    }

    if triage_needed(*auth_pressure, *security_pressure)
        && workflow_due(
            LAST_ERROR_TRIAGE_TICK.load(Ordering::Acquire),
            now_ticks,
            WorkflowKind::ErrorTriage,
        )
    {
        execute_error_triage(now_ticks, *auth_pressure, *security_pressure);
        // Triage only runs under elevated pressure — running at all is
        // the noteworthy event.
        notify_scheduled_workflow(
            WorkflowKind::ErrorTriage,
            now_ticks,
            true,
            *auth_pressure,
            *security_pressure,
        );
    }
}

/// Emit a <task-notification> for a scheduled (autonomous) workflow run —
/// but ONLY when the run was noteworthy: new findings (approximated by a
/// rise in security pressure — firewall disabled, threat-scan hits) or an
/// error-triage run (which only executes under elevated pressure).  A
/// quiet success every 15-60 s would be console spam; a coordination
/// signal should mean something (2026-08-28).
/// Emit a <task-notification> for a scheduled (autonomous) workflow run —
/// but ONLY when the run was noteworthy: new findings (approximated by a
/// rise in security pressure — firewall disabled, threat-scan hits) or an
/// error-triage run (which only executes under elevated pressure).  A
/// quiet success every 15-60 s would be console spam; a coordination
/// signal should mean something (2026-08-28).  The summary carries the
/// RESULT detail so the console shows what the run found, not just that
/// it ran.
fn notify_scheduled_workflow(
    kind: WorkflowKind,
    now_ticks: u64,
    noteworthy: bool,
    auth_pressure: u32,
    security_pressure: u32,
) {
    // Dedupe: an unchanged cause (sticky error latch, steady pressures)
    // notifies ONCE, not every interval — the journal still carries every
    // run; the console only hears about state transitions.
    static LAST_NOTIFY_SIGNATURE: AtomicU64 = AtomicU64::new(u64::MAX);

    if !noteworthy {
        return;
    }
    let mut detail = String::with_capacity(64);
    match kind {
        WorkflowKind::FirewallAudit => {
            let _ = write!(
                detail,
                "firewall disabled (security pressure {security_pressure})"
            );
        }
        WorkflowKind::ThreatScan => {
            let _ = write!(
                detail,
                "findings={}",
                THREAT_SCAN_FINDINGS.load(Ordering::Acquire)
            );
        }
        WorkflowKind::ErrorTriage => {
            // The pressures alone are useless when the trigger was the
            // sticky LLM error latch (board 2026-09-06: a single
            // pack-read failure at boot flooded the console with
            // "auth_pressure=0 security_pressure=0" every tick).  Name
            // the actual cause, and dedupe below suppresses repeats.
            let llm_err = llm_engine::last_error();
            if llm_err == llm_engine::EngineErrorCode::None {
                let _ = write!(
                    detail,
                    "auth_pressure={auth_pressure} security_pressure={security_pressure}"
                );
            } else {
                let _ = write!(
                    detail,
                    "llm_error={} auth_pressure={} security_pressure={}",
                    llm_err.label(),
                    auth_pressure,
                    security_pressure
                );
            }
        }
        WorkflowKind::LogReview => {}
    }
    let signature = (kind as u64) << 48
        | u64::from(auth_pressure) << 24
        | u64::from(security_pressure) << 8
        | (llm_engine::last_error() as u64);
    if signature == LAST_NOTIFY_SIGNATURE.swap(signature, Ordering::AcqRel) {
        return;
    }
    let seq = BACKGROUND_JOB_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    emit_task_notification(
        seq,
        now_ticks,
        now_ticks,
        now_ticks,
        workflow_label(kind),
        true,
        detail.as_str(),
    );
}

fn llm_planner_ready() -> bool {
    // Local engine ready OR remote allowed by priority + configured. Either
    // path is sufficient for the planner because the inference dispatcher
    // (`planner_infer`) will route to whichever backend is live.
    if llm_runtime::planner_ready() {
        return true;
    }
    let priority = llm_runtime::priority();
    priority.allows_remote() && llm_remote::is_configured_cached()
}

/// System-prompt header shared by the remote and local planner paths. Kept
/// terse so the remote model emits a single token instead of a sentence.
const PLANNER_SYSTEM_HEADER: &str =
    "NexusAI kernel security planner. Return exactly one token from the allowed list. \
Do not explain. Output only the token.";

/// Run the autonomous planner inference, preferring the remote LLM when
/// the runtime priority permits it (default: `RemoteFirst`). Falls back to
/// the on-device engine on any remote failure or empty response.
///
/// Planner telemetry is non-PHI by construction — it contains autonomy mode,
/// pressure counters, and short log-category labels — so routing the
/// inference remote does not require a HIPAA gate.
///
/// On success returns `(len, backend)` where `backend` is the static string
/// `"remote"` or `"local"`, suitable for inclusion in the journal entry.
fn planner_infer(
    user_body: &str,
    max_tokens: usize,
    now_ticks: u64,
    out: &mut [u8],
) -> Result<(usize, &'static str), llm_engine::EngineErrorCode> {
    let priority = llm_runtime::priority();
    let remote_allowed = priority.allows_remote() && llm_remote::is_configured_cached();
    let local_allowed = priority.allows_local() && llm_runtime::planner_ready();

    if remote_allowed && priority.remote_first() {
        if let Some(len) = llm_remote::infer(PLANNER_SYSTEM_HEADER, user_body, max_tokens, out) {
            if len > 0 {
                return Ok((len, "remote"));
            }
        }
        if local_allowed {
            return run_local_planner(user_body, max_tokens, now_ticks, out)
                .map(|len| (len, "local"));
        }
        return Err(llm_engine::EngineErrorCode::FeatureDisabled);
    }

    if local_allowed {
        match run_local_planner(user_body, max_tokens, now_ticks, out) {
            Ok(len) => return Ok((len, "local")),
            Err(err) => {
                if !remote_allowed {
                    return Err(err);
                }
                // Local failed and remote is allowed as a fallback.
            }
        }
    }

    if remote_allowed {
        if let Some(len) = llm_remote::infer(PLANNER_SYSTEM_HEADER, user_body, max_tokens, out) {
            if len > 0 {
                return Ok((len, "remote"));
            }
        }
    }

    Err(llm_engine::EngineErrorCode::FeatureDisabled)
}

fn run_local_planner(
    user_body: &str,
    max_tokens: usize,
    now_ticks: u64,
    out: &mut [u8],
) -> Result<usize, llm_engine::EngineErrorCode> {
    let mut prompt = String::with_capacity(PLANNER_SYSTEM_HEADER.len() + user_body.len() + 48);
    let _ = write!(
        &mut prompt,
        "{PLANNER_SYSTEM_HEADER}\n{user_body}\nReturn one allowed token only.\n",
    );
    llm_engine::infer_with_progress_control(prompt.as_str(), max_tokens, now_ticks, out, |_| Ok(()))
}

fn planner_event_field(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).unwrap_or("?")
}

fn append_planner_journal(now_ticks: u64, outcome: &str, reason: &str) {
    let _ = append_journal_entry(now_ticks, "agent-llm-plan", outcome, reason);
}

fn append_candidate(
    out: &mut [PlannerDecision; 2],
    count: &mut usize,
    decision: Option<PlannerDecision>,
) {
    if let Some(decision) = decision {
        if *count < out.len() {
            out[*count] = decision;
            *count += 1;
        }
    }
}

fn security_candidate(mode: AutonomyMode, security_pressure: u32) -> Option<PlannerDecision> {
    if security_pressure < SECURITY_PRESSURE_THRESHOLD
        || DEFAULT_DROP_ACTIVE.load(Ordering::Acquire)
    {
        return None;
    }

    match mode {
        AutonomyMode::Off => None,
        AutonomyMode::Advisory | AutonomyMode::Staged => Some(PlannerDecision::QueueDefaultDrop),
        // With the firewall off it is a proposal only.
        AutonomyMode::Full if !firewall::is_enabled() => Some(PlannerDecision::QueueDefaultDrop),
        AutonomyMode::Full => Some(PlannerDecision::ApplyDefaultDrop),
    }
}

fn normalized_contains(haystack: &[u8], token: &[u8]) -> bool {
    let mut normalized = [0u8; PLANNER_OUTPUT_MAX];
    let mut len = 0usize;
    let mut prev_space = true;

    for &byte in haystack.iter().take(PLANNER_OUTPUT_MAX) {
        if len >= normalized.len() {
            break;
        }

        let mapped = if byte.is_ascii_alphanumeric() {
            prev_space = false;
            byte.to_ascii_uppercase()
        } else {
            if prev_space {
                continue;
            }
            prev_space = true;
            b' '
        };

        normalized[len] = mapped;
        len += 1;
    }

    normalized[..len]
        .windows(token.len())
        .any(|window| window == token)
}

fn parse_planner_decision(out: &[u8], candidates: &[PlannerDecision]) -> Option<PlannerDecision> {
    for candidate in candidates {
        let token = planner_token(*candidate);
        let mut normalized_token = [0u8; 16];
        let mut token_len = 0usize;
        let mut prev_space = true;
        for &byte in token.as_bytes() {
            let mapped = if byte.is_ascii_alphanumeric() {
                prev_space = false;
                byte.to_ascii_uppercase()
            } else {
                if prev_space {
                    continue;
                }
                prev_space = true;
                b' '
            };
            normalized_token[token_len] = mapped;
            token_len += 1;
        }

        if normalized_contains(out, &normalized_token[..token_len]) {
            return Some(*candidate);
        }
    }

    None
}

fn llm_planner_max_tokens() -> usize {
    let planning_budget_ms = PLANNING_BUDGET_MS.load(Ordering::Acquire);
    if planning_budget_ms <= 10 {
        PLANNER_MIN_TOKENS
    } else {
        PLANNER_MAX_TOKENS
    }
}

fn llm_plan_decision(
    now_ticks: u64,
    mode: AutonomyMode,
    auth_pressure: u32,
    security_pressure: u32,
    candidates: &[PlannerDecision],
    recent_events: &[logging::RecentEvent],
) -> Option<PlannerDecision> {
    if candidates.is_empty() || !llm_planner_ready() {
        return None;
    }

    let mut user_body =
        String::with_capacity(64 + candidates.len() * 24 + recent_events.len() * 64);
    let _ = write!(&mut user_body, "Allowed:");
    for candidate in candidates {
        let _ = write!(&mut user_body, " {}", planner_token(*candidate));
    }
    let _ = write!(
        &mut user_body,
        "\nmode={} auth_pressure={} security_pressure={} ssh_lockdown={} default_drop={}\nrecent:\n",
        autonomy_label(mode),
        auth_pressure,
        security_pressure,
        i32::from(ssh_block_active()),
        i32::from(DEFAULT_DROP_ACTIVE.load(Ordering::Acquire)),
    );

    if recent_events.is_empty() {
        let _ = write!(&mut user_body, "none");
    } else {
        for (index, event) in recent_events.iter().enumerate() {
            let category = match event.category {
                logging::LogCategory::System => "system",
                logging::LogCategory::Auth => "auth",
                logging::LogCategory::Network => "network",
                logging::LogCategory::Security => "security",
                logging::LogCategory::Audit => "audit",
            };
            let outcome = match event.outcome {
                logging::LogOutcome::Info => "info",
                logging::LogOutcome::Success => "success",
                logging::LogOutcome::Failure => "failure",
                logging::LogOutcome::Denied => "denied",
            };
            let _ = writeln!(
                &mut user_body,
                "{} {} {} {} {}",
                index + 1,
                category,
                outcome,
                planner_event_field(event.actor_bytes()),
                planner_event_field(event.reason_bytes()),
            );
        }
    }

    let mut out = [0u8; PLANNER_OUTPUT_MAX];
    match planner_infer(
        user_body.as_str(),
        llm_planner_max_tokens(),
        now_ticks,
        &mut out,
    ) {
        Ok((len, backend)) => {
            let decision = parse_planner_decision(&out[..len], candidates);
            if let Some(decision) = decision {
                LLM_PLANNER_DECISIONS.fetch_add(1, Ordering::AcqRel);
                LAST_LLM_PLAN_TICK.store(now_ticks, Ordering::Release);
                let reason = format!("{} via {}", planner_reason(decision), backend);
                append_planner_journal(now_ticks, "success", reason.as_str());
                logging::log_system(
                    now_ticks,
                    "agent-llm-plan",
                    logging::LogOutcome::Success,
                    reason.as_str(),
                );
                Some(decision)
            } else {
                let reason = format!("parse-failed via {backend}");
                append_planner_journal(now_ticks, "fallback", reason.as_str());
                logging::log_system(
                    now_ticks,
                    "agent-llm-plan",
                    logging::LogOutcome::Failure,
                    reason.as_str(),
                );
                None
            }
        }
        Err(error) => {
            append_planner_journal(now_ticks, "fallback", error.label());
            logging::log_system(
                now_ticks,
                "agent-llm-plan",
                logging::LogOutcome::Failure,
                error.label(),
            );
            None
        }
    }
}

fn llm_plan_decision_raw(
    now_ticks: u64,
    mode: AutonomyMode,
    auth_pressure: u32,
    security_pressure: u32,
    candidates: &[PlannerDecision],
) -> Option<PlannerDecision> {
    if candidates.is_empty() || !llm_planner_ready() {
        return None;
    }

    let mut user_body = String::with_capacity(64 + candidates.len() * 24);
    let _ = write!(&mut user_body, "Allowed:");
    for candidate in candidates {
        let _ = write!(&mut user_body, " {}", planner_token(*candidate));
    }
    let _ = write!(
        &mut user_body,
        "\nmode={} auth_pressure={} security_pressure={} ssh_lockdown={} default_drop={}\nrecent:\nnone",
        autonomy_label(mode),
        auth_pressure,
        security_pressure,
        i32::from(ssh_block_active()),
        i32::from(DEFAULT_DROP_ACTIVE.load(Ordering::Acquire)),
    );

    let mut out = [0u8; PLANNER_OUTPUT_MAX];
    match planner_infer(
        user_body.as_str(),
        llm_planner_max_tokens(),
        now_ticks,
        &mut out,
    ) {
        Ok((len, _backend)) => parse_planner_decision(&out[..len], candidates),
        Err(_) => None,
    }
}

fn queue_async_remediation(mode: AutonomyMode, auth_pressure: u32, security_pressure: u32) -> bool {
    // 2026-08-28: the LLM planner half of remediation runs on the
    // dedicated agent worker core; with no worker (single-core board
    // image) a queued remediation would sit InFlight forever.  Skip
    // instead — logged once per boot so the absence is visible, not
    // silent.  2026-11-29: the line used to say "(SMP image); skipped on
    // single-core", which was wrong on the 8-core 5B image - the worker
    // only starts under `smp-secondary-tasks` (main.rs secondary roles),
    // which no shipped image enables, so the cause is the build feature,
    // not the core count.
    if !AGENT_WORKER_ACTIVE.load(Ordering::Acquire) {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::AcqRel) {
            // 2026-12-20 (owner): log only - it came up in the middle of
            // the operator's line; `console notices on` shows it again.
            crate::kernel::console_log::status_note(
                "agent: auto-remediation skipped: this build starts no agent worker (smp-secondary-tasks off)",
            );
        }
        return false;
    }
    if ASYNC_REMEDIATE_STATE
        .compare_exchange(
            ASYNC_REMEDIATE_IDLE,
            ASYNC_REMEDIATE_QUEUED,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return false;
    }

    ASYNC_REMEDIATE_MODE.store(mode as u8, Ordering::Release);
    ASYNC_REMEDIATE_AUTH_PRESSURE.store(auth_pressure, Ordering::Release);
    ASYNC_REMEDIATE_SECURITY_PRESSURE.store(security_pressure, Ordering::Release);
    ASYNC_REMEDIATE_RESULT.store(ASYNC_RESULT_NONE, Ordering::Release);
    crate::arch::aarch64::signal_event();
    true
}

fn process_async_remediation(now_ticks: u64) -> bool {
    if ASYNC_REMEDIATE_STATE
        .compare_exchange(
            ASYNC_REMEDIATE_QUEUED,
            ASYNC_REMEDIATE_RUNNING,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return false;
    }

    let mode = AutonomyMode::from_raw(ASYNC_REMEDIATE_MODE.load(Ordering::Acquire));
    let auth_pressure = ASYNC_REMEDIATE_AUTH_PRESSURE.load(Ordering::Acquire);
    let security_pressure = ASYNC_REMEDIATE_SECURITY_PRESSURE.load(Ordering::Acquire);

    let security = security_candidate(mode, security_pressure);
    let mut candidates = [PlannerDecision::QueueDefaultDrop; 2];
    let mut candidate_count = 0usize;
    append_candidate(&mut candidates, &mut candidate_count, security);

    let result = if candidate_count == 0 {
        // Nothing was ever put before the LLM (`llm_plan_decision_raw`
        // early-returns on an empty candidate list without inferring).
        // Mark the probe as no-work so the consumer does not journal it —
        // see ASYNC_RESULT_NO_CANDIDATES.
        ASYNC_RESULT_NO_CANDIDATES
    } else {
        llm_plan_decision_raw(
            now_ticks,
            mode,
            auth_pressure,
            security_pressure,
            &candidates[..candidate_count],
        )
        .map_or(ASYNC_RESULT_NONE, decision_to_async_result)
    };

    ASYNC_REMEDIATE_RESULT.store(result, Ordering::Release);
    ASYNC_REMEDIATE_STATE.store(ASYNC_REMEDIATE_DONE, Ordering::Release);
    true
}

fn consume_async_remediation(now_ticks: u64, security_pressure: u32) {
    if ASYNC_REMEDIATE_STATE
        .compare_exchange(
            ASYNC_REMEDIATE_DONE,
            ASYNC_REMEDIATE_IDLE,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }

    let result = ASYNC_REMEDIATE_RESULT.load(Ordering::Acquire);
    if let Some(decision) = async_result_to_decision(result) {
        LLM_PLANNER_DECISIONS.fetch_add(1, Ordering::AcqRel);
        LAST_LLM_PLAN_TICK.store(now_ticks, Ordering::Release);
        append_planner_journal(now_ticks, "success", planner_reason(decision));
        logging::log_system(
            now_ticks,
            "agent-llm-plan",
            logging::LogOutcome::Success,
            planner_reason(decision),
        );
        execute_planner_decision(now_ticks, decision);
    } else {
        // 2026-10-27: a no-work probe (ASYNC_RESULT_NO_CANDIDATES — no
        // auth/security candidate crossed its threshold, so nothing ever
        // reached the LLM) is not a decision and is not journaled: SOC 2
        // CC8.1 audit covers actual remediation decisions and config
        // changes, and the old every-30 s `fallback worker-no-decision`
        // rows on an idle device were pure journal/audit-log spam (the
        // `llm_planner_fallbacks` counter now also reflects only real LLM
        // no-decisions).  The deterministic candidates are still
        // re-evaluated below either way: pressure is re-ingested every
        // tick and could have crossed a threshold between queue and
        // consume.
        if result != ASYNC_RESULT_NO_CANDIDATES {
            LLM_PLANNER_FALLBACKS.fetch_add(1, Ordering::AcqRel);
            append_planner_journal(now_ticks, "fallback", "worker-no-decision");
            logging::log_system(
                now_ticks,
                "agent-llm-plan",
                logging::LogOutcome::Failure,
                "worker-no-decision",
            );
        }

        let mode = AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire));
        if let Some(decision) = security_candidate(mode, security_pressure) {
            execute_planner_decision(now_ticks, decision);
        }
    }
}

fn execute_planner_decision(now_ticks: u64, decision: PlannerDecision) {
    match decision {
        PlannerDecision::QueueSshLockdown => {
            if !SSH_LOCKDOWN_PROPOSED.swap(true, Ordering::AcqRel)
                && !queue_policy_action(now_ticks, "agent-ssh-lockdown", planner_reason(decision))
            {
                SSH_LOCKDOWN_PROPOSED.store(false, Ordering::Release);
            }
        }
        PlannerDecision::ApplySshLockdown => {
            if SSH_LOCKDOWN_PROPOSED.swap(false, Ordering::AcqRel) {
                complete_queued_action();
            }
            if enforce_ssh_block(now_ticks, Guessing::Everywhere) {
                AUTH_PRESSURE.store(0, Ordering::Release);
            }
        }
        PlannerDecision::QueueDefaultDrop => {
            if !DEFAULT_DROP_PROPOSED.swap(true, Ordering::AcqRel)
                && !queue_policy_action(now_ticks, "agent-default-drop", planner_reason(decision))
            {
                DEFAULT_DROP_PROPOSED.store(false, Ordering::Release);
            }
        }
        PlannerDecision::ApplyDefaultDrop => {
            if DEFAULT_DROP_PROPOSED.swap(false, Ordering::AcqRel) {
                complete_queued_action();
            }
            if enforce_default_drop(now_ticks) {
                SECURITY_PRESSURE.store(0, Ordering::Release);
            }
        }
    }
}

fn ensure_storage_paths() -> bool {
    if fs::create_dir_path(CONFIG_DIR).is_err() {
        return false;
    }
    let _ = fs::create_dir_path("/var");
    if fs::create_dir_path("/var/log").is_err() {
        return false;
    }

    if fs::resolve_path(CONFIG_PATH).ok().flatten().is_none()
        && fs::create_file_path(CONFIG_PATH, b"").is_err()
    {
        return false;
    }

    if fs::resolve_path(ACTION_JOURNAL_PATH)
        .ok()
        .flatten()
        .is_none()
        && fs::create_file_path(ACTION_JOURNAL_PATH, b"").is_err()
    {
        return false;
    }

    JOURNAL_READY.store(true, Ordering::Release);
    true
}

fn append_journal_entry(now_ticks: u64, action: &str, outcome: &str, reason: &str) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut body = String::with_capacity(action.len() + outcome.len() + reason.len() + 32);
    let _ = writeln!(
        &mut body,
        "tick={now_ticks} action={action} outcome={outcome} reason={reason}",
    );

    fs::append_file_path(ACTION_JOURNAL_PATH, body.as_bytes()).is_ok()
}

fn clear_transient_state() {
    AUTH_PRESSURE.store(0, Ordering::Release);
    LOGIN_GUARD.lock().clear();
    SECURITY_PRESSURE.store(0, Ordering::Release);
    SSH_LOCKDOWN_PROPOSED.store(false, Ordering::Release);
    DEFAULT_DROP_PROPOSED.store(false, Ordering::Release);
    QUEUED_ACTIONS.store(0, Ordering::Release);
    BACKGROUND_JOB_KIND.store(BackgroundJobKind::None as u8, Ordering::Release);
    BACKGROUND_JOB_STATE.store(BackgroundJobState::Idle as u8, Ordering::Release);
    BACKGROUND_JOB_QUEUED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_STARTED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_FINISHED_TICK.store(0, Ordering::Release);
}

fn complete_queued_action() {
    let current = QUEUED_ACTIONS.load(Ordering::Acquire);
    if current > 0 {
        QUEUED_ACTIONS.store(current - 1, Ordering::Release);
    }
}

fn background_job_kind() -> BackgroundJobKind {
    BackgroundJobKind::from_raw(BACKGROUND_JOB_KIND.load(Ordering::Acquire))
}

fn background_job_state() -> BackgroundJobState {
    BackgroundJobState::from_raw(BACKGROUND_JOB_STATE.load(Ordering::Acquire))
}

fn background_job_console_label(kind: BackgroundJobKind) -> &'static str {
    match kind {
        BackgroundJobKind::None => "job",
        BackgroundJobKind::BaselineRefresh => "baseline refresh",
        BackgroundJobKind::WorkflowLog => "workflow log",
        BackgroundJobKind::WorkflowFirewall => "workflow firewall",
        BackgroundJobKind::WorkflowScan => "workflow scan",
        BackgroundJobKind::WorkflowTriage => "workflow triage",
        BackgroundJobKind::WorkflowAll => "workflow all",
        BackgroundJobKind::TimeSync => "time sync",
        BackgroundJobKind::WeatherCache => "weather cache",
        BackgroundJobKind::MedicalDevice => "medical device",
    }
}

fn manual_background_job_due(now_ticks: u64) -> bool {
    let hz = crate::arch::aarch64::counter_frequency_hz();
    if hz == 0 {
        return true;
    }
    !screensaver::recently_active(now_ticks, hz.saturating_mul(MANUAL_ASYNC_DEFER_SECS))
}

fn queue_background_job(kind: BackgroundJobKind, now_ticks: u64) -> BackgroundJobQueueResult {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return BackgroundJobQueueResult::Rejected;
    }
    if background_job_state() == BackgroundJobState::Queued
        || background_job_state() == BackgroundJobState::Running
    {
        return BackgroundJobQueueResult::Busy;
    }
    // Predictive CPU admission: don't pile NEW autonomous work onto a system the
    // forecast says is heading for exhaustion. Placed AFTER the Busy check so an
    // already-active job still reports Busy (not masked as Rejected); refused
    // jobs are retried on a later scheduling cycle (when load has dropped).
    if let Err(d) =
        crate::kernel::resource::try_admit_cpu(crate::kernel::resource::LaunchKind::AgentJob)
    {
        crate::kernel::resource::log_cpu_denied("agent background job", &d);
        return BackgroundJobQueueResult::Rejected;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    if !append_journal_entry(now_ticks, kind.action_label(), "queued", kind.label()) {
        return BackgroundJobQueueResult::Rejected;
    }

    BACKGROUND_JOB_KIND.store(kind as u8, Ordering::Release);
    BACKGROUND_JOB_STATE.store(BackgroundJobState::Queued as u8, Ordering::Release);
    BACKGROUND_JOB_QUEUED_TICK.store(now_ticks, Ordering::Release);
    BACKGROUND_JOB_STARTED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_FINISHED_TICK.store(0, Ordering::Release);
    let seq = BACKGROUND_JOB_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    BACKGROUND_JOB_TASK_SEQ.store(seq, Ordering::Release);
    QUEUED_ACTIONS.fetch_add(1, Ordering::AcqRel);
    BackgroundJobQueueResult::Queued
}

fn begin_background_job(now_ticks: u64) -> Option<BackgroundJobKind> {
    if background_job_state() != BackgroundJobState::Queued || !manual_background_job_due(now_ticks)
    {
        return None;
    }

    let kind = background_job_kind();
    if kind == BackgroundJobKind::None {
        BACKGROUND_JOB_STATE.store(BackgroundJobState::Idle as u8, Ordering::Release);
        return None;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    BACKGROUND_JOB_STATE.store(BackgroundJobState::Running as u8, Ordering::Release);
    BACKGROUND_JOB_STARTED_TICK.store(now_ticks, Ordering::Release);
    let mut notice = String::with_capacity(64);
    let _ = write!(
        &mut notice,
        "agent: background {} started",
        background_job_console_label(kind)
    );
    cli::emit_background_line(notice.as_str());
    Some(kind)
}

fn complete_background_job(kind: BackgroundJobKind, now_ticks: u64, success: bool) {
    LAST_TICK.store(now_ticks, Ordering::Release);
    BACKGROUND_JOB_STATE.store(
        if success {
            BackgroundJobState::Succeeded as u8
        } else {
            BackgroundJobState::Failed as u8
        },
        Ordering::Release,
    );
    BACKGROUND_JOB_FINISHED_TICK.store(now_ticks, Ordering::Release);
    complete_queued_action();

    if kind == BackgroundJobKind::BaselineRefresh {
        if success {
            logging::log_system(
                now_ticks,
                "agent-baseline-refresh",
                logging::LogOutcome::Success,
                "background",
            );
        } else {
            logging::log_system(
                now_ticks,
                "agent-baseline-refresh",
                logging::LogOutcome::Failure,
                "background",
            );
        }
    } else if success {
        logging::log_system(
            now_ticks,
            "agent-workflow-run",
            logging::LogOutcome::Success,
            kind.label(),
        );
    } else {
        logging::log_system(
            now_ticks,
            "agent-workflow-run",
            logging::LogOutcome::Failure,
            kind.label(),
        );
    }

    let _ = record_action(now_ticks, kind.action_label(), success, kind.label());

    let mut notice = String::with_capacity(80);
    let _ = write!(
        &mut notice,
        "agent: background {} {}",
        background_job_console_label(kind),
        if success { "completed" } else { "failed" }
    );
    cli::emit_background_line(notice.as_str());

    // Structured completion notice (2026-08-28): see emit_task_notification.
    let seq = BACKGROUND_JOB_TASK_SEQ.load(Ordering::Acquire);
    let queued_tick = BACKGROUND_JOB_QUEUED_TICK.load(Ordering::Acquire);
    let started_tick = BACKGROUND_JOB_STARTED_TICK.load(Ordering::Acquire);
    emit_task_notification(
        seq,
        queued_tick,
        started_tick,
        now_ticks,
        background_job_console_label(kind),
        success,
        "",
    );
}

/// Emit the machine-parseable <task-notification> block for a finished
/// unit of agent work (CLI-queued background job or scheduled autonomous
/// workflow).  task-id is the per-boot job sequence; tool-use-id carries
/// the queue tick, which correlates with the work's journal entries in
/// the output file.  `detail` carries the RESULT (e.g. "findings=4",
/// "firewall disabled") — the summary must say what the run found, not
/// just that it ran (2026-08-28: operators saw only "completed" and had
/// no execution results).  Console-only signal — the journal remains the
/// persistent artifact.
fn emit_task_notification(
    seq: u64,
    queued_tick: u64,
    started_tick: u64,
    finished_tick: u64,
    label: &str,
    success: bool,
    detail: &str,
) {
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let duration_ms = finished_tick
        .saturating_sub(started_tick)
        .saturating_mul(1000)
        / hz;
    let mut line = String::with_capacity(96);
    cli::emit_background_line("<task-notification>");
    let _ = write!(line, "<task-id>bg-{seq}</task-id>");
    cli::emit_background_line(line.as_str());
    line.clear();
    let _ = write!(
        line,
        "<tool-use-id>journal-tick-{queued_tick}</tool-use-id>"
    );
    cli::emit_background_line(line.as_str());
    line.clear();
    let _ = write!(line, "<output-file>{ACTION_JOURNAL_PATH}</output-file>");
    cli::emit_background_line(line.as_str());
    line.clear();
    let _ = write!(
        line,
        "<status>{}</status>",
        if success { "succeeded" } else { "failed" }
    );
    cli::emit_background_line(line.as_str());
    line.clear();
    if detail.is_empty() {
        let _ = write!(
            line,
            "<summary>{} {} in {} ms</summary>",
            label,
            if success { "completed" } else { "failed" },
            duration_ms
        );
    } else {
        let _ = write!(
            line,
            "<summary>{} {} in {} ms — {}</summary>",
            label,
            if success { "completed" } else { "failed" },
            duration_ms,
            detail
        );
    }
    cli::emit_background_line(line.as_str());
    cli::emit_background_line("</task-notification>");
}

fn run_background_job(kind: BackgroundJobKind, now_ticks: u64) -> bool {
    match kind {
        BackgroundJobKind::None => false,
        BackgroundJobKind::WorkflowLog => run_workflow_now("log", now_ticks),
        BackgroundJobKind::WorkflowFirewall => run_workflow_now("firewall", now_ticks),
        BackgroundJobKind::WorkflowScan => run_workflow_now("scan", now_ticks),
        BackgroundJobKind::WorkflowTriage => run_workflow_now("triage", now_ticks),
        BackgroundJobKind::WorkflowAll => run_workflow_now("all", now_ticks),
        BackgroundJobKind::BaselineRefresh => refresh_integrity_baseline(now_ticks),
        BackgroundJobKind::TimeSync => {
            let success = super::ntp::sync_time();
            if success {
                TIME_SYNC_SUCCEEDED.fetch_add(1, Ordering::AcqRel);
                LAST_TIME_SYNC_TICK.store(now_ticks, Ordering::Release);
            }
            TIME_SYNC_COUNT.fetch_add(1, Ordering::AcqRel);
            success
        }
        BackgroundJobKind::WeatherCache => {
            // The device's own request, also in the middle of a line about a
            // patient (2026-12-24).
            let _ = super::private_line::own_request(|| super::weather::get_weather("default"));
            WEATHER_UPDATE_COUNT.fetch_add(1, Ordering::AcqRel);
            LAST_WEATHER_UPDATE_TICK.store(now_ticks, Ordering::Release);
            true
        }
        BackgroundJobKind::MedicalDevice => {
            // Log that the medical device background probe ran.
            // Actual protocol I/O is initiated from the CLI guided workflow;
            // this job records the probe in the journal and marks it successful.
            let _ = append_journal_entry(now_ticks, "agent-medical-device", "probe", "background");
            true
        }
    }
}

fn process_background_job(now_ticks: u64) -> bool {
    let Some(kind) = begin_background_job(now_ticks) else {
        return false;
    };
    let success = run_background_job(kind, now_ticks);
    complete_background_job(kind, now_ticks, success);
    true
}

/// Called from the dedicated agent worker core (Core 3) to:
///   1. Run the full agent `tick()` when Core 0 has requested one via
///      `request_tick()`.  This is the primary mechanism that keeps agent
///      work (LLM inference, workflow scheduling, background jobs) off the
///      Core 0 console/IO loop.
///   2. Run `process_async_remediation` so the LLM planner decision (which
///      involves a blocking HTTPS round-trip) executes on Core 3.
///
/// Core 0 never calls `tick()` directly when an agent worker is active;
/// it only calls `request_tick()` which sets `AGENT_TICK_PENDING` and
/// returns immediately.
pub fn poll_background_job(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    if super::python::interpreter_busy() || super::python::foreground_gui_session_active() {
        return false;
    }

    // Consume a pending tick request from Core 0.  This runs the full
    // tick() — event drain, workflow scheduling, background jobs, async
    // remediation apply — on Core 3 so Core 0 stays free for console I/O.
    if AGENT_TICK_PENDING
        .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let tick_now = AGENT_TICK_NOW.load(Ordering::Acquire);
        tick(tick_now);
        return true;
    }

    // Secondary path: run the async LLM planner if it was queued outside
    // of a normal tick cycle (e.g. by a CLI-triggered remediation).
    if AUTO_REMEDIATION_ENABLED {
        let _ = process_async_remediation(now_ticks);
    }
    false
}

fn queue_policy_action(now_ticks: u64, action: &str, reason: &str) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    if append_journal_entry(now_ticks, action, "queued", reason) {
        QUEUED_ACTIONS.fetch_add(1, Ordering::AcqRel);
        true
    } else {
        false
    }
}

fn record_policy_action(now_ticks: u64, action: &str, allowed: bool, reason: &str) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    LAST_POLICY_TICK.store(now_ticks, Ordering::Release);
    if allowed {
        EXECUTED_ACTIONS.fetch_add(1, Ordering::AcqRel);
    } else {
        DENIED_ACTIONS.fetch_add(1, Ordering::AcqRel);
    }

    audit::audit_log(
        0,
        audit::AuditAction::ConfigChange,
        "agent-control",
        if allowed {
            audit::AuditResult::Success
        } else {
            audit::AuditResult::Denied
        },
        0,
    );

    append_journal_entry(
        now_ticks,
        action,
        if allowed { "success" } else { "denied" },
        reason,
    )
}

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

fn find_managed_default_drop_rule() -> Option<(u32, bool)> {
    let (rules, count) = firewall::snapshot_rules();
    for rule in rules.iter().take(count) {
        if rule.comment_str() == AGENT_DEFAULT_DROP_COMMENT {
            return Some((rule.id, rule.enabled));
        }
    }
    None
}

fn refresh_firewall_guard_state() {
    // Worked out each time, no cache: `fw del` and `fw disable` at the console
    // do not count as a new rule generation, so the agent took its block for
    // active and never set it again until a restart (2026-12-26).
    // A block of the port sshd used before `sshd port` protects nothing.
    SSH_LOCKDOWN_ACTIVE.store(
        firewall::agent_ssh_lockdown_covers(super::sshd::configured_port()),
        Ordering::Release,
    );
    SSH_ADDRESS_BLOCKED.store(
        firewall::agent_ssh_address_blocked(super::sshd::configured_port()),
        Ordering::Release,
    );
    DEFAULT_DROP_ACTIVE.store(
        find_managed_default_drop_rule().is_some_and(|(_, enabled)| enabled),
        Ordering::Release,
    );
}

fn classify_recent_event(event: &logging::RecentEvent) -> AgentSignal {
    match (event.category, event.outcome) {
        (
            logging::LogCategory::Auth,
            logging::LogOutcome::Failure | logging::LogOutcome::Denied,
        ) => AgentSignal::AuthPressure,
        (logging::LogCategory::Auth, logging::LogOutcome::Success) => AgentSignal::AuthRecovery,
        (
            logging::LogCategory::Security,
            logging::LogOutcome::Failure | logging::LogOutcome::Denied,
        ) => AgentSignal::SecurityPressure,
        (logging::LogCategory::Security, logging::LogOutcome::Success) => {
            AgentSignal::SecurityRecovery
        }
        (logging::LogCategory::System, _) => {
            let action = event.action_bytes();
            if starts_with(action, b"nexusai:_supervisor_service_quarantined")
                || starts_with(action, b"nexusai:_supervisor_escalation_active")
                || starts_with(action, b"nexusai:_supervisor_fault_observed")
            {
                AgentSignal::SecurityPressure
            } else {
                AgentSignal::None
            }
        }
        _ => AgentSignal::None,
    }
}

/// The agent's SSH blocks end by themselves (2026-12-26).  Also with the agent
/// switched off: whoever does that must not be left with a closed port.  If
/// the wrong logins go on, the next three close it again.
fn lift_ssh_lockdown_when_due(now_ticks: u64) {
    let now_sec = now_ticks / crate::arch::aarch64::counter_frequency_hz().max(1);
    loop {
        let (rules, count) = firewall::snapshot_rules();
        let due = SSH_BLOCK_CLOCKS.lock().due(&rules[..count], now_sec);
        let Some(id) = due else { return };
        // Not saved: gone now, back after a restart, lifted again then.
        let lifted = firewall::lift_agent_ssh_block(id).is_ok();
        refresh_firewall_guard_state();
        record_policy_action(
            now_ticks,
            "agent-ssh-lockdown-lifted",
            lifted,
            if lifted {
                "block-time-over"
            } else {
                "firewall-rule-failed"
            },
        );
    }
}

/// Seconds until this block of the agent lifts (`fw status`).
pub fn ssh_block_left(rule_id: u32) -> Option<u64> {
    let now_sec =
        crate::arch::aarch64::counter_value() / crate::arch::aarch64::counter_frequency_hz().max(1);
    SSH_BLOCK_CLOCKS.lock().left(rule_id, now_sec)
}

/// sshd reports each login result here, with the address.  Nobody else may: a
/// hospital system refused by FHIR or HL7 closed SSH once (2026-12-26).  Port checks, silent connections and
/// refusals during sshd's own lockout are no login results.
pub fn note_ssh_login(ip: [u8; 4], accepted: bool, now_sec: u64) {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let mut guesses = LOGIN_GUARD.lock();
    if accepted {
        guesses.right(ip, now_sec);
    } else {
        guesses.wrong(ip, now_sec);
    }
}

/// Password guessing: closes SSH for the address it comes from, for everyone
/// when it comes from many.  At once and without a model, in both ticks: no
/// shipped image starts the agent worker, and an idle device counted 333 wrong
/// logins without a block (QEMU 2026-12-26).
fn act_on_ssh_guessing(now_ticks: u64) -> bool {
    let now_sec = now_ticks / crate::arch::aarch64::counter_frequency_hz().max(1);
    let mut acted = false;
    loop {
        // One lock at a time: the block below writes files.
        let verdict = {
            let mut guard = LOGIN_GUARD.lock();
            let verdict = guard.verdict(now_sec);
            if let Some(found) = verdict {
                guard.settle(found);
            }
            verdict
        };
        let Some(found) = verdict else { return acted };
        let reason = match found {
            Guessing::Address(_) => "wrong-logins-one-address",
            Guessing::Everywhere => "wrong-logins-many-addresses",
        };
        logging::log_system(
            now_ticks,
            "agent-ssh-guessing",
            logging::LogOutcome::Info,
            reason,
        );
        let _ = append_journal_entry(now_ticks, "agent-ssh-guessing", "observed", reason);
        match AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire)) {
            AutonomyMode::Off => continue,
            AutonomyMode::Advisory => {
                execute_planner_decision(now_ticks, PlannerDecision::QueueSshLockdown);
            }
            AutonomyMode::Staged | AutonomyMode::Full => match found {
                Guessing::Address(_) => {
                    enforce_ssh_block(now_ticks, found);
                }
                Guessing::Everywhere => {
                    execute_planner_decision(now_ticks, PlannerDecision::ApplySshLockdown);
                }
            },
        }
        acted = true;
    }
}

/// The memory watch's state; `mem guard` reads it.
static MEM_GUARD: spin::Mutex<super::mem_guard::Guard> =
    spin::Mutex::new(super::mem_guard::Guard::new());
/// Label of the last thing the watch did or said; empty = nothing yet.
static MEM_GUARD_LAST: spin::Mutex<&'static str> = spin::Mutex::new("");

fn memory_reading() -> super::mem_guard::Reading {
    use super::{allocator, llm_engine, resource};
    // The counters only: `resource::heap_pool` also walks the free list for
    // the largest block, which this once-a-second look does not need.
    let pool = |hs: allocator::HeapStats| {
        let total = hs.heap_end.saturating_sub(hs.heap_start) as u64;
        let used = hs.bytes_allocated.saturating_sub(hs.bytes_freed);
        (total, total.saturating_sub(used))
    };
    let (heap_total, heap_free) = pool(allocator::heap_stats());
    let (model_total, model_free) = pool(allocator::model_heap_stats());
    let (frames, _) = resource::frame_pool();
    let nested = super::svc::nested_pump_active();
    super::mem_guard::Reading {
        heap_total,
        heap_free,
        model_total,
        model_free,
        pages_can_shrink_to: resource::smallest_page_pool().filter(|&min| min < frames.total),
        // Under a script, an inference or a client wait (a nested pump) the
        // engine may not be touched, not even to ask (QEMU 2026-12-31: the
        // question panicked under a Python script).  Then the models count
        // as loaded and in use: the rule waits for the idle console and says
        // nothing meanwhile; the page pool still moves.
        planner_loaded: nested || llm_engine::planner_model_loaded(),
        coder_loaded: nested || llm_engine::coder_model_loaded(),
        // Not `model_work_in_flight`: that is true inside this very tick.
        model_busy: nested
            || llm_engine::inference_in_flight()
            || matches!(background_job_state(), BackgroundJobState::Running)
            || super::python::interpreter_busy(),
    }
}

/// Memory close to running out (2026-12-31, owner: "if the OS is close to mem
/// outrun the agent should step in ... in the background"): one step of
/// `mem_guard` per call, in both ticks like the SSH block, without a model.
/// The steps are the console's own (`mem pages`, `llm planner unload`, `llm
/// coder unload`) under the same autonomy tiers; the primary model, apps and
/// cameras are never touched.  QEMU-tested with a held heap, board-untested.
///
/// During an inference (`memory_watch_tick`, 2026-12-31 evening, owner: "make
/// the memory watch run during inference too") files may not be written
/// (EFS2 has no lock and the callback can sit inside a file read), so there
/// `report` is false: the page step is done and audited in the ring, and
/// its log, note and journal rows wait in `MEM_GUARD_OWED` for the next
/// tick outside an inference.
fn act_on_memory_shortage(now_ticks: u64, report: bool) -> bool {
    use super::mem_guard::{Decision, May, Step};
    const MIB: u64 = 1024 * 1024;
    if report {
        let owed = MEM_GUARD_OWED.lock().take();
        if let Some((decision, ok)) = owed {
            report_memory_step(now_ticks, decision, ok);
        }
    }
    let may = match AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire)) {
        AutonomyMode::Off => May::Off,
        AutonomyMode::Advisory => May::Advise,
        AutonomyMode::Staged => May::Staged,
        AutonomyMode::Full => May::Full,
    };
    let now_sec = now_ticks / crate::arch::aarch64::counter_frequency_hz().max(1);
    let reading = memory_reading();
    // The lock is dropped before anything is unloaded or written.
    let decision = MEM_GUARD.lock().step(&reading, may, now_sec);
    let Some(decision) = decision else {
        return false;
    };
    let ok = match decision {
        Decision::NothingLeft | Decision::Advise(_) => false,
        Decision::Do(step) => match step {
            Step::ShrinkPages(to) => match super::resource::resize_page_pool(to) {
                Ok(_) => {
                    audit::audit_log(
                        0,
                        audit::AuditAction::ConfigChange,
                        "mem/pages",
                        audit::AuditResult::Success,
                        (to / MIB) as u32,
                    );
                    true
                }
                Err(_) => false,
            },
            Step::UnloadCoder => super::llm_engine::unload_coder_model(),
            Step::UnloadPlanner => {
                super::llm_engine::unload_planner_model();
                !super::llm_engine::planner_model_loaded()
            }
        },
    };
    *MEM_GUARD_LAST.lock() = match decision {
        Decision::NothingLeft => "nothing-left",
        Decision::Advise(step) | Decision::Do(step) => step.label(),
    };
    if report {
        report_memory_step(now_ticks, decision, ok);
    } else {
        *MEM_GUARD_OWED.lock() = Some((decision, ok));
    }
    ok
}

/// What `act_on_memory_shortage` decided and did, still to be told: one slot,
/// because an inference holds at most the one page step.
static MEM_GUARD_OWED: spin::Mutex<Option<(super::mem_guard::Decision, bool)>> =
    spin::Mutex::new(None);

/// Log, console note, journal and policy row of one memory decision.  Writes
/// files: only from a tick where that is legal.
fn report_memory_step(now_ticks: u64, decision: super::mem_guard::Decision, ok: bool) {
    use super::mem_guard::{Decision, Step};
    let note = |label: &'static str, text: &str| {
        logging::log_system(now_ticks, "agent-mem", logging::LogOutcome::Info, label);
        crate::kernel::console_log::status_note(text);
    };
    match decision {
        Decision::NothingLeft => {
            note(
                "nothing-left",
                "agent: memory is short and nothing is left that the agent may give back (see 'mem advise')",
            );
            let _ = append_journal_entry(now_ticks, "agent-mem", "observed", "nothing-left");
        }
        Decision::Advise(step) => {
            note(
                step.label(),
                match step {
                    Step::ShrinkPages(_) => {
                        "agent: memory is short; advisory autonomy: 'mem pages <MiB>' would give the heap more (see 'mem advise')"
                    }
                    Step::UnloadCoder => {
                        "agent: memory is short; advisory autonomy: 'llm coder unload' would help (see 'mem advise')"
                    }
                    Step::UnloadPlanner => {
                        "agent: memory is short; advisory autonomy: 'llm planner unload' would help (see 'mem advise')"
                    }
                },
            );
            let _ = append_journal_entry(now_ticks, "agent-mem", "advised", step.label());
        }
        Decision::Do(step) => {
            note(
                step.label(),
                match (step, ok) {
                    (Step::ShrinkPages(_), true) => {
                        "agent: memory was short: page pool made smaller, the heap has the rest until the next start"
                    }
                    (Step::UnloadCoder, true) => {
                        "agent: memory was short: coder model unloaded ('llm coder open' loads it again)"
                    }
                    (Step::UnloadPlanner, true) => {
                        "agent: memory was short: planner model unloaded ('llm planner open' loads it again)"
                    }
                    (_, false) => "agent: memory is short: a step to give memory back did not work (see 'mem advise')",
                },
            );
            record_policy_action(now_ticks, "agent-mem", ok, step.label());
        }
    }
}

/// The memory watch alone, for the pump's inference callback (`svc_policy`
/// `mem_watch`): once a second, no event ingest (the recent-event ring is
/// not this caller's), no file write.  Under that nested pump the rule sees
/// the models as in use, so only the page step can happen.
pub fn memory_watch_tick(now_ticks: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !FEATURE_AVAILABLE
        || !INITIALIZED.load(Ordering::Acquire)
        || !ENABLED.load(Ordering::Acquire)
    {
        return;
    }
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let last = LAST.load(Ordering::Acquire);
    if last != 0 && now_ticks.wrapping_sub(last) < hz {
        return;
    }
    // Not when the agent's own tick started this inference.
    let Some(_running) = TickRunningGuard::try_take() else {
        return;
    };
    LAST.store(now_ticks, Ordering::Release);
    let _ = act_on_memory_shortage(now_ticks, false);
}

/// `mem guard`: (short now, shortages seen, steps done, last label).
pub fn memory_guard_status() -> (bool, u32, u32, &'static str) {
    let g = MEM_GUARD.lock();
    (g.short_now(), g.shortages, g.steps, *MEM_GUARD_LAST.lock())
}

/// Works with the firewall switched off too, and leaves it off.
fn enforce_ssh_block(now_ticks: u64, whom: Guessing) -> bool {
    let port = super::sshd::configured_port();
    let set = match whom {
        Guessing::Address(ip) => {
            firewall::apply_agent_ssh_address_block(port, u32::from_be_bytes(ip))
        }
        Guessing::Everywhere => firewall::apply_agent_ssh_lockdown(port),
    };
    refresh_firewall_guard_state();
    let Ok(id) = set else {
        return record_policy_action(
            now_ticks,
            "agent-ssh-lockdown",
            false,
            "firewall-rule-failed",
        );
    };
    SSH_BLOCK_CLOCKS.lock().restart(
        id,
        now_ticks / crate::arch::aarch64::counter_frequency_hz().max(1),
    );
    LAST_POLICY_TICK.store(now_ticks, Ordering::Release);
    record_policy_action(
        now_ticks,
        "agent-ssh-lockdown",
        true,
        match whom {
            Guessing::Address(_) => "ssh-address-drop-active",
            Guessing::Everywhere => "ssh-port-drop-active",
        },
    )
}

fn enforce_default_drop(now_ticks: u64) -> bool {
    refresh_firewall_guard_state();
    // A person switched it off: never back on by itself (2026-12-26).
    if !firewall::is_enabled() {
        return record_policy_action(now_ticks, "agent-default-drop", false, "firewall-off");
    }

    let result = match find_managed_default_drop_rule() {
        Some((rule_id, true)) => Ok(rule_id),
        Some((rule_id, false)) => firewall::set_rule_enabled(rule_id, true).map(|()| rule_id),
        None => {
            let mut rule = firewall::Rule::empty();
            rule.priority = DEFAULT_DROP_RULE_PRIORITY;
            rule.protocol = firewall::Protocol::Any;
            rule.action = firewall::Action::Drop;
            let comment_len = AGENT_DEFAULT_DROP_COMMENT
                .len()
                .min(firewall::RULE_COMMENT_LEN);
            rule.comment[..comment_len].copy_from_slice(&AGENT_DEFAULT_DROP_COMMENT[..comment_len]);
            rule.comment_len = comment_len as u8;
            firewall::add_rule_live(rule)
        }
    };

    match result {
        Ok(_) => {
            DEFAULT_DROP_ACTIVE.store(true, Ordering::Release);
            LAST_POLICY_TICK.store(now_ticks, Ordering::Release);
            record_policy_action(
                now_ticks,
                "agent-default-drop",
                true,
                "catch-all-drop-active",
            )
        }
        Err(_) => record_policy_action(
            now_ticks,
            "agent-default-drop",
            false,
            "firewall-rule-failed",
        ),
    }
}

fn maybe_remediate(
    now_ticks: u64,
    mode: AutonomyMode,
    auth_pressure: u32,
    security_pressure: u32,
    recent_events: &[logging::RecentEvent],
) {
    if mode == AutonomyMode::Off {
        return;
    }

    let security = security_candidate(mode, security_pressure);
    let mut candidates = [PlannerDecision::QueueDefaultDrop; 2];
    let mut candidate_count = 0usize;
    append_candidate(&mut candidates, &mut candidate_count, security);

    if candidate_count == 0 {
        return;
    }

    if let Some(decision) = llm_plan_decision(
        now_ticks,
        mode,
        auth_pressure,
        security_pressure,
        &candidates[..candidate_count],
        recent_events,
    ) {
        execute_planner_decision(now_ticks, decision);
        return;
    }

    LLM_PLANNER_FALLBACKS.fetch_add(1, Ordering::AcqRel);

    if let Some(decision) = security {
        execute_planner_decision(now_ticks, decision);
    }
}

fn collect_planner_events(
    planner_recent: &mut [logging::RecentEvent; PLANNER_RECENT_EVENT_MAX],
    planner_recent_count: &mut usize,
    event: &logging::RecentEvent,
) {
    if *planner_recent_count < planner_recent.len() {
        planner_recent[*planner_recent_count] = *event;
        *planner_recent_count += 1;
    } else {
        for index in 1..planner_recent.len() {
            planner_recent[index - 1] = planner_recent[index];
        }
        planner_recent[planner_recent.len() - 1] = *event;
    }
}

pub fn set_planning_budget_ms(planning_budget_ms: u32, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || planning_budget_ms < 5 {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    PLANNING_BUDGET_MS.store(planning_budget_ms, Ordering::Release);
    true
}

pub fn refresh_integrity_baseline(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    persist_integrity_baseline(now_ticks, "manual-refresh")
}

pub fn queue_background_integrity_refresh(now_ticks: u64) -> BackgroundJobQueueResult {
    queue_background_job(BackgroundJobKind::BaselineRefresh, now_ticks)
}

pub fn queue_background_time_sync(now_ticks: u64) -> BackgroundJobQueueResult {
    queue_background_job(BackgroundJobKind::TimeSync, now_ticks)
}

pub fn queue_background_weather_cache(now_ticks: u64) -> BackgroundJobQueueResult {
    queue_background_job(BackgroundJobKind::WeatherCache, now_ticks)
}

pub fn queue_background_medical_device(now_ticks: u64) -> BackgroundJobQueueResult {
    queue_background_job(BackgroundJobKind::MedicalDevice, now_ticks)
}

pub fn queue_background_workflow(workflow: &str, now_ticks: u64) -> BackgroundJobQueueResult {
    if !FEATURE_AVAILABLE
        || !INITIALIZED.load(Ordering::Acquire)
        || !ENABLED.load(Ordering::Acquire)
    {
        return BackgroundJobQueueResult::Rejected;
    }

    let kind = match workflow {
        "log" | "log-review" => BackgroundJobKind::WorkflowLog,
        "firewall" | "firewall-audit" => BackgroundJobKind::WorkflowFirewall,
        "scan" | "threat-scan" => BackgroundJobKind::WorkflowScan,
        "triage" | "error-triage" => BackgroundJobKind::WorkflowTriage,
        "all" => BackgroundJobKind::WorkflowAll,
        _ => return BackgroundJobQueueResult::Rejected,
    };
    queue_background_job(kind, now_ticks)
}

/// Outcome of [`run_workflow_foreground`].
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ForegroundWorkflowResult {
    /// The workflow ran to its end; its findings are in the journal.
    Ran,
    /// The workflow name is unknown to `run_workflow_now`.
    Failed,
    /// A background job is queued or running; nothing was started.
    Busy,
    /// The agent is unavailable or disabled, or the name is not a built-in.
    Rejected,
}

/// Run a built-in workflow NOW and return when it has finished
/// (2026-11-21).  For a plan or `dag` step: `queue_background_workflow`
/// only queues the job for when the console is idle, so a plan such as
/// "run the error triage workflow and summarize the findings" marked the
/// step done with nothing run, and the summary was written from the words
/// "queued background workflow" (QEMU `agent plan bench 3 run`, the first
/// end-to-end run of the bench).  A step's output has to be its result.
///
/// The background-job slot is claimed for the duration (compare-exchange to
/// `Running`), so the idle scheduler and the agent worker cannot start a
/// second workflow over the same pressure counters, and a job already
/// queued or running is reported as `Busy` instead of being overtaken.
/// No CPU admission check: that gate keeps NEW AUTONOMOUS work off a loaded
/// system, and this is work an operator's request is waiting on.
pub fn run_workflow_foreground(workflow: &str, now_ticks: u64) -> ForegroundWorkflowResult {
    if !FEATURE_AVAILABLE
        || !INITIALIZED.load(Ordering::Acquire)
        || !ENABLED.load(Ordering::Acquire)
    {
        return ForegroundWorkflowResult::Rejected;
    }
    let kind = match workflow {
        "log" | "log-review" => BackgroundJobKind::WorkflowLog,
        "firewall" | "firewall-audit" => BackgroundJobKind::WorkflowFirewall,
        "scan" | "threat-scan" => BackgroundJobKind::WorkflowScan,
        "triage" | "error-triage" => BackgroundJobKind::WorkflowTriage,
        "all" => BackgroundJobKind::WorkflowAll,
        _ => return ForegroundWorkflowResult::Rejected,
    };
    let current = BACKGROUND_JOB_STATE.load(Ordering::Acquire);
    if matches!(
        BackgroundJobState::from_raw(current),
        BackgroundJobState::Queued | BackgroundJobState::Running
    ) || BACKGROUND_JOB_STATE
        .compare_exchange(
            current,
            BackgroundJobState::Running as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return ForegroundWorkflowResult::Busy;
    }
    BACKGROUND_JOB_KIND.store(kind as u8, Ordering::Release);
    BACKGROUND_JOB_STARTED_TICK.store(now_ticks, Ordering::Release);
    BACKGROUND_JOB_FINISHED_TICK.store(0, Ordering::Release);
    let ok = run_workflow_now(workflow, now_ticks);
    BACKGROUND_JOB_STATE.store(
        if ok {
            BackgroundJobState::Succeeded as u8
        } else {
            BackgroundJobState::Failed as u8
        },
        Ordering::Release,
    );
    BACKGROUND_JOB_FINISHED_TICK.store(now_ticks, Ordering::Release);
    if ok {
        ForegroundWorkflowResult::Ran
    } else {
        ForegroundWorkflowResult::Failed
    }
}

pub fn run_workflow_now(workflow: &str, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE
        || !INITIALIZED.load(Ordering::Acquire)
        || !ENABLED.load(Ordering::Acquire)
    {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    let auth_pressure = AUTH_PRESSURE.load(Ordering::Acquire);
    let mut security_pressure = SECURITY_PRESSURE.load(Ordering::Acquire);

    match workflow {
        "log" | "log-review" => {
            execute_log_review(now_ticks, auth_pressure, security_pressure, &[]);
        }
        "firewall" | "firewall-audit" => execute_firewall_audit(now_ticks, &mut security_pressure),
        "scan" | "threat-scan" => execute_threat_scan(now_ticks, &mut security_pressure),
        "triage" | "error-triage" => {
            execute_error_triage(now_ticks, auth_pressure, security_pressure);
        }
        "all" => {
            execute_log_review(now_ticks, auth_pressure, security_pressure, &[]);
            // Cooperative yield between heavy workflow steps so the UART
            // console stays responsive during a multi-step "workflow all" run.
            if crate::arch::aarch64::get_core_id() == 0 {
                crate::kernel::cli::poll();
                crate::drivers::virtio_input::poll();
            }
            execute_firewall_audit(now_ticks, &mut security_pressure);
            if crate::arch::aarch64::get_core_id() == 0 {
                crate::kernel::cli::poll();
                crate::drivers::virtio_input::poll();
            }
            execute_threat_scan(now_ticks, &mut security_pressure);
            if crate::arch::aarch64::get_core_id() == 0 {
                crate::kernel::cli::poll();
                crate::drivers::virtio_input::poll();
            }
            if triage_needed(auth_pressure, security_pressure) {
                execute_error_triage(now_ticks, auth_pressure, security_pressure);
            }
        }
        _ => return false,
    }

    AUTH_PRESSURE.store(auth_pressure, Ordering::Release);
    SECURITY_PRESSURE.store(security_pressure, Ordering::Release);
    if AUTO_REMEDIATION_ENABLED {
        let mode = AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire));
        let _ = queue_async_remediation(mode, auth_pressure, security_pressure);
    } else {
        let mode = AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire));
        maybe_remediate(now_ticks, mode, auth_pressure, security_pressure, &[]);
    }
    true
}

pub fn save_config() -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut body = String::with_capacity(64);
    let _ = write!(
        &mut body,
        "enabled={}\nautonomy={}\nplanning_budget_ms={}\n",
        i32::from(ENABLED.load(Ordering::Acquire)),
        autonomy_label(AutonomyMode::from_raw(
            AUTONOMY_MODE.load(Ordering::Acquire)
        )),
        PLANNING_BUDGET_MS.load(Ordering::Acquire),
    );

    fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_ok()
}

pub fn load_config(now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let mut buf = [0u8; CONFIG_READ_MAX];
    let Ok(len) = fs::read_file_path(CONFIG_PATH, &mut buf) else {
        return false;
    };
    let Ok(raw) = str::from_utf8(&buf[..len]) else {
        return false;
    };

    let mut enabled = false;
    let mut autonomy = AutonomyMode::Off;
    let mut planning_budget_ms = DEFAULT_PLANNING_BUDGET_MS;

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();

        match key {
            "enabled" => enabled = value == "1" || value.eq_ignore_ascii_case("true"),
            "autonomy" => {
                if let Some(parsed) = parse_autonomy(value) {
                    autonomy = parsed;
                }
            }
            "planning_budget_ms" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    planning_budget_ms = parsed.max(5);
                }
            }
            _ => {}
        }
    }

    let resolved_autonomy = if enabled {
        if autonomy == AutonomyMode::Off {
            DEFAULT_AUTONOMY_MODE
        } else {
            autonomy
        }
    } else {
        AutonomyMode::Off
    };

    LAST_TICK.store(now_ticks, Ordering::Release);
    ENABLED.store(enabled, Ordering::Release);
    store_autonomy(resolved_autonomy as u8);
    PLANNING_BUDGET_MS.store(planning_budget_ms, Ordering::Release);
    if enabled {
        seed_workflow_timestamps(now_ticks);
    }
    refresh_firewall_guard_state();
    true
}

pub fn init_persistent_state(now_ticks: u64) -> bool {
    let config_exists = fs::resolve_path(CONFIG_PATH).ok().flatten().is_some();

    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ensure_storage_paths() {
        return false;
    }

    let restored = if config_exists {
        load_config(now_ticks)
    } else {
        LAST_TICK.store(now_ticks, Ordering::Release);
        ENABLED.store(DEFAULT_AGENT_ENABLED, Ordering::Release);
        store_autonomy(if DEFAULT_AGENT_ENABLED {
            DEFAULT_AUTONOMY_MODE as u8
        } else {
            AutonomyMode::Off as u8
        });
        PLANNING_BUDGET_MS.store(DEFAULT_PLANNING_BUDGET_MS, Ordering::Release);
        if DEFAULT_AGENT_ENABLED {
            seed_workflow_timestamps(now_ticks);
        }
        save_config()
    };
    if FORCE_BOOT_ACTIVE {
        ENABLED.store(true, Ordering::Release);
        if AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire)) == AutonomyMode::Off {
            store_autonomy(DEFAULT_AUTONOMY_MODE as u8);
        }
        seed_workflow_timestamps(now_ticks);
        let _ = save_config();
    }
    // degraded-review I-4 (2026-11-27): degraded is NOT first boot — the
    // config this read is the RAM store's default, not the operator's.
    // Force the most restrictive mode an active agent runs in (Advisory:
    // it recommends, it never executes); RAM only, never saved over the
    // operator's real config.
    if crate::kernel::persistence_policy::force_most_restrictive_autonomy(fs::persist_state())
        && matches!(
            AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire)),
            AutonomyMode::Staged | AutonomyMode::Full
        )
    {
        store_autonomy(AutonomyMode::Advisory as u8);
    }
    refresh_firewall_guard_state();
    restored
}

pub fn record_action(now_ticks: u64, action: &str, allowed: bool, reason: &str) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    if allowed {
        EXECUTED_ACTIONS.fetch_add(1, Ordering::AcqRel);
    } else {
        DENIED_ACTIONS.fetch_add(1, Ordering::AcqRel);
    }

    audit::audit_log(
        0,
        audit::AuditAction::ConfigChange,
        "agent-control",
        if allowed {
            audit::AuditResult::Success
        } else {
            audit::AuditResult::Denied
        },
        0,
    );

    // Keep counters and audit breadcrumbs on the console hot path, but avoid
    // synchronous journal persistence here because it can stall interactive
    // command execution under guest storage pressure.
    let _ = (action, reason);
    true
}

pub const fn feature_available() -> bool {
    FEATURE_AVAILABLE
}

pub fn init(now_ticks: u64) {
    LAST_TICK.store(now_ticks, Ordering::Release);
    ENABLED.store(false, Ordering::Release);
    INITIALIZED.store(FEATURE_AVAILABLE, Ordering::Release);
    store_autonomy(AutonomyMode::Off as u8);
    PLANNING_BUDGET_MS.store(DEFAULT_PLANNING_BUDGET_MS, Ordering::Release);
    QUEUED_ACTIONS.store(0, Ordering::Release);
    EXECUTED_ACTIONS.store(0, Ordering::Release);
    DENIED_ACTIONS.store(0, Ordering::Release);
    SERVICE_LOOPS.store(0, Ordering::Release);
    IDLE_LOOPS.store(0, Ordering::Release);
    JOURNAL_READY.store(false, Ordering::Release);
    OBSERVED_LOG_EVENTS.store(0, Ordering::Release);
    AUTH_PRESSURE.store(0, Ordering::Release);
    LOGIN_GUARD.lock().clear();
    SECURITY_PRESSURE.store(0, Ordering::Release);
    SSH_LOCKDOWN_PROPOSED.store(false, Ordering::Release);
    DEFAULT_DROP_PROPOSED.store(false, Ordering::Release);
    LAST_POLICY_TICK.store(0, Ordering::Release);
    LLM_PLANNER_DECISIONS.store(0, Ordering::Release);
    LLM_PLANNER_FALLBACKS.store(0, Ordering::Release);
    LAST_LLM_PLAN_TICK.store(0, Ordering::Release);
    WORKFLOW_RUNS.store(0, Ordering::Release);
    THREAT_SCAN_FINDINGS.store(0, Ordering::Release);
    LAST_LOG_REVIEW_TICK.store(0, Ordering::Release);
    LAST_FIREWALL_AUDIT_TICK.store(0, Ordering::Release);
    LAST_THREAT_SCAN_TICK.store(0, Ordering::Release);
    LAST_ERROR_TRIAGE_TICK.store(0, Ordering::Release);
    INTEGRITY_BASELINE_READY.store(false, Ordering::Release);
    INTEGRITY_ENTRY_COUNT.store(0, Ordering::Release);
    INTEGRITY_MISMATCHES.store(0, Ordering::Release);
    LAST_INTEGRITY_REFRESH_TICK.store(0, Ordering::Release);
    LLM_RELOAD_REMEDIATIONS.store(0, Ordering::Release);
    LAST_REMEDIATION_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_KIND.store(BackgroundJobKind::None as u8, Ordering::Release);
    BACKGROUND_JOB_STATE.store(BackgroundJobState::Idle as u8, Ordering::Release);
    BACKGROUND_JOB_QUEUED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_STARTED_TICK.store(0, Ordering::Release);
    BACKGROUND_JOB_FINISHED_TICK.store(0, Ordering::Release);
    TOOL_REGISTRY_READY.store(false, Ordering::Release);
    TOOL_COUNT.store(0, Ordering::Release);
    TOOL_INVOCATIONS.store(0, Ordering::Release);
    TOOL_INVOCATIONS_SUCCEEDED.store(0, Ordering::Release);
    TOOL_INVOCATIONS_DENIED.store(0, Ordering::Release);
    LAST_TIME_SYNC_TICK.store(0, Ordering::Release);
    TIME_SYNC_COUNT.store(0, Ordering::Release);
    TIME_SYNC_SUCCEEDED.store(0, Ordering::Release);
    LAST_WEATHER_UPDATE_TICK.store(0, Ordering::Release);
    WEATHER_UPDATE_COUNT.store(0, Ordering::Release);
    seed_workflow_timestamps(now_ticks);
    refresh_firewall_guard_state();

    // Initialize tool registry with builtin tools
    super::tool_registry::init_builtin_tools();
    TOOL_COUNT.store(super::tool_registry::tool_count() as u32, Ordering::Release);
    TOOL_REGISTRY_READY.store(true, Ordering::Release);
}

/// Drain logging's recent-event ring into the auth/security pressure
/// counters (stored before returning) and collect the planner batch.
/// Shared by `tick()` and `tick_pressure_only()` (2026-09-29, SVC).
fn ingest_recent_events(
    planner_recent: &mut [logging::RecentEvent; PLANNER_RECENT_EVENT_MAX],
    planner_recent_count: &mut usize,
) -> (u32, u32) {
    let mut auth_pressure = AUTH_PRESSURE.load(Ordering::Acquire);
    let mut security_pressure = SECURITY_PRESSURE.load(Ordering::Acquire);
    let mut saw_auth_pressure = false;
    let mut saw_security_pressure = false;
    let mut observed = 0u64;
    let mut recent = [logging::RecentEvent::empty(); RECENT_EVENT_BATCH_MAX];

    loop {
        if observed >= MAX_RECENT_EVENTS_PER_TICK {
            break;
        }
        let count = logging::drain_recent(&mut recent);
        if count == 0 {
            break;
        }

        let remaining = (MAX_RECENT_EVENTS_PER_TICK - observed) as usize;
        let take = core::cmp::min(count, remaining);
        observed = observed.wrapping_add(take as u64);
        for event in recent.iter().take(take) {
            collect_planner_events(planner_recent, planner_recent_count, event);
            match classify_recent_event(event) {
                AgentSignal::AuthPressure => {
                    AUTH_SIGNALS_SEEN.fetch_add(1, Ordering::Relaxed);
                    auth_pressure = auth_pressure.saturating_add(1);
                    saw_auth_pressure = true;
                }
                AgentSignal::AuthRecovery => {
                    auth_pressure = auth_pressure.saturating_sub(1);
                }
                AgentSignal::SecurityPressure => {
                    security_pressure = security_pressure.saturating_add(1);
                    saw_security_pressure = true;
                }
                AgentSignal::SecurityRecovery => {
                    security_pressure = security_pressure.saturating_sub(1);
                }
                AgentSignal::None => {}
            }
        }

        if count < RECENT_EVENT_BATCH_MAX || take < count {
            break;
        }
    }

    if observed > 0 {
        OBSERVED_LOG_EVENTS.fetch_add(observed, Ordering::AcqRel);
    }
    if !saw_auth_pressure {
        auth_pressure = auth_pressure.saturating_sub(PRESSURE_DECAY_STEP);
    }
    if !saw_security_pressure {
        security_pressure = security_pressure.saturating_sub(PRESSURE_DECAY_STEP);
    }

    AUTH_PRESSURE.store(auth_pressure, Ordering::Release);
    SECURITY_PRESSURE.store(security_pressure, Ordering::Release);
    (auth_pressure, security_pressure)
}

pub fn tick(now_ticks: u64) {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    if super::python::interpreter_busy() || super::python::foreground_gui_session_active() {
        return;
    }
    let Some(_running) = TickRunningGuard::try_take() else {
        return;
    };

    LAST_TICK.store(now_ticks, Ordering::Release);
    refresh_firewall_guard_state();
    lift_ssh_lockdown_when_due(now_ticks);
    // Background jobs always run on core 0 because the workflow functions
    // access non-thread-safe filesystem and logging globals.  The dedicated
    // agent worker (core 3) acts as a signal relay: it wakes core 0 via SEV
    // when a job is queued, ensuring prompt processing without cross-core
    // data races.
    // Guard: skip blocking background jobs (NTP/weather DNS loops) while the
    // user is actively typing.  This prevents a manually-triggered `time sync`
    // or `weather` command from stalling the UART console for the duration of
    // the DNS + TCP poll loops (~50 ms–2 s).  The job remains queued and will
    // be picked up on the next tick when the user has been idle for ≥2 s.
    if background_job_state() == BackgroundJobState::Queued {
        let kind = background_job_kind();
        let is_blocking_job = matches!(
            kind,
            BackgroundJobKind::TimeSync | BackgroundJobKind::WeatherCache
        );
        if is_blocking_job {
            let hz = crate::arch::aarch64::counter_frequency_hz();
            let idle_ticks = hz.saturating_mul(2);
            if crate::kernel::screensaver::recently_active(now_ticks, idle_ticks) {
                // User is active — defer blocking DNS/network job to next tick.
                return;
            }
        }
    }
    if process_background_job(now_ticks) {
        return;
    }
    if !ENABLED.load(Ordering::Acquire) {
        IDLE_LOOPS.fetch_add(1, Ordering::AcqRel);
        return;
    }

    SERVICE_LOOPS.fetch_add(1, Ordering::AcqRel);

    let mut planner_recent = [logging::RecentEvent::empty(); PLANNER_RECENT_EVENT_MAX];
    let mut planner_recent_count = 0usize;
    let (mut auth_pressure, mut security_pressure) =
        ingest_recent_events(&mut planner_recent, &mut planner_recent_count);
    // Before the pause for a person who types: that must not keep SSH open.
    if act_on_ssh_guessing(now_ticks) {
        auth_pressure = AUTH_PRESSURE.load(Ordering::Acquire);
    }
    let _ = act_on_memory_shortage(now_ticks, true);

    if user_recently_active(now_ticks) {
        return;
    }

    run_scheduled_workflows(
        now_ticks,
        &mut auth_pressure,
        &mut security_pressure,
        &planner_recent[..planner_recent_count],
    );

    AUTH_PRESSURE.store(auth_pressure, Ordering::Release);
    SECURITY_PRESSURE.store(security_pressure, Ordering::Release);

    if AUTO_REMEDIATION_ENABLED {
        consume_async_remediation(now_ticks, security_pressure);
    }

    // Rate-limit LLM-driven remediation.  LLM inference is a blocking call
    // on the cooperative kernel thread.  Without a minimum interval the
    // planner fires on every tick while pressure stays elevated, dominating
    // core 0.  Allow at most one remediation call per REMEDIATE_MIN_INTERVAL_SECS.
    if AUTO_REMEDIATION_ENABLED {
        let last_remediate = LAST_REMEDIATION_TICK.load(Ordering::Acquire);
        let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
        let remediate_cooldown = hz.saturating_mul(REMEDIATE_MIN_INTERVAL_SECS);
        if last_remediate == 0 || now_ticks.saturating_sub(last_remediate) >= remediate_cooldown {
            let mode = AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire));
            if queue_async_remediation(mode, auth_pressure, security_pressure) {
                // Record when we queued the async request; next request is rate-limited.
                LAST_REMEDIATION_TICK.store(now_ticks, Ordering::Release);
            }
        }
    }
}

pub fn set_enabled(enabled: bool, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    ENABLED.store(enabled, Ordering::Release);
    if enabled {
        seed_workflow_timestamps(now_ticks);
        if AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire)) == AutonomyMode::Off {
            store_autonomy(DEFAULT_AUTONOMY_MODE as u8);
        }
    } else {
        store_autonomy(AutonomyMode::Off as u8);
        clear_transient_state();
    }
    true
}

pub fn set_autonomy_mode(mode: AutonomyMode, now_ticks: u64) -> bool {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }
    // degraded-review I-4 (2026-11-27): while persistence is OFF the
    // operator's persisted restriction is unreadable; nothing above
    // Advisory (recommend, never act) may be selected until it mounts.
    if crate::kernel::persistence_policy::force_most_restrictive_autonomy(fs::persist_state())
        && matches!(mode, AutonomyMode::Staged | AutonomyMode::Full)
    {
        return false;
    }

    LAST_TICK.store(now_ticks, Ordering::Release);
    store_autonomy(mode as u8);
    ENABLED.store(mode != AutonomyMode::Off, Ordering::Release);
    if mode == AutonomyMode::Off {
        clear_transient_state();
    } else {
        seed_workflow_timestamps(now_ticks);
    }
    true
}

/// Record the outcome of a `tool_registry::invoke_tool` call so the
/// `tool_invocations*` status counters reflect reality (previously the
/// counters existed but nothing ever incremented them).
pub fn record_tool_invocation(succeeded: bool, denied: bool) {
    TOOL_INVOCATIONS.fetch_add(1, Ordering::AcqRel);
    if succeeded {
        TOOL_INVOCATIONS_SUCCEEDED.fetch_add(1, Ordering::AcqRel);
    }
    if denied {
        TOOL_INVOCATIONS_DENIED.fetch_add(1, Ordering::AcqRel);
    }
}

pub fn status() -> AgentControlStatus {
    refresh_firewall_guard_state();
    AgentControlStatus {
        available: FEATURE_AVAILABLE,
        initialized: INITIALIZED.load(Ordering::Acquire),
        enabled: ENABLED.load(Ordering::Acquire),
        autonomy_mode: AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire)),
        registered_agents: if FEATURE_AVAILABLE {
            DEFAULT_REGISTERED_AGENTS
        } else {
            0
        },
        planning_budget_ms: PLANNING_BUDGET_MS.load(Ordering::Acquire),
        queued_actions: QUEUED_ACTIONS.load(Ordering::Acquire),
        executed_actions: EXECUTED_ACTIONS.load(Ordering::Acquire),
        denied_actions: DENIED_ACTIONS.load(Ordering::Acquire),
        journal_ready: JOURNAL_READY.load(Ordering::Acquire),
        service_loops: SERVICE_LOOPS.load(Ordering::Acquire),
        idle_loops: IDLE_LOOPS.load(Ordering::Acquire),
        last_tick: LAST_TICK.load(Ordering::Acquire),
        observed_log_events: OBSERVED_LOG_EVENTS.load(Ordering::Acquire),
        ssh_lockdown_active: ssh_block_active(),
        default_drop_active: DEFAULT_DROP_ACTIVE.load(Ordering::Acquire),
        last_policy_tick: LAST_POLICY_TICK.load(Ordering::Acquire),
        llm_planner_ready: llm_planner_ready(),
        llm_planner_decisions: LLM_PLANNER_DECISIONS.load(Ordering::Acquire),
        llm_planner_fallbacks: LLM_PLANNER_FALLBACKS.load(Ordering::Acquire),
        last_llm_plan_tick: LAST_LLM_PLAN_TICK.load(Ordering::Acquire),
        workflow_runs: WORKFLOW_RUNS.load(Ordering::Acquire),
        threat_scan_findings: THREAT_SCAN_FINDINGS.load(Ordering::Acquire),
        last_log_review_tick: LAST_LOG_REVIEW_TICK.load(Ordering::Acquire),
        last_firewall_audit_tick: LAST_FIREWALL_AUDIT_TICK.load(Ordering::Acquire),
        last_threat_scan_tick: LAST_THREAT_SCAN_TICK.load(Ordering::Acquire),
        last_error_triage_tick: LAST_ERROR_TRIAGE_TICK.load(Ordering::Acquire),
        integrity_baseline_ready: INTEGRITY_BASELINE_READY.load(Ordering::Acquire),
        integrity_entries: INTEGRITY_ENTRY_COUNT.load(Ordering::Acquire),
        integrity_mismatches: INTEGRITY_MISMATCHES.load(Ordering::Acquire),
        last_integrity_refresh_tick: LAST_INTEGRITY_REFRESH_TICK.load(Ordering::Acquire),
        llm_reload_remediations: LLM_RELOAD_REMEDIATIONS.load(Ordering::Acquire),
        last_remediation_tick: LAST_REMEDIATION_TICK.load(Ordering::Acquire),
        background_job_kind: background_job_kind(),
        background_job_state: background_job_state(),
        background_job_queued_tick: BACKGROUND_JOB_QUEUED_TICK.load(Ordering::Acquire),
        background_job_started_tick: BACKGROUND_JOB_STARTED_TICK.load(Ordering::Acquire),
        background_job_finished_tick: BACKGROUND_JOB_FINISHED_TICK.load(Ordering::Acquire),
        tool_registry_ready: TOOL_REGISTRY_READY.load(Ordering::Acquire),
        tool_count: TOOL_COUNT.load(Ordering::Acquire),
        tool_invocations: TOOL_INVOCATIONS.load(Ordering::Acquire),
        tool_invocations_succeeded: TOOL_INVOCATIONS_SUCCEEDED.load(Ordering::Acquire),
        tool_invocations_denied: TOOL_INVOCATIONS_DENIED.load(Ordering::Acquire),
        last_time_sync_tick: LAST_TIME_SYNC_TICK.load(Ordering::Acquire),
        time_sync_count: TIME_SYNC_COUNT.load(Ordering::Acquire),
        time_sync_succeeded: TIME_SYNC_SUCCEEDED.load(Ordering::Acquire),
        last_weather_update_tick: LAST_WEATHER_UPDATE_TICK.load(Ordering::Acquire),
        weather_update_count: WEATHER_UPDATE_COUNT.load(Ordering::Acquire),
    }
}

/// Nested-pump agent slice (2026-09-29, SVC / agent-control-plane-v02).
/// `tick()` is suspended while a script or foreground GUI owns core 0 — on a
/// kiosk-style clinical device that is the normal state — which disabled the
/// auth-failure → SSH-lockdown response for its whole duration.  This runs
/// only the lightweight part: log ingestion, pressure accounting and the
/// deterministic auth candidate (the same decision path `consume_async`_
/// remediation falls back to), through `execute_planner_decision` so every
/// autonomy/HITL rule AGENT adds there applies unchanged.  1 Hz like `tick()`.
pub fn tick_pressure_only(now_ticks: u64) {
    if !FEATURE_AVAILABLE
        || !INITIALIZED.load(Ordering::Acquire)
        || !ENABLED.load(Ordering::Acquire)
    {
        return;
    }
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let last = LAST_PRESSURE_TICK.load(Ordering::Acquire);
    if last != 0 && now_ticks.wrapping_sub(last) < hz {
        return;
    }
    let Some(_running) = TickRunningGuard::try_take() else {
        return;
    };
    LAST_PRESSURE_TICK.store(now_ticks, Ordering::Release);
    PRESSURE_ONLY_TICKS.fetch_add(1, Ordering::AcqRel);
    refresh_firewall_guard_state();
    lift_ssh_lockdown_when_due(now_ticks);
    let mut planner_recent = [logging::RecentEvent::empty(); PLANNER_RECENT_EVENT_MAX];
    let mut planner_recent_count = 0usize;
    let _ = ingest_recent_events(&mut planner_recent, &mut planner_recent_count);
    if act_on_ssh_guessing(now_ticks) {
        PRESSURE_ONLY_ACTIONS.fetch_add(1, Ordering::AcqRel);
    }
    if act_on_memory_shortage(now_ticks, true) {
        PRESSURE_ONLY_ACTIONS.fetch_add(1, Ordering::AcqRel);
    }
}

/// (most tries of one address, tries toward the whole port), `svc status`.
pub fn slow_ssh_guesses(now_ticks: u64) -> (usize, usize) {
    let now_sec = now_ticks / crate::arch::aarch64::counter_frequency_hz().max(1);
    let mut guard = LOGIN_GUARD.lock();
    (guard.slow_tries(now_sec), guard.spread_tries(now_sec))
}

static AUTH_SIGNALS_SEEN: AtomicU64 = AtomicU64::new(0);

/// Auth-failure signals ingested since boot (svc status diagnostics).
pub fn auth_signals_seen() -> u64 {
    AUTH_SIGNALS_SEEN.load(Ordering::Relaxed)
}

/// Current auth-failure pressure (svc status diagnostics).
pub fn auth_pressure() -> u32 {
    AUTH_PRESSURE.load(Ordering::Acquire)
}

pub fn pressure_only_stats() -> (u64, u64) {
    (
        PRESSURE_ONLY_TICKS.load(Ordering::Acquire),
        PRESSURE_ONLY_ACTIONS.load(Ordering::Acquire),
    )
}
