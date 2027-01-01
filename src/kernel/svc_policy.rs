//! Pure policy for the service pump — contract C-SVC (2026-09-29 gap review,
//! workstream SVC; core-kernel-02, reliability-resilience-05, networking-16,
//! python-runtime-gui-02).
//!
//! Leaf module: `core` only, no kernel imports, so `tests/kernel_unit_tests.rs`
//! can `#[path]`-mount it.  The impure half (the actual polls) is
//! `kernel::svc`.
//!
//! WHY a per-origin plan: the pump runs nested inside a `MicroPython` bytecode
//! loop, inside the LLM per-layer callback (while `llm_engine::ENGINE` is
//! mutably borrowed), inside GUI idle waits and inside client wait loops.
//! Each parent holds state that a full main-loop pass would re-enter — the
//! SSH shell dispatches CLI commands that start Python, the camera streamer
//! draws to the framebuffer the GUI owns — so nested origins get a reduced
//! plan: transport-level SSH only, no camstream, no blocking DHCP
//! re-acquire, rate-limited listener passes.

use core::sync::atomic::{AtomicBool, Ordering};

/// Who is calling the pump.  Discriminants index the per-origin stats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PumpOrigin {
    /// `task_service_io` on the core-0 scheduler (20 Hz).
    MainLoop = 0,
    /// `MICROPY_VM_HOOK_LOOP/RETURN` and the blocking `input()` wait.
    PythonVmHook = 1,
    /// `llm_engine` per-layer progress callback.
    InferenceCallback = 2,
    /// Python `nexusai_gui_idle_wait`, Rust WM and `agent_ui` modal loops.
    GuiEventLoop = 3,
    /// DNS/NTP/DHCP/HTTPS/gRPC/camstream client wait loops (`svc::wait_until`).
    ClientWait = 4,
}

pub const PUMP_ORIGIN_COUNT: usize = 5;

impl PumpOrigin {
    pub const ALL: [PumpOrigin; PUMP_ORIGIN_COUNT] = [
        PumpOrigin::MainLoop,
        PumpOrigin::PythonVmHook,
        PumpOrigin::InferenceCallback,
        PumpOrigin::GuiEventLoop,
        PumpOrigin::ClientWait,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            PumpOrigin::MainLoop => "main",
            PumpOrigin::PythonVmHook => "py-hook",
            PumpOrigin::InferenceCallback => "llm",
            PumpOrigin::GuiEventLoop => "gui",
            PumpOrigin::ClientWait => "client-wait",
        }
    }
}

/// How much of the SSH daemon a pump pass may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SshdMode {
    /// Not at all.
    Off,
    /// Accept, key exchange, authentication, keep-alive, deadlines and
    /// output flush — but never dispatch a CLI command (shell line, exec,
    /// SFTP): those would re-enter the CLI/Python/LLM the pump is nested in.
    TransportOnly,
    /// Everything (main loop with no foreground script/GUI).
    Full,
}

/// What one pump call may service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PumpPlan {
    /// Drain NIC RX / TCP timers on every call (client waits need their own
    /// connection's bytes on each iteration).
    pub net_every_call: bool,
    /// Drain NIC RX / TCP timers on a listener pass.
    pub net_on_pass: bool,
    /// gRPC, HTTPS/FHIR, MLLP, DICOM, IEEE 11073 listeners.
    pub listeners: bool,
    pub sshd: SshdMode,
    /// `dhcp::poll` (may block in the expiry re-acquire).
    pub dhcp_full: bool,
    /// `dhcp::poll_renewal_only` (non-blocking renew/rebind).
    pub dhcp_renew_only: bool,
    /// `camstream::poll` — draws to the framebuffer, main loop only.
    pub camstream: bool,
    /// `agent_control::tick_pressure_only` (auth-pressure → SSH lockdown).
    pub agent_pressure: bool,
    /// `agent_control::memory_watch_tick`: the memory watch alone, where the
    /// whole pressure tick may not run (2026-12-31).
    pub mem_watch: bool,
    /// Listener passes at most once per `svc` nested period.
    pub rate_limited: bool,
}

