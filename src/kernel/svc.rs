//! Service pump — contract C-SVC (2026-09-29 gap review, workstream SVC;
//! core-kernel-02, reliability-resilience-05, networking-16, python-runtime-
//! gui-02, core-kernel-v02).
//!
//! WHY: `task_service_io` (main.rs) was the only caller of `net::poll` and of
//! every listener poll; it returned early whenever Python ran, a foreground
//! GUI session was active or a WM window was focused — and the main loop
//! does not run at all while a CLI command (python run / gui / llm infer)
//! blocks core 0.  A focused clinical GUI therefore took SSH, MLLP, DICOM,
//! IEEE 11073 and HTTPS/FHIR offline.  The pump is now called from every
//! long-running context: main loop, `MicroPython` VM hook, LLM per-layer
//! callback, GUI idle waits and client wait loops; `svc_policy::plan_for`
//! decides what each may run.
//!
//! Invariants (docs/architecture/service-loop-bounded-latency.md):
//!  * Only core 0 runs pump steps (`svc_policy::pump_allowed_on_core`).
//!  * Each step is claimed with `svc_policy::StepGuard`; a step already on
//!    the stack (`sshd::poll` running an SSH-launched script) is skipped.
//!  * Nothing reachable from a nested step calls python exec, CLI dispatch,
//!    `llm_engine` ENGINE, or draws — debug-asserted (Task 10).
//!  * Statistics are core-0-only plain statics (the pump never runs off
//!    core 0, and `svc status` runs on the core-0 CLI).

use crate::kernel::svc_policy::{
    self, GapTracker, LatencyStats, SshdMode, StepGuard, PUMP_ORIGIN_COUNT,
};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub use crate::kernel::svc_policy::PumpOrigin;

/// Nested listener-pass period.  10 ms keeps MLLP/DICOM ACK latency far
/// inside sender timeouts while costing <1 % of a 1–5 ms LLM layer.
pub const DEFAULT_NESTED_PERIOD_MS: u64 = 10;

/// OTA-5b: last monotonic-ms timestamp `service_pump` was entered, on any
/// core (stamped before the off-core/idle early-returns, so it reflects "the
/// pump function itself is being invoked by the scheduler/hooks", not
/// "listeners actually polled" — the weaker, cheaper signal is what
/// `ota_probation`'s `ServicePumpLive` criterion needs: proof the main
/// loop/hooks are still alive and reaching this function, not proof a
/// listener had work). `0` means "never pumped this boot".
static LAST_PUMP_MS: AtomicU64 = AtomicU64::new(0);

static NESTED_ENABLED: AtomicBool = AtomicBool::new(true);
static NESTED_PERIOD_MS: AtomicU64 = AtomicU64::new(DEFAULT_NESTED_PERIOD_MS);
static LAST_NESTED_PASS: AtomicU64 = AtomicU64::new(0);
static NESTED_DEPTH: AtomicU32 = AtomicU32::new(0);
static OFFCORE_SKIPS: AtomicU32 = AtomicU32::new(0);

static DHCP_STEP: AtomicBool = AtomicBool::new(false);
static LISTENER_STEP: AtomicBool = AtomicBool::new(false);
/// `PumpOrigin::index()` of the listener pass now running (see
/// `listener_fs_legal`).  Starts at the inference callback: not legal.
static LISTENER_ORIGIN: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(PumpOrigin::InferenceCallback as usize);
static CAMSTREAM_STEP: AtomicBool = AtomicBool::new(false);
static AGENT_STEP: AtomicBool = AtomicBool::new(false);

struct SvcStats {
    per_origin: [LatencyStats; PUMP_ORIGIN_COUNT],
    gap: GapTracker,
}

static mut STATS: SvcStats = SvcStats {
    per_origin: [LatencyStats::new(); PUMP_ORIGIN_COUNT],
    gap: GapTracker::new(),
};

/// Longest SFTP transfer burst inside one main-loop pump pass.
const SFTP_BURST_MS: u64 = 20;
/// The same for an incoming DICOM object, and how long a burst waits for the
/// sender to answer a window update before it gives the pass back (longer
/// than a Wi-Fi round trip; a wired one is well under a millisecond).
#[cfg(feature = "dicom")]
const DICOM_BURST_MS: u64 = 30;
#[cfg(feature = "dicom")]
const DICOM_BURST_QUIET_MS: u64 = 10;

fn now() -> u64 {
    crate::arch::aarch64::counter_value()
}

fn freq() -> u64 {
    crate::arch::aarch64::counter_frequency_hz().max(1)
}

pub(crate) fn on_core0() -> bool {
    svc_policy::pump_allowed_on_core(crate::arch::aarch64::get_core_id())
}

pub(crate) fn foreground_busy() -> bool {
    crate::kernel::python::interpreter_busy()
        || crate::kernel::python::foreground_gui_session_active()
        || crate::kernel::wm::gui_active_window() != usize::MAX
}

