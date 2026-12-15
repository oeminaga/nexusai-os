# Service Loop Decoupling (SVC) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep NIC RX, TCP timers and every network/medical listener serviced while MicroPython runs, a GUI is focused or the local LLM decodes; bound scripts with Ctrl-C and a wall-clock budget; time out half-open TCP and idle/pre-auth SSH; and remove the multi-million-iteration DNS/NTP/DHCP spin waits.

**Architecture:** A re-entrancy-guarded service pump (`kernel::svc::service_pump`, contract C-SVC) replaces the gated body of `task_service_io`. The main loop, the MicroPython VM hook, the LLM per-layer callback, the GUI idle waits and every client wait loop call it, and a pure policy module (`kernel::svc_policy`, host-tested) decides what each origin may service. Only core 0 runs pump steps. The NIC RX ring gets one owner (`net::poll`, now guarded); UDP clients receive replies through an SPSC mailbox that `net::poll` fills. A MicroPython `MICROPY_VM_HOOK_LOOP` raises `KeyboardInterrupt` on Ctrl-C or when the budget runs out, and escalates to `mp_sched_vm_abort` when the script swallows the interrupt.

**Tech Stack:** Rust `no_std` (core/alloc), AArch64 CNTVCT/CNTFRQ tick arithmetic, MicroPython v1.22.2 port (`mpconfigport.h`, `nexusai_mp.c`), vendored sunset SSH, host tests in `tests/kernel_unit_tests.rs`, QEMU `virt` serial-driven tests, bash plus Python e2e clients.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md`. Findings core-kernel-01/02/08/17/v02, networking-02/16/17/24, python-runtime-gui-02/03, reliability-resilience-05/06/09/13, agent-control-plane-08/v02 and appendix reliability-resilience-v04 (line 4750). Also top-15 gap #3, theme T3, Tier-1 sequencing item 4. Roadmap: `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

## Global Constraints

- Kernel code is `no_std`: `core` + `alloc` only. New pure modules import nothing from `crate::` so that `tests/kernel_unit_tests.rs` can `#[path]`-mount them.
- Host tests: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`. Never run them on the default bare-metal target.
- Bare-metal gates after every task that touches `src/`: `cargo build --target aarch64-unknown-none`, `cargo check --target aarch64-unknown-none --no-default-features`, and `cargo check --target aarch64-unknown-none --features medical-device,agent-control` (the pump has `#[cfg(feature = "mllp"|"dicom"|"ieee-11073")]` arms).
- Feature gating: the medical listener arms keep their existing `mllp` / `dicom` / `ieee-11073` gates. MicroPython-only code stays inside `#[cfg(feature = "micropython")]` modules of `python.rs`. GMAC changes stay inside `net_gmac_rk3588.rs` (already `net-gmac-rk3588` / `soc-rk3588` gated), except that the pure helpers must remain host-compilable.
- After any edit to `micropython_port/mpconfigport.h`, run `make -C micropython_port clean` before building. MicroPython object and header dependencies were already the cause of one stale-artifact incident (see the `llm-decode-regress-mali` memory).
- Never enable `npu-high-dram-model-heap`, `smp-secondary-tasks` or `*-stub-blobs`.
- `COMPLIANCE_*_CONTROLS.md` are generated. Edit only `docs/compliance/UCF_CONTROLS.yaml`, then run `python3 tools/compliance/ucf_export.py --emit` and `--check` (contract C-UCFCHECK, owned by TRUTH).
- Every RK3588 register value cites the TRM or mainline Linux and is marked **board-verify**. GMAC bits cite `drivers/net/ethernet/stmicro/stmmac/dwmac4.h` (`GMAC_PACKET_FILTER_HPF BIT(10)`, `_RA BIT(31)`) and `dwmac4_core.c::dwmac4_set_filter` (https://github.com/torvalds/linux/blob/master/drivers/net/ethernet/stmicro/stmmac/dwmac4.h, …/dwmac4_core.c).
- Comments follow house style: dense, dated (2026-09-29), explain why, name the finding id. Keep existing dated incident comments intact and reword only the claims this plan makes false.
- Invariant stated in the ADR and enforced by debug assertions: code reachable from a nested pump step must never call `python::*` exec, `cli::*` dispatch, `llm_engine` `ENGINE`, or draw to the framebuffer.
- Commits are small conventional commits that end with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. The tree carries unrelated uncommitted work, so always `git add` explicit paths and never `-A`.
- Board time is scarce. Every silicon check is batched into one kernel-only flash (see *Board verification batch*).

## Review Focus

The five failure modes, most likely first, that the findings imply but that no task's happy-path tests would otherwise exercise. Each has a named test in its owning task.

1. **Re-entrancy.** A pump step is already on the stack: an SSH-launched script reaches the VM hook while `sshd::poll` is executing, or a client wait runs inside a listener step. Tests: `step_guard_blocks_reentry_and_releases_on_drop` (Task 1), the `svc: sshd reentry_skips=` counter plus liveness phase `[e]` (SSH-launched script while DICOM C-ECHO runs, Task 18), and the `debug_assert` on `ENGINE` and on Python exec from a nested pump (Task 10).
2. **Cross-core callers.** The agent worker on core 3 resolves DNS or calls `https_client`, and previously called `net::poll` concurrently with core 0. Tests: `only_core_zero_pumps` (Task 1), SPSC ordering tests `armed_port_round_trips_one_frame` / `full_slot_drops_newest_and_counts` (Task 2), and the `offcore_skips=` counter printed by `svc status` (Task 5).
3. **Tick arithmetic at the edges.** Covers CNTVCT wrap, `ms × freq` overflow and deadlines computed before a counter wrap. Tests: `deadline_math_survives_counter_wrap` and `ms_ticks_conversion_is_exact_and_saturating` (Task 1), `syn_step_is_wrap_safe` (Task 6), and `session_verdict_survives_clock_anomaly` (Task 4).
4. **Scripts that do not honour an interrupt.** This covers `except BaseException: pass` loops, scripts parked in `input()`, and `gui.py` handlers that catch `BaseException`. Tests: QEMU phases `abort`, `input-budget` and `gui-ctrl-c` (Tasks 12 and 13), plus `budget_reinterrupts_then_aborts_after_grace` and `ctrl_c_never_auto_escalates` (Task 12).
5. **Hostile or odd TCP/UDP input.** This covers spoofed SYNs filling every slot, an ACK with the wrong acknowledgement number completing a half-open connection, and a UDP reply from the wrong source port or IP landing in the mailbox. Tests: `svc selftest syn` (Task 6), `synack_ack_must_match_iss_plus_one` (Task 6), and `check_udp_reply_rejects_wrong_src_port` / `accepts_ntp_port_123` (Task 8).

## Findings covered

| Finding | Sev | Status in current tree (verified) | Closed by |
|---|---|---|---|
| core-kernel-01 | high | confirmed. `src/kernel/scheduler.rs:51-55` holds a fixed `TaskSlot` array. `dispatch_due_on_cpu` (128-195) runs each task to completion. `src/main.rs:4066-4068` only sets `request_preempt`. | T16 (per-task CPU measurement), T19 (bounded-latency ADR with measured worst case). Preemptive/IRQ model handed to KERNEL. |
| core-kernel-02 | high | confirmed. `src/main.rs:545-549` early-returns before every listener poll (551-563). `scheduler.rs:176-184` yields only to cli/virtio_input. `llm_engine.rs:9748` callback is spinner/cancel only. | T5, T3, T10, T11, T12, T18 |
| core-kernel-08 | high | confirmed. No `MICROPY_VM_HOOK*`/`KBD_EXCEPTION`/`ENABLE_SCHEDULER` in `micropython_port/`. `mpconfigport.h:17` says 128 MiB while `:130` defines 32 MiB. `python.rs:51,54`: 8 MiB counter, `SANDBOX_ENABLED=false`. | T12, T13, T14 (VM hook, interrupt, abort, stack check; T12 fixes the heap comment). Allocator-enforced cap and default-on sandbox go to AGENT; guarded interpreter stack goes to KERNEL. |
| core-kernel-17 | medium | confirmed. `resource.rs:240` `CPU_COST_PCT` is static. `try_admit*` callers are only `llm_engine.rs:6671/6680`, `agent_control.rs:2099`, `cli.rs:2485/22311`. | T16 (measured per-task duration and overrun counter), T12/T13 (per-script budget). Heap admission tokens for services go to KERNEL. |
| core-kernel-v02 | medium | confirmed. 27 `net::poll();` sites outside net.rs: weather 1, grpc_client 4, camstream 8, dns 3, ota_doorbell 2, web_search 1, miot 2, cli 2, https_client 4. Plus raw-ring readers `dns.rs:1422` and `dhcp.rs:288`. | T2 (single guarded drainer + mailbox), T8 (DNS/NTP off the raw ring), T9 (client waits pump). DHCP boot acquire stays raw (documented exception). |
| networking-02 | high | confirmed. `net.rs:1178` per-IP SYN guard. `:1201-1219` SynRcvd with no timer. `free_slot` (`:293-300`) skips live SynRcvd. `MAX_TCP_CONNS=4` (`:54`). | T6 |
| networking-16 | high | confirmed. `main.rs:545` gate. `net.rs:547` `MAX_RX_FRAMES_PER_POLL=64`. `net_gmac_rk3588.rs:143` `RX_RING_SIZE=64`. `:979` receive-all filter. | T5, T10–T12 (servicing), T17 (filter plus ring, board-verify) |
| networking-17 | medium | confirmed. `dns.rs:1402-1500` spin with `timeout_loops`. Callers `:714`/`:820` pass 2 000 000. `ntp.rs:73` `NTP_TIMEOUT_LOOPS=1_000_000`, call at `:261`. `dhcp.rs:442` `RENEW_TIMEOUT_LOOPS=200_000` used at `:505` from `dhcp::poll`. | T7 (DHCP renewal non-blocking), T8 (DNS/NTP deadline waits) |
| networking-24 | medium | confirmed. `sshd.rs:13` `MAX_SESSIONS=4`, no timeout symbols. `net.rs:561-569` `register_server` falls through silently (comment `:533-544` admits it). | T4 (SSH pre-auth/idle/absolute), T2 (loud `register_server`). Configurable per-listener capacity goes to NETSTK (each `TcpConn` carries a 512 KiB RX ring, `net.rs:55`). |
| python-runtime-gui-02 | high | confirmed. `main.rs:545`. `python.rs:6567-6578` idle-wait comment ("polling is the ONLY input source"). `gui.py:8041-8047` `App.run` only calls `_step`. | T5, T11, T12, T18 |
| python-runtime-gui-03 | high | confirmed with one nuance. No budget or interrupt exists: `mphalport.h:26-27` delay no-ops, `python.rs:411-421` spins forever, `mpconfigport.h:174` `STACK_CHECK=0`. Python-function recursion **is** already bounded by the patched pystack (`third_party/micropython/py/pystack.c:66-69` raises `RuntimeError(pystack_space_exhausted)`). Only native C recursion (repr/print of deep containers) is unbounded. | T12, T13, T14 |
| reliability-resilience-05 | blocker | confirmed. `main.rs:545-550`. `sshd.rs:730-735` repeats the gate. `python.rs:11982` background poll only re-runs a GUI script. | T5, T3, T11, T12, T18 |
| reliability-resilience-06 | high | confirmed. `net.rs:1210-1219` (`snd_una = snd_next`, `rto_deadline = 0`). `rto_poll` (`:1496-1498`) needs `tx_len != 0`. No age field in `TcpConn` (`:69-107`). **Also found:** the `SynRcvd` arm (`:1279-1286`) accepts ANY ACK and does not compare against `snd_iss+1`. | T6 (timer, eviction, ACK validation) |
| reliability-resilience-09 | medium | confirmed. `cli.rs:3216-3221` only drains console input. `llm_engine.rs:8353-8357` mid-layer yield. `supervisor.rs:74-78` raises LlmRuntime stall to 120 s. | T10. FAULT re-tunes the 120 s threshold after T10 lands. |
| reliability-resilience-13 | medium | confirmed. `sshd.rs:12-25` constants cover throttling only. The `sshd.rs:749-800` accept loop closes only on throttle, policy or capacity. | T4 |
| agent-control-plane-08 | high | confirmed. `python.rs:11779-11790` `execute_script` has no deadline. `python.rs:54` `SANDBOX_ENABLED=false`. `agent_os.py:20` `TOOLS_DIR="/tools"`. | T12, T13 (VM budget, 30 s default for agent-generated non-GUI scripts). Sandbox default-on and tools under the sandbox root go to AGENT. |
| agent-control-plane-v02 | medium | confirmed. `agent_control.rs:2988-2990` `tick()` returns while busy or GUI. `request_tick` (`:381`) and `poll_background_job` (`:2342`) repeat it. `HANDBOOK.md:602` describes the tick with no caveat. | T15 (pressure-only tick incl. SSH lockdown from nested pumps), T19 (HANDBOOK) |
| APPX:reliability-resilience-v04 (line 4750) | high | confirmed. Same as python-runtime-gui-03. `docs/compliance/THREAT_MODEL.md:198` still lists "bounded plugin runtime (planned)". | T12, T13, T19 (threat-model row D) |

Other defects found while verifying, all covered:

- The DNS reply filter at `dns.rs:1476` drops every reply whose source port is not 53 unless the device sits on slirp. NTP uses the same function (`ntp.rs:261`), so NTP replies from port 123 are rejected on a real LAN. T8 fixes this with an `expected_src_port` parameter.
- On SMP images the agent worker on core 3 runs `tick()` → background jobs → `dns` → `net::poll()` concurrently with core 0's `task_service_io`. Two cores then drain the same NIC descriptor ring. T5 introduces the core-0-only rule, and T8/T9 remove the off-core drains.

## Contracts

**Produced — C-SVC (owner SVC).** The sketch was right. Two adaptations: a fifth origin `ClientWait` for client wait loops, and a `wait_until` helper that replaces every spin wait.

Pure (host-mounted), `src/kernel/svc_policy.rs`:

```rust
pub enum PumpOrigin { MainLoop = 0, PythonVmHook = 1, InferenceCallback = 2, GuiEventLoop = 3, ClientWait = 4 }
pub enum SshdMode { Off, TransportOnly, Full }
pub struct PumpPlan { pub net_every_call: bool, pub net_on_pass: bool, pub listeners: bool, pub sshd: SshdMode,
                      pub dhcp_full: bool, pub dhcp_renew_only: bool, pub camstream: bool,
                      pub agent_pressure: bool, pub rate_limited: bool }
pub fn plan_for(origin: PumpOrigin, foreground_busy: bool, nested_enabled: bool) -> PumpPlan;
pub struct StepGuard { .. }  impl StepGuard { pub fn try_take(flag: &'static AtomicBool) -> Option<StepGuard> }
pub fn ms_to_ticks(ms: u64, freq_hz: u64) -> u64;  pub fn ticks_to_us(ticks: u64, freq_hz: u64) -> u64;
pub fn deadline_after(now: u64, ms: u64, freq_hz: u64) -> u64;  pub fn deadline_reached(now: u64, deadline: u64) -> bool;
pub enum HookAction { Continue = 0, Interrupt = 1, Abort = 2 }          // FFI discriminants
pub struct ScriptRun { .. }  pub struct ScriptOutcome { pub reason: StopReason, pub aborted: bool, pub budget_ms: Option<u64> }
pub fn generated_script_budget_ms(is_gui: bool, requires_stdin: bool, configured_ms: u64) -> Option<u64>;
```

Impure, `src/kernel/svc.rs`:

```rust
pub use crate::kernel::svc_policy::PumpOrigin;
pub fn service_pump(origin: PumpOrigin);                  // core 0 only; re-entrancy guarded per step; rate limited for nested origins
pub fn wait_until(timeout_ms: u64, ready: impl FnMut() -> bool) -> bool;   // deadline wait that keeps pumping
pub fn nested_pump_active() -> bool;
pub fn script_budget_exceeded() -> bool;                  // C-SVC name kept; read-only
pub fn set_next_exec_budget(ms: Option<u64>);
pub fn vm_hook(stack_used_bytes: usize) -> HookAction;    // called by nexusai_vm_hook (python.rs FFI)
```

Other interfaces this plan defines (not cross-workstream contracts):

- `net::udp_mailbox_arm/take/disarm`
- `net::poll_reentry_skips`, `net::syn_rcvd_stats`, `net::selftest_syn_rcvd`
- `sshd::poll_with_mode`, `sshd::timeouts/set_timeouts/timeout_stats`
- `dhcp::poll_renewal_only/force_renewal/renew_stats`
- `agent_control::tick_pressure_only/pressure_only_stats`
- `scheduler::overrun_stats`
- `drivers::net_gmac_rk3588::packet_filter_value/set_promiscuous`

**Consumed:**

- **C-UCFCHECK** (TRUTH): T19 edits `UCF_CONTROLS.yaml` and runs `--emit`/`--check`.
- **C-TIME** (TIME): not required. `svc` deadlines use CNTVCT directly, which is the same monotonic source C-TIME's `monotonic_ms()` wraps. Once TIME lands, the one-line `now` helpers may be re-pointed; no behaviour depends on it.
- **C-FAULT** (FAULT): no code dependency. FAULT adds `supervisor::heartbeat(ServiceId::…)` inside `service_pump` (see Handoffs).
- **C-KEYROLES** (KEYS): not consumed. The liveness test depends on today's slot `0xD604` seed that `run_e2e.sh` bakes in. KEYS must keep `run_e2e.sh` provisioning an SSH-usable key when it splits the slot roles.

## File Structure

| File | Action | Responsibility |
|---|---|---|
| `src/kernel/svc_policy.rs` | Create (T1, extended T12) | Pure pump plan, tick math, latency/gap stats, step guard, script-run interrupt/budget state machine |
| `src/kernel/udp_mailbox.rs` | Create (T2, extended T8) | Pure SPSC UDP reply mailbox and UDP-reply frame validation |
| `src/kernel/session_deadline.rs` | Create (T4) | Pure SSH pre-auth/idle/absolute deadline policy |
| `src/kernel/tcp_timers.rs` | Create (T6) | Pure SYN-RCVD lifetime policy, half-open victim choice, ACK check, test-frame builder |
| `src/kernel/svc.rs` | Create (T5, extended T6/7/12/13/15/16) | Impure pump, `wait_until`, stats, VM hook, UART pushback, script budget state |
| `src/kernel/mod.rs` | Modify | Register the five new modules |
| `src/kernel/net.rs` | Modify (T2, T6) | Guarded single RX drainer, mailbox delivery, loud `register_server`, SYN-RCVD timer/eviction/ACK check, selftest |
| `src/kernel/dhcp.rs` | Modify (T7) | Non-blocking renewal via mailbox, renew-only entry, forced renewal hook |
| `src/kernel/dns.rs` | Modify (T8, T9) | `poll_udp_response` via mailbox + `wait_until`; ARP and retry waits pump |
| `src/kernel/ntp.rs` | Modify (T8) | Arm mailbox, ms timeout, source port 123 |
| `src/kernel/sshd.rs` | Modify (T3, T4) | `poll_with_mode`, re-entrancy guard, deferred exec, busy notice, session deadlines, timeouts CLI backend |
| `src/main.rs` | Modify (T5) | `task_service_io` becomes a pump call plus the existing deferred logging |
| `src/kernel/cli.rs` | Modify (T4, T5, T6, T7, T9, T12, T13) | `svc` command, `sshd timeouts`, generated-script budget, two client waits |
| `src/kernel/python.rs` | Modify (T10, T11, T12) | Exec begin/end budget plumbing, outcome messages, `nexusai_vm_hook` export, input() pump, GUI idle-wait pump |
| `micropython_port/mpconfigport.h` | Modify (T12, T13, T14) | VM hook macros, `KBD_EXCEPTION`, `ENABLE_VM_ABORT`, `STACK_CHECK` |
| `micropython_port/nexusai_mp.c` | Modify (T12, T13) | `nexusai_vm_hook_c`, abort buffer, post-abort hygiene |
| `micropython_port/gui.py` | Modify (T12) | `KeyboardInterrupt` stops `App` cleanly instead of being logged as a widget fault |
| `src/kernel/llm_engine.rs` | Modify (T10) | Pump from the per-layer callback; `ENGINE` nested-pump assertion |
| `src/kernel/wm.rs`, `src/kernel/agent_ui.rs` | Modify (T11) | Pump from Rust GUI loops |
| `src/kernel/{weather,grpc_client,camstream,ota_doorbell,web_search,miot,https_client}.rs` | Modify (T9) | Client waits call `service_pump(ClientWait)` |
| `src/kernel/agent_control.rs` | Modify (T15) | Shared event ingestion, pressure-only tick, tick mutual exclusion |
| `src/kernel/scheduler.rs` | Modify (T16) | Per-dispatch duration measurement and overrun counters |
| `src/drivers/net_gmac_rk3588.rs` | Modify (T17) | Perfect+broadcast filter, 256-entry RX ring, promiscuous escape hatch |
| `tests/kernel_unit_tests.rs` | Modify | Mount and test the pure modules and the GMAC filter helper |
| `tests/svc/svc_cli_driver.py` | Create (T5, phases added later) | QEMU serial driver for `make test-svc-cli` |
| `Makefile` | Modify (T5, T18) | `test-svc-cli`, `test-svc-liveness` |
| `tools/medical_test_env/run_e2e.sh`, `tools/medical_test_env/clients.py` | Modify (T18) | Opt-in liveness mode, suite selection, SSH banner and pre-auth suites |
| `docs/architecture/service-loop-bounded-latency.md` | Create (T19) | ADR: execution model, invariants, measured worst-case service latency |
| `HANDBOOK.md`, `docs/compliance/THREAT_MODEL.md`, `docs/compliance/UCF_CONTROLS.yaml`, `docs/python_api/gui.md` | Modify (T19) | Truthful operator and compliance text |

---

### Task 1: Pure pump policy module (`svc_policy.rs`)

**Files:**
- Create: `src/kernel/svc_policy.rs`
- Modify: `src/kernel/mod.rs`: add `pub mod svc_policy;` after `pub mod sshd;` (line 196)
- Test: `tests/kernel_unit_tests.rs` (append at end of file)

**Interfaces:** Produces `PumpOrigin`, `SshdMode`, `PumpPlan`, `plan_for`, `StepGuard`, `pump_allowed_on_core`, `ms_to_ticks`, `ticks_to_us`, `deadline_after`, `deadline_reached`, `gate_open`, `LatencyStats`, `GapTracker`. Consumes nothing.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/svc_policy.rs"]
mod kernel_svc_policy;

mod svc_policy_tests {
    //! C-SVC pure policy (2026-09-29 gap review, workstream SVC).
    use super::kernel_svc_policy::*;
    use core::sync::atomic::AtomicBool;
    use PumpOrigin::*;

    #[test]
    fn main_loop_idle_runs_everything() {
        let p = plan_for(MainLoop, false, true);
        assert!(p.net_every_call && p.listeners && p.dhcp_full && p.camstream);
        assert_eq!(p.sshd, SshdMode::Full);
        assert!(!p.rate_limited && !p.agent_pressure && !p.dhcp_renew_only);
    }

    #[test]
    fn busy_main_loop_downgrades_to_foreground_plan() {
        let p = plan_for(MainLoop, true, true);
        assert_eq!(p.sshd, SshdMode::TransportOnly);
        assert!(!p.camstream && p.rate_limited && p.dhcp_renew_only && !p.dhcp_full);
    }

    #[test]
    fn nested_origins_never_run_full_sshd_camstream_or_blocking_dhcp() {
        for o in [PythonVmHook, GuiEventLoop, InferenceCallback] {
            for busy in [false, true] {
                let p = plan_for(o, busy, true);
                assert_ne!(p.sshd, SshdMode::Full, "{:?}", o);
                assert!(!p.camstream && !p.dhcp_full && p.rate_limited && p.listeners);
                assert!(p.net_on_pass && !p.net_every_call);
            }
        }
    }

    #[test]
    fn inference_callback_never_touches_agent_state() {
        assert!(!plan_for(InferenceCallback, false, true).agent_pressure);
        assert!(plan_for(PythonVmHook, true, true).agent_pressure);
        assert!(plan_for(GuiEventLoop, true, true).agent_pressure);
    }

    #[test]
    fn client_wait_always_drains_net_even_when_nested_disabled() {
        let on = plan_for(ClientWait, false, true);
        assert!(on.net_every_call && on.listeners && on.rate_limited);
        assert_eq!(on.sshd, SshdMode::TransportOnly);
        let off = plan_for(ClientWait, false, false);
        assert!(off.net_every_call && !off.listeners);
        assert_eq!(off.sshd, SshdMode::Off);
    }

    #[test]
    fn nested_off_restores_the_old_gate() {
        assert!(plan_for(PythonVmHook, true, false).is_idle());
        assert!(plan_for(MainLoop, true, false).is_idle());
        assert!(!plan_for(MainLoop, false, false).is_idle());
    }

    #[test]
    fn deadline_math_survives_counter_wrap() {
        let now = u64::MAX - 10;
        assert_eq!(deadline_after(now, 1, 1000), u64::MAX - 9);
        let d = deadline_after(now, 1000, 1000); // 1000 ticks → wraps to 989
        assert_eq!(d, 989);
        assert!(!deadline_reached(now, d));
        assert!(deadline_reached(d, d));
        assert!(deadline_reached(d.wrapping_add(5), d));
    }

    #[test]
    fn ms_ticks_conversion_is_exact_and_saturating() {
        assert_eq!(ms_to_ticks(10, 24_000_000), 240_000);
        assert_eq!(ms_to_ticks(u64::MAX, u64::MAX), u64::MAX);
        assert_eq!(ticks_to_us(24_000_000, 24_000_000), 1_000_000);
        assert_eq!(ticks_to_us(5, 0), 0);
        assert_eq!(ticks_to_us(u64::MAX, 1), u64::MAX);
    }

    #[test]
    fn gate_opens_on_first_call_and_after_period() {
        assert!(gate_open(100, 0, 50));
        assert!(!gate_open(120, 100, 50));
        assert!(gate_open(150, 100, 50));
    }

    #[test]
    fn latency_stats_track_max_and_mean() {
        let mut s = LatencyStats::new();
        assert_eq!(s.mean_ticks(), 0);
        s.record(10);
        s.record(30);
        assert_eq!((s.count, s.max_ticks, s.mean_ticks()), (2, 30, 20));
    }

    #[test]
    fn gap_tracker_ignores_first_pass_and_records_worst_gap() {
        let mut g = GapTracker::new();
        g.record_pass(1000);
        assert_eq!(g.max_gap_ticks, 0);
        g.record_pass(1500);
        g.record_pass(1600);
        assert_eq!(g.max_gap_ticks, 500);
        g.reset(2000);
        assert_eq!(g.max_gap_ticks, 0);
        g.record_pass(2100);
        assert_eq!(g.max_gap_ticks, 100);
    }

    static GUARD_FLAG: AtomicBool = AtomicBool::new(false);

    #[test]
    fn step_guard_blocks_reentry_and_releases_on_drop() {
        let g = StepGuard::try_take(&GUARD_FLAG).expect("first take");
        assert!(StepGuard::try_take(&GUARD_FLAG).is_none());
        drop(g);
        assert!(StepGuard::try_take(&GUARD_FLAG).is_some());
    }

    #[test]
    fn only_core_zero_pumps() {
        assert!(pump_allowed_on_core(0));
        assert!(!pump_allowed_on_core(3));
    }

    #[test]
    fn origin_labels_and_indices_are_stable() {
        for (i, o) in PumpOrigin::ALL.iter().enumerate() {
            assert_eq!(o.index(), i);
        }
        assert_eq!(ClientWait.label(), "client-wait");
    }
}
```

- [ ] **Step 2: Run the tests to confirm they fail.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin svc_policy`. Expected: compile error `couldn't read src/kernel/svc_policy.rs`.

- [ ] **Step 3: Implement.** Create `src/kernel/svc_policy.rs`:

```rust
//! Pure policy for the service pump — contract C-SVC (2026-09-29 gap review,
//! workstream SVC; core-kernel-02, reliability-resilience-05, networking-16,
//! python-runtime-gui-02).
//!
//! Leaf module: `core` only, no kernel imports, so tests/kernel_unit_tests.rs
//! can `#[path]`-mount it.  The impure half (the actual polls) is
//! `kernel::svc`.
//!
//! WHY a per-origin plan: the pump runs nested inside a MicroPython bytecode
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
    /// MICROPY_VM_HOOK_LOOP/RETURN and the blocking `input()` wait.
    PythonVmHook = 1,
    /// `llm_engine` per-layer progress callback.
    InferenceCallback = 2,
    /// Python `nexusai_gui_idle_wait`, Rust WM and agent_ui modal loops.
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
    rate_limited: true,
};