impl PumpPlan {
    pub const IDLE: PumpPlan = PumpPlan {
        net_every_call: false,
        net_on_pass: false,
        listeners: false,
        sshd: SshdMode::Off,
        dhcp_full: false,
        dhcp_renew_only: false,
        camstream: false,
        agent_pressure: false,
        mem_watch: false,
        rate_limited: false,
    };

    pub fn is_idle(&self) -> bool {
        *self == PumpPlan::IDLE
    }
}

const MAIN_PLAN: PumpPlan = PumpPlan {
    net_every_call: true,
    net_on_pass: true,
    listeners: true,
    sshd: SshdMode::Full,
    dhcp_full: true,
    dhcp_renew_only: false,
    camstream: true,
    agent_pressure: false,
    mem_watch: false,
    rate_limited: false,
};

const FOREGROUND_PLAN: PumpPlan = PumpPlan {
    net_every_call: false,
    net_on_pass: true,
    listeners: true,
    sshd: SshdMode::TransportOnly,
    dhcp_full: false,
    dhcp_renew_only: true,
    camstream: false,
    agent_pressure: true,
    mem_watch: false,
    rate_limited: true,
};

const CLIENT_WAIT_PLAN: PumpPlan = PumpPlan {
    net_every_call: true,
    net_on_pass: true,
    listeners: true,
    sshd: SshdMode::TransportOnly,
    dhcp_full: false,
    dhcp_renew_only: false,
    camstream: false,
    agent_pressure: false,
    mem_watch: false,
    rate_limited: true,
};

/// Decide what `origin` may service.
///
/// `foreground_busy` = a `MicroPython` exec, a foreground GUI session or a
/// focused WM window is active.  `nested_enabled` = `svc nested on|off`
/// (board A/B knob); `off` restores the pre-2026-09-29 behaviour exactly:
/// nothing runs while foreground-busy, client waits only drain the NIC.
pub fn plan_for(origin: PumpOrigin, foreground_busy: bool, nested_enabled: bool) -> PumpPlan {
    match origin {
        PumpOrigin::MainLoop if !foreground_busy => MAIN_PLAN,
        PumpOrigin::ClientWait => {
            if nested_enabled {
                CLIENT_WAIT_PLAN
            } else {
                PumpPlan {
                    net_every_call: true,
                    ..PumpPlan::IDLE
                }
            }
        }
        _ if !nested_enabled => PumpPlan::IDLE,
        // The per-layer callback runs inside ENGINE.with_mut and possibly on
        // an operator console command while the core-3 agent worker is live:
        // the agent tick shares the log recent-event ring with that worker.
        // The memory watch alone does run there: it reads counters, moves
        // the heap / page-pool boundary and writes no file (2026-12-31).
        PumpOrigin::InferenceCallback => PumpPlan {
            agent_pressure: false,
            mem_watch: true,
            ..FOREGROUND_PLAN
        },
        // PythonVmHook, GuiEventLoop, and a MainLoop call that finds the
        // foreground busy (defensive — the main loop does not normally run
        // while core 0 is inside a script/GUI/inference).
        _ => FOREGROUND_PLAN,
    }
}

/// `svc nested off` on a busy foreground restores the pre-SVC gate: the
/// `MainLoop` pump is idle, so `ServiceIo` is idle BY DESIGN and must be stall-
/// exempt (the old `task_service_io` gate set this; FAULT T9).  Without it the
/// critical service escalated to a safe reset ~10 s later (SVC final review
/// I5, 2026-09-30).
pub fn service_io_exempt(origin: PumpOrigin, foreground_busy: bool, nested_enabled: bool) -> bool {
    origin == PumpOrigin::MainLoop && foreground_busy && !nested_enabled
}

/// Only core 0 runs pump steps: the NIC rings, the `TcpServer` tables and all
/// listener state are core-0 state.  (Before 2026-09-29 the core-3 agent
/// worker's DNS/NTP background jobs called `net::poll` concurrently with core
/// 0's `task_service_io` — two drainers on one descriptor ring.)
pub fn pump_allowed_on_core(core_id: u64) -> bool {
    core_id == 0
}

// ── Wrapping-safe tick arithmetic (CNTVCT) ────────────────────────────────

