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
| MainLoop | task_service_io, 20 Hz | net, netcfg (link + DHCP full) + SNTP (time_service), sshd Full, gRPC/HTTPS/MLLP/DICOM/11073, camstream |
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

### QEMU measurement (make test-svc-liveness, TCG, `-cpu max`, 2026-09-30)
    svc: nested=on period_ms=10 depth=0 offcore_skips=0
    svc: origin=main runs=957 max_us=20004191 mean_us=21212
    svc: origin=py-hook runs=3123 max_us=2197 mean_us=27
    svc: origin=llm runs=0 max_us=0 mean_us=0
    svc: origin=gui runs=208 max_us=2036 mean_us=89
    svc: origin=client-wait runs=93029 max_us=300 mean_us=0
    svc: listener_gap_max_ms=678
    svc: net reentry_skips=0 udp_mailbox_dropped=0
    svc: sshd reentry_skips=1923 deferred_execs=0
    svc: ssh timeouts preauth=1 idle=0 absolute=0
    svc: sched overruns=3 worst_ms=20004 worst_fn=0x40259090
    svc: agent pressure_only_ticks=37 actions=0 auth_pressure=0 auth_signals=0 log_reentrant_drops=0
    svc: dhcp renew_ok=0 renew_fail=0
    svc: script active=false interrupts=3 aborts=0 stack_skips=0 pushback=0
    svc: agent script budget_ms=30000
    svc: tcp syn_rcvd_evicted=0 expired=0 synack_retx=0 bad_ack=0

Reading: during a Python busy loop, a `gui widgets` session and an SSH-launched script the listeners
were serviced by the VM hook (`py-hook runs`) and GUI loops (`gui runs`); the largest gap between
listener passes was the `listener_gap_max_ms` above (TCG — a TLS 1.3 handshake inside one pass costs
hundreds of ms under emulation). `sched worst_ms` is the blocking `task_console_io` command itself
(the foreground script), which no longer bounds listener latency.

### Orange Pi 5B measurement (board batch B1-B12)
Appended from the board session log (see docs/superpowers/plans/2026-09-29-gap-service-loop.md).

## Known non-pumping stretches (residual risk)
- DHCP selecting / expiry re-acquire / link-up reverify (MainLoop only): blocking raw-ring exchanges
  bounded by SELECTING_TIMEOUT_LOOPS / RENEW_TIMEOUT_LOOPS (NET to make non-blocking). Periodic
  renewal is non-blocking (UDP mailbox).
- NPU warmup / model load / filesystem bulk I/O paths have no pump call.
- A single listener pass that performs a TLS 1.3 handshake runs the X25519/Ed25519 math inline.
- Off-core clients (core-3 agent worker) depend on core 0 pumping; they stall when core 0 is in one of the
  stretches above.

## Integration with other workstreams
- FAULT: every listener pass issues `supervisor::heartbeat(ServiceIo)`; nested origins report
  `fault::note_checkpoint` so the watchdog petter sees progress while the main loop is blocked.
- AGENT: `agent_control::tick_pressure_only` keeps log ingestion / auth-pressure accounting running from
  nested pumps. SSH authentication failures reach the agent's auth pressure, and three close together
  block the port sshd is set to, during a script as well. `make test-svc-liveness` step d provokes the block and checks
  that the other listeners still answer (2026-12-25: before, the block closed every port).

## Operator notes (HANDBOOK is at its on-device size budget; this is the reference)
- Python: Ctrl-C interrupts a running script (`KeyboardInterrupt`); a second Ctrl-C aborts it.
  `svc budget agent <ms>` sets the wall-clock budget for agent-generated scripts (default 30 000 ms,
  `0` = off); `svc budget next <ms>` bounds the next run.
- Agent: while a script, GUI app or local inference owns core 0 the full tick pauses; log ingestion and
  auth-pressure accounting keep running from the service pump (`svc status` → `agent pressure_only_ticks`).
- SSH: sessions close after 30 s without authentication, 15 min without client traffic, or 12 h after
  authentication (`sshd timeouts`, shortenable only). While a foreground script/GUI/inference runs, SSH
  stays connected and authenticates, but commands wait until it finishes (a one-line notice is shown).
- Network listeners (SSH, HTTPS/FHIR, gRPC, MLLP, DICOM, IEEE 11073) are serviced by the service pump from the main loop, the MicroPython VM hook, GUI event loops, the local-LLM decode callback and every network client wait. `svc status` shows per-origin pump counts and `listener_gap_max_ms`, the worst gap between listener passes; see docs/architecture/service-loop-bounded-latency.md for the model and the measured bound. `svc nested off` disables nested servicing (diagnostic only). Half-open TCP connections expire after 7 s (`svc selftest syn` verifies this).

## Consequences
Listener availability no longer depends on foreground activity; `svc nested off` restores the old
behaviour for A/B comparison. The cooperative model stays; KERNEL owns the preemptive/IRQ successor.