/// Decide what `origin` may service.
///
/// `foreground_busy` = a MicroPython exec, a foreground GUI session or a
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
        PumpOrigin::InferenceCallback => PumpPlan {
            agent_pressure: false,
            ..FOREGROUND_PLAN
        },
        // PythonVmHook, GuiEventLoop, and a MainLoop call that finds the
        // foreground busy (defensive — the main loop does not normally run
        // while core 0 is inside a script/GUI/inference).
        _ => FOREGROUND_PLAN,
    }
}

/// Only core 0 runs pump steps: the NIC rings, the TcpServer tables and all
/// listener state are core-0 state.  (Before 2026-09-29 the core-3 agent
/// worker's DNS/NTP background jobs called net::poll concurrently with core
/// 0's task_service_io — two drainers on one descriptor ring.)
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

/// RAII claim on a pump step.  A step already on the stack (e.g. sshd::poll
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
```

Add `pub mod svc_policy;` to `src/kernel/mod.rs` directly after `pub mod sshd;`.

- [ ] **Step 4: Run the tests to confirm they pass.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin svc_policy`. Expected: `test result: ok. 14 passed`.
- [ ] **Step 5: Run the bare-metal gates.** `cargo build --target aarch64-unknown-none` and `cargo check --target aarch64-unknown-none --no-default-features` both succeed. The module is unused so far; the `#[allow(dead_code)]` sits only on the test mount, so a `dead_code` warning in the kernel build is expected until Task 5.
- [ ] **Step 6: Commit.**

```bash
git add src/kernel/svc_policy.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(svc): pure service-pump policy, tick math and step guard (C-SVC)

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: One RX-ring owner. Guarded `net::poll`, UDP reply mailbox, loud `register_server`

**Files:**
- Create: `src/kernel/udp_mailbox.rs`
- Modify: `src/kernel/net.rs`:
  - `init` (lines 437-452)
  - `register_server` (561-569) and its comment (533-544)
  - `poll` (571-676)
  - the non-fragment UDP arm of `handle_ipv4` (1027-1041)
- Modify: `src/kernel/mod.rs` (`pub mod udp_mailbox;` in alphabetical position)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces `udp_mailbox::FrameMailbox { new, arm, disarm, is_armed, offer, take, dropped }`.
- Produces `net::udp_mailbox_arm(port: u16) -> bool`, `net::udp_mailbox_take(port: u16, out: &mut [u8]) -> Option<usize>`, `net::udp_mailbox_disarm(port: u16)`, `net::udp_mailbox_dropped() -> u32`.
- Produces `net::poll_reentry_skips() -> u32` and `net::register_server(*mut TcpServer) -> bool` (was `()`).

- [ ] **Step 1: Write the failing tests.** Append:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/udp_mailbox.rs"]
mod kernel_udp_mailbox;

mod udp_mailbox_tests {
    use super::kernel_udp_mailbox::*;

    fn frame(tag: u8, len: usize) -> Vec<u8> {
        vec![tag; len]
    }

    #[test]
    fn unarmed_port_is_not_consumed() {
        let mb = FrameMailbox::new();
        assert!(!mb.offer(53000, &frame(1, 60)));
    }

    #[test]
    fn armed_port_round_trips_one_frame() {
        let mb = FrameMailbox::new();
        assert!(mb.arm(53000));
        assert!(mb.offer(53000, &frame(7, 60)));
        let mut out = [0u8; 1600];
        assert_eq!(mb.take(53000, &mut out), Some(60));
        assert!(out[..60].iter().all(|&b| b == 7));
        assert_eq!(mb.take(53000, &mut out), None);
    }

    #[test]
    fn full_slot_drops_newest_and_counts() {
        let mb = FrameMailbox::new();
        mb.arm(68);
        assert!(mb.offer(68, &frame(1, 300)));
        assert!(mb.offer(68, &frame(2, 300)), "armed port consumes even when full");
        assert_eq!(mb.dropped(), 1);
        let mut out = [0u8; 1600];
        assert_eq!(mb.take(68, &mut out), Some(300));
        assert_eq!(out[0], 1, "first frame kept");
    }

    #[test]
    fn oversize_frame_is_dropped_not_truncated() {
        let mb = FrameMailbox::new();
        mb.arm(123);
        assert!(mb.offer(123, &frame(9, MAILBOX_FRAME_MAX + 1)));
        let mut out = [0u8; 2048];
        assert_eq!(mb.take(123, &mut out), None);
        assert_eq!(mb.dropped(), 1);
    }

    #[test]
    fn arm_is_idempotent_and_capacity_bounded() {
        let mb = FrameMailbox::new();
        for p in 1..=MAILBOX_SLOTS as u16 {
            assert!(mb.arm(p));
        }
        assert!(!mb.arm(99), "no free slot");
        assert!(mb.arm(3), "already armed");
        mb.disarm(3);
        assert!(mb.arm(99));
        assert!(mb.is_armed(99) && !mb.is_armed(3));
    }

    #[test]
    fn disarm_discards_pending_frame() {
        let mb = FrameMailbox::new();
        mb.arm(5353);
        mb.offer(5353, &frame(4, 80));
        mb.disarm(5353);
        mb.arm(5353);
        let mut out = [0u8; 128];
        assert_eq!(mb.take(5353, &mut out), None);
    }

    #[test]
    fn port_zero_is_never_armed() {
        let mb = FrameMailbox::new();
        assert!(!mb.arm(0));
        assert!(!mb.offer(0, &frame(1, 10)));
    }

    #[test]
    fn take_truncates_to_caller_buffer() {
        let mb = FrameMailbox::new();
        mb.arm(40000);
        mb.offer(40000, &frame(3, 100));
        let mut out = [0u8; 10];
        assert_eq!(mb.take(40000, &mut out), Some(10));
    }
}
```

- [ ] **Step 2: Run the tests to confirm they fail.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin udp_mailbox`. Expected: `couldn't read src/kernel/udp_mailbox.rs`.

- [ ] **Step 3: Implement the pure mailbox.** Create `src/kernel/udp_mailbox.rs`:

```rust
//! Single-producer / single-consumer UDP reply mailbox (2026-09-29, SVC —
//! core-kernel-v02, networking-17).
//!
//! WHY: DNS, NTP and the DHCP renewal pulled raw frames off the NIC RX ring
//! themselves (net::recv_raw_ethernet_frame) and re-injected what was not
//! theirs, so during every lookup the ring had two owners and no TCP flush,
//! RTO or listener poll ran (dhcp.rs even warned "do NOT call net::poll()
//! here").  Now net::poll is the only drainer: a client ARMS a slot for its
//! local UDP port, net.rs OFFERS each IPv4/UDP frame to the mailbox before
//! its listener dispatch, and the client TAKES the frame from its wait loop.
//!
//! Concurrency: `offer` runs on core 0 inside net::poll; `arm`/`take`/
//! `disarm` run on the client's core (the SMP agent worker resolves DNS on
//! core 3).  A slot's `state` is the only handshake: the producer writes the
//! frame and publishes FULL (Release); the consumer observes FULL (Acquire),
//! copies, publishes EMPTY.  The buffer is never written while FULL.  A
//! frame in flight across a disarm/re-arm can surface under the new port;
//! every consumer re-validates ports/ids (dhcp parse_reply xid,
//! check_udp_reply dst port), so that race is harmless.
//!
//! Leaf module (`core` only) — host-mounted by tests/kernel_unit_tests.rs.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU8, AtomicUsize, Ordering};

pub const MAILBOX_SLOTS: usize = 4;
/// Largest Ethernet frame kept (ETH_MTU is 1514 on both NIC backends).
pub const MAILBOX_FRAME_MAX: usize = 1536;

const STATE_EMPTY: u8 = 0;
const STATE_FULL: u8 = 1;

#[allow(clippy::declare_interior_mutable_const)]
const PORT_INIT: AtomicU16 = AtomicU16::new(0);
#[allow(clippy::declare_interior_mutable_const)]
const STATE_INIT: AtomicU8 = AtomicU8::new(STATE_EMPTY);
#[allow(clippy::declare_interior_mutable_const)]
const LEN_INIT: AtomicUsize = AtomicUsize::new(0);

pub struct FrameMailbox {
    ports: [AtomicU16; MAILBOX_SLOTS],
    state: [AtomicU8; MAILBOX_SLOTS],
    lens: [AtomicUsize; MAILBOX_SLOTS],
    frames: [UnsafeCell<[u8; MAILBOX_FRAME_MAX]>; MAILBOX_SLOTS],
    dropped: AtomicU32,
}

// Safety: see module doc — a slot buffer is written only by the producer
// while state == EMPTY and read only by the consumer while state == FULL.
unsafe impl Sync for FrameMailbox {}

impl FrameMailbox {
    pub const fn new() -> Self {
        Self {
            ports: [PORT_INIT; MAILBOX_SLOTS],
            state: [STATE_INIT; MAILBOX_SLOTS],
            lens: [LEN_INIT; MAILBOX_SLOTS],
            frames: [
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
            ],
            dropped: AtomicU32::new(0),
        }
    }

    fn slot_of(&self, port: u16) -> Option<usize> {
        if port == 0 {
            return None;
        }
        (0..MAILBOX_SLOTS).find(|&i| self.ports[i].load(Ordering::Acquire) == port)
    }

    /// Claim a slot for `port` (idempotent).  False when port is 0 or all
    /// slots are taken.
    pub fn arm(&self, port: u16) -> bool {
        if port == 0 {
            return false;
        }
        if self.slot_of(port).is_some() {
            return true;
        }
        for i in 0..MAILBOX_SLOTS {
            if self.ports[i]
                .compare_exchange(0, port, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.state[i].store(STATE_EMPTY, Ordering::Release);
                return true;
            }
        }
        false
    }

    pub fn disarm(&self, port: u16) {
        if let Some(i) = self.slot_of(port) {
            self.ports[i].store(0, Ordering::Release);
            self.state[i].store(STATE_EMPTY, Ordering::Release);
        }
    }

    pub fn is_armed(&self, port: u16) -> bool {
        self.slot_of(port).is_some()
    }

    /// Producer (net::poll).  Returns true when an armed slot for `dst_port`
    /// consumed the frame (stored, or dropped because full/oversize) — the
    /// caller must then NOT dispatch it to UDP listeners.
    pub fn offer(&self, dst_port: u16, frame: &[u8]) -> bool {
        let Some(i) = self.slot_of(dst_port) else {
            return false;
        };
        if frame.len() > MAILBOX_FRAME_MAX || self.state[i].load(Ordering::Acquire) == STATE_FULL {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        // Safety: state == EMPTY — the consumer is not reading this buffer.
        unsafe {
            (*self.frames[i].get())[..frame.len()].copy_from_slice(frame);
        }
        self.lens[i].store(frame.len(), Ordering::Relaxed);
        self.state[i].store(STATE_FULL, Ordering::Release);
        true
    }

    /// Consumer.  Copies the pending frame (truncated to `out`) and frees
    /// the slot for the next one.
    pub fn take(&self, port: u16, out: &mut [u8]) -> Option<usize> {
        let i = self.slot_of(port)?;
        if self.state[i].load(Ordering::Acquire) != STATE_FULL {
            return None;
        }
        let n = self.lens[i].load(Ordering::Relaxed).min(out.len());
        // Safety: state == FULL — the producer does not write this buffer
        // until we publish EMPTY below.
        unsafe {
            out[..n].copy_from_slice(&(*self.frames[i].get())[..n]);
        }
        self.state[i].store(STATE_EMPTY, Ordering::Release);
        Some(n)
    }

    pub fn dropped(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed)
    }
}
```

- [ ] **Step 4: Implement the net.rs side.**
  - (a) Next to `static mut SERVERS` (line ~548) add:

```rust
/// UDP reply mailbox (2026-09-29, SVC).  Heap-allocated once in `init()`
/// (BSS TLB-aliasing note above) before any core can arm a slot.
static mut UDP_MAILBOX: *const crate::kernel::udp_mailbox::FrameMailbox = core::ptr::null();

fn udp_mailbox() -> Option<&'static crate::kernel::udp_mailbox::FrameMailbox> {
    unsafe {
        let p = core::ptr::read_volatile(core::ptr::addr_of!(UDP_MAILBOX));
        if p.is_null() { None } else { Some(&*p) }
    }
}

pub fn udp_mailbox_arm(port: u16) -> bool {
    udp_mailbox().map_or(false, |m| m.arm(port))
}

pub fn udp_mailbox_take(port: u16, out: &mut [u8]) -> Option<usize> {
    udp_mailbox()?.take(port, out)
}

pub fn udp_mailbox_disarm(port: u16) {
    if let Some(m) = udp_mailbox() {
        m.disarm(port);
    }
}

pub fn udp_mailbox_dropped() -> u32 {
    udp_mailbox().map_or(0, |m| m.dropped())
}

/// Single-drainer guard for [`poll`] (2026-09-29, SVC / core-kernel-v02).
/// A nested call — a client wait loop reached from inside a pump step while
/// an outer poll is still on the stack, or another core — returns at once
/// instead of recursing into the frame handlers or racing the descriptor
/// ring.
static NET_POLL_ACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static NET_POLL_REENTRY_SKIPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub fn poll_reentry_skips() -> u32 {
    NET_POLL_REENTRY_SKIPS.load(core::sync::atomic::Ordering::Relaxed)
}
```

  - (b) In `init()`, before `true`: allocate the mailbox exactly once.

```rust
    unsafe {
        if core::ptr::read_volatile(core::ptr::addr_of!(UDP_MAILBOX)).is_null() {
            let mb = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(
                crate::kernel::udp_mailbox::FrameMailbox::new(),
            ));
            core::ptr::write_volatile(core::ptr::addr_of_mut!(UDP_MAILBOX), mb as *const _);
        }
    }
```

  - (c) Rename the existing `pub fn poll() {` to `fn poll_inner() {` (body unchanged) and add above it:

```rust
pub fn poll() {
    use core::sync::atomic::Ordering;
    if NET_POLL_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        NET_POLL_REENTRY_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    poll_inner();
    NET_POLL_ACTIVE.store(false, Ordering::Release);
}
```

  - (d) Replace `register_server` and rewrite the "fails SILENTLY" sentence of the comment above `MAX_SERVERS` to: "`register_server` now returns false and logs loudly when the table is full (2026-09-29, networking-24); keep this ≥ 2× the number of registered servers."

```rust
pub fn register_server(server: *mut TcpServer) -> bool {
    let servers = ensure_servers();
    for i in 0..MAX_SERVERS {
        if servers[i].is_null() || servers[i] == server {
            servers[i] = server;
            return true;
        }
    }
    let port = unsafe { (*server).listen_port };
    crate::drivers::uart::Uart::new().write_line(&alloc::format!(
        "net: server table full ({} slots) - listener port {} NOT registered",
        MAX_SERVERS, port
    ));
    logging::log_network(
        crate::arch::aarch64::counter_value(),
        "net",
        "register-server-failed",
        &alloc::format!("port={}", port),
        logging::LogOutcome::Failure,
        "server-table-full",
    );
    false
}
```

  - (e) In `handle_ipv4`'s non-fragment `IPPROTO_UDP =>` arm, directly before `dispatch_udp(dst_port, src_ip, payload);` insert:

```rust
            // Armed UDP clients (DNS/NTP/DHCP renewal) get their replies from
            // the mailbox instead of draining the RX ring themselves.
            if let Some(mb) = udp_mailbox() {
                if mb.offer(dst_port, frame) {
                    return;
                }
            }
```

  - (f) Register the module: add `pub mod udp_mailbox;` to `src/kernel/mod.rs`.

- [ ] **Step 5: Run tests and gates.**
  - `cargo test --test kernel_unit_tests --target aarch64-apple-darwin udp_mailbox`. Expected: `8 passed`.
  - Run the three bare-metal gates. Callers of `register_server` ignore the new `bool`; that is not a warning for plain `bool`.
- [ ] **Step 6: Run the QEMU regression.** Run `make test-cli`. Expected: `test-cli: PASS`. Then `grep -c "dhcp lease acquired" .state/serial.log` should print ≥ 1. Boot DHCP still uses the raw path, and port 68 is not armed at boot.
- [ ] **Step 7: Commit.**

```bash
git add src/kernel/udp_mailbox.rs src/kernel/net.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(net): single guarded RX drainer, UDP reply mailbox, loud register_server

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 3: sshd transport-only mode, re-entrancy guard, deferred exec

**Files:** Modify `src/kernel/sshd.rs`:

- imports (lines 1-10)
- constants (12-25)
- `Session` struct (79-111)
- `init_sessions` (397-436)
- `poll` (722-1706)

**Interfaces:**
- Consumes `svc_policy::SshdMode`.
- Produces `pub fn poll_with_mode(requested: SshdMode)`, `pub fn reentry_stats() -> (u32, u32)`, and `pub fn poll()`, which keeps its signature and means `poll_with_mode(SshdMode::Full)`.

- [ ] **Step 1: Write the failing check.** No host test is possible: `sshd.rs` depends on sunset, cli and net. The failing check is the build itself. Temporarily add `let _ = crate::kernel::sshd::poll_with_mode;` at the top of `task_service_io` in `src/main.rs`, then run `cargo build --target aarch64-unknown-none`. Expected: `error[E0425]: cannot find function poll_with_mode`. Remove the probe line.

- [ ] **Step 2: Implement.**
  - (a) Imports:
    - Add `use crate::kernel::svc_policy::SshdMode;`
    - Add `use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};`
  - (b) Constants after `SSHD_RESPONSE_MAX`:

```rust
/// While a foreground script/GUI/inference owns core 0 the pump runs sshd in
/// TransportOnly mode (no CLI dispatch).  Stop pulling bytes off the TCP
/// ring once this much undelivered input is buffered, so the TCP window
/// closes (flow control) instead of SSHD_TCP_RX_MAX dropping the session
/// (2026-09-29, SVC).
const SSHD_TRANSPORT_ONLY_RX_HIGH_WATER: usize = 16 * 1024;
const SSHD_BUSY_NOTICE: &[u8] = b"\r\n[nexusai: device busy - a foreground script, GUI or local inference is running; input is held until it finishes]\r\n";

/// sshd::poll dispatches CLI commands, which can start Python or the LLM,
/// whose VM hook / per-layer callback pump the listeners again.  This guard
/// makes that nested call skip sshd instead of aliasing `&mut SshdState`.
static SSHD_POLL_ACTIVE: AtomicBool = AtomicBool::new(false);
static SSHD_REENTRY_SKIPS: AtomicU32 = AtomicU32::new(0);
static SSHD_DEFERRED_EXECS: AtomicU32 = AtomicU32::new(0);
```

  - (c) Add to `struct Session` after `auth_user_id`:

```rust
    /// `exec` request that arrived while the pump ran sshd TransportOnly;
    /// dispatched on the next Full-mode poll (2026-09-29, SVC).
    pending_exec: Option<(alloc::string::String, sunset::ChanNum)>,
    /// One busy notice per TransportOnly stretch for interactive shells.
    busy_notice_sent: bool,