/// Milliseconds → counter ticks, exact (u128) and saturating.
pub fn ms_to_ticks(ms: u64, freq_hz: u64) -> u64 {
    let t = (u128::from(freq_hz) * u128::from(ms)) / 1000;
    if t > u128::from(u64::MAX) {
        u64::MAX
    } else {
        t as u64
    }
}

/// Counter ticks → microseconds, exact (u128) and saturating; 0 when the
/// frequency is unknown.
pub fn ticks_to_us(ticks: u64, freq_hz: u64) -> u64 {
    if freq_hz == 0 {
        return 0;
    }
    let us = (u128::from(ticks) * 1_000_000) / u128::from(freq_hz);
    if us > u128::from(u64::MAX) {
        u64::MAX
    } else {
        us as u64
    }
}

/// Deadline `ms` after `now` (wraps with the counter).
pub fn deadline_after(now: u64, ms: u64, freq_hz: u64) -> u64 {
    now.wrapping_add(ms_to_ticks(ms, freq_hz))
}

/// True once `now` is at or past `deadline` (two's-complement half-range
/// test, same trick as scheduler.rs `dispatch_due_on_cpu`).
pub fn deadline_reached(now: u64, deadline: u64) -> bool {
    now.wrapping_sub(deadline) < (1u64 << 63)
}

/// Rate gate: open when `last == 0` (never ran) or `period` ticks elapsed.
pub fn gate_open(now: u64, last: u64, period: u64) -> bool {
    last == 0 || now.wrapping_sub(last) >= period
}

/// CR+LF collapse for console input (2026-11-16 board transcript: the first
/// `input()` of a generated script returned an empty line).  The console
/// line editor ends a command on the CR of a CR+LF terminal and runs it
/// synchronously, so the LF was still in the UART FIFO when the script's
/// first `input()` read it.  The LF half of a CR+LF pair is the tail of a
/// line already ended, never a line of its own.  LF-only and CR-only
/// terminals are unaffected: they never put a LF right after a CR.
pub fn is_crlf_tail(prev_was_cr: bool, byte: u8) -> bool {
    prev_was_cr && byte == b'\n'
}

// ── Latency accounting (svc status / ADR evidence) ─────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatencyStats {
    pub count: u64,
    pub max_ticks: u64,
    pub total_ticks: u64,
}

impl LatencyStats {
    pub const fn new() -> Self {
        Self {
            count: 0,
            max_ticks: 0,
            total_ticks: 0,
        }
    }

    pub fn record(&mut self, ticks: u64) {
        self.count = self.count.saturating_add(1);
        self.total_ticks = self.total_ticks.saturating_add(ticks);
        if ticks > self.max_ticks {
            self.max_ticks = ticks;
        }
    }

    pub fn mean_ticks(&self) -> u64 {
        if self.count == 0 {
            0
        } else {
            self.total_ticks / self.count
        }
    }
}

/// Worst gap between two consecutive listener passes — the "worst-case
/// service latency" the ADR records.  The first pass only arms the tracker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GapTracker {
    pub last_pass: u64,
    pub max_gap_ticks: u64,
}

impl GapTracker {
    pub const fn new() -> Self {
        Self {
            last_pass: 0,
            max_gap_ticks: 0,
        }
    }

    pub fn record_pass(&mut self, now: u64) {
        if self.last_pass != 0 {
            let gap = now.wrapping_sub(self.last_pass);
            if gap < (1u64 << 63) && gap > self.max_gap_ticks {
                self.max_gap_ticks = gap;
            }
        }
        self.last_pass = now;
    }

    pub fn reset(&mut self, now: u64) {
        self.last_pass = now;
        self.max_gap_ticks = 0;
    }
}

// ── Per-step re-entrancy guard ─────────────────────────────────────────────

/// RAII claim on a pump step.  A step already on the stack (e.g. `sshd::poll`
/// running an SSH-launched script that reaches the VM hook) is skipped
/// instead of re-entered.  `panic = "abort"` on dev/release, so Drop only
/// runs on normal scope exit.
pub struct StepGuard {
    flag: &'static AtomicBool,
}