/// May the listener pass that is running touch EFS2?  (2026-12-12)
///
/// EFS2 has no lock, so file access is legal only from pump origins that
/// are never inside a file-system call: the main loop, the GUI event loop
/// and the Python VM hook — the same three `screen_capture::tick` is run
/// from.  The inference callback and client waits are not.  For a listener
/// to call from its `poll`; meaningless outside a listener pass.
pub fn listener_fs_legal() -> bool {
    let o = LISTENER_ORIGIN.load(Ordering::Relaxed);
    o == PumpOrigin::MainLoop.index()
        || o == PumpOrigin::GuiEventLoop.index()
        || o == PumpOrigin::PythonVmHook.index()
}

/// Service NIC RX / TCP timers and the listeners allowed for `origin`.
pub fn service_pump(origin: PumpOrigin) {
    // OTA-5b: stamped unconditionally on entry, before the off-core/idle
    // early-returns — see `LAST_PUMP_MS`'s doc comment for why this
    // deliberately does not wait for an actual listener pass.
    LAST_PUMP_MS.store(crate::kernel::wallclock::monotonic_ms(), Ordering::Relaxed);
    if !on_core0() {
        OFFCORE_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // Type-C role switch (2026-11-16, usb-mtp plan 3 Task 2 review fix):
    // long compute paths (LLM per-layer callback, MicroPython VM hook, GUI
    // idle waits, client waits) pump only this function, not USB — tick the
    // role service here too, BEFORE the idle-plan early return, so a cable
    // moved from a powered stick to a PC still drops VBUS during an
    // inference.  Rate-limited (one FUSB302 read per 200 ms) and re-entry
    // guarded inside; a few-ms I2C transaction is the same cost class as the
    // listener pass below.
    #[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
    crate::kernel::usb_role_svc::tick();
    // The MTP gadget (plan 3 Task 5) is pumped beside the role tick, so a
    // PC copy keeps flowing during an inference / VM run.
    #[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
    crate::drivers::usb_dwc3_gadget::poll();
    // Safety link (2026-11-21): the safety MCU's host watch needs a
    // heartbeat inside 500 ms or it raises its display-failure alarm, so the
    // link is driven from every pump origin, BEFORE the idle-plan return,
    // like the role tick above.  Re-entry guarded and `try_lock` only.
    #[cfg(feature = "safety-link")]
    crate::kernel::safety_link_svc::tick();
    // Redundancy group (2026-12-09): heartbeats and the leader's lease must
    // keep going through a long inference, so every origin pumps it; file
    // writes inside are held for a main-loop pass (group_svc FILE WRITES).
    #[cfg(feature = "redundancy-group")]
    crate::kernel::group_svc::pump(origin);
    // Operator-connected sensor source (2026-11-30): same contract, one
    // atomic load when nothing is bound.
    crate::kernel::sensor_svc::tick();
    // Counts of repeated refusals (2026-12-24): queues at most a few audit rows.
    crate::kernel::refusal_svc::tick();
    // Bluetooth (2026-12-19): link supervision and the protocol's 30 s
    // timers must keep going through a long inference, so every origin
    // pumps it; one atomic load when the switch is off; the bond file is
    // written only from the origins where a file write is legal.
    #[cfg(feature = "bluetooth")]
    crate::kernel::bt_svc::pump(origin);
    // Real-time detection (2026-12-09): one atomic load when off; the work
    // itself runs only from the main loop, GUI loop and VM hook (never an
    // inference callback: the NPU is not re-entrant), bounded per tick.
    crate::kernel::det_svc::tick(origin);
    // Live video pane (2026-12-10): one atomic load when no pane was open;
    // releases det_svc's colour-copy buffer 2 s after the last pane read.
    crate::kernel::live_pane_svc::pump();
    // Signed-driver PnP launches an EL0 process and reads its package, so it
    // runs only from the main loop, never from a nested FS/client/VM pump.
    #[cfg(feature = "driver-modules")]
    if origin == PumpOrigin::MainLoop {
        crate::kernel::driver_service::tick();
    }
    // Resident native drivers (2026-12-02): one bounded poll per service pass,
    // with IRQ delivery and unload serialized by el1_service.
    #[cfg(feature = "driver-modules")]
    crate::kernel::el1_service::poll();
    // Screen/console capture jobs (2026-11-30, `shot` / `rec screen`): FS
    // writes, and EFS2 has no lock, so only from origins that are never
    // inside an FS call — not the inference callback, not client waits.
    if matches!(
        origin,
        PumpOrigin::MainLoop | PumpOrigin::GuiEventLoop | PumpOrigin::PythonVmHook
    ) {
        crate::kernel::screen_capture::tick();
        // The audit trail (2026-12-24): while a script or window runs, the
        // service task that writes it out does not.
        crate::kernel::audit::flush_if_pressured();
        // The state the running app saved last (2026-12-25).
        crate::kernel::app_state::tick();
        // The apps' hourly counts (2026-12-24): one look a second.
        #[cfg(feature = "medical-remote")]
        crate::kernel::med_app_svc::limits_tick();
    }
    // Detection log (2027-01-01): one atomic load when no session logs.
    crate::kernel::det_log_svc::tick(matches!(
        origin,
        PumpOrigin::MainLoop | PumpOrigin::GuiEventLoop | PumpOrigin::PythonVmHook
    ));
    // Device behaviour recorder (2026-12-26): one atomic load when off.
    crate::kernel::world_device_svc::tick(matches!(
        origin,
        PumpOrigin::MainLoop | PumpOrigin::GuiEventLoop | PumpOrigin::PythonVmHook
    ));
    // Trust-bundle check-in (Plan D fix round 2, 2026-11-26, review N-1):
    // while a foreground command holds core 0 the main loop's
    // `cert_bundle_svc::tick` never runs.  A nested pump never RUNS a
    // check-in (the GUI idle doze does, `python.rs nexusai_gui_idle_wait`);
    // it records a due one as suspended so `cert status` shows it and the
    // 1 h cap is audited.  1 s rate limit and `try_lock` only inside.
    #[cfg(feature = "cert-bundle")]
    if origin != PumpOrigin::MainLoop {
        crate::kernel::cert_bundle_svc::note_nested();
    }
    let busy = foreground_busy();
    let nested_enabled = NESTED_ENABLED.load(Ordering::Relaxed);
    let plan = svc_policy::plan_for(origin, busy, nested_enabled);
    if plan.is_idle() {
        if svc_policy::service_io_exempt(origin, busy, nested_enabled) {
            crate::kernel::supervisor::set_stall_exempt(
                crate::kernel::supervisor::ServiceId::ServiceIo,
                true,
            );
        }
        return;
    }
    let start = now();
    let pass_due = if plan.rate_limited {
        let period = svc_policy::ms_to_ticks(NESTED_PERIOD_MS.load(Ordering::Relaxed), freq());
        if svc_policy::gate_open(start, LAST_NESTED_PASS.load(Ordering::Relaxed), period) {
            LAST_NESTED_PASS.store(start, Ordering::Relaxed);
            true
        } else {
            false
        }
    } else {
        true
    };
    if !plan.net_every_call && !pass_due {
        return;
    }
    let nested = origin != PumpOrigin::MainLoop;
    if nested {
        NESTED_DEPTH.fetch_add(1, Ordering::AcqRel);
    }
    if plan.net_every_call || (pass_due && plan.net_on_pass) {
        crate::kernel::net::poll();
    }
    if pass_due {
        // 2026-12-12: listeners that keep files (DICOM SCP) ask
        // `listener_fs_legal` before touching EFS2.  Only one listener pass
        // runs at a time (LISTENER_STEP), and this is stored right before
        // it, so the value is the origin of the pass that is running.
        LISTENER_ORIGIN.store(origin.index(), Ordering::Relaxed);
        run_listener_pass(&plan, start);
    }
    // SFTP transfer burst (2026-12-08).  One sshd poll moves at most 1 KiB
    // per session each way and the main loop pumps at 20 Hz: about 10 KiB/s
    // measured, so a 5 MiB model or log file took most of ten minutes.
    // While the last poll moved SFTP bytes, keep alternating NIC and sshd
    // for a bounded slice of this pass.  Main loop only and only with
    // nothing in the foreground - a script, GUI or inference never pays for
    // it - and the slice is well under the 50 ms pump period, so the console
    // and the other tasks keep their turn.
    if origin == PumpOrigin::MainLoop && plan.sshd == SshdMode::Full {
        let budget = svc_policy::ms_to_ticks(SFTP_BURST_MS, freq());
        let burst_start = now();
        while crate::kernel::sshd::take_sftp_activity() && now().wrapping_sub(burst_start) < budget
        {
            crate::kernel::net::poll();
            crate::kernel::sshd::poll_with_mode(SshdMode::Full);
        }
    }
    #[cfg(feature = "dicom")]
    if origin == PumpOrigin::MainLoop && plan.listeners {
        dicom_burst();
    }
    if nested {
        NESTED_DEPTH.fetch_sub(1, Ordering::AcqRel);
        // FAULT handoff: a pump running from inside a script / inference /
        // GUI wait is proof that core 0 is making progress while its main
        // loop is blocked (fault::pet_decision checkpoint path).
        let source = match origin {
            PumpOrigin::PythonVmHook => crate::kernel::fault_policy::ProgressSource::PythonVmHook,
            PumpOrigin::InferenceCallback => {
                crate::kernel::fault_policy::ProgressSource::InferenceCallback
            }
            PumpOrigin::GuiEventLoop => crate::kernel::fault_policy::ProgressSource::GuiEventLoop,
            _ => crate::kernel::fault_policy::ProgressSource::ServicePump,
        };
        crate::kernel::fault::note_checkpoint(source, now());
    }
    let elapsed = now().wrapping_sub(start);
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    unsafe {
        STATS.per_origin[origin.index()].record(elapsed);
    }
}

/// DICOM object burst (2026-12-22): same rules as the SFTP burst in
/// `service_pump`.  Only after a pass that moved bytes of an object.
#[cfg(feature = "dicom")]
fn dicom_burst() {
    use crate::kernel::dicom_scp;
    if !dicom_scp::take_bulk_activity() {
        return;
    }
    let Some(_g) = StepGuard::try_take(&LISTENER_STEP) else {
        return;
    };
    let budget = svc_policy::ms_to_ticks(DICOM_BURST_MS, freq());
    let quiet = svc_policy::ms_to_ticks(DICOM_BURST_QUIET_MS, freq());
    let start = now();
    let mut last = start;
    while now().wrapping_sub(start) < budget && now().wrapping_sub(last) < quiet {
        crate::kernel::net::poll();
        dicom_scp::poll_burst();
        if dicom_scp::take_bulk_activity() {
            last = now();
        }
    }
}

/// Order preserved from the pre-2026-09-29 `task_service_io`: net (above),
/// DHCP (after `net::poll`, never nested inside it), sshd, gRPC, HTTPS,
/// MLLP, DICOM, 11073, camstream.
fn run_listener_pass(plan: &svc_policy::PumpPlan, _pass_start: u64) {
    if plan.dhcp_renew_only && !plan.dhcp_full {
        // Nested pump: non-blocking renewal only (SVC T7).
        if let Some(_g) = StepGuard::try_take(&DHCP_STEP) {
            crate::kernel::dhcp::poll_renewal_only();
        }
    }
    if plan.dhcp_full {
        if let Some(_g) = StepGuard::try_take(&DHCP_STEP) {
            // NET (2026-09-29): link monitor + DHCP T1/T2/expiry live in
            // netcfg::poll (it calls dhcp::poll when the link is up).
            crate::kernel::netcfg::poll();
            // TIME (UCF TIME-001): due-time-gated SNTP discipline.  Main-loop
            // only (dhcp_full) until its UDP wait moves to wait_until (T8).
            crate::kernel::time_service::poll();
        }
    }
    if plan.sshd != SshdMode::Off {
        crate::kernel::sshd::poll_with_mode(plan.sshd);
    }
    if plan.listeners {
        if let Some(_g) = StepGuard::try_take(&LISTENER_STEP) {
            crate::kernel::grpc::poll();
            crate::kernel::https::poll();
            #[cfg(feature = "mllp")]
            crate::kernel::mllpd::poll();
            #[cfg(feature = "dicom")]
            crate::kernel::dicom_scp::poll();
            #[cfg(feature = "ieee-11073")]
            crate::kernel::ieee11073d::poll();
        }
    }
    if plan.camstream {
        if let Some(_g) = StepGuard::try_take(&CAMSTREAM_STEP) {
            crate::kernel::camstream::poll();
        }
    }
    if plan.agent_pressure {
        if let Some(_g) = StepGuard::try_take(&AGENT_STEP) {
            crate::kernel::agent_control::tick_pressure_only(now());
        }
    }
    if plan.mem_watch {
        if let Some(_g) = StepGuard::try_take(&AGENT_STEP) {
            crate::kernel::agent_control::memory_watch_tick(now());
        }
    }
    if plan.listeners {
        // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
        unsafe {
            STATS.gap.record_pass(now());
        }
        // FAULT (C-FAULT): every listener got a poll round — ServiceIo's
        // proof of life, now from whichever context pumped it.
        let t = now();
        crate::kernel::supervisor::set_stall_exempt(
            crate::kernel::supervisor::ServiceId::ServiceIo,
            false,
        );
        crate::kernel::supervisor::heartbeat(crate::kernel::supervisor::ServiceId::ServiceIo, t);
    }
}

/// Deadline wait that keeps the pump running — replaces the loop-counted
/// spin waits (dns 2M, ntp 1M, dhcp renew 200k iterations, networking-17).
/// Returns true as soon as `ready()` does, false at the deadline.
pub fn wait_until(timeout_ms: u64, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = svc_policy::deadline_after(now(), timeout_ms, freq());
    let core0 = on_core0();
    loop {
        service_pump(PumpOrigin::ClientWait);
        if ready() {
            return true;
        }
        if svc_policy::deadline_reached(now(), deadline) {
            return false;
        }
        if core0 {
            // Same console servicing the old DNS/DHCP spin loops did.
            // 2026-10-27: poll_all (not just virtio poll) so an attached USB
            // keyboard stays responsive during these waits -- on RK3588 there
            // is no virtio-input and the xHCI/OHCI drain is the sole source.
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll_all();
        }
        for _ in 0..64 {
            core::hint::spin_loop();
        }
    }
}

/// OTA-5b `ServicePumpLive` criterion: last monotonic-ms timestamp
/// `service_pump` was entered, or `0` if it has never run this boot.
pub fn last_pump_ms() -> u64 {
    LAST_PUMP_MS.load(Ordering::Relaxed)
}

/// True while any non-main-loop pump is on the stack.
pub fn nested_pump_active() -> bool {
    NESTED_DEPTH.load(Ordering::Acquire) > 0
}

pub fn set_nested_enabled(enabled: bool) {
    NESTED_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn nested_enabled() -> bool {
    NESTED_ENABLED.load(Ordering::Relaxed)
}

/// Returns the applied period (clamped 1..=100 ms).
pub fn set_nested_period_ms(ms: u64) -> u64 {
    let ms = ms.clamp(1, 100);
    NESTED_PERIOD_MS.store(ms, Ordering::Relaxed);
    ms
}

pub fn reset_stats() {
    crate::kernel::scheduler::reset_overrun_stats();
    crate::kernel::cli::reset_poll_gap_stats();
    crate::kernel::metrics::reset_main_loop_phase_max();
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    unsafe {
        STATS = SvcStats {
            per_origin: [LatencyStats::new(); PUMP_ORIGIN_COUNT],
            gap: GapTracker::new(),
        };
        STATS.gap.reset(now());
    }
}

/// `svc status` lines (also the ADR's measurement source).
pub fn status_lines() -> Vec<String> {
    let f = freq();
    let mut out = Vec::new();
    out.push(format!(
        "svc: nested={} period_ms={} depth={} offcore_skips={}",
        if nested_enabled() { "on" } else { "off" },
        NESTED_PERIOD_MS.load(Ordering::Relaxed),
        NESTED_DEPTH.load(Ordering::Relaxed),
        OFFCORE_SKIPS.load(Ordering::Relaxed)
    ));
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    let (per_origin, gap) = unsafe { (STATS.per_origin, STATS.gap) };
    for origin in PumpOrigin::ALL {
        let s = per_origin[origin.index()];
        out.push(format!(
            "svc: origin={} runs={} max_us={} mean_us={}",
            origin.label(),
            s.count,
            svc_policy::ticks_to_us(s.max_ticks, f),
            svc_policy::ticks_to_us(s.mean_ticks(), f)
        ));
    }
    out.push(format!(
        "svc: listener_gap_max_ms={}",
        svc_policy::ticks_to_us(gap.max_gap_ticks, f) / 1000
    ));
    out.push(format!(
        "svc: net reentry_skips={} udp_mailbox_dropped={}",
        crate::kernel::net::poll_reentry_skips(),
        crate::kernel::net::udp_mailbox_dropped()
    ));
    let (sshd_skips, sshd_deferred) = crate::kernel::sshd::reentry_stats();
    out.push(format!(
        "svc: sshd reentry_skips={sshd_skips} deferred_execs={sshd_deferred}"
    ));
    let (pre, idle, abs) = crate::kernel::sshd::timeout_stats();
    out.push(format!(
        "svc: ssh timeouts preauth={pre} idle={idle} absolute={abs}"
    ));
    let (ov, worst, wfn) = crate::kernel::scheduler::overrun_stats();
    out.push(format!(
        "svc: sched overruns={} worst_ms={} worst_fn=0x{:x}",
        ov,
        svc_policy::ticks_to_us(worst, f) / 1000,
        wfn
    ));
    // Typing-lag view (2026-11-03): worst wait before the console looked at
    // input, and the worst single pass of each main-loop phase (cli includes
    // command run time; sched is the whole dispatch sweep).
    let phase_max = crate::kernel::metrics::main_loop_phase_max();
    let mut phases = String::new();
    for (i, ticks) in phase_max.iter().enumerate() {
        phases.push_str(&format!(
            " {}={}",
            crate::kernel::metrics::main_loop_phase_name(i),
            svc_policy::ticks_to_us(*ticks, f) / 1000
        ));
    }
    out.push(format!(
        "svc: console poll_gap_max_ms={} phase_max_ms:{}",
        svc_policy::ticks_to_us(crate::kernel::cli::poll_gap_max_ticks(), f) / 1000,
        phases
    ));
    let (pt, pa) = crate::kernel::agent_control::pressure_only_stats();
    let (one_address, spread) = crate::kernel::agent_control::slow_ssh_guesses(now());
    out.push(format!(
        "svc: agent pressure_only_ticks={} actions={} auth_pressure={} auth_signals={} log_reentrant_drops={} slow_ssh_guesses={}/{} spread_ssh_guesses={}/{}",
        pt,
        pa,
        crate::kernel::agent_control::auth_pressure(),
        crate::kernel::agent_control::auth_signals_seen(),
        crate::kernel::logging::reentrant_drops(),
        one_address,
        crate::kernel::sshd_throttle::SLOW_GUESS_TRIES,
        spread,
        crate::kernel::sshd_throttle::SLOW_GUESS_TRIES
    ));
    let (ok, fail) = crate::kernel::dhcp::renew_stats();
    out.push(format!("svc: dhcp renew_ok={ok} renew_fail={fail}"));
    out.push(format!(
        "svc: script active={} interrupts={} aborts={} stack_skips={} pushback={}",
        // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
        unsafe { SCRIPT.is_active() },
        HOOK_INTERRUPTS.load(Ordering::Relaxed),
        HOOK_ABORTS.load(Ordering::Relaxed),
        HOOK_STACK_SKIPS.load(Ordering::Relaxed),
        // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
        unsafe { PUSHBACK_LEN }
    ));
    out.push(format!(
        "svc: agent script budget_ms={}",
        agent_script_budget_ms()
    ));
    let (ev, ex, rt, ba) = crate::kernel::net::syn_rcvd_stats();
    out.push(format!(
        "svc: tcp syn_rcvd_evicted={ev} expired={ex} synack_retx={rt} bad_ack={ba}"
    ));
    out
}

// ── MicroPython VM hook (2026-09-29, SVC) ──────────────────────────────────

use crate::kernel::svc_policy::{HookAction, ScriptOutcome, ScriptRun};

/// The hook skips the pump when the interpreter's C stack is already this
/// deep (the pump adds Rust frames — TLS handshakes — on top; the primary
/// stack is 4 MiB, `boot_stack_layout.rs`, and `MICROPY_STACK_CHECK` caps
/// Python recursion at 1 MiB once Task 14 lands).
pub const PUMP_MAX_PY_STACK_BYTES: usize = 1536 * 1024;
const HOOK_CHECK_PERIOD_MS: u64 = 2;
const NO_BUDGET: u64 = u64::MAX;
/// Sentinel for "no input-line cap armed" — mirrors `NO_BUDGET`.
const NO_INPUT_CAP: u32 = u32::MAX;

static LAST_HOOK_CHECK: AtomicU64 = AtomicU64::new(0);
static NEXT_BUDGET_MS: AtomicU64 = AtomicU64::new(NO_BUDGET);
static NEXT_INPUT_LINES: AtomicU32 = AtomicU32::new(NO_INPUT_CAP);
static NEXT_CPU_BUDGET_MS: AtomicU64 = AtomicU64::new(NO_BUDGET);
static HOOK_INTERRUPTS: AtomicU32 = AtomicU32::new(0);
static HOOK_ABORTS: AtomicU32 = AtomicU32::new(0);
static HOOK_STACK_SKIPS: AtomicU32 = AtomicU32::new(0);

/// Core-0-only (`MicroPython` runs on core 0).
static mut SCRIPT: ScriptRun = ScriptRun::idle();

/// 256 since Plan D fix round 2 (2026-11-26): the scheduled cert
/// check-in's background-input mode keeps typed bytes here too, for up to
/// its 15 s budget.
const PUSHBACK_CAP: usize = 256;
static mut PUSHBACK: [u8; PUSHBACK_CAP] = [0; PUSHBACK_CAP];
static mut PUSHBACK_HEAD: usize = 0;
static mut PUSHBACK_LEN: usize = 0;

fn pushback_push(b: u8) {
    let _ = uart_pushback_push(b);
}

/// Queue one console byte read ahead of its consumer; false when full
/// (the byte is dropped).  Core 0 (VM hook, `cli` background-input mode).
pub fn uart_pushback_push(b: u8) -> bool {
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    unsafe {
        if PUSHBACK_LEN < PUSHBACK_CAP {
            PUSHBACK[(PUSHBACK_HEAD + PUSHBACK_LEN) % PUSHBACK_CAP] = b;
            PUSHBACK_LEN += 1;
            true
        } else {
            false
        }
    }
}

/// Bytes the VM hook read while looking for Ctrl-C; `input()` consumes them
/// first so typing during a script is not lost.
pub fn uart_pushback_pop() -> Option<u8> {
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    unsafe {
        if PUSHBACK_LEN == 0 {
            return None;
        }
        let b = PUSHBACK[PUSHBACK_HEAD];
        PUSHBACK_HEAD = (PUSHBACK_HEAD + 1) % PUSHBACK_CAP;
        PUSHBACK_LEN -= 1;
        Some(b)
    }
}

/// Background-input overflow (cert-sync fix round 3, 2026-11-26, review
/// m-C): drop the queued bytes after the last CR / LF — the line whose tail
/// (and Enter) did not fit.  Returns `(dropped, had_terminator)`; without a
/// terminator the whole queue was one cut line and is dropped.
pub fn uart_pushback_drop_unfinished_line() -> (usize, bool) {
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    unsafe {
        let mut linear = [0u8; PUSHBACK_CAP];
        for (i, slot) in linear.iter_mut().enumerate().take(PUSHBACK_LEN) {
            *slot = PUSHBACK[(PUSHBACK_HEAD + i) % PUSHBACK_CAP];
        }
        let (tail, terminated) =
            crate::kernel::busy_cancel_latch::unfinished_tail(&linear[..PUSHBACK_LEN]);
        PUSHBACK_LEN -= tail;
        (tail, terminated)
    }
}

/// A Ctrl-C the scheduled cert check-in's background-input mode read while
/// a foreground app ran (fix round 3, review m-D): it cancels the check-in
/// AND is delivered to the app at its next VM-hook check, as if the hook had
/// read it itself.
static APP_CTRL_C: AtomicBool = AtomicBool::new(false);

pub fn post_app_ctrl_c() {
    APP_CTRL_C.store(true, Ordering::Release);
}

fn uart_pushback_clear() {
    // Safety: single-threaded cooperative kernel — this static is only mutated from the svc pump / script-hook paths on the primary core.
    unsafe {
        PUSHBACK_HEAD = 0;
        PUSHBACK_LEN = 0;
    }
}

fn poll_uart_ctrl_c() -> bool {
    let mut uart = crate::drivers::uart::Uart::new();
    let mut ctrl_c = false;
    for _ in 0..16 {
        match uart.read_byte_nonblocking() {
            Some(0x03) => ctrl_c = true,
            Some(b) => pushback_push(b),
            None => break,
        }
    }
    ctrl_c
}

/// Arm a wall-clock budget for the NEXT `MicroPython` exec (`svc budget next`,
/// generated-script launchers).  Consumed by `take_next_exec_budget`.
pub fn set_next_exec_budget(ms: Option<u64>) {
    NEXT_BUDGET_MS.store(ms.unwrap_or(NO_BUDGET), Ordering::Relaxed);
}

pub fn take_next_exec_budget() -> Option<u64> {
    let b = NEXT_BUDGET_MS.swap(NO_BUDGET, Ordering::AcqRel);
    if b == NO_BUDGET {
        None
    } else {
        Some(b)
    }
}

/// Arm an input-line cap for the NEXT `MicroPython` exec (generated-script
/// launchers; `GENERATED_SCRIPT_INPUT_LINE_CAP` explains why).  Consumed by
/// `script_begin`, exactly like the wall-clock budget above — an armed cap
/// can never leak into a later, unrelated exec.
pub fn set_next_exec_input_lines(lines: Option<u32>) {
    NEXT_INPUT_LINES.store(lines.unwrap_or(NO_INPUT_CAP), Ordering::Relaxed);
}

fn take_next_exec_input_lines() -> Option<u32> {
    let n = NEXT_INPUT_LINES.swap(NO_INPUT_CAP, Ordering::AcqRel);
    if n == NO_INPUT_CAP {
        None
    } else {
        Some(n)
    }
}

/// Arm a CPU-time budget for the NEXT `MicroPython` exec (generated-script
/// launchers; `GENERATED_SCRIPT_CPU_BUDGET_MS` explains why).  Same
/// next-exec consume discipline as the wall-clock budget.
pub fn set_next_exec_cpu_budget(ms: Option<u64>) {
    NEXT_CPU_BUDGET_MS.store(ms.unwrap_or(NO_BUDGET), Ordering::Relaxed);
}

fn take_next_exec_cpu_budget() -> Option<u64> {
    let b = NEXT_CPU_BUDGET_MS.swap(NO_BUDGET, Ordering::AcqRel);
    if b == NO_BUDGET {
        None
    } else {
        Some(b)
    }
}

/// python.rs `begin_exec` — after the busy flag is won.
pub fn script_begin(budget_ms: Option<u64>) {
    let input_lines = take_next_exec_input_lines();
    let cpu_budget = take_next_exec_cpu_budget();
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe {
        SCRIPT = ScriptRun::begin(now(), budget_ms, freq());
        if let Some(n) = input_lines {
            SCRIPT = SCRIPT.with_input_line_budget(n);
        }
        if let Some(ms) = cpu_budget {
            SCRIPT = SCRIPT.with_cpu_budget_ms(ms);
        }
        if let Some(s) = crate::kernel::app_state::hang_s() {
            SCRIPT = SCRIPT.with_hang(s);
        }
    }
    LAST_HOOK_CHECK.store(0, Ordering::Relaxed);
    // A Ctrl-C posted for an earlier script is not this one's (review m-D).
    APP_CTRL_C.store(false, Ordering::Release);
    // Pushback is NOT cleared: cli::poll runs a short background-GUI exec
    // on every tick, and clearing here dropped whatever the operator was
    // typing (SVC-12 ruling).  It only ever holds operator keystrokes, in
    // arrival order, and the console drains it first.
}

/// python.rs background-GUI keep-alive poll (SVC final review I1).
pub fn script_begin_background() {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe {
        SCRIPT = ScriptRun::begin_background(now());
    }
    LAST_HOOK_CHECK.store(0, Ordering::Relaxed);
}

/// python.rs `end_exec` — returns how the run was stopped (if it was).
pub fn script_end() -> ScriptOutcome {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    let outcome = unsafe { SCRIPT.outcome() };
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe {
        SCRIPT = ScriptRun::idle();
    }
    // Keep leftover type-ahead: the console reads it next (cli.rs byte
    // source).  Discarding it here lost commands typed while a short
    // `python -c` finished (SVC-12 ruling).
    outcome
}

/// C-SVC: true once the running script's budget has elapsed (read-only).
pub fn script_budget_exceeded() -> bool {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe { SCRIPT.budget_exceeded(now()) }
}

/// `app.alive()`.
pub fn note_alive() {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe { SCRIPT.note_alive(now()) }
}

/// `input()` wait path (python.rs `nexusai_uart_read_byte`).
pub fn take_input_interrupt() -> bool {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe { SCRIPT.take_input_interrupt(now(), freq()) }
}

/// Last console input byte was a CR (shared by the console line editor and
/// the Python `input()` byte source, so a CR+LF pair split across the two is
/// still one terminator).
static CONSOLE_LAST_CR: AtomicBool = AtomicBool::new(false);

/// Feed every console input byte through here, from both
/// `cli::process_console_byte` and python.rs `nexusai_uart_read_byte`.
/// Returns true when `byte` is the LF tail of a CR+LF pair whose CR already
/// ended a line, so the caller drops it (`svc_policy::is_crlf_tail`).
pub fn console_crlf_tail(byte: u8) -> bool {
    let prev = CONSOLE_LAST_CR.swap(byte == b'\r', Ordering::Relaxed);
    crate::kernel::svc_policy::is_crlf_tail(prev, byte)
}

/// python.rs `nexusai_uart_read_byte` — the running script consumed one
/// console input line (a CR or LF byte was returned to it).
pub fn note_input_line() {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe { SCRIPT.note_input_line(now()) }
}

/// python.rs `nexusai_uart_read_byte` brackets the blocking `input()` wait
/// with these, so the CPU-time budget never counts human typing time.
pub fn note_input_wait_begin() {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe { SCRIPT.note_input_wait_begin(now()) }
}

pub fn note_input_wait_end() {
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    unsafe { SCRIPT.note_input_wait_end(now()) }
}

/// Called every `MICROPY_VM_HOOK_COUNT` branches/returns via `nexusai_vm_hook`.
/// Cheap path: one CNTVCT read + compare.  Every `HOOK_CHECK_PERIOD_MS`: look
/// for Ctrl-C on the UART, apply the budget, run the pump.
pub fn vm_hook(stack_used_bytes: usize) -> HookAction {
    if !on_core0() {
        return HookAction::Continue;
    }
    let t = now();
    let f = freq();
    if !svc_policy::gate_open(
        t,
        LAST_HOOK_CHECK.load(Ordering::Relaxed),
        svc_policy::ms_to_ticks(HOOK_CHECK_PERIOD_MS, f),
    ) {
        return HookAction::Continue;
    }
    LAST_HOOK_CHECK.store(t, Ordering::Relaxed);
    // The background-GUI keep-alive exec must not eat console bytes (a
    // Ctrl-C at the CLI prompt stopped the app — SVC final review I1).
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    let ctrl_c = unsafe { (*core::ptr::addr_of!(SCRIPT)).reads_console() }
        && (poll_uart_ctrl_c() | APP_CTRL_C.swap(false, Ordering::AcqRel));
    // Safety: SCRIPT is owned by the python exec lifecycle (begin/end on the single-threaded console); this call site runs on that path.
    let action = unsafe { SCRIPT.decide(t, f, ctrl_c) };
    match action {
        HookAction::Interrupt => {
            HOOK_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
        }
        HookAction::Abort => {
            HOOK_ABORTS.fetch_add(1, Ordering::Relaxed);
        }
        HookAction::Continue => {}
    }
    if stack_used_bytes <= PUMP_MAX_PY_STACK_BYTES {
        // A whole-screen live picture keeps moving while the script runs
        // (one atomic load when there is none); under the same stack bound
        // as the pump.
        #[cfg(feature = "micropython")]
        crate::kernel::ui_engine::live_hook_frame();
        service_pump(PumpOrigin::PythonVmHook);
    } else {
        HOOK_STACK_SKIPS.fetch_add(1, Ordering::Relaxed);
    }
    action
}

static AGENT_BUDGET_MS: AtomicU64 = AtomicU64::new(svc_policy::DEFAULT_AGENT_SCRIPT_BUDGET_MS);

/// Wall-clock budget for agent-generated non-GUI scripts (0 = off).
pub fn agent_script_budget_ms() -> u64 {
    AGENT_BUDGET_MS.load(Ordering::Relaxed)
}

/// Clamped to ≤ 1 h; returns the applied value.
pub fn set_agent_script_budget_ms(ms: u64) -> u64 {
    let ms = ms.min(3_600_000);
    AGENT_BUDGET_MS.store(ms, Ordering::Relaxed);
    ms
}