```

    Initialise both in `init_sessions` (`pending_exec: None, busy_notice_sent: false,`) and in the accept path next to `sess.auth_user_id = None;` (`sess.pending_exec = None; sess.busy_notice_sent = false;`).
  - (d) Replace the head of `pub fn poll() {`, i.e. the doc comment and the `interpreter_busy … return;` gate at lines 723-735, with:

```rust
pub fn poll() {
    poll_with_mode(SshdMode::Full);
}

pub fn reentry_stats() -> (u32, u32) {
    (
        SSHD_REENTRY_SKIPS.load(Ordering::Relaxed),
        SSHD_DEFERRED_EXECS.load(Ordering::Relaxed),
    )
}

/// Service-pump entry (contract C-SVC).  The old gate — return while Python
/// ran, a foreground GUI session was active or a WM window was focused
/// ("sunset-side churn/crashes", sshd.rs pre-2026-09-29) — made SSH, the only
/// remote recovery path, dead for the whole session.  Now a busy foreground
/// downgrades to TransportOnly: key exchange, auth, deadlines and output
/// flush keep running; CLI dispatch waits for the foreground to finish.
pub fn poll_with_mode(requested: SshdMode) {
    if requested == SshdMode::Off {
        return;
    }
    if SSHD_POLL_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        SSHD_REENTRY_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let busy = crate::kernel::python::interpreter_busy()
        || crate::kernel::python::foreground_gui_session_active()
        || crate::kernel::wm::gui_active_window() != usize::MAX;
    let mode = if requested == SshdMode::Full && busy {
        SshdMode::TransportOnly
    } else {
        requested
    };
    poll_inner(mode);
    SSHD_POLL_ACTIVE.store(false, Ordering::Release);
}

fn poll_inner(mode: SshdMode) {
```

    The remainder of the old body (from `let Some(s) = sshd_opt() else {`) becomes the body of `poll_inner`.
  - (e) Extract the exec block into a helper placed above `poll()`:

```rust
/// Run one SSH `exec` through the CLI shell and send output, exit-status and
/// EOF.  Extracted from poll() (2026-09-29, SVC) so an exec that arrives while
/// core 0 is inside a foreground script/GUI/inference is parked in
/// `Session::pending_exec` instead of re-entering the CLI from the pump.
fn dispatch_exec(sess: &mut Session, cmd: &str, ch_num: sunset::ChanNum) {
    let Some(ref chan) = sess.chan else {
        return;
    };
    if chan.num() != ch_num {
        return;
    }
    logging::log_auth(0, "ssh-session", "session-exec", cmd, logging::LogOutcome::Success, "command-dispatched");
    let mut out = alloc::vec::Vec::new();
    uart::intercept_begin();
    let mut my_uart = uart::Uart::new_noop();
    sess.shell.execute(cmd.as_bytes(), &mut my_uart);
    let captured = uart::intercept_end();
    if !captured.is_empty() {
        out.extend_from_slice(captured);
    }
    if out.is_empty() || !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    let _ = sess.runner.write_channel(chan, ChanData::Normal, &out);
    // RFC 4254 §6.6: exec expects an exit-status before EOF/close
    // (send_exit_status is the NexusAI patch on the vendored sunset crate).
    let _ = sess.runner.send_exit_status(chan, 0);
    sess.close_after_flush = true;
}
```

    Replace the in-loop block `if let (Some(cmd), Some(ch_num)) = (exec_cmd.as_ref(), exec_chan_num) { … }` with:

```rust
                if let (Some(cmd), Some(ch_num)) = (exec_cmd.take(), exec_chan_num) {
                    if mode == SshdMode::Full {
                        dispatch_exec(sess, &cmd, ch_num);
                    } else {
                        SSHD_DEFERRED_EXECS.fetch_add(1, Ordering::Relaxed);
                        sess.pending_exec = Some((cmd, ch_num));
                    }
                }
```

  - (f) The RX pop: replace `n = conn.rx_pop(&mut tmp_in);` with:

```rust
            n = if mode == SshdMode::TransportOnly
                && sess.tcp_rx_buf.len() >= SSHD_TRANSPORT_ONLY_RX_HIGH_WATER
            {
                0
            } else {
                conn.rx_pop(&mut tmp_in)
            };
```

  - (g) Directly before `if sess.active {` that opens the `runner.progress()` loop, insert:

```rust
        if sess.active && mode == SshdMode::Full {
            if let Some((cmd, ch_num)) = sess.pending_exec.take() {
                dispatch_exec(sess, &cmd, ch_num);
            }
            sess.busy_notice_sent = false;
        }
```

  - (h) Channel data. Split the block that begins `if sess.active { let mut read_buf = [0u8; 256];` at the comment `// Detect channel EOF from client`:
    - The `while let … read_channel_ready()` loop becomes `if sess.active && mode == SshdMode::Full { let mut read_buf = [0u8; 256]; while let … { … } }`.
    - Add a busy-notice branch:

```rust
        } else if sess.active && !sess.busy_notice_sent && sess.runner.read_channel_ready().is_some() {
            if let Some(ref chan) = sess.chan {
                let _ = sess.runner.write_channel(chan, ChanData::Normal, SSHD_BUSY_NOTICE);
                sess.busy_notice_sent = true;
            }
        }
```

    - The EOF detection moves into its own `if sess.active { … }` block, unchanged in content.

- [ ] **Step 3: Run the gates.** `cargo build --target aarch64-unknown-none`, `cargo check --target aarch64-unknown-none --no-default-features`, `cargo check --target aarch64-unknown-none --features medical-device,agent-control`.
- [ ] **Step 4: Run the QEMU regression.** `make test-sshd` should print `test-sshd: PASS`. `make test-medical-e2e` should print `run_e2e: PASS`. SSH is not exercised there, but the image boots with sshd listening.
- [ ] **Step 5: Commit.**

```bash
git add src/kernel/sshd.rs
git commit -m "feat(sshd): transport-only mode and re-entrancy guard; defer exec while foreground busy

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: SSH pre-auth, idle and absolute deadlines

**Files:**
- Create: `src/kernel/session_deadline.rs`
- Modify: `src/kernel/sshd.rs` (`Session`, accept path, per-session loop, auth-success arms, new statics and fns)
- Modify: `src/kernel/cli.rs`: `handle_sshd_command` (46704-…) and help text (44628-44632)
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces `session_deadline::{SessionTimeouts, SessionVerdict, session_verdict, PREAUTH_TIMEOUT_SECS, IDLE_TIMEOUT_SECS, ABSOLUTE_TIMEOUT_SECS}`.
- Produces `sshd::timeouts() -> SessionTimeouts`, `sshd::set_timeouts(u64, u64, u64) -> SessionTimeouts`, `sshd::timeout_stats() -> (u32, u32, u32)`.

- [ ] **Step 1: Write the failing tests.**

```rust
#[path = "../src/kernel/session_deadline.rs"]
mod kernel_session_deadline;

mod session_deadline_tests {
    use super::kernel_session_deadline::*;

    const T: SessionTimeouts = SessionTimeouts::DEFAULT;

    #[test]
    fn defaults_match_ucf_ac005() {
        assert_eq!((T.preauth_secs, T.idle_secs, T.absolute_secs), (30, 900, 43_200));
    }

    #[test]
    fn preauth_deadline_applies_only_before_auth() {
        assert_eq!(session_verdict(129, 100, 100, None, &T), SessionVerdict::Keep);
        assert_eq!(session_verdict(130, 100, 129, None, &T), SessionVerdict::PreauthExpired);
        assert_eq!(session_verdict(130, 100, 129, Some(110), &T), SessionVerdict::Keep);
    }

    #[test]
    fn idle_counts_from_last_peer_byte() {
        assert_eq!(session_verdict(1000 + 899, 0, 1000, Some(10), &T), SessionVerdict::Keep);
        assert_eq!(session_verdict(1000 + 900, 0, 1000, Some(10), &T), SessionVerdict::IdleExpired);
    }

    #[test]
    fn absolute_wins_over_idle() {
        let v = session_verdict(50_000, 0, 0, Some(100), &T);
        assert_eq!(v, SessionVerdict::AbsoluteExpired);
        assert_eq!(v.label(), "absolute-timeout");
    }

    #[test]
    fn clamp_never_lengthens_past_ac005_ceilings() {
        let t = SessionTimeouts::clamped(0, 99_999, 1);
        assert_eq!((t.preauth_secs, t.idle_secs, t.absolute_secs), (5, 900, 600));
        let t = SessionTimeouts::clamped(500, 30, 999_999);
        assert_eq!((t.preauth_secs, t.idle_secs, t.absolute_secs), (120, 60, 43_200));
    }

    #[test]
    fn session_verdict_survives_clock_anomaly() {
        // now earlier than the stamps (counter reset / bad stamp): never expire.
        assert_eq!(session_verdict(5, 100, 100, None, &T), SessionVerdict::Keep);
        assert_eq!(session_verdict(5, 100, 100, Some(100), &T), SessionVerdict::Keep);
    }
}
```

- [ ] **Step 2: Run the tests to confirm they fail.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin session_deadline`. Expected: the module file is missing.

- [ ] **Step 3: Implement the pure module** `src/kernel/session_deadline.rs`:

```rust
//! Pure SSH session deadline policy (2026-09-29, SVC — reliability-
//! resilience-13, networking-24; UCF AC-005 "15 min idle, 12 h absolute").
//!
//! WHY: sshd had auth-failure throttling only.  A peer that connected and
//! never authenticated, or an authenticated session left open, held one of
//! the 4 session/TCP slots forever — two idle peers (per-IP cap 2) could lock
//! administrators out of the only remote recovery path.
//!
//! Leaf module (`core` only) — host-mounted by tests/kernel_unit_tests.rs.

pub const PREAUTH_TIMEOUT_SECS: u64 = 30;
pub const IDLE_TIMEOUT_SECS: u64 = 15 * 60;
pub const ABSOLUTE_TIMEOUT_SECS: u64 = 12 * 60 * 60;

/// Operator-settable ranges.  The upper bounds ARE the AC-005 ceilings: a
/// runtime override may shorten a deadline, never lengthen it past policy.
pub const PREAUTH_RANGE: (u64, u64) = (5, 120);
pub const IDLE_RANGE: (u64, u64) = (60, IDLE_TIMEOUT_SECS);
pub const ABSOLUTE_RANGE: (u64, u64) = (600, ABSOLUTE_TIMEOUT_SECS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionTimeouts {
    pub preauth_secs: u64,
    pub idle_secs: u64,
    pub absolute_secs: u64,
}

impl SessionTimeouts {
    pub const DEFAULT: SessionTimeouts = SessionTimeouts {
        preauth_secs: PREAUTH_TIMEOUT_SECS,
        idle_secs: IDLE_TIMEOUT_SECS,
        absolute_secs: ABSOLUTE_TIMEOUT_SECS,
    };

    pub fn clamped(preauth: u64, idle: u64, absolute: u64) -> Self {
        Self {
            preauth_secs: preauth.clamp(PREAUTH_RANGE.0, PREAUTH_RANGE.1),
            idle_secs: idle.clamp(IDLE_RANGE.0, IDLE_RANGE.1),
            absolute_secs: absolute.clamp(ABSOLUTE_RANGE.0, ABSOLUTE_RANGE.1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionVerdict {
    Keep = 0,
    PreauthExpired = 1,
    IdleExpired = 2,
    AbsoluteExpired = 3,
}

impl SessionVerdict {
    pub const fn label(self) -> &'static str {
        match self {
            SessionVerdict::Keep => "keep",
            SessionVerdict::PreauthExpired => "preauth-timeout",
            SessionVerdict::IdleExpired => "idle-timeout",
            SessionVerdict::AbsoluteExpired => "absolute-timeout",
        }
    }
}

/// All arguments are monotonic seconds (sshd::monotonic_seconds).
/// `authenticated_s` is the time auth succeeded, `None` while pre-auth.
pub fn session_verdict(
    now_s: u64,
    opened_s: u64,
    last_rx_s: u64,
    authenticated_s: Option<u64>,
    t: &SessionTimeouts,
) -> SessionVerdict {
    match authenticated_s {
        None => {
            if now_s.saturating_sub(opened_s) >= t.preauth_secs {
                SessionVerdict::PreauthExpired
            } else {
                SessionVerdict::Keep
            }
        }
        Some(auth_s) => {
            if now_s.saturating_sub(auth_s) >= t.absolute_secs {
                SessionVerdict::AbsoluteExpired
            } else if now_s.saturating_sub(last_rx_s) >= t.idle_secs {
                SessionVerdict::IdleExpired
            } else {
                SessionVerdict::Keep
            }
        }
    }
}
```

- [ ] **Step 4: Wire it into sshd.rs.**
  - (a) Add `use crate::kernel::session_deadline::{self, SessionTimeouts, SessionVerdict};` and `AtomicU64` to the atomic import.
  - (b) Statics and functions:

```rust
static SSH_PREAUTH_SECS: AtomicU64 = AtomicU64::new(session_deadline::PREAUTH_TIMEOUT_SECS);
static SSH_IDLE_SECS: AtomicU64 = AtomicU64::new(session_deadline::IDLE_TIMEOUT_SECS);
static SSH_ABSOLUTE_SECS: AtomicU64 = AtomicU64::new(session_deadline::ABSOLUTE_TIMEOUT_SECS);
static SSH_PREAUTH_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static SSH_IDLE_TIMEOUTS: AtomicU32 = AtomicU32::new(0);
static SSH_ABSOLUTE_TIMEOUTS: AtomicU32 = AtomicU32::new(0);

pub fn timeouts() -> SessionTimeouts {
    SessionTimeouts {
        preauth_secs: SSH_PREAUTH_SECS.load(Ordering::Relaxed),
        idle_secs: SSH_IDLE_SECS.load(Ordering::Relaxed),
        absolute_secs: SSH_ABSOLUTE_SECS.load(Ordering::Relaxed),
    }
}

/// Runtime override (not persisted).  Clamped to the AC-005 ceilings and
/// audited as a configuration change (HIPAA §164.312(b)).
pub fn set_timeouts(preauth: u64, idle: u64, absolute: u64) -> SessionTimeouts {
    let t = SessionTimeouts::clamped(preauth, idle, absolute);
    SSH_PREAUTH_SECS.store(t.preauth_secs, Ordering::Relaxed);
    SSH_IDLE_SECS.store(t.idle_secs, Ordering::Relaxed);
    SSH_ABSOLUTE_SECS.store(t.absolute_secs, Ordering::Relaxed);
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "sshd_timeouts",
        crate::kernel::audit::AuditResult::Success,
        t.idle_secs as u32,
    );
    t
}

pub fn timeout_stats() -> (u32, u32, u32) {
    (
        SSH_PREAUTH_TIMEOUTS.load(Ordering::Relaxed),
        SSH_IDLE_TIMEOUTS.load(Ordering::Relaxed),
        SSH_ABSOLUTE_TIMEOUTS.load(Ordering::Relaxed),
    )
}
```

  - (c) `Session` fields: `opened_at_s: u64, last_rx_s: u64, auth_at_s: Option<u64>,`. Initialise them to `0, 0, None` in `init_sessions`. In the accept path set `sess.opened_at_s = now_sec; sess.last_rx_s = now_sec; sess.auth_at_s = None;`. `now_sec` is already in scope there.
  - (d) In `poll_inner`, before `let mut to_close = alloc::vec::Vec::new();` add `let mut preauth_expired_ips: alloc::vec::Vec<[u8; 4]> = alloc::vec::Vec::new();`. Right after `let ci = sess.conn_idx;` insert:

```rust
        let now_s = monotonic_seconds();
        let verdict = session_deadline::session_verdict(
            now_s,
            sess.opened_at_s,
            sess.last_rx_s,
            sess.auth_at_s,
            &timeouts(),
        );
        if verdict != SessionVerdict::Keep {
            let peer = s.server.conns[ci].remote_ip;
            match verdict {
                SessionVerdict::PreauthExpired => {
                    SSH_PREAUTH_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    // Slot squatting before auth is hostile: count it toward
                    // the per-IP auth throttle and the agent's auth pressure.
                    preauth_expired_ips.push(peer);
                    logging::log_auth(0, "ssh-session", verdict.label(), "sshd", logging::LogOutcome::Denied, "no-authentication-before-deadline");
                }
                SessionVerdict::IdleExpired => {
                    SSH_IDLE_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    logging::log_auth(0, "ssh-session", verdict.label(), "sshd", logging::LogOutcome::Info, "idle-deadline");
                }
                SessionVerdict::AbsoluteExpired => {
                    SSH_ABSOLUTE_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    logging::log_auth(0, "ssh-session", verdict.label(), "sshd", logging::LogOutcome::Info, "absolute-deadline");
                }
                SessionVerdict::Keep => {}
            }
            crate::kernel::audit::audit_log(
                sess.auth_user_id.unwrap_or(0),
                crate::kernel::audit::AuditAction::SessionExpired,
                "sshd_session_deadline",
                crate::kernel::audit::AuditResult::Denied,
                verdict as u32,
            );
            if let Some(tok) = sess.session_token.take() {
                crate::kernel::auth::session::SESSION_TABLE.revoke(&tok);
            }
            sess.active = false;
            to_close.push(ci);
            continue;
        }
```

  - (e) Inside `if n > 0 {` after `sess.tcp_rx_buf.extend_from_slice(&tmp_in[..n]);` add `sess.last_rx_s = monotonic_seconds();`.
  - (f) Set `sess.auth_at_s = Some(monotonic_seconds());` after each `sess.authenticated = true;` in the password-success and pubkey `is_real` arms.
  - (g) Before `for ci in to_close {` add `for ip in preauth_expired_ips { record_auth_failure(s, ip, monotonic_seconds()); }`.

- [ ] **Step 5: Add the CLI.** In `handle_sshd_command`, add before the final `else` branch:

```rust
    } else if sub == b"timeouts" {
        let (a, r1) = split_once_space(trim_spaces(rest));
        if !a.is_empty() {
            let (b, r2) = split_once_space(trim_spaces(r1));
            let (c, _) = split_once_space(trim_spaces(r2));
            match (parse_u64_ascii(a), parse_u64_ascii(b), parse_u64_ascii(c)) {
                (Some(p), Some(i), Some(ab)) => {
                    let _ = kernel::sshd::set_timeouts(p, i, ab);
                }
                _ => {
                    uart.write_line("sshd timeouts: usage sshd timeouts [<preauth_s> <idle_s> <absolute_s>]");
                    return;
                }
            }
        }
        let t = kernel::sshd::timeouts();
        uart.write_line(&alloc::format!(
            "sshd: timeouts preauth={}s idle={}s absolute={}s",
            t.preauth_secs, t.idle_secs, t.absolute_secs
        ));
```

  Extend the help family string at `write_help_family(uart, "sshd", …)` with `|timeouts [<preauth_s> <idle_s> <absolute_s>]`. Register `pub mod session_deadline;` in `mod.rs`.

- [ ] **Step 6: Run the tests and gates.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin session_deadline` should report `6 passed`. Then run the three bare-metal gates. The QEMU check for `sshd timeouts` is phase `ssh-timeouts`, added in Task 5. The real pre-auth expiry is exercised by liveness suite `ssh-preauth` (Task 18).
- [ ] **Step 7: Commit.**

```bash
git add src/kernel/session_deadline.rs src/kernel/sshd.rs src/kernel/cli.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(sshd): pre-auth 30s / idle 15min / absolute 12h session deadlines (AC-005)

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 5: The service pump, `wait_until`, `task_service_io`, `svc` CLI, `test-svc-cli`

**Files:**
- Create: `src/kernel/svc.rs`, `tests/svc/svc_cli_driver.py`
- Modify: `src/kernel/mod.rs` (`pub mod svc;`)
- Modify: `src/main.rs`: `task_service_io` (535-564) and the stale "100 Hz" comment (566-569)
- Modify: `src/kernel/cli.rs`:
  - `CLI_COMMAND_NAMES`: add `b"svc",` after `b"sshd",` at line 2236
  - dispatch: add after the `net` arm at 45925
  - help: after the `sshd` family at 44628
  - a new `handle_svc_command`
- Modify: `Makefile` (new target after `test-sshd`, line 3988)

**Interfaces:**
- Consumes `svc_policy::*`, `net::poll/poll_reentry_skips/udp_mailbox_dropped`, `sshd::poll_with_mode/reentry_stats/timeout_stats`, `dhcp::poll`, and the listener `poll()` functions.
- Produces `svc::{service_pump, wait_until, nested_pump_active, status_lines, reset_stats, set_nested_enabled, set_nested_period_ms, DEFAULT_NESTED_PERIOD_MS}`.

- [ ] **Step 1: Write the failing QEMU driver and target.**
  - Create `tests/svc/svc_cli_driver.py`:

```python
#!/usr/bin/env python3
"""Serial-console driver for `make test-svc-cli` (SVC workstream, 2026-09-29).

Boots the kernel ELF under QEMU virt (serial on stdio, virtio-net for DHCP,
virtio-gpu for the GUI phases), waits for the CLI banner and the DHCP lease,
then runs named phases.  Step kinds:
  ("send", bytes)                write to the guest UART
  ("sleep", seconds)             keep reading output for N seconds
  ("mark",)                      later "expect" steps only see newer output
  ("expect", regex_bytes, secs)  wait until the regex matches
Exit 0 when every selected phase passes, 1 on the first failure (the last
4 KiB of the transcript is printed), 2 on bad arguments.  The full
transcript is written to --log.
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

BANNER = rb"NexusAI OS: uart cli ready"

PHASES = {
    "status": [
        ("send", b"svc status\n"),
        ("expect", rb"svc: nested=on period_ms=10", 15),
        ("expect", rb"svc: origin=main runs=[1-9]", 15),
        ("expect", rb"svc: listener_gap_max_ms=\d+", 15),
    ],
    "ssh-timeouts": [
        ("send", b"sshd timeouts\n"),
        ("expect", rb"sshd: timeouts preauth=30s idle=900s absolute=43200s", 15),
        ("mark",),
        ("send", b"sshd timeouts 1 99999 1\n"),
        ("expect", rb"sshd: timeouts preauth=5s idle=900s absolute=600s", 15),
        ("mark",),
        ("send", b"sshd timeouts 30 900 43200\n"),
        ("expect", rb"sshd: timeouts preauth=30s idle=900s absolute=43200s", 15),
    ],
}
ORDER = ["status", "ssh-timeouts"]


class Guest:
    def __init__(self, cmd, log_path):
        self.proc = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, bufsize=0)
        self.fd = self.proc.stdout.fileno()
        self.buf = bytearray()
        self.log = open(log_path, "wb")

    def _read(self, timeout):
        r, _, _ = select.select([self.fd], [], [], timeout)
        if r:
            chunk = os.read(self.fd, 65536)
            if chunk:
                self.buf.extend(chunk)
                self.log.write(chunk)
                self.log.flush()

    def drain(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self._read(0.2)

    def wait_for(self, pattern, timeout, start):
        rx = re.compile(pattern)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if rx.search(bytes(self.buf[start:])):
                return True
            if self.proc.poll() is not None:
                break
            self._read(0.2)
        return bool(rx.search(bytes(self.buf[start:])))

    def send(self, data):
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def close(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self.log.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--elf", required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--cpu", default="cortex-a72")
    ap.add_argument("--phases", default="all")
    ap.add_argument("--boot-timeout", type=int, default=240)
    args = ap.parse_args()

    names = ORDER if args.phases == "all" else [p for p in args.phases.split(",") if p]
    unknown = [n for n in names if n not in PHASES]
    if unknown:
        print(f"test-svc-cli: unknown phase(s) {unknown}; known: {ORDER}")
        return 2

    cmd = ["qemu-system-aarch64", "-M", "virt", "-cpu", args.cpu, "-smp", "4",
           "-m", "512M", "-display", "none", "-monitor", "none",
           "-device", "virtio-gpu-pci",
           "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0",
           "-serial", "stdio", "-kernel", args.elf]
    g = Guest(cmd, args.log)
    try:
        if not g.wait_for(BANNER, args.boot_timeout, 0):
            print("test-svc-cli: FAIL boot banner not seen")
            return 1
        # Listener init and DHCP finish after the banner (see run_e2e.sh).
        g.wait_for(rb"dhcp lease acquired", 90, 0)
        g.drain(3)
        for name in names:
            start = len(g.buf)
            for step in PHASES[name]:
                kind = step[0]
                if kind == "send":
                    g.send(step[1])
                elif kind == "sleep":
                    g.drain(step[1])
                elif kind == "mark":
                    start = len(g.buf)
                elif kind == "expect":
                    if not g.wait_for(step[1], step[2], start):
                        sys.stdout.write(bytes(g.buf[-4096:]).decode("utf-8", "replace"))
                        print(f"\ntest-svc-cli: FAIL phase {name}: missing {step[1]!r}")
                        return 1
            print(f"test-svc-cli: phase {name} PASS")
        print("test-svc-cli: PASS")
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    raise SystemExit(main())
```

  - Makefile, after the `test-sshd` recipe:

```make
SVC_PHASES ?= all

.PHONY: test-svc-cli
test-svc-cli:
	# SVC workstream (2026-09-29 gap review): service pump, SSH deadlines,
	# SYN-RCVD, DHCP renewal, script interrupt/budget/abort, recursion guard
	# over the serial console.  Same boot prerequisites as test-cli
	# (provisioned FS seed + virtio-gpu build); virtio-net for DHCP.
	# Run a subset with SVC_PHASES=status,ctrl-c.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tests/svc/svc_cli_driver.py --elf $(KERNEL_ELF) --log $(STATE_DIR)/svc-cli-serial.log --phases $(SVC_PHASES)
```

  - Run `make test-svc-cli`. Expected: `test-svc-cli: FAIL phase status: missing b'svc: nested=on period_ms=10'`. The guest answers with the unknown-command text.

- [ ] **Step 2: Implement `src/kernel/svc.rs`.**

```rust
//! Service pump — contract C-SVC (2026-09-29 gap review, workstream SVC;
//! core-kernel-02, reliability-resilience-05, networking-16, python-runtime-
//! gui-02, core-kernel-v02).
//!
//! WHY: `task_service_io` (main.rs) was the only caller of net::poll and of
//! every listener poll; it returned early whenever Python ran, a foreground
//! GUI session was active or a WM window was focused — and the main loop
//! does not run at all while a CLI command (python run / gui / llm infer)
//! blocks core 0.  A focused clinical GUI therefore took SSH, MLLP, DICOM,
//! IEEE 11073 and HTTPS/FHIR offline.  The pump is now called from every
//! long-running context: main loop, MicroPython VM hook, LLM per-layer
//! callback, GUI idle waits and client wait loops; `svc_policy::plan_for`
//! decides what each may run.
//!
//! Invariants (docs/architecture/service-loop-bounded-latency.md):
//!  * Only core 0 runs pump steps (svc_policy::pump_allowed_on_core).
//!  * Each step is claimed with svc_policy::StepGuard; a step already on
//!    the stack (sshd::poll running an SSH-launched script) is skipped.
//!  * Nothing reachable from a nested step calls python exec, CLI dispatch,
//!    llm_engine ENGINE, or draws — debug-asserted (Task 10).
//!  * Statistics are core-0-only plain statics (the pump never runs off
//!    core 0, and `svc status` runs on the core-0 CLI).

use crate::kernel::svc_policy::{self, GapTracker, LatencyStats, SshdMode, StepGuard, PUMP_ORIGIN_COUNT};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub use crate::kernel::svc_policy::PumpOrigin;

/// Nested listener-pass period.  10 ms keeps MLLP/DICOM ACK latency far
/// inside sender timeouts while costing <1 % of a 1–5 ms LLM layer.
pub const DEFAULT_NESTED_PERIOD_MS: u64 = 10;

static NESTED_ENABLED: AtomicBool = AtomicBool::new(true);
static NESTED_PERIOD_MS: AtomicU64 = AtomicU64::new(DEFAULT_NESTED_PERIOD_MS);
static LAST_NESTED_PASS: AtomicU64 = AtomicU64::new(0);
static NESTED_DEPTH: AtomicU32 = AtomicU32::new(0);
static OFFCORE_SKIPS: AtomicU32 = AtomicU32::new(0);

static DHCP_STEP: AtomicBool = AtomicBool::new(false);
static LISTENER_STEP: AtomicBool = AtomicBool::new(false);
static CAMSTREAM_STEP: AtomicBool = AtomicBool::new(false);

struct SvcStats {
    per_origin: [LatencyStats; PUMP_ORIGIN_COUNT],
    gap: GapTracker,
}

static mut STATS: SvcStats = SvcStats {
    per_origin: [LatencyStats::new(); PUMP_ORIGIN_COUNT],
    gap: GapTracker::new(),
};

fn now() -> u64 {
    crate::arch::aarch64::counter_value()
}

fn freq() -> u64 {
    crate::arch::aarch64::counter_frequency_hz().max(1)
}

fn on_core0() -> bool {
    svc_policy::pump_allowed_on_core(crate::arch::aarch64::get_core_id())
}

fn foreground_busy() -> bool {
    crate::kernel::python::interpreter_busy()
        || crate::kernel::python::foreground_gui_session_active()
        || crate::kernel::wm::gui_active_window() != usize::MAX
}

/// Service NIC RX / TCP timers and the listeners allowed for `origin`.
pub fn service_pump(origin: PumpOrigin) {
    if !on_core0() {
        OFFCORE_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let plan = svc_policy::plan_for(origin, foreground_busy(), NESTED_ENABLED.load(Ordering::Relaxed));
    if plan.is_idle() {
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
        run_listener_pass(&plan, start);
    }
    if nested {
        NESTED_DEPTH.fetch_sub(1, Ordering::AcqRel);
    }
    let elapsed = now().wrapping_sub(start);
    unsafe {
        STATS.per_origin[origin.index()].record(elapsed);
    }
}

/// Order preserved from the pre-2026-09-29 task_service_io: net (above),
/// DHCP (after net::poll, never nested inside it), sshd, gRPC, HTTPS,
/// MLLP, DICOM, 11073, camstream.
fn run_listener_pass(plan: &svc_policy::PumpPlan, _pass_start: u64) {
    if plan.dhcp_full {
        if let Some(_g) = StepGuard::try_take(&DHCP_STEP) {
            crate::kernel::dhcp::poll();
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
    if plan.listeners {
        unsafe {
            STATS.gap.record_pass(now());
        }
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
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
        }
        for _ in 0..64 {
            core::hint::spin_loop();
        }
    }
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
    out.push(format!("svc: sshd reentry_skips={} deferred_execs={}", sshd_skips, sshd_deferred));
    let (pre, idle, abs) = crate::kernel::sshd::timeout_stats();
    out.push(format!("svc: ssh timeouts preauth={} idle={} absolute={}", pre, idle, abs));
    out
}
```

  Register `pub mod svc;` in `mod.rs`.

- [ ] **Step 3: Replace the head of `task_service_io`** in `src/main.rs`. The old gate plus the direct polls (lines 536-564) become:

```rust
fn task_service_io(context: &mut TaskContext) {
    // Transport + listener servicing lives in kernel::svc (contract C-SVC,
    // 2026-09-29 gap review, core-kernel-02 / reliability-resilience-05).
    // The early return on interpreter_busy / foreground GUI / focused WM
    // window (2026-05-29; the inverted `!= 0` compare of 2026-08-05 froze
    // networking for the whole post-boot life) is gone: while those states
    // hold, core 0 is INSIDE the script / GUI loop / inference, and those
    // paths now call svc::service_pump themselves.  If this task ever runs
    // while one is active, svc_policy downgrades the MainLoop plan to the
    // foreground plan (transport-only SSH, no camstream) instead of skipping
    // every listener.
    kernel::svc::service_pump(kernel::svc::PumpOrigin::MainLoop);
```

  Keep everything from `// Deferred audit logging:` on. In that comment, replace "(at 100 Hz via the scheduler)" with "(at 20 Hz via the scheduler — freq/20, main.rs task registration)".

- [ ] **Step 4: Add the CLI.** Add `b"svc",` to `CLI_COMMAND_NAMES`. Add the dispatch arm `} else if name == b"svc" { handle_svc_command(args, uart);` next to the `net` arm. Add the help line after the `sshd` family: `write_help_family(uart, "svc", " svc [status|reset|nested on|off|period <ms>|dhcp renew|selftest syn [port]|budget next <ms>|budget agent <ms>]");`. Add the handler:

```rust
/// `svc …` — service-pump diagnostics and board A/B knobs (2026-09-29, SVC;
/// docs/architecture/service-loop-bounded-latency.md).
fn handle_svc_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    let (sub, rest) = split_once_space(trim_spaces(args));
    if sub.is_empty() || sub == b"status" {
        for line in kernel::svc::status_lines() {
            uart.write_line(&line);
        }
    } else if sub == b"reset" {
        kernel::svc::reset_stats();
        uart.write_line("svc: stats reset");
    } else if sub == b"nested" {
        let v = trim_spaces(rest);
        if v == b"on" {
            kernel::svc::set_nested_enabled(true);
            uart.write_line("svc: nested pump on");
        } else if v == b"off" {
            kernel::svc::set_nested_enabled(false);
            uart.write_line("svc: nested pump off (listeners stall during scripts/GUI/inference)");
        } else {
            uart.write_line("svc: usage svc nested on|off");
        }
    } else if sub == b"period" {
        match parse_u64_ascii(trim_spaces(rest)) {
            Some(ms) => {
                let applied = kernel::svc::set_nested_period_ms(ms);
                uart.write_line(&alloc::format!("svc: nested period {} ms", applied));
            }
            None => uart.write_line("svc: usage svc period <1-100 ms>"),
        }
    } else {
        uart.write_line("svc: usage svc [status|reset|nested on|off|period <ms>|dhcp renew|selftest syn [port]|budget next <ms>|budget agent <ms>]");
    }
}
```

- [ ] **Step 5: Run the gates.** Run the three bare-metal gates, then `cargo test --test kernel_unit_tests --target aarch64-apple-darwin svc_policy` should still pass.
- [ ] **Step 6: Run the QEMU checks.**
  - `make test-svc-cli`. Expected: `test-svc-cli: phase status PASS`, `test-svc-cli: phase ssh-timeouts PASS`, `test-svc-cli: PASS`.
  - Regressions: `make test-cli` must print `PASS`, and `make test-medical-e2e` must print `run_e2e: PASS`. The medical listeners are now serviced through the pump.
- [ ] **Step 7: Commit.**

```bash
git add src/kernel/svc.rs src/kernel/mod.rs src/main.rs src/kernel/cli.rs Makefile tests/svc/svc_cli_driver.py
git commit -m "feat(svc): re-entrancy-guarded service pump replaces the gated task_service_io

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 6: SYN-RCVD lifetime, half-open eviction, ACK validation, `svc selftest syn`

**Files:**
- Create: `src/kernel/tcp_timers.rs`
- Modify: `src/kernel/net.rs`:
  - `TcpConn` (69-107) and `empty()` (109-135)
  - SYN path (1178-1223)
  - `SynRcvd` ACK arm (1279-1287)
  - the `poll_inner` per-connection loop (after `let server = &mut *server_ptr;`)
  - a new selftest
- Modify: `src/kernel/svc.rs` (status line), `src/kernel/cli.rs` (`svc selftest`), `src/kernel/mod.rs`, `tests/svc/svc_cli_driver.py`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces `tcp_timers::{SYN_RCVD_INITIAL_RTO_MS, SYN_RCVD_MAX_RETRIES, SynRcvdAction, syn_rcvd_deadline, syn_rcvd_step, syn_rcvd_lifetime_ms, pick_half_open_victim, synack_ack_acceptable, build_ipv4_tcp_frame, TEST_FRAME_LEN}`.
- Produces `net::syn_rcvd_stats() -> (u32, u32, u32, u32)` and `net::selftest_syn_rcvd(port: u16, out: &mut dyn FnMut(&str)) -> bool`.

- [ ] **Step 1: Write the failing tests.**

```rust
#[path = "../src/kernel/tcp_timers.rs"]
mod kernel_tcp_timers;

mod tcp_timers_tests {
    use super::kernel_tcp_timers::*;

    const F: u64 = 1000; // 1 tick per ms keeps the arithmetic readable

    #[test]
    fn half_open_lifetime_is_seven_seconds() {
        assert_eq!(syn_rcvd_lifetime_ms(), 1000 + 2000 + 4000);
    }

    #[test]
    fn syn_rcvd_retransmits_twice_then_evicts() {
        let d0 = syn_rcvd_deadline(0, F, 0);
        assert_eq!(d0, 1000);
        assert_eq!(syn_rcvd_step(999, d0, 0, F), SynRcvdAction::Wait);
        let SynRcvdAction::RetransmitSynAck { next_deadline: d1 } = syn_rcvd_step(1000, d0, 0, F) else { panic!() };
        assert_eq!(d1, 3000);
        let SynRcvdAction::RetransmitSynAck { next_deadline: d2 } = syn_rcvd_step(3000, d1, 1, F) else { panic!() };
        assert_eq!(d2, 7000);
        assert_eq!(syn_rcvd_step(7000, d2, 2, F), SynRcvdAction::Evict);
    }

    #[test]
    fn syn_step_is_wrap_safe() {
        let now = u64::MAX - 100;
        let d = syn_rcvd_deadline(now, F, 0);
        assert_eq!(syn_rcvd_step(now, d, 0, F), SynRcvdAction::Wait);
        assert!(matches!(syn_rcvd_step(d, d, 0, F), SynRcvdAction::RetransmitSynAck { .. }));
    }

    #[test]
    fn victim_is_oldest_half_open_and_never_established() {
        let slots = [(false, 0u64), (true, 500), (true, 200), (false, 100)];
        assert_eq!(pick_half_open_victim(&slots, 1000), Some(2));
        assert_eq!(pick_half_open_victim(&[(false, 0), (false, 1)], 10), None);
        // age across a counter wrap
        let wrapped = [(true, u64::MAX - 5), (true, 3)];
        assert_eq!(pick_half_open_victim(&wrapped, 10), Some(0));
    }

    #[test]
    fn synack_ack_must_match_iss_plus_one() {
        assert!(synack_ack_acceptable(1001, 1000));
        assert!(!synack_ack_acceptable(1002, 1000));
        assert!(synack_ack_acceptable(0, u32::MAX));
    }

    fn fold(mut sum: u32) -> u16 {
        while sum >> 16 != 0 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        sum as u16
    }

    fn sum16(data: &[u8]) -> u32 {
        data.chunks(2)
            .map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])))
            .sum()
    }

    #[test]
    fn test_frame_has_valid_ip_and_tcp_checksums() {
        let f = build_ipv4_tcp_frame([2, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0x99, 0], [10, 99, 0, 1], [10, 0, 2, 15], 40001, 8443, 1000, 0, 0x02);
        assert_eq!(f.len(), TEST_FRAME_LEN);
        assert_eq!(&f[12..14], &[0x08, 0x00]);
        assert_eq!(fold(sum16(&f[14..34])), 0xFFFF, "IPv4 header checksum");
        let mut pseudo = Vec::new();
        pseudo.extend_from_slice(&f[26..34]);
        pseudo.extend_from_slice(&[0, 6, 0, 20]);
        pseudo.extend_from_slice(&f[34..54]);
        assert_eq!(fold(sum16(&pseudo)), 0xFFFF, "TCP checksum");
        assert_eq!(f[47], 0x02);
        assert_eq!(u16::from_be_bytes([f[36], f[37]]), 8443);
    }
}
```

- [ ] **Step 2: Run the tests to confirm they fail.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tcp_timers`. Expected: the module file is missing.

- [ ] **Step 3: Implement** `src/kernel/tcp_timers.rs`:

```rust
//! Pure half-open (SYN-RCVD) lifetime policy + selftest frame builder
//! (2026-09-29, SVC — networking-02, reliability-resilience-06).
//!
//! WHY: a SYN allocated one of the listener's MAX_TCP_CONNS=4 slots in
//! SynRcvd; the SYN-ACK was never retransmitted and nothing reaped the slot,
//! so four SYNs from four spoofed sources took SSH/HTTPS/MLLP/DICOM/11073
//! down until reboot (the per-IP cap of 1 does not stop spoofing).  Now a
//! half-open slot retransmits its SYN-ACK at 1 s and 2 s and is evicted
//! 4 s later (7 s total); a SYN that finds the table full evicts the
//! OLDEST half-open slot; and the handshake-completing ACK must acknowledge
//! exactly ISS+1 (RFC 793 §3.4 — previously ANY ACK from the 4-tuple
//! completed the handshake, defeating the RFC 6528 random ISN).
//! SYN cookies are NETSTK's follow-up.
//!
//! Leaf module (`core` only) — host-mounted.

pub const SYN_RCVD_INITIAL_RTO_MS: u64 = 1_000;
pub const SYN_RCVD_MAX_RETRIES: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynRcvdAction {
    Wait,
    RetransmitSynAck { next_deadline: u64 },
    Evict,
}

fn ms_ticks(ms: u64, freq_hz: u64) -> u64 {
    let t = (u128::from(freq_hz) * u128::from(ms)) / 1000;
    if t > u128::from(u64::MAX) { u64::MAX } else { t as u64 }
}

fn reached(now: u64, deadline: u64) -> bool {
    now.wrapping_sub(deadline) < (1u64 << 63)
}

/// Deadline for the `retries`-th wait: 1 s, 2 s, 4 s, …
pub fn syn_rcvd_deadline(now: u64, freq_hz: u64, retries: u8) -> u64 {
    let ms = SYN_RCVD_INITIAL_RTO_MS << u32::from(retries.min(6));
    now.wrapping_add(ms_ticks(ms, freq_hz))
}

pub fn syn_rcvd_step(now: u64, deadline: u64, retries: u8, freq_hz: u64) -> SynRcvdAction {
    if !reached(now, deadline) {
        return SynRcvdAction::Wait;
    }
    if retries >= SYN_RCVD_MAX_RETRIES {
        return SynRcvdAction::Evict;
    }
    SynRcvdAction::RetransmitSynAck {
        next_deadline: syn_rcvd_deadline(now, freq_hz, retries + 1),
    }
}

/// Worst-case half-open lifetime (7000 ms with the defaults).
pub fn syn_rcvd_lifetime_ms() -> u64 {
    (0..=SYN_RCVD_MAX_RETRIES).map(|r| SYN_RCVD_INITIAL_RTO_MS << u32::from(r)).sum()
}

/// `slots[i] = (is_half_open, opened_at_ticks)`; returns the oldest
/// half-open index (wrapping-safe age).
pub fn pick_half_open_victim(slots: &[(bool, u64)], now: u64) -> Option<usize> {
    let mut best: Option<(usize, u64)> = None;
    for (i, &(half_open, opened)) in slots.iter().enumerate() {
        if !half_open {
            continue;
        }
        let age = now.wrapping_sub(opened);
        if best.map_or(true, |(_, a)| age > a) {
            best = Some((i, age));
        }
    }
    best.map(|(i, _)| i)
}

/// RFC 793: in SYN-RECEIVED the only acceptable ACK acknowledges our SYN.
pub fn synack_ack_acceptable(seg_ack: u32, snd_iss: u32) -> bool {
    seg_ack == snd_iss.wrapping_add(1)
}

pub const TEST_FRAME_LEN: usize = 14 + 20 + 20;

fn csum_fold(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn csum_add(data: &[u8], mut sum: u32) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    sum
}

/// Ethernet + IPv4 + 20-byte TCP header, valid checksums.  Used only by
/// `net::selftest_syn_rcvd` to inject spoofed segments through the normal
/// frame path.
#[allow(clippy::too_many_arguments)]
pub fn build_ipv4_tcp_frame(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
) -> [u8; TEST_FRAME_LEN] {
    let mut f = [0u8; TEST_FRAME_LEN];
    f[0..6].copy_from_slice(&dst_mac);
    f[6..12].copy_from_slice(&src_mac);
    f[12] = 0x08;
    f[13] = 0x00;
    f[14] = 0x45;
    f[16..18].copy_from_slice(&40u16.to_be_bytes());
    f[20] = 0x40; // DF
    f[22] = 64; // TTL
    f[23] = 6; // TCP
    f[26..30].copy_from_slice(&src_ip);
    f[30..34].copy_from_slice(&dst_ip);
    let ip_ck = csum_fold(csum_add(&f[14..34], 0));
    f[24..26].copy_from_slice(&ip_ck.to_be_bytes());
    f[34..36].copy_from_slice(&src_port.to_be_bytes());
    f[36..38].copy_from_slice(&dst_port.to_be_bytes());
    f[38..42].copy_from_slice(&seq.to_be_bytes());
    f[42..46].copy_from_slice(&ack.to_be_bytes());
    f[46] = 0x50; // data offset 5 words
    f[47] = flags;
    f[48..50].copy_from_slice(&0xFFFFu16.to_be_bytes());
    let mut pseudo = csum_add(&src_ip, 0);
    pseudo = csum_add(&dst_ip, pseudo);
    pseudo += 6 + 20;
    let tcp_ck = csum_fold(csum_add(&f[34..54], pseudo));
    f[50..52].copy_from_slice(&tcp_ck.to_be_bytes());
    f
}
```

- [ ] **Step 4: Wire it into net.rs.**
  - (a) `TcpConn`: after `dup_acks: u8,` add:

```rust
    // Half-open lifetime (2026-09-29, SVC — networking-02): opened_at for
    // oldest-first eviction, deadline + retry count for SYN-ACK retransmit.
    syn_opened_at: u64,
    syn_deadline: u64,
    synack_retries: u8,
```

    Add `syn_opened_at: 0, syn_deadline: 0, synack_retries: 0,` to `empty()`.
  - (b) Counters and stats accessor near `NET_POLL_ACTIVE`:

```rust
static SYN_RCVD_EVICTIONS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SYN_RCVD_EXPIRED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SYNACK_RETRANSMITS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SYN_RCVD_BAD_ACKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// (evicted-for-new-SYN, expired, SYN-ACK retransmits, rejected ACKs)
pub fn syn_rcvd_stats() -> (u32, u32, u32, u32) {
    use core::sync::atomic::Ordering::Relaxed;
    (
        SYN_RCVD_EVICTIONS.load(Relaxed),
        SYN_RCVD_EXPIRED.load(Relaxed),
        SYNACK_RETRANSMITS.load(Relaxed),
        SYN_RCVD_BAD_ACKS.load(Relaxed),
    )
}

fn oldest_half_open(server: &TcpServer) -> Option<usize> {
    let mut slots = [(false, 0u64); MAX_TCP_CONNS];
    for (i, c) in server.conns.iter().enumerate() {
        slots[i] = (c.state == TcpState::SynRcvd, c.syn_opened_at);
    }
    crate::kernel::tcp_timers::pick_half_open_victim(&slots, crate::arch::aarch64::counter_value())
}
```

  - (c) SYN path. Replace the `let idx = server.find_conn(…).or_else(|| server.free_slot()); let Some(idx) = idx else { … };` block with:

```rust
        let mut idx = server
            .find_conn(src_ip, src_port)
            .or_else(|| server.free_slot());
        if idx.is_none() {
            // Table full: the oldest half-open slot yields to the new SYN, so
            // spoofed SYNs can no longer pin every slot (networking-02).
            if let Some(victim) = oldest_half_open(server) {
                evict_server_connection(server, victim);
                SYN_RCVD_EVICTIONS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                idx = Some(victim);
            }
        }
        let Some(idx) = idx else {
            server.ip_on_syn_abort(src_ip);
            return;
        };
```

    After `c.dup_acks = 0;` add:

```rust
        let syn_now = crate::arch::aarch64::counter_value();
        c.syn_opened_at = syn_now;
        c.synack_retries = 0;
        c.syn_deadline = crate::kernel::tcp_timers::syn_rcvd_deadline(
            syn_now,
            crate::arch::aarch64::counter_frequency_hz().max(1),
            0,
        );
```

  - (d) `SynRcvd` ACK arm. Directly inside `if flags & F_ACK != 0 {` insert:

```rust
                if !crate::kernel::tcp_timers::synack_ack_acceptable(ack, server.conns[idx].snd_iss) {
                    SYN_RCVD_BAD_ACKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    return;
                }
```

  - (e) In `poll_inner`: add `let syn_freq = crate::arch::aarch64::counter_frequency_hz().max(1);` next to `firewall_generation`. Inside `for idx in 0..MAX_TCP_CONNS {`, as the first statement, insert:

```rust
                    if server.conns[idx].state == TcpState::SynRcvd {
                        let now = crate::arch::aarch64::counter_value();
                        match crate::kernel::tcp_timers::syn_rcvd_step(
                            now,
                            server.conns[idx].syn_deadline,
                            server.conns[idx].synack_retries,
                            syn_freq,
                        ) {
                            crate::kernel::tcp_timers::SynRcvdAction::Wait => {}
                            crate::kernel::tcp_timers::SynRcvdAction::RetransmitSynAck { next_deadline } => {
                                let c = &mut server.conns[idx];
                                let (snd, rcv) = (c.snd_iss, c.rcv_next);
                                let _ = send_tcp_segment(net, c, snd, rcv, F_SYN | F_ACK, &[]);
                                c.synack_retries = c.synack_retries.saturating_add(1);
                                c.syn_deadline = next_deadline;
                                SYNACK_RETRANSMITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            }
                            crate::kernel::tcp_timers::SynRcvdAction::Evict => {
                                let port = server.listen_port;
                                evict_server_connection(server, idx);
                                let n = SYN_RCVD_EXPIRED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                                // Rate-limited: a flood must not become a log flood.
                                if n % 64 == 0 {
                                    logging::log_network(now, "tcp", "syn-rcvd-expired",
                                        &alloc::format!("port={} total={}", port, n + 1),
                                        logging::LogOutcome::Info, "half-open-reaped");
                                }
                            }
                        }
                        continue;
                    }
```

  - (f) Selftest, appended to net.rs:

```rust
// ── `svc selftest syn [port]` (2026-09-29, SVC) ─────────────────────────────

fn find_server_by_port(port: u16) -> Option<*mut TcpServer> {
    let srvs = ensure_servers();
    srvs.iter()
        .copied()
        .find(|p| !p.is_null() && unsafe { (**p).listen_port } == port)
}

/// Inject spoofed SYNs into the listener on `port` through the normal frame
/// path and check the half-open machinery end to end: fill every slot,
/// evict the oldest on a fifth SYN, reject a wrong ACK, then reap all slots
/// within the 7 s lifetime while the pump runs.  Holds the listener's slots
/// for up to ~7 s — refuses to run when any slot is alive.
pub fn selftest_syn_rcvd(port: u16, out: &mut dyn FnMut(&str)) -> bool {
    use crate::kernel::tcp_timers;
    use core::sync::atomic::Ordering::Relaxed;
    if !is_up() {
        out("svc selftest syn: FAIL network down");
        return false;
    }
    let Some(srv) = find_server_by_port(port) else {
        out(&alloc::format!("svc selftest syn: FAIL no listener on port {}", port));
        return false;
    };
    let alive = |p: *mut TcpServer| -> usize { unsafe { (*p).conns.iter().filter(|c| c.is_alive()).count() } };
    let half_open = |p: *mut TcpServer| -> usize {
        unsafe { (*p).conns.iter().filter(|c| c.state == TcpState::SynRcvd).count() }
    };
    if alive(srv) != 0 {
        out("svc selftest syn: SKIP listener has live connections");
        return false;
    }
    let (mac, ip) = (our_mac(), our_ip());
    let src_mac = [0x02, 0x00, 0x00, 0x00, 0x99, 0x00];
    let spoof = |k: u8| -> [u8; 4] { [10, 99, 0, k] };
    let (ev0, ex0, rt0, ba0) = syn_rcvd_stats();
    for k in 1..=MAX_TCP_CONNS as u8 {
        let f = tcp_timers::build_ipv4_tcp_frame(mac, src_mac, spoof(k), ip, 40000 + u16::from(k), port, 1000 * u32::from(k), 0, F_SYN);
        process_frame_pub(&f);
    }
    let n = half_open(srv);
    if n == 0 {
        out("svc selftest syn: SKIP no half-open slot allocated (firewall or policy dropped the SYNs)");
        return false;
    }
    if n != MAX_TCP_CONNS {
        out(&alloc::format!("svc selftest syn: FAIL expected {} half-open slots, saw {}", MAX_TCP_CONNS, n));
        return false;
    }
    let f5 = tcp_timers::build_ipv4_tcp_frame(mac, src_mac, spoof(5), ip, 40005, port, 5000, 0, F_SYN);
    process_frame_pub(&f5);
    if SYN_RCVD_EVICTIONS.load(Relaxed) != ev0 + 1 {
        out("svc selftest syn: FAIL full listener did not evict the oldest half-open slot");
        return false;
    }
    let slot5 = unsafe { (*srv).conns.iter().position(|c| c.state == TcpState::SynRcvd && c.remote_ip == spoof(5)) };
    let Some(i5) = slot5 else {
        out("svc selftest syn: FAIL new SYN did not receive the evicted slot");
        return false;
    };
    if unsafe { (*srv).conns.iter().any(|c| c.is_alive() && c.remote_ip == spoof(1)) } {
        out("svc selftest syn: FAIL oldest half-open slot (10.99.0.1) survived eviction");
        return false;
    }
    let bad_ack = unsafe { (*srv).conns[i5].snd_iss.wrapping_add(2) };
    let fa = tcp_timers::build_ipv4_tcp_frame(mac, src_mac, spoof(5), ip, 40005, port, 5001, bad_ack, F_ACK);
    process_frame_pub(&fa);
    if unsafe { (*srv).conns[i5].state } != TcpState::SynRcvd || syn_rcvd_stats().3 != ba0 + 1 {
        out("svc selftest syn: FAIL unacceptable ACK completed the handshake");
        return false;
    }
    let budget = tcp_timers::syn_rcvd_lifetime_ms() + 3_000;
    if !crate::kernel::svc::wait_until(budget, || half_open(srv) == 0) {
        out(&alloc::format!("svc selftest syn: FAIL half-open slots still held after {} ms", budget));
        return false;
    }
    let (_, ex1, rt1, _) = syn_rcvd_stats();
    let (expired, retx) = (ex1 - ex0, rt1 - rt0);
    if expired < MAX_TCP_CONNS as u32 || retx < 2 * MAX_TCP_CONNS as u32 {
        out(&alloc::format!("svc selftest syn: FAIL expired={} synack_retx={} (want >= {} / >= {})", expired, retx, MAX_TCP_CONNS, 2 * MAX_TCP_CONNS));
        return false;
    }
    out(&alloc::format!("svc selftest syn: PASS evicted=1 expired={} synack_retx={} bad_ack=1", expired, retx));
    true
}
```

- [ ] **Step 5: Add the CLI, status line and driver phase.**
  - In `handle_svc_command`, before the final `else`:

```rust
    } else if sub == b"selftest" {
        let (what, port_arg) = split_once_space(trim_spaces(rest));
        if what == b"syn" {
            let port = parse_u64_ascii(trim_spaces(port_arg)).map_or(8443, |p| p as u16);
            let _ = kernel::net::selftest_syn_rcvd(port, &mut |l: &str| uart.write_line(l));
        } else {
            uart.write_line("svc: usage svc selftest syn [port]");
        }
```

  - In `svc::status_lines`, append before `out`:

```rust
    let (ev, ex, rt, ba) = crate::kernel::net::syn_rcvd_stats();
    out.push(format!("svc: tcp syn_rcvd_evicted={} expired={} synack_retx={} bad_ack={}", ev, ex, rt, ba));
```

  - Driver: add the phase `"syn": [("send", b"svc selftest syn 8443\n"), ("expect", rb"svc selftest syn: PASS", 60)],` and append `"syn"` to `ORDER`.
  - Register `pub mod tcp_timers;`.

- [ ] **Step 6: Run the tests.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tcp_timers` should report `6 passed`. Run the three gates. `make test-svc-cli SVC_PHASES=status,syn` should print `phase syn PASS`. `make test-medical-e2e` must still pass, because every legitimate handshake still completes.
- [ ] **Step 7: Commit.**

```bash
git add src/kernel/tcp_timers.rs src/kernel/net.rs src/kernel/svc.rs src/kernel/cli.rs src/kernel/mod.rs tests/kernel_unit_tests.rs tests/svc/svc_cli_driver.py
git commit -m "fix(net): expire and evict half-open TCP slots, validate the handshake ACK

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 7: Non-blocking DHCP renewal (mailbox) and the nested renew-only step

**Files:**
- Modify: `src/kernel/dhcp.rs`:
  - imports (line 6)
  - lines 423-446 (constants and comment)
  - `renew_once` (480-509, deleted)
  - `poll` (511-613)
- Modify: `src/kernel/svc.rs` (`run_listener_pass`, status line), `src/kernel/cli.rs` (`svc dhcp renew`), `tests/svc/svc_cli_driver.py`

**Interfaces:**
- Consumes `net::udp_mailbox_*`, `svc_policy::{deadline_after, deadline_reached}`.
- Produces `dhcp::poll_renewal_only()`, `dhcp::force_renewal() -> bool`, `dhcp::renew_stats() -> (u32, u32)`. `dhcp::poll()` keeps its signature.

- [ ] **Step 1: Add the failing QEMU phase.** Add the phase below to the driver and append `"dhcp"` to `ORDER`:

```python
    "dhcp": [
        ("send", b"svc dhcp renew\n"),
        ("expect", rb"svc: dhcp renewal forced", 10),
        ("sleep", 5),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: dhcp renew_ok=[1-9]", 15),
    ],
```

  Run `make test-svc-cli SVC_PHASES=dhcp`. Expected: `FAIL phase dhcp: missing b'svc: dhcp renewal forced'`.

- [ ] **Step 2: Implement in dhcp.rs.**
  - Add `use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};`.
  - Delete `RENEW_TIMEOUT_LOOPS` and `renew_once`.
  - Rewrite the section comment's "AFTER net::poll — never nested, since we drain the RX ring ourselves" to "AFTER net::poll; the renewal ACK now arrives through the UDP reply mailbox that net::poll fills (2026-09-29, SVC)".
  - Add:

```rust
/// Reply wait for one renewal/rebind REQUEST.  Non-blocking since 2026-09-29
/// (SVC / networking-17): dhcp::poll sends the REQUEST and returns; later
/// polls collect the ACK from the UDP reply mailbox.  The old
/// RENEW_TIMEOUT_LOOPS = 200_000 spin blocked the whole service task.
const RENEW_REPLY_TIMEOUT_MS: u64 = 2_000;
/// Loop budget of the still-blocking expiry re-acquire — identical to the
/// old `RENEW_TIMEOUT_LOOPS * 5`.  Only the MainLoop pump runs it
/// (`poll_renewal_only` skips expiry); NET owns making it non-blocking.
const EXPIRY_REACQUIRE_LOOPS: u32 = 1_000_000;

struct RenewPending {
    active: bool,
    xid: u32,
    deadline: u64,
    rebind: bool,
}

static mut RENEW_PENDING: RenewPending = RenewPending { active: false, xid: 0, deadline: 0, rebind: false };
static FORCE_RENEW: AtomicBool = AtomicBool::new(false);
static DHCP_RENEW_OK: AtomicU32 = AtomicU32::new(0);
static DHCP_RENEW_FAIL: AtomicU32 = AtomicU32::new(0);

enum RenewProgress {
    Waiting,
    Acked(u32),
    TimedOut,
}

fn renew_start(lease: &DhcpLease, rebind: bool, now_tick: u64, freq: u64) -> bool {
    let mac = net::our_mac();
    let mut xid_bytes = [0u8; 4];
    crate::kernel::rng::getrandom(&mut xid_bytes);
    let xid = u32::from_be_bytes(xid_bytes);
    let server_opt = if !rebind && lease.server_id != [0, 0, 0, 0] { Some(lease.server_id) } else { None };
    let mut payload = [0u8; DHCP_PAYLOAD_LEN];
    build_dhcp_payload(&mut payload, DHCP_REQUEST, xid, mac, Some(lease.ip), server_opt);
    let mut tx_frame = [0u8; ETH_HDR + IP_HDR + UDP_HDR + DHCP_PAYLOAD_LEN];
    let Some(frame_len) = build_discover_or_request_frame(mac, &payload, &mut tx_frame) else {
        return false;
    };
    // Arm BEFORE sending: an ACK that net::poll processes immediately must
    // land in the mailbox, not in dispatch_udp (no listener on port 68).
    if !net::udp_mailbox_arm(DHCP_CLIENT_PORT) {
        return false;
    }
    if !net::send_raw_ethernet_frame(&tx_frame[..frame_len]) {
        net::udp_mailbox_disarm(DHCP_CLIENT_PORT);
        return false;
    }
    unsafe {
        RENEW_PENDING = RenewPending {
            active: true,
            xid,
            deadline: crate::kernel::svc_policy::deadline_after(now_tick, RENEW_REPLY_TIMEOUT_MS, freq),
            rebind,
        };
    }
    true
}

fn renew_finish() {
    net::udp_mailbox_disarm(DHCP_CLIENT_PORT);
    unsafe {
        RENEW_PENDING.active = false;
    }
}

fn renew_check(now_tick: u64) -> RenewProgress {
    let (xid, deadline) = unsafe { (RENEW_PENDING.xid, RENEW_PENDING.deadline) };
    let mac = net::our_mac();
    // Safety: DHCP_RX_BUF is shared with the boot acquire; both run only on
    // core 0 from boot / dhcp::poll and never overlap (a renewal is never
    // pending while acquire_ipv4_lease runs — expiry checks RENEW_PENDING first).
    while let Some(len) = net::udp_mailbox_take(DHCP_CLIENT_PORT, unsafe { &mut DHCP_RX_BUF }) {
        let frame = unsafe { &DHCP_RX_BUF[..len] };
        if let Some(parsed) = parse_reply(frame, xid, mac) {
            if parsed.msg_type == DHCP_ACK {
                renew_finish();
                return RenewProgress::Acked(parsed.lease_secs);
            }
        }
    }
    if crate::kernel::svc_policy::deadline_reached(now_tick, deadline) {
        renew_finish();
        return RenewProgress::TimedOut;
    }
    RenewProgress::Waiting
}

/// Diagnostic/test hook for `svc dhcp renew`: make a T1 renewal due on the
/// next poll (does nothing without an active lease).
pub fn force_renewal() -> bool {
    if unsafe { !LEASE_TRACK.active } {
        return false;
    }
    FORCE_RENEW.store(true, Ordering::Release);
    true
}

pub fn renew_stats() -> (u32, u32) {
    (DHCP_RENEW_OK.load(Ordering::Relaxed), DHCP_RENEW_FAIL.load(Ordering::Relaxed))
}

/// Main-loop entry: renewal timeline incl. the blocking expiry re-acquire.
pub fn poll() {
    poll_inner(true);
}

/// Nested-pump entry (Python/GUI/LLM): renew/rebind only — never the blocking
/// re-acquire, which must not run inside a foreground script.
pub fn poll_renewal_only() {
    poll_inner(false);
}
```

  - Rename the old `pub fn poll() {` to `fn poll_inner(allow_reacquire: bool) {`. Make these edits:
    - At the very top of `poll_inner` insert:

```rust
    let now_tick = crate::arch::aarch64::counter_value();
    if unsafe { RENEW_PENDING.active } {
        let rebind = unsafe { RENEW_PENDING.rebind };
        match renew_check(now_tick) {
            RenewProgress::Waiting => {}
            RenewProgress::Acked(new_lease_secs) => {
                unsafe {
                    LEASE_TRACK.acquired_tick = now_tick;
                    LEASE_TRACK.phase = 0;
                    if new_lease_secs != 0 {
                        LEASE_TRACK.lease.lease_secs = new_lease_secs;
                    }
                }
                DHCP_RENEW_OK.fetch_add(1, Ordering::Relaxed);
                crate::kernel::cli::emit_background_line(if rebind {
                    "nexusai: dhcp lease rebound"
                } else {
                    "nexusai: dhcp lease renewed"
                });
            }
            RenewProgress::TimedOut => {
                // Phase untouched: retried after RENEW_RETRY_SECS.
                DHCP_RENEW_FAIL.fetch_add(1, Ordering::Relaxed);
                crate::kernel::cli::emit_background_line(if rebind {
                    "nexusai: dhcp rebind no reply, retrying"
                } else {
                    "nexusai: dhcp renew no reply, retrying"
                });
            }
        }
        return;
    }
```

    - Remove the later `let now_tick = crate::arch::aarch64::counter_value();`.
    - After the `want_phase` computation add:

```rust
    let forced = FORCE_RENEW.swap(false, Ordering::AcqRel);
    let want_phase = if forced && want_phase == 0 { 1 } else { want_phase };
```

    - After `if want_phase <= phase { return; }` add `if want_phase == 3 && !allow_reacquire { return; }`.
    - Change the retry-spacing condition to `if !forced && last_attempt != 0 && …`.
    - Replace the whole `1 | 2 => { … }` arm with:

```rust
        1 | 2 => {
            if !renew_start(&lease, want_phase == 2, now_tick, freq) {
                DHCP_RENEW_FAIL.fetch_add(1, Ordering::Relaxed);
                crate::kernel::cli::emit_background_line("nexusai: dhcp renew request could not be sent, retrying");
            }
        }
```

    - In the expiry arm replace `acquire_ipv4_lease(RENEW_TIMEOUT_LOOPS * 5)` with `acquire_ipv4_lease(EXPIRY_REACQUIRE_LOOPS)`.

- [ ] **Step 3: Wire it into the pump and CLI.**
  - In `svc::run_listener_pass`, replace the `if plan.dhcp_full { … }` block with:

```rust
    if plan.dhcp_full || plan.dhcp_renew_only {
        if let Some(_g) = StepGuard::try_take(&DHCP_STEP) {
            if plan.dhcp_full {
                crate::kernel::dhcp::poll();
            } else {
                crate::kernel::dhcp::poll_renewal_only();
            }
        }
    }
```

  - Status line: append `let (ok, fail) = crate::kernel::dhcp::renew_stats(); out.push(format!("svc: dhcp renew_ok={} renew_fail={}", ok, fail));`.
  - CLI branch in `handle_svc_command`:

```rust
    } else if sub == b"dhcp" && trim_spaces(rest) == b"renew" {
        if kernel::dhcp::force_renewal() {
            uart.write_line("svc: dhcp renewal forced");
        } else {
            uart.write_line("svc: no active DHCP lease");
        }
```

- [ ] **Step 4: Run the gates and QEMU checks.** Run the three gates. `make test-svc-cli SVC_PHASES=status,dhcp` should print `phase dhcp PASS`. `make test-cli` must still pass.
- [ ] **Step 5: Commit.**

```bash
git add src/kernel/dhcp.rs src/kernel/svc.rs src/kernel/cli.rs tests/svc/svc_cli_driver.py
git commit -m "fix(dhcp): non-blocking lease renewal via the UDP reply mailbox

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 8: DNS and NTP replies via mailbox + `wait_until`; fix NTP source-port rejection

**Files:**
- Modify: `src/kernel/udp_mailbox.rs` (add `check_udp_reply`)
- Modify: `src/kernel/dns.rs`:
  - `poll_udp_response` (1393-1500)
  - `receive_raw_frame` (1521-1523, delete)
  - query sites (697-716, 805-822)
- Modify: `src/kernel/ntp.rs` (58-74 comment and constant, 246-262)
- Modify: `tests/svc/svc_cli_driver.py`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces `udp_mailbox::{UdpReplyExpect, UdpReplyVerdict, check_udp_reply}`.
- `dns::poll_udp_response(src_port: u16, expected_src_ip: [u8; 4], expected_src_port: u16, buf: &mut [u8], timeout_ms: u64) -> Option<usize>` changes signature. Its only callers are dns.rs (2) and ntp.rs (1).

- [ ] **Step 1: Write the failing tests.** Append inside `mod udp_mailbox_tests`:

```rust
    fn udp_frame(src_ip: [u8; 4], src_port: u16, dst_port: u16, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8; 14 + 20 + 8 + payload.len()];
        f[12] = 0x08;
        f[14] = 0x45;
        f[23] = 17;
        f[26..30].copy_from_slice(&src_ip);
        f[30..34].copy_from_slice(&[192, 168, 1, 50]);
        f[34..36].copy_from_slice(&src_port.to_be_bytes());
        f[36..38].copy_from_slice(&dst_port.to_be_bytes());
        f[38..40].copy_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
        f[42..].copy_from_slice(payload);
        f
    }

    fn exp(src_port: u16) -> UdpReplyExpect {
        UdpReplyExpect { local_port: 50000, src_ip: [1, 1, 1, 1], src_port, our_ip: [192, 168, 1, 50] }
    }

    #[test]
    fn check_udp_reply_accepts_exact_match() {
        let f = udp_frame([1, 1, 1, 1], 53, 50000, b"hello");
        assert_eq!(check_udp_reply(&f, &exp(53)), UdpReplyVerdict::Accept { payload_off: 42, payload_len: 5 });
    }

    #[test]
    fn check_udp_reply_rejects_wrong_src_port() {
        let f = udp_frame([1, 1, 1, 1], 5353, 50000, b"x");
        assert_eq!(check_udp_reply(&f, &exp(53)), UdpReplyVerdict::Reject("dns_src_port_invalid"));
    }

    #[test]
    fn check_udp_reply_accepts_ntp_port_123() {
        // Regression: NTP shared the DNS reply filter hard-wired to port 53,
        // so every real-LAN NTP reply (src port 123) was dropped.
        let f = udp_frame([1, 1, 1, 1], 123, 50000, &[0u8; 48]);
        assert!(matches!(check_udp_reply(&f, &exp(123)), UdpReplyVerdict::Accept { payload_len: 48, .. }));
    }

    #[test]
    fn check_udp_reply_rejects_wrong_src_ip_but_allows_slirp_proxy() {
        let f = udp_frame([9, 9, 9, 9], 53, 50000, b"x");
        assert_eq!(check_udp_reply(&f, &exp(53)), UdpReplyVerdict::Reject("dns_src_ip_mismatch"));
        let slirp = udp_frame([10, 0, 2, 3], 53, 50000, b"x");
        let e = UdpReplyExpect { our_ip: [10, 0, 2, 15], ..exp(53) };
        assert!(matches!(check_udp_reply(&slirp, &e), UdpReplyVerdict::Accept { .. }));
    }

    #[test]
    fn check_udp_reply_rejects_malformed() {
        let mut f = udp_frame([1, 1, 1, 1], 53, 50000, b"abc");
        f[38..40].copy_from_slice(&500u16.to_be_bytes()); // udp_len beyond frame
        assert_eq!(check_udp_reply(&f, &exp(53)), UdpReplyVerdict::Reject("udp_reply_len"));
        let other_port = udp_frame([1, 1, 1, 1], 53, 50001, b"abc");
        assert_eq!(check_udp_reply(&other_port, &exp(53)), UdpReplyVerdict::Reject("udp_reply_dst_port"));
        assert_eq!(check_udp_reply(&[0u8; 20], &exp(53)), UdpReplyVerdict::Reject("udp_reply_short"));
    }