impl StepGuard {
    pub fn try_take(flag: &'static AtomicBool) -> Option<StepGuard> {
        match flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Some(StepGuard { flag }),
            Err(_) => None,
        }
    }
}

impl Drop for StepGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

// ── Per-exec script budget + interrupt decision (2026-09-29, SVC —
// python-runtime-gui-03, agent-control-plane-08, reliability-resilience-v04;
// THREAT_MODEL row D "bounded plugin runtime") ────────────────────────────

/// A budget-interrupted script that swallows `KeyboardInterrupt` (`except:` /
/// `except BaseException`) is re-interrupted at this cadence…
pub const REINTERRUPT_MS: u64 = 250;
/// …and force-aborted (`mp_sched_vm_abort`, uncatchable) this long after the
/// first interrupt.
pub const ABORT_GRACE_MS: u64 = 2_000;
/// Default wall-clock budget for agent-generated non-GUI scripts (`svc
/// budget agent <ms>`; owner decision in the plan).
pub const DEFAULT_AGENT_SCRIPT_BUDGET_MS: u64 = 30_000;
/// The background GUI keep-alive poll re-runs a tiny script each tick.
pub const BACKGROUND_POLL_BUDGET_MS: u64 = 500;

/// Console input-line cap for agent-GENERATED interactive scripts
/// (2026-10-19 endless-echo incident: `def console(): while True:
/// print(input())` — no exit path, and interactive scripts carry no
/// wall-clock budget BY DESIGN because they wait on a human, so the run
/// never ended).  64 lines is far beyond any counted task (the review
/// gate pushes those to `for _ in range(N):`, N ≤ 99 but in practice
/// single digits) and only ever fires on a script whose input loop is
/// out of control.  Operator-typed scripts are uncapped.
pub const GENERATED_SCRIPT_INPUT_LINE_CAP: u32 = 64;

/// CPU-time budget for agent-generated console scripts (same incident,
/// residual class): a script that spins WITHOUT reading input
/// (`while True: print(1)`) never touches the line cap, and interactive
/// scripts take no wall-clock budget.  CPU time excludes the `input()`
/// wait (see `note_input_wait_begin/end`), so a slow human typist never
/// counts against the script — only actual bytecode execution does.
/// 60 s of pure compute is orders of magnitude past any legitimate
/// generated console script.
pub const GENERATED_SCRIPT_CPU_BUDGET_MS: u64 = 60_000;

/// Returned to C (`nexusai_vm_hook_c)`: discriminants are the FFI contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum HookAction {
    Continue = 0,
    Interrupt = 1,
    Abort = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    None,
    CtrlC,
    Budget,
    /// No sign of life for as long as the app's profile allows (2026-12-25).
    Hang,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptOutcome {
    pub reason: StopReason,
    pub aborted: bool,
    pub budget_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptRun {
    active: bool,
    deadline: Option<u64>,
    budget_ms: Option<u64>,
    reason: StopReason,
    first_interrupt: u64,
    last_interrupt: u64,
    interrupts: u32,
    aborted: bool,
    /// Background-GUI keep-alive exec (SVC final review I1): never
    /// interrupted, never reads the console.
    background: bool,
    /// Remaining console input lines before a Budget interrupt arms
    /// (`with_input_line_budget`; None = uncapped).  See
    /// `GENERATED_SCRIPT_INPUT_LINE_CAP`.
    input_lines_left: Option<u32>,
    /// CPU-time accounting (2026-10-19, `GENERATED_SCRIPT_CPU_BUDGET_MS)`:
    /// `started` is the begin tick, `wait_spent` accumulates ticks blocked
    /// in the `input()` wait, `wait_started` is Some while a wait is open.
    /// CPU time = now - started - `wait_spent` - open wait.
    started: u64,
    cpu_budget_ms: Option<u64>,
    wait_started: Option<u64>,
    wait_spent: u64,
    /// `on-hang` of an app the device itself started: seconds, last sign of
    /// life.
    hang_s: Option<u32>,
    alive_at: u64,
}

impl ScriptRun {
    pub const fn idle() -> Self {
        Self {
            active: false,
            deadline: None,
            budget_ms: None,
            reason: StopReason::None,
            first_interrupt: 0,
            last_interrupt: 0,
            interrupts: 0,
            aborted: false,
            background: false,
            input_lines_left: None,
            started: 0,
            cpu_budget_ms: None,
            wait_started: None,
            wait_spent: 0,
            hang_s: None,
            alive_at: 0,
        }
    }

    /// The `cli::poll` background-GUI keep-alive step.  Not an operator script:
    /// a 500 ms budget `KeyboardInterrupt` (slow _step, a GC pass) or a Ctrl-C
    /// meant for the CLI prompt used to stop or freeze the clinical app.
    pub fn begin_background(_now: u64) -> Self {
        Self {
            active: true,
            background: true,
            ..Self::idle()
        }
    }

    /// Whether the VM hook may consume console bytes looking for Ctrl-C.
    pub fn reads_console(&self) -> bool {
        self.active && !self.background
    }

    pub fn begin(now: u64, budget_ms: Option<u64>, freq_hz: u64) -> Self {
        Self {
            active: true,
            deadline: budget_ms.map(|ms| deadline_after(now, ms, freq_hz)),
            budget_ms,
            started: now,
            ..Self::idle()
        }
    }

    /// Cap the console input lines this run may consume (builder on
    /// `begin`; `GENERATED_SCRIPT_INPUT_LINE_CAP` explains why).  A run that
    /// exhausts the cap gets a Budget interrupt, delivered to the script as
    /// `KeyboardInterrupt` from its next `input()` read.
    pub fn with_input_line_budget(mut self, lines: u32) -> Self {
        self.input_lines_left = Some(lines);
        self
    }

    /// Cap the CPU time this run may burn (builder on `begin`;
    /// `GENERATED_SCRIPT_CPU_BUDGET_MS` explains why).  Time blocked in the
    /// `input()` wait is excluded, so interactive scripts waiting on a human
    /// never accrue against the budget.
    pub fn with_cpu_budget_ms(mut self, ms: u64) -> Self {
        self.cpu_budget_ms = Some(ms);
        self
    }

    /// Stop the run after `secs` seconds without [`Self::note_alive`].
    pub fn with_hang(mut self, secs: u32) -> Self {
        self.hang_s = Some(secs);
        self.alive_at = self.started;
        self
    }

    pub fn note_alive(&mut self, now: u64) {
        self.alive_at = now;
    }

    fn hung(&self, now: u64, freq_hz: u64) -> bool {
        self.active
            && self.hang_s.is_some_and(|s| {
                now.wrapping_sub(self.alive_at) >= ms_to_ticks(u64::from(s) * 1000, freq_hz)
            })
    }

    /// The script entered / left the blocking `input()` wait (python.rs
    /// `nexusai_uart_read_byte` brackets the wait with these).  No-ops for
    /// inactive runs; nested begins are ignored (single-console reality).
    pub fn note_input_wait_begin(&mut self, now: u64) {
        if self.active && self.wait_started.is_none() {
            self.wait_started = Some(now);
        }
    }

    pub fn note_input_wait_end(&mut self, now: u64) {
        if let Some(s) = self.wait_started.take() {
            self.wait_spent = self.wait_spent.saturating_add(now.wrapping_sub(s));
        }
    }

    /// Ticks of actual bytecode execution so far (elapsed minus every
    /// input wait, including the currently open one).
    fn cpu_ticks(&self, now: u64) -> u64 {
        let mut waited = self.wait_spent;
        if let Some(s) = self.wait_started {
            waited = waited.saturating_add(now.wrapping_sub(s));
        }
        now.wrapping_sub(self.started).saturating_sub(waited)
    }

    fn cpu_budget_exceeded(&self, now: u64, freq_hz: u64) -> bool {
        if !self.active || self.background {
            return false;
        }
        match self.cpu_budget_ms {
            Some(ms) => self.cpu_ticks(now) >= ms_to_ticks(ms, freq_hz),
            None => false,
        }
    }

    /// The running script consumed one console input line (python.rs byte
    /// reader counts line terminators).  On exhaustion this arms the Budget
    /// interrupt; `take_input_interrupt` then ends the `input()` wait from
    /// the script's next read.  No-op for background, inactive, aborted, or
    /// uncapped runs, and never overwrites an interrupt already in flight.
    pub fn note_input_line(&mut self, now: u64) {
        if !self.active || self.background || self.aborted {
            return;
        }
        if let Some(left) = self.input_lines_left {
            let left = left.saturating_sub(1);
            self.input_lines_left = Some(left);
            if left == 0 && self.interrupts == 0 {
                self.mark_interrupt(now, StopReason::Budget);
            }
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn interrupts(&self) -> u32 {
        self.interrupts
    }

    pub fn budget_exceeded(&self, now: u64) -> bool {
        self.active && matches!(self.deadline, Some(d) if deadline_reached(now, d))
    }

    fn mark_interrupt(&mut self, now: u64, reason: StopReason) {
        self.reason = reason;
        self.first_interrupt = now;
        self.last_interrupt = now;
        self.interrupts = 1;
    }

    /// VM-hook decision.  Ctrl-C: interrupt; a second Ctrl-C forces abort
    /// (never automatic — a `KeyboardInterrupt` handler may be cleaning up).
    /// Budget: interrupt, re-interrupt every `REINTERRUPT_MS` while the script
    /// keeps running, abort after `ABORT_GRACE_MS`.
    pub fn decide(&mut self, now: u64, freq_hz: u64, ctrl_c: bool) -> HookAction {
        if !self.active || self.aborted || self.background {
            return HookAction::Continue;
        }
        if ctrl_c {
            if self.interrupts > 0 {
                self.aborted = true;
                return HookAction::Abort;
            }
            self.mark_interrupt(now, StopReason::CtrlC);
            return HookAction::Interrupt;
        }
        if self.interrupts > 0 {
            if !matches!(self.reason, StopReason::Budget | StopReason::Hang) {
                return HookAction::Continue;
            }
            if now.wrapping_sub(self.first_interrupt) >= ms_to_ticks(ABORT_GRACE_MS, freq_hz) {
                self.aborted = true;
                return HookAction::Abort;
            }
            if now.wrapping_sub(self.last_interrupt) >= ms_to_ticks(REINTERRUPT_MS, freq_hz) {
                self.last_interrupt = now;
                self.interrupts = self.interrupts.saturating_add(1);
                return HookAction::Interrupt;
            }
            return HookAction::Continue;
        }
        if self.budget_exceeded(now) {
            self.mark_interrupt(now, StopReason::Budget);
            return HookAction::Interrupt;
        }
        if self.cpu_budget_exceeded(now, freq_hz) {
            self.mark_interrupt(now, StopReason::Budget);
            return HookAction::Interrupt;
        }
        if self.hung(now, freq_hz) {
            self.mark_interrupt(now, StopReason::Hang);
            return HookAction::Interrupt;
        }
        HookAction::Continue
    }

    /// `input()` wait path: true → `nexusai_uart_read_byte` returns Ctrl-C and
    /// `MicroPython`'s `input()` raises `KeyboardInterrupt`.
    pub fn take_input_interrupt(&mut self, now: u64, freq_hz: u64) -> bool {
        if !self.active {
            return false;
        }
        if self.interrupts > 0 {
            return matches!(self.reason, StopReason::Budget | StopReason::Hang);
        }
        if self.budget_exceeded(now) {
            self.mark_interrupt(now, StopReason::Budget);
            return true;
        }
        if self.hung(now, freq_hz) {
            self.mark_interrupt(now, StopReason::Hang);
            return true;
        }
        false
    }

    pub fn outcome(&self) -> ScriptOutcome {
        ScriptOutcome {
            reason: self.reason,
            aborted: self.aborted,
            budget_ms: self.budget_ms,
        }
    }
}

/// Budget for an agent-generated script (cli.rs generated-script launchers).
pub fn generated_script_budget_ms(
    is_gui: bool,
    requires_stdin: bool,
    configured_ms: u64,
) -> Option<u64> {
    if is_gui || requires_stdin || configured_ms == 0 {
        None
    } else {
        Some(configured_ms)
    }
}