```

- [ ] **Step 2: Run the tests to confirm they fail.** `cargo test --test kernel_unit_tests --target aarch64-apple-darwin udp_mailbox`. Expected: `cannot find type UdpReplyExpect`.

- [ ] **Step 3: Implement `check_udp_reply`.** Append to `udp_mailbox.rs`:

```rust
// ── Reply validation (moved out of dns::poll_udp_response, 2026-09-29) ─────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UdpReplyExpect {
    pub local_port: u16,
    pub src_ip: [u8; 4],
    pub src_port: u16,
    pub our_ip: [u8; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UdpReplyVerdict {
    Accept { payload_off: usize, payload_len: usize },
    /// Reason strings are audit resource names (dns::audit_dns_drop).
    Reject(&'static str),
}

/// Validate an Ethernet/IPv4/UDP reply against the query we sent.  The
/// expected source port is now a parameter: the old DNS-only filter
/// required port 53, which silently rejected NTP (port 123) on real LANs.
pub fn check_udp_reply(frame: &[u8], exp: &UdpReplyExpect) -> UdpReplyVerdict {
    const ETH: usize = 14;
    const IPH: usize = 20;
    const UDPH: usize = 8;
    if frame.len() < ETH + IPH + UDPH {
        return UdpReplyVerdict::Reject("udp_reply_short");
    }
    if u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
        return UdpReplyVerdict::Reject("udp_reply_not_ipv4");
    }
    let ip = &frame[ETH..];
    let ihl = usize::from(ip[0] & 0x0F) * 4;
    if ihl < IPH || frame.len() < ETH + ihl + UDPH {
        return UdpReplyVerdict::Reject("udp_reply_short");
    }
    if ip[9] != 17 {
        return UdpReplyVerdict::Reject("udp_reply_not_udp");
    }
    let src_ip = [ip[12], ip[13], ip[14], ip[15]];
    // QEMU slirp proxies replies from 10.0.2.2/.3 even when the query went
    // to a public resolver (behaviour preserved from dns.rs).
    let guest_on_slirp = exp.our_ip[0] == 10 && exp.our_ip[1] == 0 && exp.our_ip[2] == 2;
    let slirp_src = src_ip == [10, 0, 2, 2] || src_ip == [10, 0, 2, 3];
    if src_ip != exp.src_ip && !(guest_on_slirp && slirp_src) {
        return UdpReplyVerdict::Reject("dns_src_ip_mismatch");
    }
    let udp_off = ETH + ihl;
    let udp = &frame[udp_off..];
    let sport = u16::from_be_bytes([udp[0], udp[1]]);
    let dport = u16::from_be_bytes([udp[2], udp[3]]);
    if sport != exp.src_port && !(guest_on_slirp && slirp_src && sport != 0) {
        return UdpReplyVerdict::Reject("dns_src_port_invalid");
    }
    if dport != exp.local_port {
        return UdpReplyVerdict::Reject("udp_reply_dst_port");
    }
    let udp_len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    if udp_len < UDPH || udp_off + udp_len > frame.len() {
        return UdpReplyVerdict::Reject("udp_reply_len");
    }
    UdpReplyVerdict::Accept { payload_off: udp_off + UDPH, payload_len: udp_len - UDPH }
}
```

- [ ] **Step 4: Rewrite the DNS side.**
  - Replace `poll_udp_response` (whole fn and doc comment) with:

```rust
/// Wait for the UDP reply to `src_port` (2026-09-29, SVC / networking-17).
///
/// Was: a 2M-iteration spin that pulled raw frames off the NIC RX ring,
/// re-injected foreign ones via process_frame_pub, and serviced only the
/// console — no TCP flush, RTO or listener poll ran for the whole lookup.
/// Now net::poll (the single RX owner) delivers the reply to the UDP
/// mailbox armed for `src_port`, and svc::wait_until keeps the service pump
/// running until the reply validates or `timeout_ms` passes.  Callers arm
/// the mailbox before sending (arming again here is idempotent).
pub fn poll_udp_response(
    src_port: u16,
    expected_src_ip: [u8; 4],
    expected_src_port: u16,
    buf: &mut [u8],
    timeout_ms: u64,
) -> Option<usize> {
    use crate::kernel::udp_mailbox::{check_udp_reply, UdpReplyExpect, UdpReplyVerdict};
    if !crate::kernel::net::udp_mailbox_arm(src_port) {
        return None;
    }
    let expect = UdpReplyExpect {
        local_port: src_port,
        src_ip: expected_src_ip,
        src_port: expected_src_port,
        our_ip: crate::kernel::net::our_ip(),
    };
    let mut accepted: Option<usize> = None;
    let _ = crate::kernel::svc::wait_until(timeout_ms, || {
        // Safety: DNS_RX_BUF is only touched here, by one caller at a time.
        let Some(frame_len) = crate::kernel::net::udp_mailbox_take(src_port, unsafe { &mut DNS_RX_BUF }) else {
            return false;
        };
        let frame = unsafe { &DNS_RX_BUF[..frame_len] };
        match check_udp_reply(frame, &expect) {
            UdpReplyVerdict::Accept { payload_off, payload_len } => {
                let n = payload_len.min(buf.len());
                buf[..n].copy_from_slice(&frame[payload_off..payload_off + n]);
                accepted = Some(n);
                true
            }
            UdpReplyVerdict::Reject(reason) => {
                if reason == "dns_src_ip_mismatch" || reason == "dns_src_port_invalid" {
                    audit_dns_drop(reason);
                }
                false
            }
        }
    });
    crate::kernel::net::udp_mailbox_disarm(src_port);
    accepted
}
```

  - Delete `unsafe fn receive_raw_frame` and its comment (it is now unused).
  - Add `const DNS_QUERY_TIMEOUT_MS: u64 = 2_000;` near `DNS_PORT`.
  - In both query sites replace:

```rust
    if !send_udp_packet(src_port, ns_ip, DNS_PORT, &payload_buf[..payload_len]) {
        return None;
    }

    let mut rx_buf = [0u8; 512];
    let recv_len = poll_udp_response(src_port, ns_ip, &mut rx_buf, 2_000_000)?;
```

    with:

```rust
    let _ = crate::kernel::net::udp_mailbox_arm(src_port);
    if !send_udp_packet(src_port, ns_ip, DNS_PORT, &payload_buf[..payload_len]) {
        crate::kernel::net::udp_mailbox_disarm(src_port);
        return None;
    }

    let mut rx_buf = [0u8; 512];
    let recv_len = poll_udp_response(src_port, ns_ip, DNS_PORT, &mut rx_buf, DNS_QUERY_TIMEOUT_MS)?;
```

- [ ] **Step 5: Update the NTP side.**
  - Replace `const NTP_TIMEOUT_LOOPS: u32 = 1_000_000;` with:

```rust
/// Reply wait per attempt.  Was NTP_TIMEOUT_LOOPS = 1_000_000 spin
/// iterations servicing only the console; now a deadline wait that keeps the
/// service pump running (2026-09-29, SVC / networking-17).
const NTP_TIMEOUT_MS: u64 = 1_500;
```

  - In the `NTP_SERVERS` doc comment, replace "each DNS lookup runs a 2M-iteration spin loop … stalls the UART console" with "each DNS lookup waits up to DNS_QUERY_TIMEOUT_MS per nameserver (listeners keep running since 2026-09-29)".
  - Before `if !dns::send_udp_packet(src_port, ip_bytes, SNTP_PORT, &req_bytes) {` insert `let _ = net::udp_mailbox_arm(src_port);`. In that send-failure branch add `net::udp_mailbox_disarm(src_port);` before `if attempt + 1 …`.
  - Change the poll call to `dns::poll_udp_response(src_port, ip_bytes, SNTP_PORT, &mut response, NTP_TIMEOUT_MS)`.

- [ ] **Step 6: Add the QEMU phase.** Append `"time-sync"` to `ORDER` and add:

```python
    "time-sync": [
        ("send", b"svc reset\n"),
        ("expect", rb"svc: stats reset", 10),
        ("mark",),
        ("send", b"time sync\n"),
        ("expect", rb"time: (synced|sync failed)", 120),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: origin=client-wait runs=[1-9]", 15),
    ],
```

  The phase passes online (synced) and offline (sync failed) alike. It asserts that the wait now pumps.
- [ ] **Step 7: Run the tests.** `cargo test … udp_mailbox` should report `13 passed`. Run the three gates. `make test-svc-cli SVC_PHASES=time-sync` should print `phase time-sync PASS`.
- [ ] **Step 8: Commit.**

```bash
git add src/kernel/udp_mailbox.rs src/kernel/dns.rs src/kernel/ntp.rs tests/kernel_unit_tests.rs tests/svc/svc_cli_driver.py
git commit -m "fix(dns,ntp): deadline waits over the UDP mailbox; accept NTP replies from port 123

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 9: Every client wait loop pumps (`ClientWait`) instead of draining the ring

**Files:** Modify the 27 `net::poll();` sites:

- `src/kernel/weather.rs:572`
- `grpc_client.rs:265,320,511,569`
- `camstream.rs:533,740,749,1057,1127,1130,1198,1300`
- `dns.rs:436,657,1310`
- `ota_doorbell.rs:471,522`
- `web_search.rs:764`
- `miot.rs:896,951`
- `cli.rs:39113,40431`
- `https_client.rs:243,354,768,953`

**Interfaces:** Consumes `svc::service_pump(PumpOrigin::ClientWait)`.

- [ ] **Step 1: Record the failing check.** Run `grep -rn "net::poll();" src/kernel | grep -v "^src/kernel/net.rs\|^src/kernel/svc.rs" | wc -l`. Expected: `27`. The target is `0`.
- [ ] **Step 2: Replace them mechanically.**

```bash
perl -pi -e 's/\b(?:crate::kernel::|kernel::)?net::poll\(\);/crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);/' \
  src/kernel/weather.rs src/kernel/grpc_client.rs src/kernel/camstream.rs src/kernel/dns.rs \
  src/kernel/ota_doorbell.rs src/kernel/web_search.rs src/kernel/miot.rs src/kernel/cli.rs src/kernel/https_client.rs
```

  Then add one explanatory comment at the first replaced site in each file:

  ```rust
  // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
  ```

- [ ] **Step 3: Verify the replacement.** `grep -rn "net::poll();" src/kernel | grep -v "^src/kernel/net.rs\|^src/kernel/svc.rs"` should print nothing. `grep -rn "PumpOrigin::ClientWait" src/kernel | grep -v "src/kernel/svc.rs\|src/kernel/svc_policy.rs" | wc -l` should print `27`. Run `cargo build --target aarch64-unknown-none` and remove any `unused import: net` warnings it reports in the edited files. The listed files use other `net::` items, so none is expected.
- [ ] **Step 4: Run the gates and QEMU checks.** Run the three gates. `make test-svc-cli SVC_PHASES=status,time-sync,syn` should pass. `make test-cloud` and `make test-medical-e2e` should still `PASS`.
- [ ] **Step 5: Commit.**

```bash
git add src/kernel/weather.rs src/kernel/grpc_client.rs src/kernel/camstream.rs src/kernel/dns.rs src/kernel/ota_doorbell.rs src/kernel/web_search.rs src/kernel/miot.rs src/kernel/cli.rs src/kernel/https_client.rs
git commit -m "refactor(net): client wait loops call the service pump instead of draining the RX ring

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 10: Service listeners from the LLM per-layer callback; nested-pump assertions

**Files:**
- Modify: `src/kernel/llm_engine.rs`:
  - `GlobalEngine::with_mut/with_ref` (1633-1641)
  - `infer_with_progress_control_inner` (9845-9857, after the `InferGuard` acquire at 9872-9886)
- Modify: `src/kernel/python.rs`: `begin_exec` (11646-11650)

**Interfaces:** Consumes `svc::{service_pump, nested_pump_active}`.

- [ ] **Step 1: Record the failing check.** `grep -n "service_pump" src/kernel/llm_engine.rs` prints nothing. On the board (batch B4) `svc status` after `llm infer` shows `origin=llm runs=0`.
- [ ] **Step 2: Implement.**
  - (a) `GlobalEngine`: first line of both `with_mut` and `with_ref`:

```rust
        debug_assert!(
            !crate::kernel::svc::nested_pump_active(),
            "llm_engine: ENGINE touched from inside a nested service-pump step (see svc.rs invariants)"
        );
```

  - (b) In `infer_with_progress_control_inner`, directly after the `let _guard = match InferGuard::acquire() { … };` statement:

```rust
    // 2026-09-29 (SVC / reliability-resilience-09): decode used to service
    // only the console for 10–15 s per local inference, stalling TLS
    // handshakes, MLLP ACKs, DICOM C-STORE and SSH.  Every progress tick now
    // also runs the service pump (rate-limited to the svc nested period,
    // listener steps only — nothing that touches ENGINE; debug-asserted in
    // GlobalEngine).  Wrapping here covers every caller (CLI, Python
    // `_llm.chat`, agent planner).
    let mut caller_progress = on_progress;
    let mut on_progress = move |units: usize| -> Result<(), EngineErrorCode> {
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::InferenceCallback);
        caller_progress(units)
    };
```

    `on_progress` was declared `mut on_progress: P`. Shadowing it keeps the later `&mut on_progress` in `model.generate(...)` unchanged.
  - (c) `python.rs` `begin_exec`, first line:

```rust
        debug_assert!(
            !crate::kernel::svc::nested_pump_active(),
            "python: exec requested from inside a nested service-pump step"
        );
```

- [ ] **Step 3: Run the gates and QEMU regression.** Run the three gates. `make test-llm-selftest` must keep passing; it exercises the infer path with callbacks. Run it in the debug profile so the assertions are live. `make test-svc-cli SVC_PHASES=status` must keep passing.
- [ ] **Step 4: Commit.**

```bash
git add src/kernel/llm_engine.rs src/kernel/python.rs
git commit -m "feat(llm): run the service pump from the per-layer inference callback

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 11: Service listeners from GUI loops (Python idle wait, WM, agent_ui)

**Files:**
- Modify: `src/kernel/python.rs`: `nexusai_gui_idle_wait` loop head (line 6609 `loop {`)
- Modify: `src/kernel/wm.rs`: `draw_message_box` loop (2792) and `run_interactive` loop (7804)
- Modify: `src/kernel/agent_ui.rs`: loops at 223, 302, 410, 482
- Modify: `tests/svc/svc_cli_driver.py`

**Interfaces:** Consumes `svc::service_pump(PumpOrigin::GuiEventLoop)`.

- [ ] **Step 1: Add the failing QEMU phase.** Append `"wm-gui"` to `ORDER` and add:

```python
    "wm-gui": [
        ("send", b"svc reset\n"),
        ("expect", rb"svc: stats reset", 10),
        ("mark",),
        ("send", b"gui run\n"),
        ("expect", rb"gui: entering interactive mode", 60),
        ("sleep", 5),
        ("send", b"\x1b"),
        ("expect", rb"gui: exited interactive mode", 30),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: origin=gui runs=[1-9]", 15),
    ],
```

  Run `make test-svc-cli SVC_PHASES=wm-gui`. Expected: `FAIL phase wm-gui: missing b'svc: origin=gui runs=[1-9]'`.
- [ ] **Step 2: Implement.** Make the pump the first statement inside each of the seven `loop {` bodies:

```rust
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
```

  In `nexusai_gui_idle_wait` the WFE doze returns within ≤ 2 ms per wake, and the pump is rate-limited to 10 ms, so the idle doze keeps its power profile.
- [ ] **Step 3: Run the gates and QEMU checks.** Run the three gates. `make test-svc-cli SVC_PHASES=wm-gui` should print `phase wm-gui PASS`. `make test-gui-python-ci` must still pass.
- [ ] **Step 4: Commit.**

```bash
git add src/kernel/python.rs src/kernel/wm.rs src/kernel/agent_ui.rs tests/svc/svc_cli_driver.py
git commit -m "feat(gui): service listeners from Python and Rust GUI event loops

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 12: MicroPython VM hook with Ctrl-C and wall-clock budget; `input()` keeps pumping

**Files:**
- Modify: `src/kernel/svc_policy.rs` (append the script-run section)
- Modify: `src/kernel/svc.rs` (VM hook, UART pushback, script state, status line)
- Modify: `micropython_port/mpconfigport.h`: heap comment at line 17, plus new hook block after line 174
- Modify: `micropython_port/nexusai_mp.c`: add `nexusai_vm_hook_c` above `nexusai_micropython_exec_inner` (7104)
- Modify: `src/kernel/python.rs`:
  - `nexusai_uart_read_byte` (409-421)
  - `begin_exec`/`end_exec` (11646-11663)
  - `execute_with_ffi` (11730-11759)
  - `execute_repl_line` (11826-11851)
  - `poll_background_gui` (11982-12020)
  - new export `nexusai_vm_hook` in `mp_ffi`
- Modify: `micropython_port/gui.py`: `_safe_widget_call` (~5795-5815) and `_step` (~7582)
- Modify: `src/kernel/cli.rs` (`svc budget next`), `tests/svc/svc_cli_driver.py`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces `svc_policy::{HookAction, StopReason, ScriptOutcome, ScriptRun, REINTERRUPT_MS, ABORT_GRACE_MS, DEFAULT_AGENT_SCRIPT_BUDGET_MS, BACKGROUND_POLL_BUDGET_MS, generated_script_budget_ms}`.
- Produces `svc::{vm_hook, script_begin, script_end, script_budget_exceeded, take_input_interrupt, set_next_exec_budget, take_next_exec_budget, uart_pushback_pop, PUMP_MAX_PY_STACK_BYTES}`.
- Produces the C symbol `int nexusai_vm_hook(unsigned long)`.

- [ ] **Step 1: Write the failing host tests.** Append inside `mod svc_policy_tests`:

```rust
    const HZ: u64 = 1000;

    #[test]
    fn hook_action_ffi_discriminants_are_fixed() {
        assert_eq!(HookAction::Continue as i32, 0);
        assert_eq!(HookAction::Interrupt as i32, 1);
        assert_eq!(HookAction::Abort as i32, 2);
    }

    #[test]
    fn idle_run_is_inert() {
        let mut r = ScriptRun::idle();
        assert_eq!(r.decide(1, HZ, true), HookAction::Continue);
        assert!(!r.budget_exceeded(u64::MAX));
    }

    #[test]
    fn no_budget_never_interrupts_without_ctrl_c() {
        let mut r = ScriptRun::begin(0, None, HZ);
        assert_eq!(r.decide(10_000_000, HZ, false), HookAction::Continue);
        assert_eq!(r.outcome().reason, StopReason::None);
    }

    #[test]
    fn ctrl_c_interrupts_then_second_ctrl_c_aborts() {
        let mut r = ScriptRun::begin(0, None, HZ);
        assert_eq!(r.decide(5, HZ, true), HookAction::Interrupt);
        assert_eq!(r.decide(6, HZ, false), HookAction::Continue);
        assert_eq!(r.decide(7, HZ, true), HookAction::Abort);
        let o = r.outcome();
        assert_eq!((o.reason, o.aborted), (StopReason::CtrlC, true));
        assert_eq!(r.decide(8, HZ, true), HookAction::Continue, "abort already scheduled");
    }

    #[test]
    fn ctrl_c_never_auto_escalates() {
        // A script's KeyboardInterrupt cleanup handler must not be re-interrupted.
        let mut r = ScriptRun::begin(0, None, HZ);
        r.decide(0, HZ, true);
        assert_eq!(r.decide(60_000, HZ, false), HookAction::Continue);
    }

    #[test]
    fn budget_reinterrupts_then_aborts_after_grace() {
        let mut r = ScriptRun::begin(0, Some(1000), HZ);
        assert_eq!(r.decide(999, HZ, false), HookAction::Continue);
        assert_eq!(r.decide(1000, HZ, false), HookAction::Interrupt);
        assert_eq!(r.decide(1100, HZ, false), HookAction::Continue);
        assert_eq!(r.decide(1250, HZ, false), HookAction::Interrupt, "swallowed → re-raise");
        assert_eq!(r.decide(3000, HZ, false), HookAction::Abort, "grace over");
        let o = r.outcome();
        assert_eq!((o.reason, o.aborted, o.budget_ms), (StopReason::Budget, true, Some(1000)));
    }

    #[test]
    fn input_wait_honours_the_budget() {
        let mut r = ScriptRun::begin(0, Some(1500), HZ);
        assert!(!r.take_input_interrupt(1499));
        assert!(r.take_input_interrupt(1500));
        assert!(r.take_input_interrupt(1600), "stays interrupted");
        assert_eq!(r.outcome().reason, StopReason::Budget);
    }

    #[test]
    fn generated_script_budget_policy() {
        assert_eq!(generated_script_budget_ms(false, false, 30_000), Some(30_000));
        assert_eq!(generated_script_budget_ms(true, false, 30_000), None, "GUI apps run until closed");
        assert_eq!(generated_script_budget_ms(false, true, 30_000), None, "stdin scripts wait for a human");
        assert_eq!(generated_script_budget_ms(false, false, 0), None, "0 disables");
    }
```

- [ ] **Step 2: Run the tests to confirm they fail.** `cargo test … svc_policy`. Expected: `cannot find type ScriptRun`.

- [ ] **Step 3: Implement the pure script run.** Append to `svc_policy.rs`:

```rust
// ── Per-exec script budget + interrupt decision (2026-09-29, SVC —
// python-runtime-gui-03, agent-control-plane-08, reliability-resilience-v04;
// THREAT_MODEL row D "bounded plugin runtime") ────────────────────────────

/// A budget-interrupted script that swallows KeyboardInterrupt (`except:` /
/// `except BaseException`) is re-interrupted at this cadence…
pub const REINTERRUPT_MS: u64 = 250;
/// …and force-aborted (mp_sched_vm_abort, uncatchable) this long after the
/// first interrupt.
pub const ABORT_GRACE_MS: u64 = 2_000;
/// Default wall-clock budget for agent-generated non-GUI scripts (`svc
/// budget agent <ms>`; owner decision in the plan).
pub const DEFAULT_AGENT_SCRIPT_BUDGET_MS: u64 = 30_000;
/// The background GUI keep-alive poll re-runs a tiny script each tick.
pub const BACKGROUND_POLL_BUDGET_MS: u64 = 500;

/// Returned to C (nexusai_vm_hook_c): discriminants are the FFI contract.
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
        }
    }

    pub fn begin(now: u64, budget_ms: Option<u64>, freq_hz: u64) -> Self {
        Self {
            active: true,
            deadline: budget_ms.map(|ms| deadline_after(now, ms, freq_hz)),
            budget_ms,
            ..Self::idle()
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
    /// (never automatic — a KeyboardInterrupt handler may be cleaning up).
    /// Budget: interrupt, re-interrupt every REINTERRUPT_MS while the script
    /// keeps running, abort after ABORT_GRACE_MS.
    pub fn decide(&mut self, now: u64, freq_hz: u64, ctrl_c: bool) -> HookAction {
        if !self.active || self.aborted {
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
            if self.reason != StopReason::Budget {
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
        HookAction::Continue
    }

    /// `input()` wait path: true → nexusai_uart_read_byte returns Ctrl-C and
    /// MicroPython's input() raises KeyboardInterrupt.
    pub fn take_input_interrupt(&mut self, now: u64) -> bool {
        if !self.active {
            return false;
        }
        if self.interrupts > 0 {
            return self.reason == StopReason::Budget;
        }
        if self.budget_exceeded(now) {
            self.mark_interrupt(now, StopReason::Budget);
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
pub fn generated_script_budget_ms(is_gui: bool, requires_stdin: bool, configured_ms: u64) -> Option<u64> {
    if is_gui || requires_stdin || configured_ms == 0 {
        None
    } else {
        Some(configured_ms)
    }
}
```

  Run `cargo test … svc_policy`. Expected: `22 passed`.

- [ ] **Step 4: Add the VM hook, pushback and script state to svc.rs.** Append:

```rust
// ── MicroPython VM hook (2026-09-29, SVC) ──────────────────────────────────

use crate::kernel::svc_policy::{HookAction, ScriptOutcome, ScriptRun};

/// The hook skips the pump when the interpreter's C stack is already this
/// deep (the pump adds Rust frames — TLS handshakes — on top; the primary
/// stack is 4 MiB, boot_stack_layout.rs, and MICROPY_STACK_CHECK caps
/// Python recursion at 1 MiB once Task 14 lands).
pub const PUMP_MAX_PY_STACK_BYTES: usize = 1536 * 1024;
const HOOK_CHECK_PERIOD_MS: u64 = 2;
const NO_BUDGET: u64 = u64::MAX;

static LAST_HOOK_CHECK: AtomicU64 = AtomicU64::new(0);
static NEXT_BUDGET_MS: AtomicU64 = AtomicU64::new(NO_BUDGET);
static HOOK_INTERRUPTS: AtomicU32 = AtomicU32::new(0);
static HOOK_ABORTS: AtomicU32 = AtomicU32::new(0);
static HOOK_STACK_SKIPS: AtomicU32 = AtomicU32::new(0);

/// Core-0-only (MicroPython runs on core 0).
static mut SCRIPT: ScriptRun = ScriptRun::idle();

const PUSHBACK_CAP: usize = 64;
static mut PUSHBACK: [u8; PUSHBACK_CAP] = [0; PUSHBACK_CAP];
static mut PUSHBACK_HEAD: usize = 0;
static mut PUSHBACK_LEN: usize = 0;

fn pushback_push(b: u8) {
    unsafe {
        if PUSHBACK_LEN < PUSHBACK_CAP {
            PUSHBACK[(PUSHBACK_HEAD + PUSHBACK_LEN) % PUSHBACK_CAP] = b;
            PUSHBACK_LEN += 1;
        }
    }
}

/// Bytes the VM hook read while looking for Ctrl-C; `input()` consumes them
/// first so typing during a script is not lost.
pub fn uart_pushback_pop() -> Option<u8> {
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

fn uart_pushback_clear() {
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

/// Arm a wall-clock budget for the NEXT MicroPython exec (`svc budget next`,
/// generated-script launchers).  Consumed by `take_next_exec_budget`.
pub fn set_next_exec_budget(ms: Option<u64>) {
    NEXT_BUDGET_MS.store(ms.unwrap_or(NO_BUDGET), Ordering::Relaxed);
}

pub fn take_next_exec_budget() -> Option<u64> {
    let b = NEXT_BUDGET_MS.swap(NO_BUDGET, Ordering::AcqRel);
    if b == NO_BUDGET { None } else { Some(b) }
}

/// python.rs begin_exec — after the busy flag is won.
pub fn script_begin(budget_ms: Option<u64>) {
    unsafe {
        SCRIPT = ScriptRun::begin(now(), budget_ms, freq());
    }
    LAST_HOOK_CHECK.store(0, Ordering::Relaxed);
    uart_pushback_clear();
}

/// python.rs end_exec — returns how the run was stopped (if it was).
pub fn script_end() -> ScriptOutcome {
    let outcome = unsafe { SCRIPT.outcome() };
    unsafe {
        SCRIPT = ScriptRun::idle();
    }
    uart_pushback_clear();
    outcome
}

/// C-SVC: true once the running script's budget has elapsed (read-only).
pub fn script_budget_exceeded() -> bool {
    unsafe { SCRIPT.budget_exceeded(now()) }
}

/// input() wait path (python.rs nexusai_uart_read_byte).
pub fn take_input_interrupt() -> bool {
    unsafe { SCRIPT.take_input_interrupt(now()) }
}

/// Called every MICROPY_VM_HOOK_COUNT branches/returns via nexusai_vm_hook.
/// Cheap path: one CNTVCT read + compare.  Every HOOK_CHECK_PERIOD_MS: look
/// for Ctrl-C on the UART, apply the budget, run the pump.
pub fn vm_hook(stack_used_bytes: usize) -> HookAction {
    if !on_core0() {
        return HookAction::Continue;
    }
    let t = now();
    let f = freq();
    if !svc_policy::gate_open(t, LAST_HOOK_CHECK.load(Ordering::Relaxed), svc_policy::ms_to_ticks(HOOK_CHECK_PERIOD_MS, f)) {
        return HookAction::Continue;
    }
    LAST_HOOK_CHECK.store(t, Ordering::Relaxed);
    let ctrl_c = poll_uart_ctrl_c();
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
        service_pump(PumpOrigin::PythonVmHook);
    } else {
        HOOK_STACK_SKIPS.fetch_add(1, Ordering::Relaxed);
    }
    action
}
```

  In `status_lines`, append:

```rust
    out.push(format!(
        "svc: script active={} interrupts={} aborts={} stack_skips={}",
        unsafe { SCRIPT.is_active() },
        HOOK_INTERRUPTS.load(Ordering::Relaxed),
        HOOK_ABORTS.load(Ordering::Relaxed),
        HOOK_STACK_SKIPS.load(Ordering::Relaxed)
    ));
```

- [ ] **Step 5: C side.**
  - In `mpconfigport.h`, change the comment "Heap is 128 MiB (MICROPY_GC_HEAP_SIZE below)" to "Heap is 32 MiB (MICROPY_GC_HEAP_SIZE below)" (core-kernel-08). After the `MICROPY_STACK_CHECK` define add:

```c
// ─── Script preemption hook (2026-09-29, SVC) ───────────────────────────────
// python-runtime-gui-03 / reliability-resilience-v04: a `while True: pass`
// used to hang the console and — with the service loop gated on
// interpreter_busy — every listener, until power cycle.  Every
// MICROPY_VM_HOOK_COUNT backward branches / returns the VM calls
// nexusai_vm_hook_c() (nexusai_mp.c) → Rust svc::vm_hook: services the
// network listeners, raises KeyboardInterrupt on UART Ctrl-C or when the
// per-exec wall-clock budget runs out.  256 keeps the hook to one counter
// decrement on the hot path; the Rust side is itself time-gated (2 ms).
#define MICROPY_KBD_EXCEPTION               (1)
#define MICROPY_VM_HOOK_COUNT               (256)
#define MICROPY_VM_HOOK_INIT static unsigned int vm_hook_divisor = MICROPY_VM_HOOK_COUNT;
#define MICROPY_VM_HOOK_POLL if (--vm_hook_divisor == 0) { \
        vm_hook_divisor = MICROPY_VM_HOOK_COUNT; \
        extern void nexusai_vm_hook_c(void); \
        nexusai_vm_hook_c(); \
}
#define MICROPY_VM_HOOK_LOOP                MICROPY_VM_HOOK_POLL
#define MICROPY_VM_HOOK_RETURN              MICROPY_VM_HOOK_POLL
```

  - In `nexusai_mp.c`, above `static void nexusai_after_…`/`nexusai_micropython_exec_inner`:

```c
// ─── VM hook bridge (2026-09-29, SVC) ───────────────────────────────────────
// Rust: src/kernel/python.rs nexusai_vm_hook → svc::vm_hook.  Return values
// are svc_policy::HookAction: 0 continue, 1 KeyboardInterrupt, 2 abort.
// Until MICROPY_ENABLE_VM_ABORT is enabled (Task 13) an abort request is
// delivered as another KeyboardInterrupt.
extern int nexusai_vm_hook(unsigned long stack_used_bytes);
void nexusai_vm_hook_c(void) {
    int action = nexusai_vm_hook((unsigned long)mp_stack_usage());
    if (action == 1 || action == 2) {
        mp_sched_keyboard_interrupt();
    }
}
```

- [ ] **Step 6: Rust FFI and exec plumbing (python.rs).**
  - (a) In `mod mp_ffi`, next to `nexusai_uart_read_byte`:

```rust
    /// MicroPython VM hook (MICROPY_VM_HOOK_LOOP/RETURN → nexusai_vm_hook_c →
    /// here).  Returns svc_policy::HookAction as i32.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_vm_hook(stack_used_bytes: u64) -> i32 {
        crate::kernel::svc::vm_hook(stack_used_bytes as usize) as i32
    }
```

  - (b) Replace the body of `nexusai_uart_read_byte`:

```rust
        let mut uart = drivers::uart::Uart::new();
        loop {
            if let Some(b) = crate::kernel::svc::uart_pushback_pop() {
                return b;
            }
            if let Some(b) = uart.read_byte_nonblocking() {
                return b;
            }
            // 2026-09-29 (SVC): input() used to spin here forever with every
            // listener stalled.  Keep the pump running and let the script
            // budget end the wait — returning Ctrl-C makes nexusai_mp_readline
            // return 3 and input() raise KeyboardInterrupt.
            if crate::kernel::svc::take_input_interrupt() {
                return 0x03;
            }
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::PythonVmHook);
            for _ in 0..1000 {
                core::hint::spin_loop();
            }
        }
```

  - (c) In `micropython_impl`, replace `begin_exec`/`end_exec`:

```rust
    fn begin_exec() -> bool {
        begin_exec_with(crate::kernel::svc::take_next_exec_budget())
    }

    fn begin_exec_with(budget_ms: Option<u64>) -> bool {
        debug_assert!(
            !crate::kernel::svc::nested_pump_active(),
            "python: exec requested from inside a nested service-pump step"
        );
        let won = MP_EXEC_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if won {
            crate::kernel::svc::script_begin(budget_ms);
        }
        won
    }

    fn end_exec() -> crate::kernel::svc_policy::ScriptOutcome {
        super::mp_ffi::sandbox_clear_active_user_id();
        super::mp_ffi::sandbox_clear_active_session_token();
        let outcome = crate::kernel::svc::script_end();
        MP_EXEC_BUSY.store(false, Ordering::Release);
        outcome
    }

    /// Operator-visible result of an interrupted/aborted run (+ audit for
    /// budget stops, UCF SBX-001).
    fn report_script_outcome(uart: &mut drivers::uart::Uart, o: crate::kernel::svc_policy::ScriptOutcome) {
        use crate::kernel::svc_policy::StopReason;
        match (o.reason, o.aborted) {
            (StopReason::None, _) => return,
            (StopReason::CtrlC, false) => uart.write_line("python: interrupted (Ctrl-C)"),
            (StopReason::CtrlC, true) => uart.write_line("python: aborted (second Ctrl-C)"),
            (StopReason::Budget, aborted) => {
                let ms = o.budget_ms.unwrap_or(0);
                if aborted {
                    uart.write_line(&alloc::format!("python: aborted (budget {} ms; interrupt was not honoured)", ms));
                } else {
                    uart.write_line(&alloc::format!("python: interrupted (budget {} ms exceeded)", ms));
                }
                crate::kernel::logging::log_system(
                    crate::arch::aarch64::counter_value(),
                    "python-script-budget",
                    crate::kernel::logging::LogOutcome::Denied,
                    if aborted { "aborted" } else { "interrupted" },
                );
                crate::kernel::audit::audit_log(
                    0,
                    crate::kernel::audit::AuditAction::CapabilityDeny,
                    "python_script_budget",
                    crate::kernel::audit::AuditResult::Denied,
                    ms as u32,
                );
            }
        }
        super::PY_LAST_SCRIPT_FAILED.store(true, Ordering::Release);
    }
```

  - (d) In `execute_with_ffi`, replace `end_exec();` with `let outcome = end_exec();`. After the existing `if rc != 0 { … }` add `report_script_outcome(uart, outcome);`. Make the same change in `execute_repl_line`, placing `report_script_outcome` after its rc messages.
  - (e) In `poll_background_gui`, replace `if !begin_exec() {` with `if !begin_exec_with(Some(crate::kernel::svc_policy::BACKGROUND_POLL_BUDGET_MS)) {` and `end_exec();` with `let _ = end_exec();`.

- [ ] **Step 7: Make gui.py stop cleanly on Ctrl-C.**
  - In `_safe_widget_call`, directly before `except BaseException as exc:` add:

```python
        except KeyboardInterrupt:
            # 2026-09-29 (SVC): operator Ctrl-C (VM hook) — let _step stop the
            # app instead of quarantining the widget that happened to be running.
            raise
```

  - In `_step`, first lines inside `except BaseException as exc:`:

```python
            # 2026-09-29 (SVC): KeyboardInterrupt is the operator's Ctrl-C from
            # the MicroPython VM hook (src/kernel/svc.rs).  Treat it as a stop
            # request so _finish_loop() restores the display, rather than a
            # fault to log and carry on from.
            if isinstance(exc, KeyboardInterrupt):
                self._running = False
                return False
```

- [ ] **Step 8: Add the CLI.** In `handle_svc_command`, before the final `else`:

```rust
    } else if sub == b"budget" {
        let (which, val) = split_once_space(trim_spaces(rest));
        match (which, parse_u64_ascii(trim_spaces(val))) {
            (b"next", Some(ms)) if ms > 0 => {
                kernel::svc::set_next_exec_budget(Some(ms));
                uart.write_line(&alloc::format!("svc: next exec budget {} ms", ms));
            }
            _ => uart.write_line("svc: usage svc budget next <ms> | svc budget agent <ms>"),
        }
```

- [ ] **Step 9: Add the QEMU phases.** Append `"ctrl-c", "budget", "input-budget", "gui-ctrl-c"` to `ORDER` and add:

```python
    "ctrl-c": [
        ("send", b"write /spin.py while True:\\n    pass\\n\n"),
        ("sleep", 2),
        ("mark",),
        ("send", b"python run /spin.py\n"),
        ("sleep", 4),
        ("send", b"\x03"),
        ("expect", rb"python: interrupted \(Ctrl-C\)", 30),
        ("mark",),
        ("send", b"python -c \"print(6*7)\"\n"),
        ("expect", rb"\b42\b", 30),
    ],
    "budget": [
        ("send", b"svc budget next 2000\n"),
        ("expect", rb"svc: next exec budget 2000 ms", 10),
        ("mark",),
        ("send", b"python run /spin.py\n"),
        ("expect", rb"python: interrupted \(budget 2000 ms exceeded\)", 40),
    ],
    "input-budget": [
        ("send", b"svc budget next 1500\n"),
        ("expect", rb"svc: next exec budget 1500 ms", 10),
        ("mark",),
        ("send", b"python -c \"input('waiting> ')\"\n"),
        ("expect", rb"python: interrupted \(budget 1500 ms exceeded\)", 40),
    ],
    "gui-ctrl-c": [
        ("send", b"svc reset\n"),
        ("expect", rb"svc: stats reset", 10),
        ("mark",),
        ("send", b"gui widgets\n"),
        ("expect", rb"GUI_WIDGET_STAGE run-begin", 300),
        ("sleep", 5),
        ("send", b"\x03"),
        ("expect", rb"python: interrupted \(Ctrl-C\)", 60),
        ("mark",),
        ("send", b"svc status\n"),
        ("expect", rb"svc: origin=py-hook runs=[1-9]", 15),
        ("expect", rb"svc: origin=gui runs=[1-9]", 15),
    ],
```

- [ ] **Step 10: Build and test.** Run `make -C micropython_port clean`, then the three gates, then `cargo test … svc_policy` (expected `22 passed`). Then run `make test-svc-cli SVC_PHASES=ctrl-c,budget,input-budget,gui-ctrl-c`. All four phases must PASS. Regressions: `make test-python`, `make test-gui-python-ci` and `make test-agent-workflows` must pass.
- [ ] **Step 11: Commit.**

```bash
git add src/kernel/svc_policy.rs src/kernel/svc.rs src/kernel/python.rs src/kernel/cli.rs micropython_port/mpconfigport.h micropython_port/nexusai_mp.c micropython_port/gui.py tests/kernel_unit_tests.rs tests/svc/svc_cli_driver.py
git commit -m "feat(python): VM hook with Ctrl-C, wall-clock budget and listener servicing

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 13: Uncatchable abort escalation + budget for agent-generated scripts

**Files:**
- Modify: `micropython_port/mpconfigport.h` (hook block)
- Modify: `micropython_port/nexusai_mp.c`: `nexusai_vm_hook_c` and `nexusai_micropython_exec_inner` (7104-7170)
- Modify: `src/kernel/svc.rs` (agent budget knob, status line)
- Modify: `src/kernel/cli.rs`: launchers at 14975, 15259, 15304, 15361, and `svc budget agent`
- Modify: `tests/svc/svc_cli_driver.py`

**Interfaces:** Produces `svc::{agent_script_budget_ms, set_agent_script_budget_ms}`. Exec rc `2` means aborted.

- [ ] **Step 1: Add the failing QEMU phase.** Append `"abort"` to `ORDER`:

```python
    "abort": [
        ("send", b"write /swallow.py while True:\\n    try:\\n        while True:\\n            pass\\n    except BaseException:\\n        pass\\n\n"),
        ("sleep", 2),
        ("send", b"svc budget next 1000\n"),
        ("expect", rb"svc: next exec budget 1000 ms", 10),
        ("mark",),
        ("send", b"python run /swallow.py\n"),
        ("expect", rb"python: aborted \(budget 1000 ms; interrupt was not honoured\)", 60),
        ("mark",),
        ("send", b"python -c \"print(6*7)\"\n"),
        ("expect", rb"\b42\b", 30),
    ],
```

  Run `make test-svc-cli SVC_PHASES=abort`. Expected: FAIL (timeout). Without VM abort the swallowing loop keeps catching every `KeyboardInterrupt`.
- [ ] **Step 2: Implement the C side.**
  - `mpconfigport.h`: add `#define MICROPY_ENABLE_VM_ABORT             (1)` to the hook block, with the comment `// uncatchable abort for scripts that swallow KeyboardInterrupt (svc_policy ABORT_GRACE_MS)`.
  - `nexusai_mp.c`: change the hook bridge to:

```c
void nexusai_vm_hook_c(void) {
    int action = nexusai_vm_hook((unsigned long)mp_stack_usage());
    if (action == 1) {
        mp_sched_keyboard_interrupt();
    } else if (action == 2) {
        // Budget exhausted and the KeyboardInterrupt was swallowed (or the
        // operator pressed Ctrl-C twice): abort to the top-level exec, which
        // `except BaseException:` cannot catch.
        if (nlr_get_abort() != NULL) {
            mp_sched_vm_abort();
        } else {
            mp_sched_keyboard_interrupt();
        }
    }
}

// After a VM abort the longjmp to the top-level nlr buffer bypassed every
// intermediate unwinder: the NexusAI generator-resume pins and the
// gc_auto_collect restore in py/objgenerator.c, gc_lock holders and pystack
// frees.  Restore the invariants the next exec relies on (the pystack cursor
// is also reset at the next outermost exec entry).
static void nexusai_after_vm_abort(void) {
    extern void *nexusai_gen_pins[32];
    extern int nexusai_gen_pin_depth;
    MP_STATE_THREAD(gc_lock_depth) = 0;
    MP_STATE_MEM(gc_auto_collect_enabled) = 1;
    for (int i = 0; i < 32; i++) {
        nexusai_gen_pins[i] = NULL;
    }
    nexusai_gen_pin_depth = 0;
    MP_STATE_THREAD(mp_pending_exception) = MP_OBJ_NULL;
#if MICROPY_ENABLE_PYSTACK
    if (MP_STATE_THREAD(pystack_start) != NULL) {
        MP_STATE_THREAD(pystack_cur) = MP_STATE_THREAD(pystack_start);
    }
#endif
    nexusai_set_last_exc_type(MP_OBJ_NULL);
    nexusai_clear_last_exc_text();
}
```

  - In `nexusai_micropython_exec_inner`:
    - Directly after `if (nlr_push(&nlr) == 0) {` add:

```c
#if MICROPY_ENABLE_VM_ABORT && MICROPY_ENABLE_PYSTACK
        if (nexusai_exec_depth == 1) {
            nlr_set_abort(&nlr);
        }
#endif
```

    - Directly after `nlr_pop();` in the success branch, and as the first statement of the `else` branch, add:

```c
#if MICROPY_ENABLE_VM_ABORT && MICROPY_ENABLE_PYSTACK
        if (nexusai_exec_depth == 1) {
            nlr_set_abort(NULL);
        }
#endif
```

    - In the `else` branch, after the `gc_was_locked` unlock, change `if (is_system_exit((mp_obj_t)nlr.ret_val)) {` into:

```c
        if (nlr.ret_val == NULL) {
            // MICROPY_ENABLE_VM_ABORT: nlr_jump_abort() delivers NULL.
            nexusai_after_vm_abort();
            rc = 2;
        } else if (is_system_exit((mp_obj_t)nlr.ret_val)) {
```

    - Keep the rest unchanged. `nexusai_set_last_exc_type` and `nexusai_clear_last_exc_text` are defined above `nexusai_micropython_exec_inner`, so place `nexusai_after_vm_abort` after them.

- [ ] **Step 3: Budget agent-generated scripts.**
  - In `svc.rs`:

```rust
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
```

    Status line: `out.push(format!("svc: agent script budget_ms={}", agent_script_budget_ms()));`.
  - In `cli.rs`, at each of the four generated-script launch sites, insert immediately before the `kernel::python::execute_script(…)` call:
    - `run_generated_python_inline` (`Ok(script_text) =>` arm at ~14975)
    - the two `Ok(script) => kernel::python::execute_script(script, …)` arms at ~15259 and ~15304
    - the `executable_gui_body` arm at ~15361

```rust
                kernel::svc::set_next_exec_budget(kernel::svc_policy::generated_script_budget_ms(
                    is_gui_script,
                    requires_stdin,
                    kernel::svc::agent_script_budget_ms(),
                ));
```

    Both variables are in scope at all four sites; each passes them to `maybe_write_gui_launch_notice`. At the two single-expression match arms, turn the arm into a block `Ok(script) => { <budget stmt>; kernel::python::execute_script(…) }`.
  - Extend `svc budget` with the agent branch:

```rust
            (b"agent", Some(ms)) => {
                let applied = kernel::svc::set_agent_script_budget_ms(ms);
                uart.write_line(&alloc::format!("svc: agent script budget {} ms", applied));
            }
```

- [ ] **Step 4: Build and test.** Run `make -C micropython_port clean`, then the three gates. `make test-svc-cli SVC_PHASES=ctrl-c,budget,abort` should PASS. `make test-agent-workflow-generation` and `make test-console-chat` should PASS, because generated scripts complete well inside 30 s under TCG.
- [ ] **Step 5: Commit.**

```bash
git add micropython_port/mpconfigport.h micropython_port/nexusai_mp.c src/kernel/svc.rs src/kernel/cli.rs tests/svc/svc_cli_driver.py
git commit -m "feat(python): uncatchable abort escalation and 30s budget for agent-generated scripts

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 14: Native-recursion guard (`MICROPY_STACK_CHECK`)

**Files:** Modify `micropython_port/mpconfigport.h` (161-174), `tests/svc/svc_cli_driver.py`.

**Interfaces:** None new. The per-exec `mp_stack_set_limit(NEXUSAI_MP_RECURSION_LIMIT_BYTES)` wiring already exists in all four exec wrappers (`nexusai_mp.c:7211-7280`).

- [ ] **Step 1: Add the failing QEMU phase.** Append `"recursion"` to `ORDER`:

```python
    "recursion": [
        ("send", b"write /deep.py a = []\\nfor i in range(200000):\\n    a = [a]\\nprint(len(repr(a)))\\n\n"),
        ("sleep", 2),
        ("mark",),
        ("send", b"python run /deep.py\n"),
        ("expect", rb"maximum recursion depth exceeded", 120),
        ("mark",),
        ("send", b"python -c \"print(6*7)\"\n"),
        ("expect", rb"\b42\b", 30),
    ],
```

  Run `make test-svc-cli SVC_PHASES=recursion`. Expected: FAIL. `repr()` of a 200 000-deep list recurses in C through `mp_obj_print_helper` and overruns the 4 MiB primary stack. QEMU faults or goes silent, and the phase times out. Python-function recursion is already bounded by pystack; this phase targets native recursion only.
- [ ] **Step 2: Implement.** Replace the `// ─── C-stack recursion guard — DISABLED` block with:

```c
// ─── C-stack recursion guard — ENABLED (2026-09-29, SVC) ─────────────────────
// History: briefly enabled, then disabled because MP_STACK_CHECK compares
// against `stack_top`, which this port re-anchors only inside the
// nexusai_micropython_exec*() wrappers, and "Python that runs from another
// entry/stack (background GUI poll, callbacks)" checked a stale anchor.
// Re-verified 2026-09-29: every VM entry in the tree now goes through an
// anchoring wrapper — nexusai_micropython_exec/_single/_repl/_complete
// (nexusai_mp.c), including poll_background_gui, which calls
// nexusai_micropython_exec; `grep -n mp_call_function micropython_port/*.c`
// finds only the one inside nexusai_micropython_exec_inner.  Python-function
// recursion was already bounded by the pystack (py/pystack.c); this bounds
// NATIVE recursion (repr/print/compare of deep containers), which overran
// the 4 MiB core-0 stack and corrupted kernel state (python-runtime-gui-03).
// The 1 MiB limit (NEXUSAI_MP_RECURSION_LIMIT_BYTES) stays below
// svc::PUMP_MAX_PY_STACK_BYTES so the VM hook can always pump.  board-verify
// (batch B8): GUI demo + agent GUI launch must not raise spurious
// RecursionError.
#define MICROPY_STACK_CHECK                 (1)
```

- [ ] **Step 3: Build and test.** Run `make -C micropython_port clean`, then the three gates. `make test-svc-cli SVC_PHASES=recursion,ctrl-c,gui-ctrl-c` should PASS. `make test-python` and `make test-gui-python-ci` should PASS, with no `maximum recursion depth` lines in their transcripts.
- [ ] **Step 4: Commit.**

```bash
git add micropython_port/mpconfigport.h tests/svc/svc_cli_driver.py
git commit -m "fix(python): re-enable MICROPY_STACK_CHECK now that every VM entry anchors stack_top

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 15: Agent pressure accounting and SSH lockdown keep running during scripts and GUI

**Files:**
- Modify: `src/kernel/agent_control.rs`:
  - statics (near 363)
  - `tick` (2984-3120): extract ingestion and add the guard
  - new `tick_pressure_only`, `pressure_only_stats`
- Modify: `src/kernel/svc.rs`: `run_listener_pass` and status line

**Interfaces:** Produces `agent_control::tick_pressure_only(now_ticks: u64)` and `agent_control::pressure_only_stats() -> (u64, u64)`. Consumes `auth_candidate` and `execute_planner_decision` (existing, private).

- [ ] **Step 1: Record the failing check.** Liveness phase `[d]` (Task 18) asserts `svc: agent pressure_only_ticks=[1-9]… actions=[1-9]`. `grep -n tick_pressure_only src/kernel/agent_control.rs` prints nothing today.
- [ ] **Step 2: Implement.**
  - (a) Statics next to `AGENT_TICK_PENDING`:

```rust
/// tick() may run on the core-3 agent worker while tick_pressure_only() runs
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
```

    Check the file's `use core::sync::atomic::{…}` line and add `AtomicU64` if missing.
  - (b) Extract `ingest_recent_events`. Move the block from `let mut auth_pressure = AUTH_PRESSURE.load(…)` through the two `…PRESSURE.store(…)` calls just before `if user_recently_active(now_ticks) {`, verbatim, into:

```rust
/// Drain logging's recent-event ring into the auth/security pressure
/// counters (stored before returning) and collect the planner batch.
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
    // … existing drain loop, unchanged, with `planner_recent` /
    //   `planner_recent_count` now the parameters …
    // … existing OBSERVED_LOG_EVENTS / decay / store lines, unchanged …
    (auth_pressure, security_pressure)
}
```

    Only the three locals `recent`, `planner_recent` and `planner_recent_count` change ownership. In `tick()` the moved block is replaced by:

```rust
    let mut planner_recent = [logging::RecentEvent::empty(); PLANNER_RECENT_EVENT_MAX];
    let mut planner_recent_count = 0usize;
    let (mut auth_pressure, mut security_pressure) =
        ingest_recent_events(&mut planner_recent, &mut planner_recent_count);
```

    Also add at the top of `tick()`, right after the `interpreter_busy` early-return: `let Some(_running) = TickRunningGuard::try_take() else { return; };`.
  - (c) New entry point:

```rust
/// Nested-pump agent slice (2026-09-29, SVC / agent-control-plane-v02).
/// tick() is suspended while a script or foreground GUI owns core 0 — on a
/// kiosk-style clinical device that is the normal state — which disabled the
/// auth-failure → SSH-lockdown response for its whole duration.  This runs
/// only the lightweight part: log ingestion, pressure accounting and the
/// deterministic auth candidate (the same decision path consume_async_
/// remediation falls back to), through execute_planner_decision so every
/// autonomy/HITL rule AGENT adds there applies unchanged.  1 Hz like tick().
pub fn tick_pressure_only(now_ticks: u64) {
    if !FEATURE_AVAILABLE || !INITIALIZED.load(Ordering::Acquire) || !ENABLED.load(Ordering::Acquire) {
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
    let mut planner_recent = [logging::RecentEvent::empty(); PLANNER_RECENT_EVENT_MAX];
    let mut planner_recent_count = 0usize;
    let (auth_pressure, _security_pressure) = ingest_recent_events(&mut planner_recent, &mut planner_recent_count);
    if AUTO_REMEDIATION_ENABLED {
        let mode = AutonomyMode::from_raw(AUTONOMY_MODE.load(Ordering::Acquire));
        if let Some(decision) = auth_candidate(mode, auth_pressure) {
            PRESSURE_ONLY_ACTIONS.fetch_add(1, Ordering::AcqRel);
            execute_planner_decision(now_ticks, decision);
        }
    }
}

pub fn pressure_only_stats() -> (u64, u64) {
    (
        PRESSURE_ONLY_TICKS.load(Ordering::Acquire),
        PRESSURE_ONLY_ACTIONS.load(Ordering::Acquire),
    )
}
```

  - (d) `svc.rs`: add `static AGENT_STEP: AtomicBool = AtomicBool::new(false);`. In `run_listener_pass`, after the camstream block:

```rust
    if plan.agent_pressure {
        if let Some(_g) = StepGuard::try_take(&AGENT_STEP) {
            crate::kernel::agent_control::tick_pressure_only(now());
        }
    }
```

    Status line: `let (t, a) = crate::kernel::agent_control::pressure_only_stats(); out.push(format!("svc: agent pressure_only_ticks={} actions={}", t, a));`.
- [ ] **Step 3: Run the gates and QEMU regressions.** Run the three gates, with `--features medical-device,agent-control` covering the agent path. `make test-agent-workflows` and `make test-agent-llm-remediation` should PASS. The end-to-end check is liveness phase `[d]` (Task 18).
- [ ] **Step 4: Commit.**

```bash
git add src/kernel/agent_control.rs src/kernel/svc.rs
git commit -m "feat(agent): keep auth-pressure accounting and SSH lockdown alive during scripts and GUI

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 16: Measure per-task dispatch time on core 0 (CPU budget evidence)

**Files:** Modify `src/kernel/scheduler.rs` (imports at line 1; dispatch at 170), `src/kernel/svc.rs` (status line and reset), `tests/svc/svc_cli_driver.py`.

**Interfaces:** Produces `scheduler::{TASK_BUDGET_MS, overrun_stats() -> (u32, u64, usize), reset_overrun_stats()}`.

- [ ] **Step 1: Add the failing QEMU phase.** Append `"sched"` to `ORDER`: `"sched": [("send", b"svc status\n"), ("expect", rb"svc: sched overruns=\d+ worst_ms=\d+ worst_fn=0x[0-9a-f]+", 15)],`. Run `make test-svc-cli SVC_PHASES=sched`. Expected: FAIL.
- [ ] **Step 2: Implement.**
  - `scheduler.rs`: change the import to `use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};` and add:

```rust
/// Per-dispatch CPU budget on core 0 (2026-09-29, SVC / core-kernel-01, -17).
/// The cooperative table has no preemption; these counters make overruns
/// VISIBLE (svc status) and feed the bounded-latency ADR.  task_console_io
/// runs blocking CLI commands, so it is expected to dominate worst_fn — the
/// service pump runs nested inside those commands (svc.rs), which is why
/// listener latency no longer tracks this number.
pub const TASK_BUDGET_MS: u64 = 50;
static TASK_OVERRUNS: AtomicU32 = AtomicU32::new(0);
static WORST_TASK_TICKS: AtomicU64 = AtomicU64::new(0);
static WORST_TASK_FN: AtomicUsize = AtomicUsize::new(0);

fn note_task_duration(func: TaskFn, ticks: u64) {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    if ticks.saturating_mul(1000) / freq > TASK_BUDGET_MS {
        TASK_OVERRUNS.fetch_add(1, Ordering::Relaxed);
    }
    if ticks > WORST_TASK_TICKS.load(Ordering::Relaxed) {
        WORST_TASK_TICKS.store(ticks, Ordering::Relaxed);
        WORST_TASK_FN.store(func as usize, Ordering::Relaxed);
    }
}

/// (overruns, worst dispatch ticks, worst task fn address — map with
/// `rust-nm target/aarch64-unknown-none/<profile>/nexusai | grep -i <addr>`).
pub fn overrun_stats() -> (u32, u64, usize) {
    (
        TASK_OVERRUNS.load(Ordering::Relaxed),
        WORST_TASK_TICKS.load(Ordering::Relaxed),
        WORST_TASK_FN.load(Ordering::Relaxed),
    )
}

pub fn reset_overrun_stats() {
    TASK_OVERRUNS.store(0, Ordering::Relaxed);
    WORST_TASK_TICKS.store(0, Ordering::Relaxed);
    WORST_TASK_FN.store(0, Ordering::Relaxed);
}
```

    Replace `(task.func)(&mut context);` with:

```rust
                    let t0 = crate::arch::aarch64::counter_value();
                    (task.func)(&mut context);
                    if cpu_id == 0 {
                        note_task_duration(
                            task.func,
                            crate::arch::aarch64::counter_value().wrapping_sub(t0),
                        );
                    }
```

  - `svc.rs` status line:

```rust
    let (ov, worst, wfn) = crate::kernel::scheduler::overrun_stats();
    out.push(format!("svc: sched overruns={} worst_ms={} worst_fn=0x{:x}", ov, svc_policy::ticks_to_us(worst, f) / 1000, wfn));
```

    In `reset_stats()` add `crate::kernel::scheduler::reset_overrun_stats();`.
- [ ] **Step 3: Run the gates and QEMU checks.** Run the three gates. `make test-svc-cli` (all phases) should end with `test-svc-cli: PASS`.
- [ ] **Step 4: Commit.**

```bash
git add src/kernel/scheduler.rs src/kernel/svc.rs tests/svc/svc_cli_driver.py
git commit -m "feat(scheduler): measure per-task dispatch time and count budget overruns on core 0

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 17: GMAC perfect+broadcast filter, 256-entry RX ring, promiscuous escape hatch (board-verify)

**Files:**
- Modify: `src/drivers/net_gmac_rk3588.rs`:
  - filter constant block (110-113)
  - `RX_RING_SIZE` (141-143)
  - step 10 filter write (979)
  - new `FILTER_READY` static and `set_promiscuous` in the `target_os = "none"` module
- Modify: `src/kernel/cli.rs`: `handle_gmac_command` (25955-25963)
- Test: `tests/kernel_unit_tests.rs` (`mod net_gmac_rk3588_tests`, line 230)

**Interfaces:** Produces `net_gmac_rk3588::packet_filter_value(promiscuous: bool) -> u32` (pure, host-compiled) and `net_gmac_rk3588::set_promiscuous(on: bool) -> bool` (MMIO).

- [ ] **Step 1: Write the failing test.** Add inside `mod net_gmac_rk3588_tests`:

```rust
    #[test]
    fn packet_filter_matches_mainline_dwmac4_set_filter() {
        // dwmac4.h: GMAC_PACKET_FILTER_HPF BIT(10), _RA BIT(31), _PR BIT(0),
        // _PM BIT(4); dwmac4_core.c dwmac4_set_filter programs HPF alone for
        // an interface with no mc/uc lists and neither PROMISC nor ALLMULTI.
        assert_eq!(gmac::packet_filter_value(false), 1 << 10);
        assert_eq!(gmac::packet_filter_value(true), 1 << 31);
        let normal = gmac::packet_filter_value(false);
        assert_eq!(normal & ((1 << 0) | (1 << 4) | (1 << 5)), 0, "no PR/PM, broadcast not disabled (DBF)");
    }

    #[test]
    fn rx_ring_has_burst_headroom() {
        assert!(gmac::RX_RING_SIZE >= 256);
        assert!(gmac::RX_RING_SIZE <= 1024, "DMA_CH0_RXDESC_RING_LENGTH is 10 bits (entries - 1)");
    }
```

  Run `cargo test … net_gmac_rk3588_tests`. Expected: `cannot find function packet_filter_value`.
- [ ] **Step 2: Implement.**
  - Replace the RA comment/constant block with:

```rust
// MAC_PACKET_FILTER (dwmac4.h `GMAC_PACKET_FILTER_*`; mainline
// drivers/net/ethernet/stmicro/stmmac/dwmac4.h, dwmac4_core.c
// dwmac4_set_filter).  board-verify.
//
// 2026-09-29 (SVC / networking-16): the driver ran in RA (receive-all) mode,
// so every unicast frame on a busy VLAN landed in a polled 64-slot ring that
// is only drained 20×/s.  Normal operation now mirrors mainline for an
// interface with no multicast list: HPF with HUC/HMC clear = perfect filter
// on MAC_Address0 (programmed in probe step 6) + broadcast (DBF clear), so
// ARP and DHCP still arrive.  `gmac filter promisc` restores RA at runtime.
const GMAC_PACKET_FILTER_HPF: u32 = 1 << 10;
const GMAC_PACKET_FILTER_RA: u32 = 1 << 31;

/// MAC_PACKET_FILTER value: `false` = perfect(MAC0)+broadcast, `true` = RA.
pub const fn packet_filter_value(promiscuous: bool) -> u32 {
    if promiscuous {
        GMAC_PACKET_FILTER_RA
    } else {
        GMAC_PACKET_FILTER_HPF
    }
}
```

  - `pub const RX_RING_SIZE: usize = 256;` with the comment: "256 (was 64, 2026-09-29): 12.8 ms of line-rate 64-byte frames at 100 Mb/s between 20 Hz polls instead of 3.2 ms; stmmac's DMA_DEFAULT_RX_SIZE is 512. RX_BUFS grows 128 → 512 KiB of BSS. board-verify."
  - Step 10: `w32(base, MAC_PACKET_FILTER, packet_filter_value(false));`. Update the step-10 comment accordingly.
  - In the `target_os = "none"` module:

```rust
    static FILTER_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

    /// Runtime escape hatch (`gmac filter promisc|perfect`).  False before
    /// probe finished (no MMIO touch on an unprobed controller).
    pub fn set_promiscuous(on: bool) -> bool {
        if !FILTER_READY.load(core::sync::atomic::Ordering::Acquire) {
            return false;
        }
        w32(GMAC1_BASE, MAC_PACKET_FILTER, super::packet_filter_value(on));
        true
    }
```

    Set `FILTER_READY.store(true, core::sync::atomic::Ordering::Release)` right after the step-10 writes. `packet_filter_value` sits at file top level, and the MMIO module starts at line 392 (`#[cfg(target_os = "none")]`). Reach it with `super::packet_filter_value` if that module is a nested `mod`. If the file uses an item-level `#[cfg]` block instead, call it unqualified. Check which one line 392 opens before writing the call. The CLI branch below is cfg-gated to RK3588 builds, so no stub is needed elsewhere.
  - `cli.rs`: guard the new branch with the same cfg the driver uses in `handle_net_command`, `#[cfg(all(feature = "soc-rk3588", feature = "net-gmac-rk3588"))]`:

```rust
    #[cfg(all(feature = "soc-rk3588", feature = "net-gmac-rk3588"))]
    {
        let (sub, arg) = split_once_space(subcmd);
        if sub == b"filter" {
            let promisc = match trim_spaces(arg) {
                b"promisc" => true,
                b"perfect" => false,
                _ => {
                    uart.write_line("gmac: usage gmac filter promisc|perfect");
                    return;
                }
            };
            if drivers::net_gmac_rk3588::set_promiscuous(promisc) {
                uart.write_line(if promisc { "gmac: filter receive-all (RA)" } else { "gmac: filter perfect+broadcast" });
            } else {
                uart.write_line("gmac: controller not probed");
            }
            return;
        }
    }
```

    Update the usage string to `gmac [diag|filter promisc|perfect]`.
- [ ] **Step 3: Test.** `cargo test … net_gmac_rk3588_tests` should pass. Run the three gates plus `cargo check --target aarch64-unknown-none --features board-orangepi-5b`. QEMU does not exercise GMAC; verification is board batch B6.
- [ ] **Step 4: Commit.**

```bash
git add src/drivers/net_gmac_rk3588.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "fix(gmac): perfect+broadcast RX filter and 256-entry ring with runtime RA escape hatch

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 18: `make test-svc-liveness`. Listeners, SSH and lockdown stay alive during scripts and GUI

**Files:**
- Modify: `tools/medical_test_env/clients.py`:
  - imports (33-38)
  - new suites `suite_ssh_banner`, `suite_ssh_preauth`
  - `main` (461-515)
- Modify: `tools/medical_test_env/run_e2e.sh` (build step, ports, QEMU launch, step 5, cleanup)
- Modify: `Makefile` (target after `test-medical-e2e`, line 3759)

**Interfaces:** Adds `clients.py --suites <csv>`, `--ssh-banner-port N`, `--ssh-preauth-port N`, and `run_e2e.sh` `E2E_LIVENESS=1`.

- [ ] **Step 1: Write the failing test.** Add the target:

```make
.PHONY: test-svc-liveness
test-svc-liveness:
	# SVC workstream: SSH banner, DICOM C-ECHO and FHIR must keep working while
	# a Python busy loop, a GUI session and an SSH-launched script own core 0;
	# an idle pre-auth SSH connection is closed at 30 s; the agent's SSH
	# lockdown fires during a script.  Reuses the medical mTLS environment.
	@E2E_LIVENESS=1 bash tools/medical_test_env/run_e2e.sh
```

  Run `make test-svc-liveness`. Expected: it behaves exactly like `test-medical-e2e`, because `E2E_LIVENESS` is not yet read. It must not report the liveness phases. Confirm the log lacks `run_e2e: liveness`.
- [ ] **Step 2: Update clients.py.**
  - Add `import time`.
  - Add the suites:

```python
def suite_ssh_banner(host: str, port: int) -> Suite:
    suite = Suite("SSH banner")
    print(f"== SSH identification suite (port {port}) ==")
    data = b""
    try:
        with socket.create_connection((host, port), timeout=5) as sock:
            sock.settimeout(5)
            while b"\n" not in data and len(data) < 256:
                chunk = sock.recv(256)
                if not chunk:
                    break
                data += chunk
    except OSError as exc:
        data = repr(exc).encode()
    suite.check("server sends SSH-2.0 identification within 5 s", data.startswith(b"SSH-2.0-"), repr(data[:64]))
    return suite


def suite_ssh_preauth(host: str, port: int) -> Suite:
    """A silent client must be disconnected by the 30 s pre-auth deadline."""
    suite = Suite("SSH pre-auth deadline")
    print(f"== SSH pre-auth deadline suite (port {port}) ==")
    start = time.monotonic()
    closed_after = None
    try:
        with socket.create_connection((host, port), timeout=5) as sock:
            sock.settimeout(50)
            banner = sock.recv(256)
            suite.check("banner received", banner.startswith(b"SSH-2.0-"), repr(banner[:64]))
            try:
                while True:
                    if not sock.recv(256):
                        closed_after = time.monotonic() - start
                        break
            except socket.timeout:
                pass
            except OSError:
                closed_after = time.monotonic() - start
    except OSError as exc:
        suite.check("connect", False, str(exc))
        return suite
    suite.check("silent pre-auth connection closed within 25-45 s",
                closed_after is not None and 25 <= closed_after <= 45, f"closed_after={closed_after}")
    return suite
```

  - In `main`: add arguments `--suites` (default `"fhir,mllp,dicom,ieee11073"`), `--ssh-banner-port` (int, default 0) and `--ssh-preauth-port` (int, default 0). Replace the fixed `suites = [...]` with:

```python
    builders = {
        "fhir": lambda: suite_fhir(args.host, args.fhir_port, client_cert, client_key),
        "mllp": lambda: suite_mllp(args.host, args.mllp_port, client_cert, client_key),
        "dicom": lambda: suite_dicom(args.host, args.dicom_port, client_cert, client_key),
        "ieee11073": lambda: suite_ieee11073(args.host, args.phd_port, client_cert, client_key),
    }
    selected = [s.strip() for s in args.suites.split(",") if s.strip()]
    unknown = [s for s in selected if s not in builders]
    if unknown:
        print(f"clients: error: unknown suite(s) {unknown}; known: {sorted(builders)}")
        return 2
    suites = [builders[name]() for name in selected]
    if args.ssh_banner_port:
        suites.append(suite_ssh_banner(args.host, args.ssh_banner_port))
    if args.ssh_preauth_port:
        suites.append(suite_ssh_preauth(args.host, args.ssh_preauth_port))
```

    Change the summary lines to `print(f"clients: {failed}/{len(suites)} suites FAILED")` and `print(f"clients: all {len(suites)} suites PASS")`. Default arguments reproduce today's behaviour, so `make test-medical-e2e` output keeps `all 4 suites PASS`.
- [ ] **Step 3: Update run_e2e.sh.** All additions sit behind `E2E_LIVENESS`; default behaviour is byte-for-byte unchanged.
  - Build:

```bash
FEATURES="medical-device"
if [ "${E2E_LIVENESS:-0}" = "1" ]; then FEATURES="medical-device,agent-control"; fi
```

    Use `NPU_FEATURE="$FEATURES"` in the `make build` line.
  - Ports: `SSH_PORT=""; if [ "${E2E_LIVENESS:-0}" = "1" ]; then SSH_PORT="$(pick_port 2222)"; fi`.
  - Serial: when liveness is on, replace `-serial "file:$SERIAL_LOG"` with a FIFO pair:

```bash
SERIAL_ARG="file:$SERIAL_LOG"
HOSTFWD="hostfwd=tcp::$FHIR_PORT-:8443,hostfwd=tcp::$MLLP_PORT-:2575,hostfwd=tcp::$DICOM_PORT-:11112,hostfwd=tcp::$PHD_PORT-:11073"
CAT_PID=""
if [ "${E2E_LIVENESS:-0}" = "1" ]; then
    FIFO="$STATE_DIR/serial-fifo"
    rm -f "$FIFO.in" "$FIFO.out"
    mkfifo "$FIFO.in" "$FIFO.out"
    cat "$FIFO.out" > "$SERIAL_LOG" &
    CAT_PID=$!
    SERIAL_ARG="pipe:$FIFO"
    HOSTFWD="$HOSTFWD,hostfwd=tcp::$SSH_PORT-:22"
fi
```

    Use `-netdev "user,id=net0,$HOSTFWD"` and `-serial "$SERIAL_ARG"`. After `QEMU_PID=$!`, add `if [ -n "$CAT_PID" ]; then exec 7>"$FIFO.in"; fi`. In `cleanup()`, add `if [ -n "$CAT_PID" ]; then exec 7>&- 2>/dev/null || true; kill "$CAT_PID" >/dev/null 2>&1 || true; fi`.
  - Helpers and phases, placed before step 5:

```bash
guest() { printf '%b' "$1" >&7; }
mark() { wc -c < "$SERIAL_LOG" | tr -d ' '; }
wait_serial() {  # $1 ERE, $2 timeout s, $3 byte offset
    local waited=0
    while [ "$waited" -lt "$2" ]; do
        if tail -c +"$(($3 + 1))" "$SERIAL_LOG" | grep -Eq "$1"; then return 0; fi
        sleep 1; waited=$((waited + 1))
    done
    echo "run_e2e: liveness: timed out waiting for /$1/" >&2
    return 1
}
run_clients() {  # $1 suites csv, $2 extra args
    "$PYTHON" tools/medical_test_env/clients.py --fhir-port "$FHIR_PORT" --mllp-port "$MLLP_PORT" \
        --dicom-port "$DICOM_PORT" --phd-port "$PHD_PORT" --state-dir "$STATE_DIR" \
        --suites "$1" $2 2>&1 | tee -a "$LOG_DIR/clients.log"
    return "${PIPESTATUS[0]}"
}
liveness() {
    local m
    [ -f "$STATE_DIR/liveness_ok_key" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE_DIR/liveness_ok_key"
    [ -f "$STATE_DIR/liveness_bad_key" ] || ssh-keygen -q -t ed25519 -N '' -f "$STATE_DIR/liveness_bad_key"
    local ok_hex
    ok_hex=$("$PYTHON" -c "import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())" "$STATE_DIR/liveness_ok_key.pub")
    m=$(mark); guest 'sshd status\n'; wait_serial 'listening=yes' 20 "$m" || return 1
    guest "ssh auth add $ok_hex\n"; sleep 2
    guest 'write /spin.py while True:\\n    pass\\n\n'; sleep 2
    guest 'write /spin20.py import time\\nt = time.ticks_ms()\\nwhile time.ticks_diff(time.ticks_ms(), t) < 20000:\\n    pass\\n\n'; sleep 2
    echo "run_e2e: liveness [a] baseline + SSH pre-auth deadline"
    run_clients dicom,fhir "--ssh-banner-port $SSH_PORT --ssh-preauth-port $SSH_PORT" || return 1
    echo "run_e2e: liveness [b] python busy loop"
    m=$(mark); guest 'python run /spin.py\n'; sleep 3
    run_clients dicom,fhir "--ssh-banner-port $SSH_PORT" || return 1
    guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 20 "$m" || return 1
    echo "run_e2e: liveness [c] GUI session"
    m=$(mark); guest 'gui widgets\n'; wait_serial 'GUI_WIDGET_STAGE run-begin' 300 "$m" || return 1; sleep 3
    run_clients dicom,fhir "--ssh-banner-port $SSH_PORT" || return 1
    guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 60 "$m" || return 1
    echo "run_e2e: liveness [e] SSH-launched script (sshd re-entrancy guard)"
    ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
        -o ConnectTimeout=10 -i "$STATE_DIR/liveness_ok_key" -p "$SSH_PORT" root@127.0.0.1 'python run /spin20.py' \
        > "$LOG_DIR/ssh-exec.log" 2>&1 &
    local ssh_pid=$!
    sleep 6
    run_clients dicom,fhir "" || return 1
    wait "$ssh_pid" || { echo "run_e2e: liveness: SSH exec failed (see $LOG_DIR/ssh-exec.log)" >&2; return 1; }
    m=$(mark); guest 'svc status\n'; wait_serial 'svc: sshd reentry_skips=[1-9]' 20 "$m" || return 1
    echo "run_e2e: liveness [d] agent SSH lockdown during a script"
    guest 'agent enable\n'; sleep 1; guest 'agent autonomy staged\n'; sleep 2
    m=$(mark); guest 'python run /spin.py\n'; sleep 3
    for _ in 1 2 3 4; do
        ssh -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
            -o ConnectTimeout=5 -i "$STATE_DIR/liveness_bad_key" -p "$SSH_PORT" probe@127.0.0.1 true >/dev/null 2>&1 || true
    done
    sleep 4
    guest '\003'; wait_serial 'python: interrupted \(Ctrl-C\)' 20 "$m" || return 1
    m=$(mark); guest 'svc status\n'; wait_serial 'svc: agent pressure_only_ticks=[1-9][0-9]* actions=[1-9]' 20 "$m" || return 1
    m=$(mark); guest 'agent status\n'; wait_serial 'ssh_lockdown=1' 20 "$m" || return 1
    m=$(mark); guest 'svc status\n'; wait_serial 'svc: sched overruns=' 20 "$m" || return 1
    tail -c +"$((m + 1))" "$SERIAL_LOG" | grep -E '^svc: ' > "$LOG_DIR/svc-status.txt" || true
    return 0
}
```

  - Step 5: wrap the existing client call:

```bash
if [ "${E2E_LIVENESS:-0}" = "1" ]; then
    set +e; liveness; CLIENT_RC=$?; set -e
else
    <existing clients.py invocation and CLIENT_RC capture, unchanged>
fi
```

  Phase `[d]` runs last because the auth failures from slirp source `10.0.2.2` trip the per-IP throttle and the lockdown, and those block port 22 for later checks.
- [ ] **Step 4: Run it.** `make test-svc-liveness` should end with `run_e2e: PASS`, and `.state/medical_test_env/logs/svc-status.txt` should contain the `svc:` lines. Regression: `make test-medical-e2e` should still end with `run_e2e: PASS` and `clients: all 4 suites PASS`.
- [ ] **Step 5: Commit.**

```bash
git add tools/medical_test_env/clients.py tools/medical_test_env/run_e2e.sh Makefile
git commit -m "test(svc): liveness e2e - SSH, C-ECHO and FHIR during scripts, GUI and SSH-launched runs

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 19: ADR with measured worst-case service latency; truthful operator and compliance docs

**Files:**
- Create: `docs/architecture/service-loop-bounded-latency.md`
- Modify:
  - `HANDBOOK.md`: §4 "Python REPL" (334-358), "Autonomous operation (board)" item 2 (602-607), §7.3 (976-986), new §7.6 after §7.5 (1010-1017)
  - `docs/compliance/THREAT_MODEL.md:198`
  - `docs/compliance/UCF_CONTROLS.yaml`: AC-005 `current_state` (431-434), SBX-001 `current_state` (1016-1019)
  - `docs/python_api/gui.md`: the `App.run` entry

**Interfaces:** Consumes C-UCFCHECK.

- [ ] **Step 1: Collect the measurement.** Run `make test-svc-liveness`. Copy `.state/medical_test_env/logs/svc-status.txt` verbatim; it is the QEMU evidence block below.
- [ ] **Step 2: Write the ADR** `docs/architecture/service-loop-bounded-latency.md`:

```markdown
# ADR: Bounded-latency service model (cooperative + nested service pump)

**Status:** Accepted (2026-09-29) · **Workstream:** SVC · **Findings:** core-kernel-01/02/08/17/v02,
networking-02/16/17/24, python-runtime-gui-02/03, reliability-resilience-05/06/09/13/v04,
agent-control-plane-08/v02 (docs/OS_GAP_REVIEW_2026-09-29.md)

## Context
Core 0 runs a cooperative run-to-completion scheduler (scheduler.rs). CLI commands — `python run`,
`gui widgets`, `llm infer` — execute inside `task_console_io` and block the main loop for their whole
duration; `task_service_io` additionally returned early whenever Python ran or a GUI was focused. SSH and
the four medical listeners therefore went dark in the device's normal operating state.

## Decision
Keep the cooperative scheduler (preemption / IRQ-driven I/O is KERNEL Tier 3) and make latency bounded by
construction: every context that can hold core 0 for more than a few milliseconds calls
`svc::service_pump(origin)`:

| Origin | Caller | Plan (svc_policy::plan_for) |
|---|---|---|
| MainLoop | task_service_io, 20 Hz | net, DHCP (full), sshd Full, gRPC/HTTPS/MLLP/DICOM/11073, camstream |
| PythonVmHook | MICROPY_VM_HOOK every 256 branches, 2 ms gate; input() wait | net, DHCP renew-only, sshd TransportOnly, listeners, agent pressure; 10 ms rate |
| InferenceCallback | llm_engine per-layer callback | as PythonVmHook minus agent pressure |
| GuiEventLoop | Python idle wait, WM and agent_ui loops | as PythonVmHook |
| ClientWait | svc::wait_until and all former `net::poll()` client loops | net every call; listeners at 10 ms |

Invariants: core 0 only; per-step StepGuard; nested steps never call Python exec, CLI dispatch, the LLM
ENGINE or draw (debug-asserted); net::poll is the single NIC RX drainer; UDP clients use the mailbox.

Script bound: Ctrl-C → KeyboardInterrupt; second Ctrl-C → uncatchable abort; per-exec wall-clock budget
(agent-generated non-GUI scripts 30 s by default) → KeyboardInterrupt, re-raised every 250 ms,
uncatchable abort 2 s later; native recursion capped at 1 MiB (MICROPY_STACK_CHECK).

TCP/SSH bounds: SYN-RCVD lifetime 7 s with oldest-first eviction; SSH pre-auth 30 s, idle 15 min,
absolute 12 h (AC-005 ceilings, runtime-shortenable only).

## Worst-case service latency
Definition: `svc: listener_gap_max_ms` — the largest gap between two consecutive listener passes since
`svc reset`. Bound by design: max(10 ms nested period, longest single pump pass, longest non-pumping
stretch listed below).

### QEMU measurement (make test-svc-liveness, TCG, cortex-a72)
    <paste .state/medical_test_env/logs/svc-status.txt here, verbatim>

### Orange Pi 5B measurement (board batch B1-B12)
Appended from the board session log (see docs/superpowers/plans/2026-09-29-gap-service-loop.md).

## Known non-pumping stretches (residual risk)
- DHCP expiry re-acquire (MainLoop only): ≤ 3 × EXPIRY_REACQUIRE_LOOPS raw polls (NET to make non-blocking).
- NPU warmup / model load / filesystem bulk I/O paths have no pump call.
- A single listener pass that performs a TLS 1.3 handshake runs the X25519/Ed25519 math inline.
- Off-core clients (core-3 agent worker) depend on core 0 pumping; they stall when core 0 is in one of the
  stretches above.

## Consequences
Listener availability no longer depends on foreground activity; `svc nested off` restores the old
behaviour for A/B comparison. The cooperative model stays; KERNEL owns the preemptive/IRQ successor.
```

  Replace the `<paste …>` line with the actual file contents from Step 1, indented four spaces.
- [ ] **Step 3: Update HANDBOOK.**
  - Python REPL section: add "Ctrl-C interrupts a running script (`KeyboardInterrupt`); a second Ctrl-C aborts it. `svc budget agent <ms>` sets the wall-clock budget for agent-generated scripts (default 30 000 ms, `0` = off); `svc budget next <ms>` bounds the next run."
  - Autonomous operation item 2: append "While a script, GUI app or local inference owns core 0 the full tick pauses; log ingestion, auth-pressure accounting and the SSH-lockdown response keep running from the service pump (`svc status` → `agent pressure_only_ticks`)."
  - §7.3: add "Sessions are closed after 30 s without authentication, 15 min without client traffic, or 12 h after authentication (`sshd timeouts`, shortenable only). While a foreground script/GUI/inference runs, SSH stays connected and authenticates, but commands wait until it finishes (a one-line notice is shown)."
  - New section:

```markdown
### 7.6 Service availability while scripts, GUI apps and inference run

Network listeners (SSH, HTTPS/FHIR, gRPC, MLLP, DICOM, IEEE 11073) are serviced by the service pump
from the main loop, the MicroPython VM hook, GUI event loops, the local-LLM decode callback and every
network client wait. `svc status` shows per-origin pump counts and `listener_gap_max_ms`, the worst gap
between listener passes; see docs/architecture/service-loop-bounded-latency.md for the model and the
measured bound. `svc nested off` disables nested servicing (diagnostic only). Half-open TCP connections
expire after 7 s (`svc selftest syn` verifies this).
```

- [ ] **Step 4: Update the threat model and UCF.**
  - `THREAT_MODEL.md:198`: replace `bounded plugin runtime (planned); watchdog` with `bounded plugin runtime: VM-hook wall-clock budget + Ctrl-C/abort (src/kernel/svc.rs, svc_policy.rs); listeners serviced during scripts (docs/architecture/service-loop-bounded-latency.md); watchdog (planned — FAULT workstream)`.
  - UCF AC-005 `current_state`:
    - append to `notes`: ` SSH sessions (src/kernel/sshd.rs) enforce pre-auth 30 s / idle 15 min / absolute 12 h via src/kernel/session_deadline.rs (host-tested), audited as SessionExpired.`
    - add `"src/kernel/sshd.rs", "src/kernel/session_deadline.rs"` to `references`.
    - Do not change `status`; TRUTH owns status.
  - UCF SBX-001 `current_state`:
    - append to `notes`: ` Scripts are bounded: Ctrl-C/KeyboardInterrupt, per-exec wall-clock budget (agent-generated default 30 s) with uncatchable abort escalation, native-recursion cap (src/kernel/svc.rs, src/kernel/svc_policy.rs, micropython_port/mpconfigport.h).`
    - add `"src/kernel/svc.rs", "src/kernel/svc_policy.rs"` to `references`.
  - Run `python3 tools/compliance/ucf_export.py --emit` and then `python3 tools/compliance/ucf_export.py --check`. Expected: exit 0. Stage the regenerated `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/ISO27001_SOA.md`, `docs/compliance/IEC62304_TRACEABILITY.csv` and `docs/compliance/RISK_TREATMENT_PLAN.md`. Stage only files whose diff comes from this edit; run `git diff --stat` first.
- [ ] **Step 5: Update gui.md.** In the `App.run` entry of `docs/python_api/gui.md`, add: "Ctrl-C on the serial console stops the loop cleanly (`KeyboardInterrupt` ends `run()` after `_finish_loop()`)."
- [ ] **Step 6: Commit.**

```bash
git add docs/architecture/service-loop-bounded-latency.md HANDBOOK.md docs/compliance/THREAT_MODEL.md docs/compliance/UCF_CONTROLS.yaml docs/python_api/gui.md COMPLIANCE_*_CONTROLS.md docs/compliance/ISO27001_SOA.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md
git commit -m "docs(svc): bounded-latency ADR with measured service gap; truthful handbook and controls

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Board verification batch

One flash covers everything, after Tasks 1-17 are merged.

- **Image:** `make flash-orangepi-5b-llm-kernel FLASH_DISK=/dev/diskN`. This is kernel only, keeps the model blob, and uses the default `LLM_BOARD_FEATURE` (single_core, board-local-llm, agent-control).
- **Console:** `picocom -b 1500000 --flow n --databits 8 --parity n --stopbits 1 /dev/cu.usbserial-0001`. Run `lsof` on the port first.
- **Host:** on the same LAN. `BOARD` is the IP shown by `net status`.
- **Capture:** after every block, save the `svc status` output to the session log. It is appended to the ADR's board section.

| # | Console / host action | Expected | Failure means |
|---|---|---|---|
| B1 | `svc status`, `sshd status`. Host: `ping -c 5 $BOARD`, `nc -z -w 3 $BOARD 8443`, `nc -w 3 $BOARD 22 </dev/null \| head -c 8` | `nested=on`. Ping 0 % loss. nc exits 0. `SSH-2.0-` (only when `listening=yes`; otherwise record "sshd not listening in this image" and skip the SSH columns below). | Pump or boot regression. Stop the batch and collect `svc status` + `gmac diag`. |
| B2 | `write /spin.py while True:\n    pass\n`, `python run /spin.py`. Host repeats the B1 checks. Then Ctrl-C in picocom. | Host checks pass while it spins. `python: interrupted (Ctrl-C)`. | Nested pump not running on silicon (check `svc: origin=py-hook runs`). |
| B3 | `gui widgets` on HDMI. Host repeats B1. Move the USB mouse and hover buttons. Ctrl-C in picocom. | Host checks pass. Hover stays smooth (subjective; compare against pre-flash feel). GUI exits and `python: interrupted (Ctrl-C)` appears. | Frame-time cost of the hook. Retry with `svc period 50` and record. |
| B4 | `svc reset`; `llm infer "Write two sentences about the sea."` while the host runs `ping -i 0.2 -c 100 $BOARD`. Then `svc status`. Record `llm: ms_per_tok=`. Then `svc nested off`, `svc reset`, repeat, record. Then `svc nested on`. | With nested on: ping loss ≤ 2 %, `origin=llm runs>0`, `listener_gap_max_ms` < 100. With nested off: gap ≈ inference duration. ms_per_tok difference < 3 %. | Decode overhead too high → raise `svc period` and record the value for an owner decision. |
| B5 | `sshd timeouts`. Host: `nc $BOARD 22` and stay silent. | Closed after ~30 s. `svc: ssh timeouts preauth=1`. | Deadline clock or accept-path timestamps wrong. |
| B6 | `gmac diag` (note `rx_frames`/`rx_dropped`). Host `ping -c 20 $BOARD`. `gmac filter promisc`, ping, `gmac filter perfect`, ping. | Ping works in both modes. `rx_dropped` does not grow under perfect mode. | If ping dies in perfect mode: MAC0 mismatch. Leave `promisc`, record the `gmac diag` MAC and the host `arp -a` entry, and flag the filter change for revert. |
| B7 | `svc selftest syn 8443` | `svc selftest syn: PASS evicted=1 expired=4 synack_retx=8 bad_ack=1` | SYN timer/eviction issue on silicon. |
| B8 | `svc budget next 2000`, `python run /spin.py`. Swallow script from phase `abort` with `svc budget next 1000`. Deep-repr script from phase `recursion`. Then `python -c "print(6*7)"`. `gui widgets` again, then Ctrl-C. | Budget message. `python: aborted (budget 1000 ms; interrupt was not honoured)`. `maximum recursion depth exceeded`. `42`. GUI runs with no spurious `RecursionError`. | Abort hygiene incomplete (heap/NLR). Capture the fault dump. The STACK_CHECK revert path is one define. |
| B9 | `svc dhcp renew`, then `svc status` after 5 s | `svc: dhcp renew_ok=1` | Mailbox not receiving ACKs on GMAC (filter or port 68). |
| B10 | `time sync` | `time: synced` (fixed NTP port-123 filter). | NET gateway dependency (NET workstream). Record. |
| B11 | `svc status` | `svc: sched overruns=… worst_fn=0x…`. Map the address: `rust-nm target/aarch64-unknown-none/release/nexusai \| grep -i <addr>`. | Informational. Record for the ADR. |
| B12 | Save all `svc status` blocks | They go into the ADR "Orange Pi 5B measurement" section (commit `docs(svc): board measurement`). | n/a |

## Handoffs and out of scope

- **FAULT:** add `supervisor::heartbeat(ServiceId::<net-listeners id FAULT defines>, now)` at the end of `svc::run_listener_pass`, so listener liveness is supervised. Place the watchdog kick at the same point or in `vm_hook`, not in `task_service_io` alone. After T10, revisit `HEARTBEAT_STALL_SECS[LlmRuntime] = 120` (`supervisor.rs:78`). Keep `task_supervisor`'s gate decision (FAULT scope).
- **AUDIT:** the audit and log flush stays in `task_service_io` (MainLoop only, gated on console idleness), so durable audit still pauses during scripts. Consider adding a flush step to the nested plan in `svc_policy::plan_for`. `mgmt_api` routes, once registered, run inside nested pumps and must not touch `llm_engine::ENGINE` or Python; the debug assertion catches violations.
- **NET:** make the DHCP expiry re-acquire non-blocking; it now runs only from the MainLoop pump (`EXPIRY_REACQUIRE_LOOPS`). `handle_ipv4` gained the mailbox offer before `dispatch_udp`; keep it when adding netmask or subnet-broadcast acceptance. The mailbox is available for any new UDP client (ARP needs none).
- **TIME:** `dns::poll_udp_response` now takes `expected_src_port` and `timeout_ms`. NTP must arm the mailbox before sending (done in T8). Any NTP rewrite keeps these semantics and uses `svc::wait_until` for waits.
- **NETSTK:** SYN cookies; configurable per-listener capacity (each `TcpConn` carries a 512 KiB RX ring); TCP keepalive; delivery of reassembled (fragmented) UDP to the mailbox.
- **KERNEL:** the preemptive or IRQ-driven successor to this ADR; a guarded dedicated interpreter stack; per-CPU state or an IrqSpinlock for `net`'s client pool (off-core clients still read `client_drain` while core 0 writes); heap admission tokens for services (remainder of core-kernel-17).
- **AGENT:** sandbox default-on, allocator-enforced memory cap, and tools under the sandbox root (remainder of agent-control-plane-08 and core-kernel-08). HITL rules in `execute_planner_decision` automatically cover `tick_pressure_only`.
- **PYGUI:** implement `time.sleep`/`utime.sleep_ms` on top of `svc::wait_until`; they are absent today. Add an equivalent step budget for the fallback interpreter (`--no-default-features`).
- **MED:** `run_e2e.sh` gained an opt-in `E2E_LIVENESS` mode and `clients.py --suites`. Keep both when extending the medical e2e.
- **TRUTH:** AC-005 and SBX-001 `status` values; the THREAT_MODEL C.4 / RM-001 row.
- **CI:** add `make test-svc-cli` and `make test-svc-liveness` to the Linux QEMU job. The host tests run automatically in `kernel_unit_tests`.
- **SOAK:** a multi-hour run of `gui widgets` plus a medical-traffic generator with `svc status` sampling.
- **COMPLY:** turn the ADR's measured `listener_gap_max_ms` into an SLO / requirement (MLLP/DICOM ACK budget) and a 14971 availability-hazard mitigation entry.
- **Deferred inside SVC:** pumping from NPU warmup, model load and bulk filesystem copies (listed as residual in the ADR); Ctrl-C from an SSH session for SSH-launched scripts (that sshd is guarded out while its own command runs).

## Open decisions for the owner

1. **Default budget for agent-generated non-GUI scripts.** Recommendation: 30 s (`svc budget agent`, 0 = off). Generated one-shot scripts finish in well under 10 s on the board, and GUI or stdin scripts are exempt.
2. **SSH deadlines.** Recommendation: pre-auth 30 s, idle 15 min, absolute 12 h, matching UCF AC-005, runtime-shortenable only and not persisted. OpenSSH's 120 s LoginGraceTime is looser than the review asks.
3. **Nested pump default.** Recommendation: on, with `svc nested off` as the diagnostic escape hatch. Board check B4 quantifies the decode cost before this is locked in.
4. **GMAC filter default.** Recommendation: perfect+broadcast (mainline behaviour), with `gmac filter promisc` as the fallback. Revert the default only if B6 fails.
5. **SSH commands during a foreground script.** Recommendation: defer `exec` and hold interactive input, with a notice. The alternative is to reject with an error; deferring preserves automation (`ssh host cmd` completes when the script ends).
6. **Execution model.** Recommendation: accept the cooperative-plus-nested-pump ADR now for the 5B release, and schedule the preemptive/IRQ model under KERNEL Tier 3 rather than blocking Tier-1 availability on it.
