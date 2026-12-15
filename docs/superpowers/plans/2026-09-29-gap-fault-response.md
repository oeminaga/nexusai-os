# Defined Fault Response (FAULT) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give every way the kernel can stop being trustworthy (panic, fatal trap, SError, native MicroPython fatal, hang, stalled critical service, broken boot loop, HIPAA seed gate) one defined response: persist the reason where it survives a warm reset, reset through a path proven on the target (or enter a defined safe hold when resetting cannot help), and read and audit that evidence on the next boot. A hardware watchdog backs all of this on RK3588 and in QEMU.

**Architecture:** A pure, host-mounted policy module (`src/kernel/fault_policy.rs`) makes every decision: reset-reason and scratch-word encoding, boot classification, boot-loop streak, watchdog pet decision, stalled cross-core job verdict. A pure DW-WDT and reset-routing register file lives in the first stage (`boot/rk3588-skeleton/src/wdt_regs.rs`) and the kernel includes it with `#[path]`, following the `bootctl.rs`/`measurement.rs` pattern. `src/kernel/fault.rs` is the MMIO half: `.noinit` record plus PMU1GRF scratch register, `safe_reset`, `safe_hold`, `boot_init`, IRQ-side watchdog petting and the `fault` CLI. `src/drivers/wdt.rs` holds the RK3588 DW-WDT and QEMU i6300esb backends. The supervisor is rewritten (still pure) so that restart means a registered hook, a service without a hook is quarantined instead of being relabelled, and a quarantined critical service escalates to `safe_reset`.

**Tech Stack:** Rust `no_std` (core + alloc), AArch64 EL1, GIC timer IRQ, DesignWare APB watchdog (RK3588 `wdt@feaf0000`), Intel 6300ESB PCI watchdog (QEMU `-device i6300esb`), PSCI 1.1 over SMC/HVC, RK3588 CRU global soft reset, MicroPython C port, host tests in `tests/kernel_unit_tests.rs`, a Python QEMU expect driver, Makefile targets.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md`. Main findings: core-kernel-03, core-kernel-06, core-kernel-11, core-kernel-v01, core-kernel-v03, core-kernel-v04, core-kernel-v05, platform-boot-time-power-05, -06, -07, -12, -17, -19, -v05, reliability-resilience-01, -02, -03, -04, -10, -v03, -v06, audit-logging-observability-09, -10, -v03, drivers-hardware-v01, board-support-15. Appendix findings (located by line): APPX:core-kernel-v03 (4629), APPX:drivers-hardware-v02 (4671), APPX:storage-fs-ota-v01 (4791), APPX:core-kernel-v02 (4925), APPX:core-kernel-v04 (4934), APPX:platform-boot-time-power-v04 (5033), APPX:platform-boot-time-power-v06 (5247), APPX:reliability-resilience-v05 (5272). Also see synthesis theme T2, top-15 gap #2, Tier-1 sequencing item 3 and the completeness-critic "error-handling discipline" dimension. The program roadmap is `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

## Global Constraints

- The kernel is `no_std` (core + alloc). `fault_policy.rs`, `supervisor.rs` and `boot/rk3588-skeleton/src/wdt_regs.rs` must never reference `crate::` and must contain no `asm!` and no MMIO. The host tests mount them with `#[path]`.
- The panic path, the trap path, `safe_reset`, `safe_hold` and `on_timer_irq` must not allocate or take a blocking lock. They may use atomics, `drivers::uart::begin_panic_uart`, raw MMIO and `spin::Mutex::try_lock` only.
- Feature gates: RK3588 MMIO sits behind `#[cfg(feature = "soc-rk3588")]`. The i6300esb backend sits behind `#[cfg(not(feature = "soc-rk3588"))]`. SD card preparation sits behind `#[cfg(feature = "blk-tf-sdmmc")]`. The new test-only features `fault-injection` and `fault-halt-debug` are never enabled in any bundle or default. `fault-halt-debug` joins the danger-flag list in AGENTS.md.
- Never enable `npu-high-dram-model-heap`, `smp-secondary-tasks` or any `*-stub-blobs` feature.
- Every RK3588 address, offset and bitfield in this plan cites TF-A (`plat/rockchip/rk3588`), mainline Linux or U-Boot and is marked **board-verify**. The Board verification batch at the end settles all of them.
- `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/IEC62304_TRACEABILITY.csv`, `docs/compliance/ISO27001_SOA.md` and `docs/compliance/RISK_TREATMENT_PLAN.md` are generated. Edit only `docs/compliance/UCF_CONTROLS.yaml` and run `python3 tools/compliance/ucf_export.py --emit`. `docs/compliance/RISK_FILE_14971.md` H-03 belongs to TRUTH; this plan only hands over the evidence.
- Host tests: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`. Run one cargo command at a time: the disk is 94% full and `target/` lock contention is severe.
- Keep the existing boot strings `NexusAI OS: uart cli ready` and `TRAP_EC=0x`. Makefile tests and `tools/board_llm_firstboot_test.py` depend on them.
- Comments follow the house style: dense, dated (2026-09-29), explain *why*, and cite the review finding id. Keep existing dated incident notes intact when editing nearby code.
- **Preflight (before Task 1):** these target files carry other people's staged, uncommitted work: `Cargo.toml`, `Makefile`, `src/main.rs`, `src/kernel/cli.rs`, `src/kernel/python.rs`, `src/drivers/mod.rs`, `micropython_port/nexusai_mp.c`, `tests/kernel_unit_tests.rs`, `HANDBOOK.md`, `README.md`, `AGENTS.md`. Run `git -C /path/to/nexusai-os status --short -- <those paths>`. If any line starts with `M` in the first column, stop and ask the owner to commit or shelve that work. Never commit foreign hunks.
- Commit hygiene: never use `git add -A`, `git add .` or `git commit -a`. Stage only the paths the step lists. Every commit message ends with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Line numbers are from the working tree on 2026-09-29. Always locate code by the quoted anchor text; the numbers are hints.
- Board time is scarce. All board checks are in the single "Board verification batch" (two flashes). No task blocks on the board.

## Review Focus

These five failure modes follow from the findings, but no task's happy-path test would exercise them. Each one has a test in the task named.

1. **A failure inside the fault path itself.** Examples: a panic while formatting the panic message, an OOM panic, a trap inside `safe_reset`'s SD/PMIC preparation, or a second core faulting while the first is resetting. Tests: `fault_policy_stack_text_truncates_without_alloc` (Task 5), the QEMU `nested_panic` and `oom` scenarios (Task 5), and the `RESET_IN_PROGRESS` re-entry path exercised by `nested_panic`.
2. **Legitimate long work mistaken for a hang.** A 40-second CLI command, a foreground Python/GUI session or a slow boot with an LLM auto-load must not trip the watchdog. Tests: `fault_policy_pet_decision_table` rows for Python busy, boot phase and stall window (Task 2), the QEMU `long_busy_no_reset` scenario (Task 7), and board check A7.
3. **Clock edge cases.** These are "last progress" stamps that lie in the future, zero counter frequency, and supervisor ticks after a multi-second blackout. Tests: `fault_policy_pet_decision_future_stamp_is_fresh` (Task 2), `supervisor_policy_blackout_rebases_heartbeats` and `supervisor_policy_zero_freq_never_stalls` (Task 3).
4. **Garbage or stale persisted state.** Cases: random DRAM after a power-on, a torn record, an unknown reason code, a record left over from an older reset, and a scratch register the DDR blob clobbered. Tests: `fault_policy_scratch_rejects_garbage`, `fault_policy_record_rejects_corruption` and `fault_policy_classify_matrix` (Task 1), plus the stale-record rule in `boot_init` (Task 4) exercised by the QEMU sequence, where every scenario's record must name that scenario's reason.
5. **Mixed reset sequences and boot loops.** An operator reboot or power-on between fault resets must clear the streak. Unexpected and thermal resets count as faults. A deterministic boot failure must converge to safe hold, not reset forever. Tests: `fault_policy_streak_sequences` (Task 1), the QEMU `boot_loop_safe_hold` scenario (Task 8) and board check A6.

## Findings covered

| Finding | Sev | Status in current tree (verified file:line) | Tasks |
| --- | --- | --- | --- |
| core-kernel-03 | blocker | confirmed. `watchdog_init` has no caller (`src/kernel/power.rs:95`). Supervisor "restart" is a state store (`src/kernel/supervisor.rs:236-246`). The panic handler spins (`src/main.rs:4222-4225`) and so does `exception_default_handler` (`src/kernel/interrupts.rs:500-505`). | 3, 4, 5, 6, 7, 9 |
| core-kernel-06 | high | confirmed. The skip set is at `src/boot.S:319-348` and the LR-redirect heuristic at `src/boot.S:395-424`. | 6 |
| core-kernel-11 | high | partially-fixed. The root cause (TF-A's secure carve-out was mapped NS-cacheable at EL1) was fixed in commit a932dda (`src/kernel/vm.rs:255-292`). But the `src/kernel/psci.rs:38-45` comment still says "unexplained", `src/kernel/power.rs:180-243` still carries the diagnostics, there is no CRU fallback, and no board run confirms `reboot`. On the `image-orangepi-5b-llm` chain there is no BL31 at all, so the SMC has no handler. | 4, board B1, A3 |
| core-kernel-v01 | medium | confirmed. `task_supervisor` self-heartbeats OtaManager/Telemetry (`src/main.rs:393-394`). `task_npu_service` heartbeats before its telemetry read (`src/main.rs:299`). `task_service_io` has no ServiceId (`src/main.rs:535-651`). The llm half is already fine: `task_llm_runtime` heartbeats after `llm_runtime::tick` (`src/main.rs:336-337`). | 3, 9 |
| core-kernel-v03 | low | confirmed. `alloc::format!` in the panic handler (`src/main.rs:4204-4212`), then `log_security` (4213-4220). | 5 |
| core-kernel-v04 | low | confirmed. Registration errors are only printed (`src/main.rs:3571-3647`). | 9 |
| core-kernel-v05 | low | confirmed. `SUPERVISOR_FAULT_INJECT_EVERY = u64::MAX` (`src/main.rs:148`), the task (`src/main.rs:397-424`), its registration (`src/main.rs:3619-3629`) and the live `inject_fault` (`src/kernel/supervisor.rs:163`). | 3, 9 |
| platform-boot-time-power-05 | high | confirmed. The only watchdog driver is an unarmed SP805 at 0x0901_0000 (`src/kernel/power.rs:39`). That address is actually the PL031 RTC on QEMU virt (`qemu/hw/arm/virt.c:190`) and DRAM on RK3588 (`src/kernel/vm.rs:293-301`). There is no DW-WDT driver. | 7, 11 |
| platform-boot-time-power-06 | high | confirmed. Panic spins (`src/main.rs:4223`). The fatal trap path does `b .Lhang` (`src/boot.S:765`, `.Lhang` at 251-253). The skeleton `#[panic_handler]` (`boot/rk3588-skeleton/src/main.rs:3614-3618`) and 12 HALT loops (1152…1529) spin as well. | 5, 6, 11 |
| platform-boot-time-power-07 | high | partially-fixed. Same as core-kernel-11. Also `HANDBOOK.md:331-332` gives no caveat, and there is no reset fallback. | 4, 12 |
| platform-boot-time-power-12 | medium | confirmed (`src/kernel/supervisor.rs:236-246`, `src/main.rs:368-395`). | 3, 9 |
| platform-boot-time-power-17 | low | confirmed. The `cpu_on` result is only printed (`src/main.rs:1728-1780`). `SECONDARY_ENTER_COUNT` exists (`src/main.rs:70`) but is never compared at boot. The `wfe` parking at `src/main.rs:706-716` is reachable only under the danger flag `smp-secondary-tasks`. | 10 |
| platform-boot-time-power-v05 | low | confirmed. `handoff.boot_counter` is only hashed (`src/main.rs:2425`), and no source reads the CRU `GLB_RST_ST`. | 4, 8, 11 |
| reliability-resilience-01 | blocker | confirmed (same evidence as platform-05). | 7, 11 |
| reliability-resilience-02 | high | confirmed (`src/main.rs:4186-4225`, `src/kernel/interrupts.rs:500-505`). There is no `#[alloc_error_handler]`; on stable no_std the default handler panics. | 5, 6 |
| reliability-resilience-03 | high | partially-fixed (same as core-kernel-11). | 4 |
| reliability-resilience-04 | high | confirmed. `README.md:60` and `README.md:1039` still claim fault-injection hooks. | 3, 9, 12 |
| reliability-resilience-10 | medium | confirmed. The waits in `src/kernel/llm_workers.rs:301-303`, `344-356` and `366-377` have no deadline. The trap handler exports no core-dead flag (`src/kernel/interrupts.rs:500-505`). | 2, 6, 10 |
| reliability-resilience-v03 | medium | confirmed, but reachable only with the danger flag `smp-secondary-tasks`. `task_heartbeat_secondary` (`src/main.rs:281-292`) is scheduled only by `build_secondary_service_scheduler` (`src/main.rs:671-699`), which runs only under that feature (`src/main.rs:1554-1570`). | 3, 9 |
| reliability-resilience-v06 | low | partially-fixed. `poll_kernel_fault` does run automatically from every `cli::poll` (`src/kernel/cli.rs:47360-47364`), not only from a command. Still missing: an audit event, a boot summary, and any boot-loop policy. | 8 |
| audit-logging-observability-09 | high | confirmed. Panics never reach the `.noinit` ring (`src/kernel/interrupts.rs:487-497` records only EC 0x24/0x25), `log_security` is queued and never flushed, and no watchdog exists. | 5, 7, 8 |
| audit-logging-observability-10 | high | confirmed (`src/kernel/supervisor.rs:236-246`, `src/main.rs:381-394`). | 3, 9 |
| audit-logging-observability-v03 | medium | confirmed (`src/main.rs:368-371`). | 9 |
| drivers-hardware-v01 | high | confirmed. It is worse than stated: SP805_BASE is the QEMU PL031 RTC (`qemu/hw/arm/virt.c:190`), so arming it would have written the RTC load register (RTCLR, +0x08). | 7 |
| board-support-15 | high | confirmed for the watchdog and reset path (`src/kernel/power.rs:35-104`, `src/kernel/psci.rs:37-45`). **reassign:** the thermal half (TSADC, clock-boost throttling) goes to SOAK. | 4, 7, 11 (thermal → SOAK) |
| APPX:core-kernel-v03 (4629) | high | confirmed (`src/kernel/llm_workers.rs:344-377`, `src/kernel/interrupts.rs:500-505`). | 2, 6, 10 |
| APPX:drivers-hardware-v02 (4671) | high | confirmed (duplicate of drivers-hardware-v01). | 7, 11 |
| APPX:storage-fs-ota-v01 (4791) | high | partially-fixed. The PSCI root cause is fixed (a932dda). Still true: no watchdog, the skeleton HALTs in `wfe` (`boot/rk3588-skeleton/src/main.rs:1152-1530`), and the supervisor never resets. The OTA health gate itself belongs to OTA. | 4, 7, 11 |
| APPX:core-kernel-v02 (4925) | medium | confirmed. `msr daifset, #0xf` (`src/boot.S:174`), and the only unmask is `daifclr #0b0011` (`src/arch/aarch64.rs:74`). | 6 |
| APPX:core-kernel-v04 (4934) | medium | confirmed (`src/main.rs:4204-4220`). Stable no_std Rust has no `#[alloc_error_handler]`, so OOM goes through `#[panic_handler]`. | 5 |
| APPX:platform-boot-time-power-v04 (5033) | medium | confirmed (`src/kernel/supervisor.rs:4-11`, `src/main.rs:393-394`). | 3, 9 |
| APPX:platform-boot-time-power-v06 (5247) | low | confirmed. `MeasurementHandoff` has no reset-cause field (`boot/rk3588-skeleton/src/measurement.rs:140`), and nothing reads `GLB_RST_ST`. | 4, 8, 11 |
| APPX:reliability-resilience-v05 (5272) | low | confirmed. `nlr_jump_fail` and `nexusai_assert_fail` spin in `wfi` (`micropython_port/nexusai_mp.c:1051-1057`, `296-299`). | 6 |

## Contracts

### Produced: C-FAULT (owner FAULT)

The sketch is kept with three explicit adaptations:

1. `supervisor::heartbeat` keeps its current signature, `(ServiceId, u64 now_ticks)`, because every existing caller already passes the tick.
2. A deterministic failure (the seed gate, or a boot loop) gets `safe_hold(HoldCause) -> !` instead of a reset, because resetting cannot fix it and would loop forever.
3. The module location is `crate::kernel::fault` (hardware half) plus `crate::kernel::fault_policy` (pure half).

```rust
// src/kernel/fault_policy.rs  (pure, host-mountable)
#[repr(u8)] pub enum ResetReason { Panic = 1, FatalTrap = 2, Watchdog = 3, SupervisorEscalation = 4, Operator = 5, OtaRollback = 6, SeedGate = 7 }
pub enum BootCause { ColdPowerOn, Reset(ResetReason), UnexpectedReset, ThermalReset }
pub enum HoldCause { SeedGate, BootLoop { last: BootCause, streak: u8 } }
pub struct ResetRecord { pub reason: ResetReason, pub core: u8, pub esr: u64, pub elr: u64, pub far: u64, pub line: u32, pub file_hash: u32, /* msg: up to 64 bytes */ }
#[repr(u8)] pub enum ProgressSource { ServicePump = 1, PythonVmHook = 2, InferenceCallback = 3, GuiEventLoop = 4 }

// src/kernel/fault.rs
pub fn safe_reset(reason: ResetReason) -> !;
pub fn safe_reset_with(record: ResetRecord) -> !;
pub fn safe_hold(cause: HoldCause) -> !;
pub fn last_reset_reason() -> Option<ResetReason>;   // None for cold / unexpected / thermal
pub fn last_boot_cause() -> BootCause;
pub fn boot_record() -> Option<ResetRecord>;
pub fn watchdog_armed() -> bool;                      // requested by OTA (WatchdogArmed criterion)
pub fn note_main_loop_progress(now_ticks: u64);
pub fn note_checkpoint(source: ProgressSource, now_ticks: u64); // called by SVC's service_pump
pub fn note_core_faulted(core: usize);
pub fn faulted_core_mask() -> u32;
pub fn bl31_resident() -> bool;

// src/kernel/supervisor.rs  (pure, host-mountable)
pub fn heartbeat(service: ServiceId, now_ticks: u64);
pub fn register_restart_hook(service: ServiceId, hook: fn(u64) -> bool);
pub fn set_stall_exempt(service: ServiceId, exempt: bool);
```

`ServiceId` gains `ServiceIo` and `ConsoleIo`. The shared register file `boot/rk3588-skeleton/src/wdt_regs.rs` is what OTA's plan asked for as "a pure DW-WDT register module includable by the skeleton". The name is `wdt_regs.rs`, not `wdt.rs`.

### Consumed

- **C-SVC** (owner SVC). There is no direct call from FAULT code. SVC's `service_pump(origin)` must call `kernel::fault::note_checkpoint(ProgressSource::…, now)`, mapping `PumpOrigin::{PythonVmHook, InferenceCallback, GuiEventLoop}` to the same-named `ProgressSource` and `MainLoop` to `ServicePump`. Once that call is live from the MicroPython VM hook, SVC sets `fault::INTERIM_PYTHON_BUSY_PETS` to `false`. Until then, "the interpreter is busy" alone keeps the watchdog petted (see Open decisions, item 3).
- **C-UCFCHECK** (owner TRUTH). Task 12 adds control AVL-001 and must pass `ucf_export.py --check` in whatever form TRUTH leaves it.
- Not consumed: C-BLK. Reset reasons do not need block I/O, and doing I/O in the panic path is exactly what this plan avoids.

## File Structure

| File | Action | Single responsibility |
| --- | --- | --- |
| `src/kernel/fault_policy.rs` | create | Pure decisions: reason/scratch/record encoding, boot classification, streak, pet decision, i6300esb timing, worker-wait verdicts, `StackText`. |
| `boot/rk3588-skeleton/src/wdt_regs.rs` | create | Pure RK3588 DW-WDT, CRU global-reset and reset-routing register facts plus TOP arithmetic. Shared by the skeleton, the kernel and the host tests. |
| `src/kernel/fault.rs` | create | Hardware half: persistence, `safe_reset`/`safe_hold`, `boot_init`, IRQ-side petting, boot audit, `fault` CLI, `nexusai_fatal` FFI. |
| `src/drivers/wdt.rs` | create | Watchdog backends: RK3588 DW-WDT and QEMU i6300esb. |
| `tools/qemu_fault_test.py` | create | QEMU expect driver for the reset-reason, watchdog and safe-hold scenarios. |
| `src/kernel/supervisor.rs` | rewrite | Pure supervisor: policies, hooks, exemptions, blackout, per-core liveness. |
| `src/kernel/power.rs` | rewrite | Scheduled `reboot`/`shutdown` only. The SP805 code is deleted. |
| `src/kernel/psci.rs` | modify | Returning `system_reset_request`/`system_off_request`; stale comment corrected. |
| `src/kernel/llm_workers.rs` | modify | Bounded waits, dead-worker abandon, parallel latch, `assigned_count`. |
| `src/kernel/smp.rs` | modify | Pure `SmpHealth`. |
| `src/kernel/interrupts.rs` | modify | Timer IRQ calls `fault::on_timer_irq`; fatal trap records and resets; logical core id fix. |
| `src/boot.S` | modify | Synchronous-exception recovery narrowed to FP-enable, WFI/WFE hint skip and single-step. |
| `src/arch/aarch64.rs` | modify | `serror_pending`, `unmask_serror`. |
| `src/drivers/pci.rs` | modify | `PciDevice::write_u8`. |
| `src/drivers/blk_dwmmc.rs` | modify | `try_prepare_for_reboot` (try-lock variant for the fault path). |
| `src/kernel/audit.rs`, `src/kernel/python.rs` | modify | `AuditAction::SystemReset = 29` and its export mapping. |
| `src/main.rs` | modify | Panic handler delegates; `boot_init`/`set_bl31_resident`/boot audit/seed-gate hold; supervisor integration; SMP report; main-loop progress. |
| `src/kernel/cli.rs` | modify | `fault` verb dispatch, command list and Staged delegation tier. |
| `src/kernel/mod.rs`, `src/drivers/mod.rs` | modify | Module declarations. |
| `micropython_port/nexusai_mp.c` | modify | `nlr_jump_fail` / `nexusai_assert_fail` route to `nexusai_fatal`. |
| `boot/rk3588-skeleton/src/main.rs`, `boot/rk3588-skeleton/Cargo.toml` | modify | Reset routing, first-stage watchdog arm, `halt()`, reset-status print, `hw-watchdog` feature. |
| `Cargo.toml` | modify | `fault-injection`, `fault-halt-debug` features. |
| `Makefile` | modify | `FAULT_FEATURE`, `SKELETON_WDT`, `test-fault-response`, `test-fault-seed-gate`. |
| `tests/kernel_unit_tests.rs` | modify | Mount and test the pure modules. |
| `HANDBOOK.md`, `README.md`, `SECURITY.md`, `AGENTS.md`, `docs/architecture/system-overview.md`, `docs/compliance/UCF_CONTROLS.yaml` (+ generated views) | modify | Truthful operator, security and compliance documentation. |

---

### Task 1: Pure reset-reason, record and boot-classification policy

**Files:**
- Create: `src/kernel/fault_policy.rs`
- Modify: `src/kernel/mod.rs` (after `pub mod error;`, line 54)
- Test: `tests/kernel_unit_tests.rs` (append at end of file)

**Interfaces:**
- Consumes: nothing.
- Produces: `ResetReason`, `ScratchWord`, `HwResetEvidence`, `BootCause`, `HoldCause`, `ResetRecord`, `fnv1a32`, `decode_glb_rst_st`, `classify_boot`, `next_streak`, `boot_loop_tripped`, `BOOT_LOOP_LIMIT`, `RECORD_BYTES`.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
// ── FAULT workstream (2026-09-29): pure fault-response policy ───────────────
// docs/superpowers/plans/2026-09-29-gap-fault-response.md, Tasks 1/2/5.
#[allow(dead_code)]
#[path = "../src/kernel/fault_policy.rs"]
mod fault_policy_under_test;

#[cfg(test)]
mod fault_policy_tests {
    use super::fault_policy_under_test::*;

    const ALL: [ResetReason; 7] = [
        ResetReason::Panic,
        ResetReason::FatalTrap,
        ResetReason::Watchdog,
        ResetReason::SupervisorEscalation,
        ResetReason::Operator,
        ResetReason::OtaRollback,
        ResetReason::SeedGate,
    ];

    #[test]
    fn fault_policy_reason_codes_round_trip() {
        for r in ALL {
            assert_eq!(ResetReason::from_code(r.code()), Some(r));
            assert!(!r.as_str().is_empty());
        }
        assert_eq!(ResetReason::from_code(0), None);
        assert_eq!(ResetReason::from_code(0xA5), None);
        assert_eq!(ResetReason::from_code(0xFF), None);
    }

    #[test]
    fn fault_policy_scratch_round_trip() {
        for r in ALL {
            for streak in [0u8, 1, 3, 255] {
                let w = ScratchWord { reason: Some(r), streak };
                assert_eq!(ScratchWord::decode(w.encode()), Some(w));
            }
        }
        let run = ScratchWord::running(2);
        assert_eq!(run.encode() >> 16, SCRATCH_MAGIC);
        assert_eq!(ScratchWord::decode(run.encode()), Some(run));
    }

    #[test]
    fn fault_policy_scratch_rejects_garbage() {
        // Power-on DRAM / a cleared PMU register / a foreign value.
        for w in [0u32, 0xFFFF_FFFF, 0xDEAD_BEEF, 0x4E58_0001 ^ 0x0001_0000] {
            assert_eq!(ScratchWord::decode(w), None, "{w:#x}");
        }
        // Right magic, unknown state byte.
        assert_eq!(ScratchWord::decode((SCRATCH_MAGIC << 16) | (0x42 << 8)), None);
    }

    #[test]
    fn fault_policy_record_round_trip() {
        let mut rec = ResetRecord::empty(ResetReason::FatalTrap);
        rec.core = 5;
        rec.esr = 0xF200_0001;
        rec.elr = 0x0048_1234;
        rec.far = 0x0000_0080_0000_0000;
        rec.line = 4211;
        rec.file_hash = fnv1a32(b"src/kernel/fault.rs");
        rec.set_msg(b"fault-injection: operator-requested panic");
        let bytes = rec.encode();
        assert_eq!(bytes.len(), RECORD_BYTES);
        assert_eq!(ResetRecord::decode(&bytes), Some(rec));
        assert_eq!(rec.msg(), b"fault-injection: operator-requested panic");
    }

    #[test]
    fn fault_policy_record_truncates_long_message() {
        let mut rec = ResetRecord::empty(ResetReason::Panic);
        rec.set_msg(&[b'x'; 200]);
        assert_eq!(rec.msg().len(), RECORD_MSG_BYTES);
        assert_eq!(ResetRecord::decode(&rec.encode()).map(|r| r.msg().len()), Some(RECORD_MSG_BYTES));
    }

    #[test]
    fn fault_policy_record_rejects_corruption() {
        let rec = ResetRecord::empty(ResetReason::Panic);
        let good = rec.encode();
        // Flip one byte anywhere before the checksum: rejected.
        for i in [0usize, 5, 6, 20, 40, 60, 123] {
            let mut bad = good;
            bad[i] ^= 0x01;
            assert_eq!(ResetRecord::decode(&bad), None, "byte {i}");
        }
        // All-zero and all-0xFF (power-on DRAM patterns).
        assert_eq!(ResetRecord::decode(&[0u8; RECORD_BYTES]), None);
        assert_eq!(ResetRecord::decode(&[0xFFu8; RECORD_BYTES]), None);
        // Valid checksum over an unknown reason code: rejected.
        let mut unknown = good;
        unknown[6] = 0x42;
        let sum = fnv1a32(&unknown[..RECORD_CHECK_OFFSET]);
        unknown[RECORD_CHECK_OFFSET..].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(ResetRecord::decode(&unknown), None);
    }

    #[test]
    fn fault_policy_glb_rst_st_decode() {
        assert_eq!(decode_glb_rst_st(0), HwResetEvidence::default());
        assert!(decode_glb_rst_st(1 << 4).watchdog);
        assert!(decode_glb_rst_st(1 << 5).watchdog);
        assert!(decode_glb_rst_st(1 << 2).thermal);
        assert!(decode_glb_rst_st(1 << 0).soft_global);
        assert!(!decode_glb_rst_st(1 << 0).watchdog);
    }

    #[test]
    fn fault_policy_classify_matrix() {
        let none = HwResetEvidence::default();
        let wdt = HwResetEvidence { watchdog: true, ..HwResetEvidence::default() };
        let hot = HwResetEvidence { thermal: true, ..HwResetEvidence::default() };
        assert_eq!(classify_boot(None, none), BootCause::ColdPowerOn);
        assert_eq!(classify_boot(None, wdt), BootCause::Reset(ResetReason::Watchdog));
        assert_eq!(classify_boot(None, hot), BootCause::ThermalReset);
        let run = Some(ScratchWord::running(0));
        assert_eq!(classify_boot(run, none), BootCause::UnexpectedReset);
        assert_eq!(classify_boot(run, wdt), BootCause::Reset(ResetReason::Watchdog));
        assert_eq!(classify_boot(run, hot), BootCause::ThermalReset);
        // A software-persisted reason wins over hardware evidence: the
        // watchdog may legitimately fire while the reset path runs.
        let pan = Some(ScratchWord { reason: Some(ResetReason::Panic), streak: 1 });
        assert_eq!(classify_boot(pan, wdt), BootCause::Reset(ResetReason::Panic));
        for c in [
            BootCause::ColdPowerOn,
            BootCause::UnexpectedReset,
            BootCause::ThermalReset,
            BootCause::Reset(ResetReason::Operator),
            BootCause::Reset(ResetReason::FatalTrap),
        ] {
            assert_eq!(BootCause::from_u8(c.to_u8()), c);
        }
    }

    #[test]
    fn fault_policy_streak_sequences() {
        let prev = |s: u8| Some(ScratchWord::running(s));
        assert_eq!(next_streak(None, BootCause::ColdPowerOn), 0);
        assert_eq!(next_streak(prev(0), BootCause::Reset(ResetReason::Panic)), 1);
        assert_eq!(next_streak(prev(1), BootCause::Reset(ResetReason::Watchdog)), 2);
        assert_eq!(next_streak(prev(2), BootCause::UnexpectedReset), 3);
        assert_eq!(next_streak(prev(2), BootCause::ThermalReset), 3);
        // Operator / OTA / seed-gate / cold power-on clear the streak.
        assert_eq!(next_streak(prev(2), BootCause::Reset(ResetReason::Operator)), 0);
        assert_eq!(next_streak(prev(2), BootCause::Reset(ResetReason::OtaRollback)), 0);
        assert_eq!(next_streak(prev(2), BootCause::Reset(ResetReason::SeedGate)), 0);
        assert_eq!(next_streak(None, BootCause::Reset(ResetReason::Panic)), 1);
        assert_eq!(next_streak(prev(255), BootCause::Reset(ResetReason::Panic)), 255);
        assert!(!boot_loop_tripped(BOOT_LOOP_LIMIT - 1));
        assert!(boot_loop_tripped(BOOT_LOOP_LIMIT));
        assert_eq!(BOOT_LOOP_LIMIT, 3);
    }

    #[test]
    fn fault_policy_hold_cause_names() {
        assert_eq!(HoldCause::SeedGate.as_str(), "seed-gate");
        let b = HoldCause::BootLoop { last: BootCause::Reset(ResetReason::Panic), streak: 3 };
        assert_eq!(b.as_str(), "boot-loop");
    }
}
```

- [ ] **Step 2: Run it and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin fault_policy`. Expected: a compile error, `couldn't read .../src/kernel/fault_policy.rs: No such file or directory`.

- [ ] **Step 3: Implement.** Create `src/kernel/fault_policy.rs`:

```rust
//! Pure fault-response policy (FAULT workstream, 2026-09-29).
//!
//! Every decision the fault path makes — how a reset reason is encoded into
//! the scratch word that survives a warm reset, how the next boot classifies
//! what happened, when a run of fault resets is a boot loop, when the
//! hardware watchdog may be petted, when a cross-core job is dead — is plain
//! arithmetic here: NO MMIO, NO asm!, NO `crate::` imports, so
//! `tests/kernel_unit_tests.rs` mounts this exact file via `#[path]`.  The
//! hardware half lives in `kernel::fault` and `drivers::wdt`.
//!
//! Why: docs/OS_GAP_REVIEW_2026-09-29.md [core-kernel-03] (no defined fault
//! response), [platform-boot-time-power-06/v05] (panics spin forever; no
//! reset-cause evidence).  Risk control for RISK_FILE_14971.md H-03 measure 2
//! (watchdog + crash capture + reboot) and IEC 62304 §9 problem-resolution
//! evidence (UCF AVL-001).

/// Why the kernel reset.  Persisted BEFORE the reset (except `Watchdog`,
/// which the next boot infers from hardware evidence + the RUNNING marker).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetReason {
    /// Rust panic, including allocation failure (the stable no_std default
    /// alloc-error handler panics).
    Panic = 1,
    /// Fatal synchronous exception or SError on any core.
    FatalTrap = 2,
    /// Hardware watchdog expiry.
    Watchdog = 3,
    /// A critical supervised service was quarantined, or a cross-core job
    /// stalled past `PARALLEL_STALL_SECS`.
    SupervisorEscalation = 4,
    /// `reboot` from the console / SSH.
    Operator = 5,
    /// OTA rollback (C-FAULT consumer: OTA workstream).
    OtaRollback = 6,
    /// HIPAA provisioned-seed gate refused boot (safe hold, recorded so a
    /// later warm reset still explains itself).
    SeedGate = 7,
}

impl ResetReason {
    pub const fn code(self) -> u8 {
        self as u8
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Panic),
            2 => Some(Self::FatalTrap),
            3 => Some(Self::Watchdog),
            4 => Some(Self::SupervisorEscalation),
            5 => Some(Self::Operator),
            6 => Some(Self::OtaRollback),
            7 => Some(Self::SeedGate),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Panic => "panic",
            Self::FatalTrap => "fatal-trap",
            Self::Watchdog => "watchdog",
            Self::SupervisorEscalation => "supervisor-escalation",
            Self::Operator => "operator",
            Self::OtaRollback => "ota-rollback",
            Self::SeedGate => "seed-gate",
        }
    }

    /// Counts toward the boot-loop streak.
    pub const fn is_fault(self) -> bool {
        matches!(
            self,
            Self::Panic | Self::FatalTrap | Self::Watchdog | Self::SupervisorEscalation
        )
    }
}

/// Upper 16 bits of every scratch word we write ("NX").
pub const SCRATCH_MAGIC: u32 = 0x4E58;
/// State byte meaning "kernel booted and is running; no reason persisted".
pub const SCRATCH_RUNNING: u8 = 0xA5;

/// The 32-bit word that survives a warm reset (PMU1GRF_OS_REG7 on RK3588,
/// `.noinit` everywhere): magic[31:16] | state[15:8] | fault streak[7:0].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScratchWord {
    /// `None` = RUNNING marker.
    pub reason: Option<ResetReason>,
    pub streak: u8,
}

impl ScratchWord {
    pub const fn running(streak: u8) -> Self {
        Self { reason: None, streak }
    }

    pub const fn encode(self) -> u32 {
        let state = match self.reason {
            Some(r) => r.code(),
            None => SCRATCH_RUNNING,
        };
        (SCRATCH_MAGIC << 16) | ((state as u32) << 8) | self.streak as u32
    }

    pub const fn decode(word: u32) -> Option<Self> {
        if word >> 16 != SCRATCH_MAGIC {
            return None;
        }
        let state = ((word >> 8) & 0xFF) as u8;
        let streak = (word & 0xFF) as u8;
        if state == SCRATCH_RUNNING {
            return Some(Self { reason: None, streak });
        }
        match ResetReason::from_code(state) {
            Some(r) => Some(Self { reason: Some(r), streak }),
            None => None,
        }
    }
}

/// What the SoC itself says about the last reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwResetEvidence {
    pub watchdog: bool,
    pub thermal: bool,
    pub soft_global: bool,
}

/// Decode RK3588 CRU_GLB_RST_ST (0xFD7C_0000 + 0xC04; offset from Linux
/// drivers/clk/rockchip/clk.h `RK3588_GLB_RST_ST` and TF-A
/// plat/rockchip/rk3588/drivers/soc/soc.h `CRU_GLB_RST_ST`).  Bit meanings
/// follow U-Boot arch/arm/include/asm/arch-rockchip/cru.h (FST/SND global
/// soft reset = bits 0/1, TSADC = 2/3, WDT = 4/5).  That header is shared by
/// older Rockchip SoCs and is NOT RK3588-TRM-confirmed: board-verify (Board
/// batch A3/A5 print the raw value next to the decoded cause).
pub const fn decode_glb_rst_st(v: u32) -> HwResetEvidence {
    HwResetEvidence {
        watchdog: v & 0b11_0000 != 0,
        thermal: v & 0b1100 != 0,
        soft_global: v & 0b11 != 0,
    }
}

/// What the previous boot ended with, as this boot concludes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootCause {
    /// No valid scratch word and no hardware evidence.
    ColdPowerOn,
    /// A software-persisted reason, or a watchdog seen in hardware.
    Reset(ResetReason),
    /// RUNNING marker survived but nothing explains the reset (brown-out,
    /// external reset line, a BL31 panic's own soft reset).
    UnexpectedReset,
    /// TSADC over-temperature global reset.
    ThermalReset,
}

impl BootCause {
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::ColdPowerOn => 0,
            Self::Reset(r) => r.code(),
            Self::UnexpectedReset => 0x80,
            Self::ThermalReset => 0x81,
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            0x80 => Self::UnexpectedReset,
            0x81 => Self::ThermalReset,
            other => match ResetReason::from_code(other) {
                Some(r) => Self::Reset(r),
                None => Self::ColdPowerOn,
            },
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ColdPowerOn => "cold-power-on",
            Self::Reset(r) => r.as_str(),
            Self::UnexpectedReset => "unexpected-reset",
            Self::ThermalReset => "thermal-reset",
        }
    }

    pub const fn is_fault(self) -> bool {
        match self {
            Self::ColdPowerOn => false,
            Self::Reset(r) => r.is_fault(),
            Self::UnexpectedReset | Self::ThermalReset => true,
        }
    }
}

/// Classify the previous boot.  A software-persisted reason always wins:
/// the watchdog may legitimately expire while `safe_reset` is running.
pub fn classify_boot(scratch: Option<ScratchWord>, hw: HwResetEvidence) -> BootCause {
    match scratch {
        Some(ScratchWord { reason: Some(r), .. }) => BootCause::Reset(r),
        Some(ScratchWord { reason: None, .. }) => {
            if hw.watchdog {
                BootCause::Reset(ResetReason::Watchdog)
            } else if hw.thermal {
                BootCause::ThermalReset
            } else {
                BootCause::UnexpectedReset
            }
        }
        None => {
            if hw.watchdog {
                BootCause::Reset(ResetReason::Watchdog)
            } else if hw.thermal {
                BootCause::ThermalReset
            } else {
                BootCause::ColdPowerOn
            }
        }
    }
}

/// Consecutive fault resets at which the boot enters safe hold instead of
/// starting services again (Task 8; review platform-boot-time-power-19
/// "watchdog-reset with a boot-loop cap").
pub const BOOT_LOOP_LIMIT: u8 = 3;

pub fn next_streak(prev: Option<ScratchWord>, cause: BootCause) -> u8 {
    let prev_streak = match prev {
        Some(w) => w.streak,
        None => 0,
    };
    if cause.is_fault() {
        prev_streak.saturating_add(1)
    } else {
        0
    }
}

pub const fn boot_loop_tripped(streak: u8) -> bool {
    streak >= BOOT_LOOP_LIMIT
}

/// Why the kernel parks in a defined safe hold instead of resetting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldCause {
    /// HIPAA mode without a provisioned root seed: deterministic, a reset
    /// cannot fix it.
    SeedGate,
    /// `BOOT_LOOP_LIMIT` consecutive fault resets.
    BootLoop { last: BootCause, streak: u8 },
}

impl HoldCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SeedGate => "seed-gate",
            Self::BootLoop { .. } => "boot-loop",
        }
    }
}

// ── Reset record (.noinit detail, 128 bytes) ─────────────────────────────
pub const RECORD_BYTES: usize = 128;
pub const RECORD_MSG_BYTES: usize = 64;
pub const RECORD_CHECK_OFFSET: usize = 124;
/// "NXRR" little-endian.
pub const RECORD_MAGIC: u32 = 0x5252_584E;
pub const RECORD_VERSION: u16 = 1;

/// FNV-1a 32.  Integrity against torn writes and power-on garbage, not a
/// security MAC: the record carries no secret and is advisory evidence.
pub fn fnv1a32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Detail that rides along with the scratch word.  Layout (LE):
/// 0 magic u32 | 4 version u16 | 6 reason u8 | 7 core u8 | 8 esr u64 |
/// 16 elr u64 | 24 far u64 | 32 line u32 | 36 file_hash u32 | 40 msg_len u8 |
/// 41..105 msg | 105..124 zero | 124 fnv1a32(bytes[0..124]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetRecord {
    pub reason: ResetReason,
    pub core: u8,
    pub esr: u64,
    pub elr: u64,
    pub far: u64,
    pub line: u32,
    pub file_hash: u32,
    msg: [u8; RECORD_MSG_BYTES],
    msg_len: u8,
}

impl ResetRecord {
    pub const fn empty(reason: ResetReason) -> Self {
        Self {
            reason,
            core: 0,
            esr: 0,
            elr: 0,
            far: 0,
            line: 0,
            file_hash: 0,
            msg: [0; RECORD_MSG_BYTES],
            msg_len: 0,
        }
    }

    /// Store up to `RECORD_MSG_BYTES` of `text` (truncating, never failing).
    pub fn set_msg(&mut self, text: &[u8]) {
        let n = text.len().min(RECORD_MSG_BYTES);
        self.msg = [0; RECORD_MSG_BYTES];
        self.msg[..n].copy_from_slice(&text[..n]);
        self.msg_len = n as u8;
    }

    pub fn msg(&self) -> &[u8] {
        &self.msg[..self.msg_len as usize]
    }

    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut b = [0u8; RECORD_BYTES];
        b[0..4].copy_from_slice(&RECORD_MAGIC.to_le_bytes());
        b[4..6].copy_from_slice(&RECORD_VERSION.to_le_bytes());
        b[6] = self.reason.code();
        b[7] = self.core;
        b[8..16].copy_from_slice(&self.esr.to_le_bytes());
        b[16..24].copy_from_slice(&self.elr.to_le_bytes());
        b[24..32].copy_from_slice(&self.far.to_le_bytes());
        b[32..36].copy_from_slice(&self.line.to_le_bytes());
        b[36..40].copy_from_slice(&self.file_hash.to_le_bytes());
        b[40] = self.msg_len;
        b[41..41 + RECORD_MSG_BYTES].copy_from_slice(&self.msg);
        let sum = fnv1a32(&b[..RECORD_CHECK_OFFSET]);
        b[RECORD_CHECK_OFFSET..RECORD_BYTES].copy_from_slice(&sum.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8; RECORD_BYTES]) -> Option<Self> {
        let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let u64_at = |o: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(&b[o..o + 8]);
            u64::from_le_bytes(w)
        };
        if u32_at(0) != RECORD_MAGIC || u16::from_le_bytes([b[4], b[5]]) != RECORD_VERSION {
            return None;
        }
        if u32_at(RECORD_CHECK_OFFSET) != fnv1a32(&b[..RECORD_CHECK_OFFSET]) {
            return None;
        }
        let reason = ResetReason::from_code(b[6])?;
        let msg_len = b[40];
        if msg_len as usize > RECORD_MSG_BYTES {
            return None;
        }
        let mut msg = [0u8; RECORD_MSG_BYTES];
        msg.copy_from_slice(&b[41..41 + RECORD_MSG_BYTES]);
        Some(Self {
            reason,
            core: b[7],
            esr: u64_at(8),
            elr: u64_at(16),
            far: u64_at(24),
            line: u32_at(32),
            file_hash: u32_at(36),
            msg,
            msg_len,
        })
    }
}
```

In `src/kernel/mod.rs`, after the line `pub mod error;`, add:

```rust
pub mod fault_policy;
```

- [ ] **Step 4: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin fault_policy`. Expected: `test result: ok. 10 passed; 0 failed`.

- [ ] **Step 5: Check the bare-metal build.** Run `cargo check --target aarch64-unknown-none --no-default-features`. Expected: `Finished` with no new errors. A `dead_code` warning for the unused module is acceptable until Task 4.

- [ ] **Step 6: Commit.**

```bash
git -C /path/to/nexusai-os add src/kernel/fault_policy.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git -C /path/to/nexusai-os commit -m "feat(fault): pure reset-reason, record and boot-classification policy

Adds kernel::fault_policy: the scratch word and 128-byte reset record
that survive a warm reset, boot classification from persisted reason +
hardware evidence, and the boot-loop streak.  Host-mounted and tested.
Review: core-kernel-03, platform-boot-time-power-v05.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 2: Pure watchdog timing, pet policy and cross-core wait verdicts, plus the shared RK3588 register file

**Files:**
- Create: `boot/rk3588-skeleton/src/wdt_regs.rs`
- Modify: `src/kernel/fault_policy.rs` (append), `src/kernel/mod.rs` (next to the `boot_measurement` include, around lines 155-158)
- Test: `tests/kernel_unit_tests.rs` (append)

**Interfaces:**
- Consumes: Task 1 module.
- Produces: `wdt_regs::{WDT_NS_BASE, WDT_CR, WDT_TORR, WDT_CRR, WDT_COMP_PARAMS_1, WDT_CR_EN, WDT_CR_RMOD, DW_WDT_KICK, DW_WDT_CLK_HZ, SKELETON_TOP, torr_value, dw_wdt_period_ms, dw_wdt_top_for_ms, CRU_BASE, CRU_GLB_RST_ST, CRU_GLB_SRST_FST, CRU_GLB_RST_CON, GLB_SRST_FST_VALUE, CRU_CLKGATE_CON15, WDT0_CLK_UNGATE, PMU1GRF_BASE, PMU1GRF_OS_REG7, PMU1GRF_RST_STS, RESET_ROUTING}`; `fault_policy::{WATCHDOG_TIMEOUT_MS, MAIN_LOOP_STALL_SECS, BOOT_PHASE_MAX_SECS, HEALTHY_UPTIME_SECS, PET_INTERVAL_MS, PARALLEL_STALL_SECS, ProgressSource, PetDecision, PetInputs, pet_decision, ESB_TICK_NS, esb_preload_for_stage_ms, esb_total_ms, WorkerWait, worker_wait_verdict, drain_verdict}`.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
#[allow(dead_code)]
#[path = "../boot/rk3588-skeleton/src/wdt_regs.rs"]
mod wdt_regs_under_test;

#[cfg(test)]
mod wdt_regs_tests {
    use super::wdt_regs_under_test::*;

    #[test]
    fn wdt_regs_top_arithmetic_matches_dw_wdt() {
        // 2^(16+TOP) cycles of the 24 MHz tclk (Linux dw_wdt.c fixed TOPs).
        assert_eq!(dw_wdt_period_ms(12, DW_WDT_CLK_HZ), 11_184);
        assert_eq!(dw_wdt_period_ms(13, DW_WDT_CLK_HZ), 22_369);
        assert_eq!(dw_wdt_period_ms(15, DW_WDT_CLK_HZ), 89_478);
        assert_eq!(dw_wdt_top_for_ms(20_000, DW_WDT_CLK_HZ), 13);
        assert_eq!(dw_wdt_top_for_ms(1, DW_WDT_CLK_HZ), 0);
        assert_eq!(dw_wdt_top_for_ms(u32::MAX, DW_WDT_CLK_HZ), 15);
        assert_eq!(torr_value(13), 0xDD);
        assert_eq!(torr_value(SKELETON_TOP), 0xFF);
    }

    #[test]
    fn wdt_regs_addresses_trace_to_tfa_and_linux() {
        assert_eq!(WDT_NS_BASE, 0xFEAF_0000); // TF-A rk3588_def.h WDT_NS_BASE; rk3588-base.dtsi wdt@feaf0000
        assert_eq!(CRU_BASE + CRU_GLB_SRST_FST, 0xFD7C_0C08);
        assert_eq!(CRU_BASE + CRU_GLB_RST_ST, 0xFD7C_0C04);
        assert_eq!(CRU_BASE + CRU_GLB_RST_CON, 0xFD7C_0C10);
        assert_eq!(GLB_SRST_FST_VALUE, 0xFDB9);
        assert_eq!(CRU_CLKGATE_CON15, 0x83C); // RK3588_CLKGATE_CON(15)
        assert_eq!(WDT0_CLK_UNGATE, 0b11 << 16); // PCLK_WDT0 bit0 + TCLK_WDT0 bit1, value 0 = ungated
        assert_eq!(PMU1GRF_BASE + PMU1GRF_OS_REG7, 0xFD58_A21C);
        assert_eq!(PMU1GRF_BASE + PMU1GRF_RST_STS, 0xFD58_A230);
        assert!(RESET_ROUTING.contains(&(0xFD7C_0C10, 0xFFDF)));
        assert!(RESET_ROUTING.contains(&(0xFD58_6008, 0x0C00_0C00)));
        assert!(RESET_ROUTING.contains(&(0xFD58_A01C, 0x3000_3000)));
        assert_eq!(RESET_ROUTING.len(), 6);
    }
}

#[cfg(test)]
mod fault_policy_watchdog_tests {
    use super::fault_policy_under_test::*;

    const HZ: u64 = 24_000_000;

    fn base() -> PetInputs {
        PetInputs {
            now: 1_000 * HZ,
            freq_hz: HZ,
            boot_phase: false,
            boot_start: 0,
            last_main_loop: 1_000 * HZ,
            last_checkpoint: None,
            python_busy: false,
            interim_python_ok: true,
            reset_in_progress: false,
            stall_secs: MAIN_LOOP_STALL_SECS,
        }
    }

    #[test]
    fn fault_policy_pet_decision_table() {
        assert_eq!(pet_decision(&base()), PetDecision::Pet);
        // Main loop silent for stall_secs + 1: hold.
        let mut i = base();
        i.last_main_loop = i.now - (MAIN_LOOP_STALL_SECS + 1) * HZ;
        assert_eq!(pet_decision(&i), PetDecision::HoldMainLoopStalled);
        // ... unless a recent service_pump checkpoint proves progress.
        i.last_checkpoint = Some(i.now - HZ);
        assert_eq!(pet_decision(&i), PetDecision::Pet);
        i.last_checkpoint = Some(i.now - (MAIN_LOOP_STALL_SECS + 1) * HZ);
        assert_eq!(pet_decision(&i), PetDecision::HoldMainLoopStalled);
        // ... or the interim Python-busy rule (until SVC's VM hook lands).
        i.python_busy = true;
        assert_eq!(pet_decision(&i), PetDecision::Pet);
        i.interim_python_ok = false;
        assert_eq!(pet_decision(&i), PetDecision::HoldMainLoopStalled);
        // Reset in progress always holds.
        let mut r = base();
        r.reset_in_progress = true;
        assert_eq!(pet_decision(&r), PetDecision::HoldResetInProgress);
        // Boot phase: pet until the boot budget, then hold.
        let mut b = base();
        b.boot_phase = true;
        b.boot_start = b.now - (BOOT_PHASE_MAX_SECS - 1) * HZ;
        b.last_main_loop = 0;
        assert_eq!(pet_decision(&b), PetDecision::Pet);
        b.boot_start = b.now - (BOOT_PHASE_MAX_SECS + 1) * HZ;
        assert_eq!(pet_decision(&b), PetDecision::HoldBootOverrun);
    }

    #[test]
    fn fault_policy_pet_decision_future_stamp_is_fresh() {
        // A stamp "ahead" of now (read ordering across cores) is fresh,
        // never a u64 wrap that looks like a century of silence.
        let mut i = base();
        i.last_main_loop = i.now + 5 * HZ;
        assert_eq!(pet_decision(&i), PetDecision::Pet);
        let mut z = base();
        z.freq_hz = 0;
        z.last_main_loop = z.now;
        assert_eq!(pet_decision(&z), PetDecision::Pet);
    }

    #[test]
    fn fault_policy_pet_decision_codes_round_trip() {
        for d in [
            PetDecision::Pet,
            PetDecision::HoldMainLoopStalled,
            PetDecision::HoldBootOverrun,
            PetDecision::HoldResetInProgress,
        ] {
            assert_eq!(PetDecision::from_u8(d as u8), d);
            assert!(!d.as_str().is_empty());
        }
    }

    #[test]
    fn fault_policy_i6300esb_timing() {
        // QEMU hw/watchdog/wdt_i6300esb.c, 1 kHz scale: (preload << 15) * 30 ns.
        assert_eq!(ESB_TICK_NS, 983_040);
        assert_eq!(esb_preload_for_stage_ms(10_000), 10_173);
        assert_eq!(esb_total_ms(10_173), 20_000);
        assert_eq!(esb_preload_for_stage_ms(0), 1);
        assert_eq!(esb_preload_for_stage_ms(u32::MAX), 0xF_FFFF);
        assert_eq!(WATCHDOG_TIMEOUT_MS, 20_000);
    }

    #[test]
    fn fault_policy_worker_wait_verdicts() {
        let stall = PARALLEL_STALL_SECS * HZ;
        assert_eq!(worker_wait_verdict(8, 8, 0, 0, stall), WorkerWait::Done);
        assert_eq!(worker_wait_verdict(9, 8, 1, stall * 2, stall), WorkerWait::Done);
        assert_eq!(worker_wait_verdict(3, 8, 0, 10, stall), WorkerWait::Wait);
        assert_eq!(worker_wait_verdict(3, 8, 1, 10, stall), WorkerWait::AbandonDeadWorkers);
        assert_eq!(worker_wait_verdict(3, 8, 0, stall, stall), WorkerWait::Stalled);
        // Drain: a dead core holds at most one in_flight claim.
        assert_eq!(drain_verdict(0, 0, 0, stall), WorkerWait::Done);
        assert_eq!(drain_verdict(1, 1, 0, stall), WorkerWait::Done);
        assert_eq!(drain_verdict(2, 1, 0, stall), WorkerWait::Wait);
        assert_eq!(drain_verdict(2, 1, stall, stall), WorkerWait::Stalled);
    }
}
```

- [ ] **Step 2: Run them and watch them fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin wdt_regs`. Expected: compile error, `couldn't read .../boot/rk3588-skeleton/src/wdt_regs.rs`.

- [ ] **Step 3: Implement.** Create `boot/rk3588-skeleton/src/wdt_regs.rs`:

```rust
//! RK3588 watchdog + global-reset register facts (FAULT workstream,
//! 2026-09-29).  Single source of truth shared by the first stage
//! (`mod wdt_regs;`), the kernel (`kernel::wdt_regs` via `#[path]`, like
//! `boot_control`/`boot_measurement`) and the host tests.  Pure: constants
//! and arithmetic only — no MMIO, no asm!, no crate deps.
//!
//! Sources (every value is board-verify — see the FAULT plan's Board batch):
//!   * WDT base 0xFEAF_0000: TF-A plat/rockchip/rk3588/rk3588_def.h
//!     `WDT_NS_BASE`; mainline arch/arm64/boot/dts/rockchip/rk3588-base.dtsi
//!     `wdt: watchdog@feaf0000` ("rockchip,rk3588-wdt", "snps,dw-wdt",
//!     clocks TCLK_WDT0/PCLK_WDT0, GIC_SPI 315).
//!   * DW-WDT register map + fixed TOPs (period = 2^(16+TOP) tclk cycles),
//!     kick value 0x76: Linux drivers/watchdog/dw_wdt.c.
//!   * tclk_wdt0 parent xin24m, gate CLKGATE_CON(15) bit 1; pclk_wdt0 gate
//!     CLKGATE_CON(15) bit 0: Linux drivers/clk/rockchip/clk-rk3588.c.
//!   * CRU GLB_RST_ST 0xC04 / GLB_SRST_FST 0xC08 (value 0xFDB9) /
//!     GLB_RST_CON 0xC10: Linux drivers/clk/rockchip/clk.h RK3588_GLB_*,
//!     TF-A soc.h CRU_GLB_* + GLB_SRST_FST_CFG_VAL.
//!   * RESET_ROUTING: verbatim from TF-A soc.c `system_reset_init()` (minus
//!     the TSADC iomux line, which belongs to the SOAK thermal workstream).
//!     BL31 runs it on the BL31 chain; the first stage runs it on BOTH
//!     chains so a WDT expiry resets the SoC even when no BL31 is resident
//!     (image-orangepi-5b-llm).
//!   * PMU1GRF os_reg[n] at 0x200 + 4n, rst_sts at 0x230: U-Boot
//!     arch/arm/include/asm/arch-rockchip/grf_rk3588.h `struct rk3588_pmu1grf`;
//!     os_reg[2..5] carry DDR size (U-Boot drivers/ram/rockchip/sdram_rk3588.c),
//!     so the kernel uses os_reg[7] for its reset scratch word.
#![allow(dead_code)]

pub const WDT_NS_BASE: usize = 0xFEAF_0000;
pub const WDT_CR: usize = 0x00;
pub const WDT_TORR: usize = 0x04;
pub const WDT_CCVR: usize = 0x08;
pub const WDT_CRR: usize = 0x0C;
pub const WDT_STAT: usize = 0x10;
pub const WDT_EOI: usize = 0x14;
pub const WDT_COMP_PARAMS_1: usize = 0xF4;
pub const WDT_CR_EN: u32 = 1 << 0;
/// Response mode: 0 = system reset on expiry (what we want), 1 = IRQ first.
pub const WDT_CR_RMOD: u32 = 1 << 1;
pub const COMP_PARAMS_1_USE_FIX_TOP: u32 = 1 << 6;
pub const DW_WDT_KICK: u32 = 0x76;
pub const DW_WDT_CLK_HZ: u32 = 24_000_000;
/// First-stage timeout: the longest fixed TOP (~89.5 s) — covers SD load,
/// hashing, BL31 and early kmain until the kernel reprograms it.
pub const SKELETON_TOP: u8 = 15;

pub const fn torr_value(top: u8) -> u32 {
    let t = (top & 0xF) as u32;
    t | (t << 4)
}

pub const fn dw_wdt_period_ms(top: u8, clk_hz: u32) -> u64 {
    ((1u64 << (16 + (top & 0xF) as u64)) * 1000) / clk_hz as u64
}

/// Smallest fixed TOP whose period is >= `ms` (TOP 15 when none is).
pub fn dw_wdt_top_for_ms(ms: u32, clk_hz: u32) -> u8 {
    let mut top = 0u8;
    while top < 15 {
        if dw_wdt_period_ms(top, clk_hz) >= ms as u64 {
            return top;
        }
        top += 1;
    }
    15
}

pub const CRU_BASE: usize = 0xFD7C_0000;
pub const CRU_GLB_RST_ST: usize = 0xC04;
pub const CRU_GLB_SRST_FST: usize = 0xC08;
pub const CRU_GLB_RST_CON: usize = 0xC10;
pub const GLB_SRST_FST_VALUE: u32 = 0xFDB9;
pub const CRU_CLKGATE_CON15: usize = 0x800 + 15 * 4;
/// HIWORD write-enable for bits 0 (pclk_wdt0) and 1 (tclk_wdt0), data 0 = ungated.
pub const WDT0_CLK_UNGATE: u32 = 0b11 << 16;

pub const PMU1GRF_BASE: usize = 0xFD58_A000;
pub const PMU1GRF_OS_REG7: usize = 0x200 + 7 * 4;
pub const PMU1GRF_RST_STS: usize = 0x230;
pub const BUSSGRF_BASE: usize = 0xFD58_6000;
pub const PMU1SGRF_BASE: usize = 0xFD58_2000;

/// (absolute address, value) pairs, in TF-A `system_reset_init()` order.
pub const RESET_ROUTING: [(usize, u32); 6] = [
    // wdt_ns0~4 + tsadc trigger the FIRST global reset; global reset and
    // wdt trigger the pmu reset.
    (CRU_BASE + CRU_GLB_RST_CON, 0xFFDF),
    // BUSSGRF SGRF_SOC_CON(2): enable wdt_s, wdt_ns reset.
    (BUSSGRF_BASE + 2 * 4, 0x0C00_0C00),
    // PMU1GRF_SOC_CON(1): reset pulse width = 0xffff.
    (PMU1GRF_BASE + 1 * 4, 0xFFFF_FFFF),
    // PMU1SGRF_SOC_CON(0): enable first/tsadc/wdt reset OUTPUT (drives the
    // PMIC reset line — board-verify whether RK806 then restores rails).
    (PMU1SGRF_BASE + 0 * 4, 0x0007_0007),
    // PMU1GRF_SOC_CON(7): hold pmu1_grf + pmu1_ioc across the global reset
    // (this is what keeps PMU1GRF_OS_REG7, our scratch word, alive).
    (PMU1GRF_BASE + 7 * 4, 0x3000_3000),
    // PMU1SGRF_SOC_CON(14): pmu1sgrf hold.
    (PMU1SGRF_BASE + 14 * 4, 0x0020_0020),
];
```

Append to `src/kernel/fault_policy.rs`:

```rust
// ── Watchdog policy (Task 2) ─────────────────────────────────────────────

/// Hardware watchdog timeout the kernel programs (RK3588: TOP 13 = 22.4 s;
/// QEMU i6300esb: two 10 s stages).
pub const WATCHDOG_TIMEOUT_MS: u32 = 20_000;
/// Longest a single main-loop iteration may take before the IRQ-side petter
/// stops petting.  Covers `llm open` of a 1.5B pack (~17 s at 70 MB/s),
/// inference (12-15 s) and OTA writes (~60 s).  Owner decision #3.
pub const MAIN_LOOP_STALL_SECS: u64 = 180;
/// Boot (kmain until the main loop) budget, incl. an LLM auto-load.
pub const BOOT_PHASE_MAX_SECS: u64 = 300;
/// Uptime after which the boot-loop streak is cleared.
pub const HEALTHY_UPTIME_SECS: u64 = 300;
/// At most one pet MMIO sequence per second from the 500 Hz timer IRQ.
pub const PET_INTERVAL_MS: u64 = 1_000;
/// A parallel_for waiting this long on live workers is a stalled core
/// (NPU AXI stall class, review drivers-hardware-v02): escalate.
pub const PARALLEL_STALL_SECS: u64 = 30;

/// Who proved progress when the main loop could not (C-SVC mapping).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressSource {
    ServicePump = 1,
    PythonVmHook = 2,
    InferenceCallback = 3,
    GuiEventLoop = 4,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PetDecision {
    Pet = 0,
    HoldMainLoopStalled = 1,
    HoldBootOverrun = 2,
    HoldResetInProgress = 3,
}

impl PetDecision {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::HoldMainLoopStalled,
            2 => Self::HoldBootOverrun,
            3 => Self::HoldResetInProgress,
            _ => Self::Pet,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pet => "pet",
            Self::HoldMainLoopStalled => "hold-main-loop-stalled",
            Self::HoldBootOverrun => "hold-boot-overrun",
            Self::HoldResetInProgress => "hold-reset-in-progress",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PetInputs {
    pub now: u64,
    pub freq_hz: u64,
    pub boot_phase: bool,
    pub boot_start: u64,
    pub last_main_loop: u64,
    pub last_checkpoint: Option<u64>,
    pub python_busy: bool,
    pub interim_python_ok: bool,
    pub reset_in_progress: bool,
    pub stall_secs: u64,
}

/// "Petted only from a verified-healthy heartbeat" (review core-kernel-03):
/// the IRQ-side petter asks this every second.  `saturating_sub` makes a
/// stamp that lies ahead of `now` count as fresh.
pub fn pet_decision(i: &PetInputs) -> PetDecision {
    if i.reset_in_progress {
        return PetDecision::HoldResetInProgress;
    }
    let window = |secs: u64| secs.saturating_mul(i.freq_hz);
    if i.boot_phase {
        return if i.now.saturating_sub(i.boot_start) <= window(BOOT_PHASE_MAX_SECS) {
            PetDecision::Pet
        } else {
            PetDecision::HoldBootOverrun
        };
    }
    let stall = window(i.stall_secs);
    if i.now.saturating_sub(i.last_main_loop) <= stall {
        return PetDecision::Pet;
    }
    if let Some(cp) = i.last_checkpoint {
        if i.now.saturating_sub(cp) <= stall {
            return PetDecision::Pet;
        }
    }
    if i.python_busy && i.interim_python_ok {
        return PetDecision::Pet;
    }
    PetDecision::HoldMainLoopStalled
}

/// i6300esb 1 kHz-scale tick: (1 << 15) * 30 ns (QEMU hw/watchdog/wdt_i6300esb.c
/// `i6300esb_restart_timer`).
pub const ESB_TICK_NS: u64 = 983_040;

pub fn esb_preload_for_stage_ms(ms: u32) -> u32 {
    let p = (ms as u64 * 1_000_000 + ESB_TICK_NS - 1) / ESB_TICK_NS;
    if p == 0 {
        1
    } else if p > 0xF_FFFF {
        0xF_FFFF
    } else {
        p as u32
    }
}

/// Total expiry time of the two-stage i6300esb with both stages = `preload`.
pub fn esb_total_ms(preload: u32) -> u32 {
    ((preload as u64 * ESB_TICK_NS * 2) / 1_000_000) as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerWait {
    Done,
    Wait,
    AbandonDeadWorkers,
    Stalled,
}

/// parallel_for tile wait (review reliability-resilience-10).
pub fn worker_wait_verdict(
    completed: usize,
    total: usize,
    dead_workers: usize,
    waited_ticks: u64,
    stall_ticks: u64,
) -> WorkerWait {
    if completed >= total {
        WorkerWait::Done
    } else if dead_workers > 0 {
        WorkerWait::AbandonDeadWorkers
    } else if waited_ticks >= stall_ticks {
        WorkerWait::Stalled
    } else {
        WorkerWait::Wait
    }
}

/// in_flight drain: each dead core can hold at most one claim forever.
pub fn drain_verdict(in_flight: usize, dead_workers: usize, waited_ticks: u64, stall_ticks: u64) -> WorkerWait {
    if in_flight <= dead_workers {
        WorkerWait::Done
    } else if waited_ticks >= stall_ticks {
        WorkerWait::Stalled
    } else {
        WorkerWait::Wait
    }
}
```

In `src/kernel/mod.rs`, directly after the two lines `#[path = "../../boot/rk3588-skeleton/src/measurement.rs"]` / `pub mod boot_measurement;`, add:

```rust
// RK3588 DW-WDT + global-reset register facts, shared with the first stage
// and the host tests (FAULT 2026-09-29; same single-source pattern as
// boot_measurement above).  Pure constants — compiled on every target.
#[path = "../../boot/rk3588-skeleton/src/wdt_regs.rs"]
pub mod wdt_regs;
```

- [ ] **Step 4: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin wdt_regs`, then `... fault_policy`. Expected: `2 passed`, then `15 passed` (10 from Task 1 plus 5 new).

- [ ] **Step 5: Commit.**

```bash
git -C /path/to/nexusai-os add boot/rk3588-skeleton/src/wdt_regs.rs src/kernel/fault_policy.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git -C /path/to/nexusai-os commit -m "feat(fault): watchdog pet policy, i6300esb/DW-WDT timing, worker wait verdicts

wdt_regs.rs is the single source for the RK3588 DW-WDT at 0xFEAF0000,
CRU global reset and TF-A's system_reset_init() routing, shared by the
skeleton, kernel and host tests.  All addresses board-verify.
Review: platform-boot-time-power-05, reliability-resilience-10.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 3: Supervisor rewrite (pure): real restart hooks, quarantine, escalation, blackout, per-core liveness

**Files:**
- Rewrite: `src/kernel/supervisor.rs` (all 257 lines)
- Test: `tests/kernel_unit_tests.rs` (append)

**Interfaces:**
- Consumes: nothing.
- Produces: `ServiceId` (+`ServiceIo`, `ConsoleIo`), `SERVICE_COUNT = 8`, `ALL_SERVICES`, `ServiceState::as_str`, `ServicePolicy`, `POLICY`, `RestartHook`, `register_restart_hook`, `restart_hook`, `set_stall_exempt`, `stall_exempt`, `core_heartbeat`, `expect_core_heartbeat`, `BLACKOUT_SECS`, `CORE_STALL_SECS`, `SupervisorSummary { .., restart_mask, newly_quarantined_mask, escalation_mask, blackout_ticks, stalled_core_mask }`. `inject_fault` is available only with `cfg(any(test, feature = "fault-injection"))`.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/supervisor.rs"]
mod supervisor_under_test;

#[cfg(test)]
mod supervisor_policy_tests {
    use super::supervisor_under_test::*;
    use std::sync::Mutex;

    // The supervisor is a set of process-wide statics: serialise.
    static LOCK: Mutex<()> = Mutex::new(());
    const HZ: u64 = 1_000;

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        init(1);
        start_boot_services(1);
        for s in ALL_SERVICES {
            heartbeat(s, 1);
        }
        g
    }

    #[test]
    fn supervisor_policy_heartbeat_promotes_starting() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        init(0);
        start_boot_services(0);
        assert_eq!(state(ServiceId::ServiceIo), ServiceState::Starting);
        heartbeat(ServiceId::ServiceIo, 5);
        assert_eq!(state(ServiceId::ServiceIo), ServiceState::Running);
    }

    #[test]
    fn supervisor_policy_stall_without_hook_quarantines_and_critical_escalates() {
        let _g = fresh();
        // Keep everything else alive and tick every second (gaps < BLACKOUT_SECS,
        // so nothing is rebased); starve ServiceIo past its 10 s budget.
        let mut t = 1;
        let mut s1 = SupervisorSummary::default();
        while s1.stalls_detected == 0 && t < 12 * HZ {
            t += HZ;
            for s in ALL_SERVICES { if s != ServiceId::ServiceIo { heartbeat(s, t); } }
            s1 = tick(t, HZ);
        }
        assert_eq!(s1.stalls_detected, 1);
        assert!(t >= 10 * HZ, "stalled too early at {t}");
        assert_eq!(state(ServiceId::ServiceIo), ServiceState::Faulted);
        assert!(!s1.escalation);
        let t3 = t + HZ;
        for s in ALL_SERVICES { if s != ServiceId::ServiceIo { heartbeat(s, t3); } }
        let s2 = tick(t3, HZ);
        assert_eq!(state(ServiceId::ServiceIo), ServiceState::Quarantined);
        assert_eq!(s2.newly_quarantined_mask, ServiceId::ServiceIo.bit());
        assert!(s2.escalation);
        assert_eq!(s2.escalation_mask, ServiceId::ServiceIo.bit());
        assert_eq!(s2.restart_mask, 0, "no hook => never 'restarted' by relabelling");
    }

    #[test]
    fn supervisor_policy_non_critical_quarantine_does_not_escalate() {
        let _g = fresh();
        assert!(inject_fault(ServiceId::NpuRuntime, 2));
        let s = tick(3, HZ);
        assert_eq!(state(ServiceId::NpuRuntime), ServiceState::Quarantined);
        assert!(!s.escalation);
    }

    fn ok_hook(_now: u64) -> bool { true }

    #[test]
    fn supervisor_policy_hook_restarts_with_backoff_then_quarantines() {
        let _g = fresh();
        register_restart_hook(ServiceId::AgentControl, ok_hook);
        assert!(restart_hook(ServiceId::AgentControl).is_some());
        let max = POLICY[ServiceId::AgentControl.index()].max_restarts;
        let backoff = POLICY[ServiceId::AgentControl.index()].backoff_ms * HZ / 1000;
        let mut now = 10;
        for n in 0..max {
            assert!(inject_fault(ServiceId::AgentControl, now));
            // Before the backoff: stays Faulted.
            let early = tick(now + 1, HZ);
            assert_eq!(early.restart_mask, 0);
            now += backoff + 2;
            let s = tick(now, HZ);
            assert_eq!(s.restart_mask, ServiceId::AgentControl.bit(), "restart {n}");
            assert_eq!(state(ServiceId::AgentControl), ServiceState::Starting);
            heartbeat(ServiceId::AgentControl, now);
            assert_eq!(restart_count(ServiceId::AgentControl), n + 1);
        }
        assert!(inject_fault(ServiceId::AgentControl, now));
        let s = tick(now + backoff + 2, HZ);
        assert_eq!(state(ServiceId::AgentControl), ServiceState::Quarantined);
        assert_eq!(s.restart_mask, 0);
    }

    #[test]
    fn supervisor_policy_exempt_service_never_stalls() {
        let _g = fresh();
        set_stall_exempt(ServiceId::ServiceIo, true);
        let later = 1 + 60 * HZ;
        for s in ALL_SERVICES { if s != ServiceId::ServiceIo { heartbeat(s, later); } }
        // Ticks every second so no blackout masks the result.
        let mut t = 1;
        while t < later { t += HZ; let s = tick(t, HZ); assert_eq!(s.stalls_detected, 0); }
        set_stall_exempt(ServiceId::ServiceIo, false);
        // Leaving the exemption does not instantly trip: heartbeat was rebased.
        assert_eq!(tick(t + 1, HZ).stalls_detected, 0);
    }

    #[test]
    fn supervisor_policy_blackout_rebases_heartbeats() {
        let _g = fresh();
        let _ = tick(2, HZ);
        // The main loop was blocked 60 s (foreground Python / long command):
        // nobody could heartbeat, so nobody is blamed.
        let s = tick(2 + 60 * HZ, HZ);
        assert!(s.blackout_ticks >= 60 * HZ);
        assert_eq!(s.stalls_detected, 0);
        assert!(!s.escalation);
    }

    #[test]
    fn supervisor_policy_zero_freq_never_stalls() {
        let _g = fresh();
        let s = tick(u64::MAX / 2, 0);
        assert_eq!(s.stalls_detected, 0);
    }

    #[test]
    fn supervisor_policy_ota_manager_is_not_stall_monitored() {
        let _g = fresh();
        assert_eq!(POLICY[ServiceId::OtaManager.index()].stall_secs, 0);
        let mut t = 1;
        while t < 100 * HZ { t += HZ; for s in ALL_SERVICES { if s != ServiceId::OtaManager { heartbeat(s, t); } } let s = tick(t, HZ); assert_eq!(s.stalls_detected, 0); }
    }

    #[test]
    fn supervisor_policy_stall_budgets_exceed_blackout() {
        for p in POLICY {
            assert!(p.stall_secs == 0 || p.stall_secs > BLACKOUT_SECS);
        }
        assert!(POLICY[ServiceId::ServiceIo.index()].critical);
        assert!(POLICY[ServiceId::ConsoleIo.index()].critical);
        assert!(POLICY[ServiceId::CoreScheduler.index()].critical);
    }

    #[test]
    fn supervisor_policy_per_core_liveness() {
        let _g = fresh();
        expect_core_heartbeat(2, 1);
        expect_core_heartbeat(3, 1);
        let mut t = 1;
        while t < 31 * HZ {
            t += HZ;
            core_heartbeat(2, t);
            for s in ALL_SERVICES { heartbeat(s, t); }
            let _ = tick(t, HZ);
        }
        let s = tick(t + 1, HZ);
        assert_eq!(s.stalled_core_mask, 1 << 3);
    }
}
```

- [ ] **Step 2: Run them and watch them fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin supervisor_policy`. Expected: compile errors (`no variant ServiceIo`, `cannot find function register_restart_hook`, …).

- [ ] **Step 3: Implement.** Replace `src/kernel/supervisor.rs` with:

```rust
//! Service supervisor: stall detection, restart hooks, quarantine and
//! escalation (rewritten 2026-09-29, FAULT workstream).
//!
//! What it can and cannot see (review [core-kernel-v01],
//! [audit-logging-observability-10], [reliability-resilience-04/v03],
//! APPX platform-boot-time-power-v04):
//!   * It runs INSIDE core 0's cooperative loop, so it cannot detect a hung
//!     core 0 — that is the hardware watchdog's job (drivers::wdt, petted by
//!     kernel::fault only while the main loop makes progress).  When the
//!     loop itself was blocked (a foreground Python script, a long CLI
//!     command) tick() sees a BLACKOUT and rebases every heartbeat instead
//!     of blaming services it could not observe.
//!   * Heartbeats come from the code that did the work — never from the
//!     supervisor (the old task_supervisor self-heartbeated OtaManager and
//!     Telemetry, so neither could ever be seen stalled).
//!   * "Restart" means calling a registered RestartHook.  A service with no
//!     hook is never "restarted" by relabelling it (the old Faulted ->
//!     Starting flip): it goes to Quarantined, and a CRITICAL service in
//!     Quarantined escalates — main.rs task_supervisor turns that into
//!     kernel::fault::safe_reset_with(SupervisorEscalation).
//!   * Secondaries report per-core liveness through core_heartbeat(), never
//!     through the CoreScheduler id core 0 uses (review
//!     reliability-resilience-v03; only reachable with smp-secondary-tasks).
//!
//! Pure atomics, no `crate::` imports: host-mounted by tests/kernel_unit_tests.rs.

use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ServiceId {
    CoreScheduler = 0,
    NpuRuntime = 1,
    Telemetry = 2,
    OtaManager = 3,
    LlmRuntime = 4,
    AgentControl = 5,
    /// task_service_io: net, DHCP, sshd, gRPC, HTTPS/FHIR, MLLP, DICOM, 11073.
    ServiceIo = 6,
    /// task_console_io: UART + USB/virtio console input.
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

/// Indexed by ServiceId.  Every non-zero stall budget exceeds BLACKOUT_SECS
/// (host test supervisor_policy_stall_budgets_exceed_blackout).
pub const POLICY: [ServicePolicy; SERVICE_COUNT] = [
    // CoreScheduler: pulsed every main-loop dispatch + the 4 Hz heartbeat
    // task.  No hook: core 0 cannot restart itself.
    ServicePolicy { stall_secs: 30, backoff_ms: 1_000, max_restarts: 0, critical: true },
    // NpuRuntime: 1 Hz task.
    ServicePolicy { stall_secs: 20, backoff_ms: 5_000, max_restarts: 3, critical: false },
    // Telemetry: heartbeat after metrics::record_snapshot (4 Hz).
    ServicePolicy { stall_secs: 20, backoff_ms: 1_000, max_restarts: 4, critical: false },
    // OtaManager: boot-time restore/confirm only; state, never stall-checked.
    ServicePolicy { stall_secs: 0, backoff_ms: 2_000, max_restarts: 2, critical: false },
    // LlmRuntime: inference legally takes 12-15 s.
    ServicePolicy { stall_secs: 120, backoff_ms: 3_000, max_restarts: 3, critical: false },
    // AgentControl: 1 Hz task.
    ServicePolicy { stall_secs: 20, backoff_ms: 3_000, max_restarts: 3, critical: false },
    // ServiceIo: 20 Hz; every listener lives here.  Critical.
    ServicePolicy { stall_secs: 10, backoff_ms: 1_000, max_restarts: 0, critical: true },
    // ConsoleIo: 500 Hz; the local operator's only access.  Critical.
    ServicePolicy { stall_secs: 10, backoff_ms: 1_000, max_restarts: 0, critical: true },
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

const STOPPED: AtomicU8 = AtomicU8::new(ServiceState::Stopped as u8);
const ZERO_U64: AtomicU64 = AtomicU64::new(0);
const ZERO_U32: AtomicU32 = AtomicU32::new(0);
const FALSE: AtomicBool = AtomicBool::new(false);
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
    for c in 0..MAX_CORES {
        CORE_LAST_HEARTBEAT[c].store(now_ticks, Ordering::Release);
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
            for i in 0..SERVICE_COUNT {
                LAST_HEARTBEAT_TICKS[i].store(now_ticks, Ordering::Release);
            }
            for c in 0..MAX_CORES {
                CORE_LAST_HEARTBEAT[c].store(now_ticks, Ordering::Release);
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
                    let since = now_ticks.saturating_sub(LAST_START_TICKS[i].load(Ordering::Acquire));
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
        for c in 0..MAX_CORES {
            if expected & (1u32 << c) != 0 {
                let last = CORE_LAST_HEARTBEAT[c].load(Ordering::Acquire);
                if now_ticks.saturating_sub(last) >= CORE_STALL_SECS.saturating_mul(freq_hz) {
                    s.stalled_core_mask |= 1u32 << c;
                }
            }
        }
    }
    s
}
```

- [ ] **Step 4: Run the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin supervisor_policy`. Expected: `10 passed`.

- [ ] **Step 5: Check the bare-metal build.** Run `cargo check --target aarch64-unknown-none --no-default-features`. Expected: errors only in `src/main.rs`, where `task_supervisor_fault_injection` calls `inject_fault`, which is now gated. Temporary fix for this step only: in `src/main.rs`, put `#[cfg(feature = "fault-injection")]` on the `fn task_supervisor_fault_injection` item and on the `if scheduler.add_periodic(task_supervisor_fault_injection, …) { … }` statement (lines 3619-3629). Task 9 deletes both. Re-run the check. Expected: `Finished` (the unknown-feature cfg warning goes away once Task 4 adds the feature).

- [ ] **Step 6: Commit.**

```bash
git -C /path/to/nexusai-os add src/kernel/supervisor.rs src/main.rs tests/kernel_unit_tests.rs
git -C /path/to/nexusai-os commit -m "feat(supervisor): hooks-or-quarantine policy, critical escalation, blackout, per-core liveness

A Faulted service is restarted only through a registered hook; with no
hook it is quarantined, and a quarantined critical service (service-io,
console-io, core-scheduler) escalates.  A blocked main loop is a
blackout, not a stall.  inject_fault is test-only.
Review: core-kernel-03/v01/v05, platform-boot-time-power-12,
audit-logging-observability-10, reliability-resilience-04/v03.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 4: Fault core: persistence, `safe_reset`, `boot_init`, `reboot`/`shutdown` rewired, `fault status`, QEMU driver

**Files:**
- Create: `src/kernel/fault.rs`, `tools/qemu_fault_test.py`
- Rewrite: `src/kernel/power.rs`
- Modify: `src/kernel/psci.rs` (lines 35-82), `src/drivers/blk_dwmmc.rs` (after `prepare_for_reboot`, line 2360), `src/kernel/mod.rs`, `src/main.rs` (handoff decode ~2416-2440, before `arch::aarch64::enable_interrupts();` ~2192, main-loop comment ~4136), `src/kernel/cli.rs` (dispatch ~45929, `CLI_COMMAND_NAMES` ~2260, delegation tier ~16269), `Cargo.toml` (features), `Makefile` (feature vars near line 41; new target after `test-cli`)
- Test: `make test-fault-response` (QEMU)

**Interfaces:**
- Consumes: Tasks 1-3.
- Produces: `fault::{safe_reset, safe_reset_with, boot_init, last_boot_cause, last_reset_reason, boot_record, set_bl31_resident, bl31_resident, prepare_power_off, handle_cli}`, `psci::{system_reset_request, system_off_request}`, `blk_dwmmc::try_prepare_for_reboot`, Cargo features `fault-injection` and `fault-halt-debug`, Makefile `FAULT_FEATURE` and `test-fault-response`.

- [ ] **Step 1: Write the failing QEMU test.** Create `tools/qemu_fault_test.py`:

```python
#!/usr/bin/env python3
"""QEMU regression driver for the FAULT workstream (2026-09-29).

Boots the fault-injection kernel under qemu-system-aarch64 with the serial
console on stdio, drives CLI verbs, and checks the reset-reason contract
across guest resets:

  * NO -no-reboot: a guest reset (PSCI SYSTEM_RESET or the watchdog)
    re-enters the kernel with guest RAM intact, which is what carries the
    .noinit reset record across the reset (kernel::fault).
  * -device i6300esb -action watchdog=reset: the QEMU stand-in for the
    RK3588 DW-WDT (drivers::wdt).

Usage: tools/qemu_fault_test.py --kernel <elf> [--log <path>] [--only NAME]...
       tools/qemu_fault_test.py --kernel <elf> --seed-gate
Exit status 0 = every selected scenario passed.
"""
import argparse
import queue
import subprocess
import sys
import threading
import time

BANNER = "NexusAI OS: uart cli ready"
BOOT_TIMEOUT = 120.0
CONTEXT = {}


class Guest:
    def __init__(self, kernel, log_path, smp=4):
        self.cmd = [
            "qemu-system-aarch64", "-M", "virt", "-cpu", "cortex-a72",
            "-smp", str(smp), "-m", "512M",
            "-display", "none", "-monitor", "none",
            "-device", "virtio-gpu-pci",
            "-device", "i6300esb", "-action", "watchdog=reset",
            "-serial", "stdio", "-kernel", kernel,
        ]
        self.log = open(log_path, "a", encoding="utf-8") if log_path else None
        self.lines = queue.Queue()
        self.history = []
        self.proc = subprocess.Popen(
            self.cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT)
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        buf = bytearray()
        while True:
            ch = self.proc.stdout.read(1)
            if not ch:
                break
            if ch == b"\n":
                line = buf.decode("utf-8", "replace").rstrip("\r")
                buf.clear()
                if self.log:
                    self.log.write(line + "\n")
                    self.log.flush()
                self.history.append(line)
                self.lines.put(line)
            else:
                buf += ch

    def expect(self, needle, timeout):
        deadline = time.monotonic() + timeout
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AssertionError(
                    f"timed out after {timeout:.0f}s waiting for {needle!r}")
            try:
                line = self.lines.get(timeout=remaining)
            except queue.Empty:
                continue
            if needle in line:
                return line

    def expect_absent(self, needle, seconds):
        deadline = time.monotonic() + seconds
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            try:
                line = self.lines.get(timeout=remaining)
            except queue.Empty:
                return
            if needle in line:
                raise AssertionError(f"unexpected {needle!r}: {line}")

    def seen(self, needle):
        return any(needle in line for line in self.history)

    def send(self, command):
        self.proc.stdin.write(command.encode("ascii") + b"\n")
        self.proc.stdin.flush()

    def drain(self):
        while True:
            try:
                self.lines.get_nowait()
            except queue.Empty:
                return

    def close(self):
        self.proc.kill()
        self.proc.wait(timeout=10)
        if self.log:
            self.log.close()


def boot(guest):
    guest.expect(BANNER, BOOT_TIMEOUT)
    time.sleep(1.0)


def status_expect(guest, needle):
    guest.drain()
    guest.send("fault status")
    return guest.expect(needle, 20)


def scenario_operator_reboot(guest):
    if not guest.seen("nexusai: last reset: cold-power-on"):
        raise AssertionError("first boot did not report cold-power-on")
    status_expect(guest, "fault: last-reset=cold-power-on streak=0")
    guest.send("reboot")
    guest.expect("nexusai: safe-reset reason=operator", 30)
    boot(guest)
    status_expect(guest, "fault: last-reset=operator streak=0")


SCENARIOS = [
    ("operator_reboot", scenario_operator_reboot),
]


def run_seed_gate(args):
    guest = Guest(args.kernel, args.log)
    try:
        guest.expect("nexusai: SAFE-HOLD cause=seed-gate", BOOT_TIMEOUT)
        # The hold loop pets the watchdog: no reset for longer than one period.
        guest.expect_absent(BANNER, 30)
    except AssertionError as exc:
        print(f"test-fault-seed-gate: FAIL ({exc})", flush=True)
        return 1
    finally:
        guest.close()
    print("test-fault-seed-gate: PASS", flush=True)
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--log", default=None)
    ap.add_argument("--only", action="append", default=[])
    ap.add_argument("--seed-gate", action="store_true")
    args = ap.parse_args()
    CONTEXT["kernel"] = args.kernel
    CONTEXT["log"] = args.log
    if args.seed_gate:
        return run_seed_gate(args)
    selected = [(n, f) for (n, f) in SCENARIOS if not args.only or n in args.only]
    guest = Guest(args.kernel, args.log)
    failed = False
    try:
        boot(guest)
        for name, fn in selected:
            try:
                fn(guest)
                print(f"test-fault-response: {name}: PASS", flush=True)
            except AssertionError as exc:
                failed = True
                print(f"test-fault-response: {name}: FAIL ({exc})", flush=True)
                break  # later scenarios assume a booted guest in a known state
    finally:
        guest.close()
    if failed:
        return 1
    print("test-fault-response: PASS", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
```

Add to the `Makefile`. First, directly before the line `ALL_FEATURE_ARGS := $(FEATURE_ARGS) $(DISPLAY_FEATURE_ARGS) $(MODEM_FEATURE_ARGS) $(BOARD_FEATURE_ARGS)` (line 41), insert:

```make
# FAULT (2026-09-29): test-only kernel features (fault-injection,
# fault-halt-debug) — never in a shipped image.  Exported so the sub-make
# behind board image targets sees it (same trap as LLM_BOARD_FEATURE).
FAULT_FEATURE ?=
FAULT_FEATURE_ARGS := $(if $(FAULT_FEATURE),--features $(FAULT_FEATURE),)
export FAULT_FEATURE
```

Then change that `ALL_FEATURE_ARGS` line to:

```make
ALL_FEATURE_ARGS := $(FEATURE_ARGS) $(DISPLAY_FEATURE_ARGS) $(MODEM_FEATURE_ARGS) $(BOARD_FEATURE_ARGS) $(FAULT_FEATURE_ARGS)
```

After the `test-cli` recipe (it ends with `echo "test-cli: PASS"`), add:

```make
# FAULT workstream (2026-09-29): reset-reason / watchdog / safe-hold
# regression.  QEMU runs WITHOUT -no-reboot (a guest reset must re-enter the
# kernel with RAM — and the .noinit reset record — intact) and with the
# i6300esb PCI watchdog, the QEMU stand-in for the RK3588 DW-WDT.  Needs the
# fault-injection build (never shipped).  Same boot prerequisites as
# test-cli (provisioned FS seed + virtio-gpu build).
.PHONY: test-fault-response
test-fault-response:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu FAULT_FEATURE=fault-injection >/dev/null
	@mkdir -p $(STATE_DIR)
	@rm -f $(STATE_DIR)/fault-serial.log
	@$(PYTHON) tools/qemu_fault_test.py --kernel $(KERNEL_ELF) --log $(STATE_DIR)/fault-serial.log $(FAULT_TEST_ARGS)
```

- [ ] **Step 2: Run it and watch it fail.** Run `make test-fault-response`. Expected: the build fails (`unknown feature fault-injection`). If you stub the feature, the build succeeds but the driver fails with `test-fault-response: operator_reboot: FAIL (first boot did not report cold-power-on)`.

- [ ] **Step 3: Add the Cargo features.** In `Cargo.toml` `[features]`, directly after the line `smp-secondary-tasks = []` (line 126), add:

```toml
# FAULT workstream (2026-09-29, docs/superpowers/plans/2026-09-29-gap-fault-response.md).
# Test-only fault injection: the `fault inject ...` CLI verbs and the
# supervisor inject_fault() API.  NEVER in a shipped image (IEC 62304 §5.5 /
# ISO 13485 test-code segregation; review core-kernel-v05).
# `make test-fault-response` and the board fault batch enable it explicitly.
fault-injection = []
# DANGER — bring-up debugging only: panic / fatal trap HALT (the
# pre-2026-09-29 behaviour) instead of persist-and-reset, and the kernel
# never arms the hardware watchdog.  Pair with SKELETON_WDT=0 on RK3588
# images or the first-stage watchdog resets the halted board after ~89 s.
fault-halt-debug = []
```

- [ ] **Step 4: Rework PSCI.** In `src/kernel/psci.rs`, replace everything from the doc comment `/// PSCI_VERSION — the one PSCI call with no side effects` to the end of the file with:

```rust
/// PSCI_VERSION — the one PSCI call with no side effects (`fault status`
/// prints it when BL31 is resident).
///
/// History: board 2026-09-14 saw EVERY SMC after early boot — including
/// this one — die with TRAP_EC=0x21 / ESR=0x86000004 (level-0 translation
/// fault at the SMC).  Root cause (commit a932dda): the kernel mapped TF-A's
/// secure carve-out 0x0..0x110000 Normal-cacheable at EL1, so dirty NS lines
/// corrupted BL31.  vm.rs now leaves the carve-out invalid.  `reboot` goes
/// through kernel::fault::safe_reset, which falls back to the CRU global
/// soft reset if SYSTEM_RESET ever returns.
///
/// Returns the raw PSCI version word (major << 16 | minor); negative values
/// are PSCI error codes.  NEVER call on RK3588 without a resident BL31
/// (image-orangepi-5b-llm chain): the SMC then has no EL3 handler.
pub fn version() -> i32 {
    unsafe { smc_call(PSCI_0_2_FN_PSCI_VERSION, 0, 0, 0) }
}

pub fn cpu_on(cpu_id: u64, entry_point: u64, context_id: u64) -> Result<(), i32> {
    let result = unsafe { smc_call(PSCI_0_2_FN_CPU_ON, cpu_id, entry_point, context_id) };
    if result == 0 {
        Ok(())
    } else {
        Err(result)
    }
}

/// PSCI SYSTEM_OFF.  Returns only if the firmware refused (PSCI status).
pub fn system_off_request() -> i32 {
    unsafe { smc_call(PSCI_0_2_FN_SYSTEM_OFF, 0, 0, 0) }
}

pub fn system_off() -> ! {
    let _ = system_off_request();
    loop {
        core::hint::spin_loop();
    }
}

/// PSCI SYSTEM_RESET.  Must not return (PSCI 1.1 §5.10); if it does, the
/// caller (kernel::fault::platform_reset) falls through to its fallback.
pub fn system_reset_request() -> i32 {
    unsafe { smc_call(PSCI_0_2_FN_SYSTEM_RESET, 0, 0, 0) }
}

pub fn system_reset() -> ! {
    let _ = system_reset_request();
    loop {
        core::hint::spin_loop();
    }
}
```

- [ ] **Step 5: Add the SD try-lock variant.** In `src/drivers/blk_dwmmc.rs`, directly after the closing brace of `pub fn prepare_for_reboot()` (line 2360), add:

```rust
/// Fault-path variant of [`prepare_for_reboot`] (FAULT 2026-09-29): never
/// blocks.  `safe_reset` runs from panics and fatal traps, which may have
/// fired while THIS core held `DEVICE` — a plain `lock()` would deadlock the
/// reset path forever.  Returns `false` when the controller is busy (card
/// state unknown: it may stay at 1.8 V and need a power cycle).
pub fn try_prepare_for_reboot() -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        return true;
    }
    let Some(mut dev) = DEVICE.try_lock() else {
        return false;
    };
    if dev.vqmmc_1v8 {
        // SAFETY: device lock held; same GPIO/PMIC restore sequence as
        // prepare_for_reboot (lock-free MMIO + counter delays only).
        unsafe { dev.power_cycle_card() };
        dev.ready = false;
        INITIALIZED.store(false, Ordering::Release);
    }
    true
}
```

- [ ] **Step 6: Create `src/kernel/fault.rs`.**

```rust
//! Kernel fault response (FAULT workstream, 2026-09-29).
//!
//! One defined path for every way the kernel stops being trustworthy:
//!   panic / fatal trap / supervisor escalation / operator `reboot`
//!     -> persist the reason where it survives a warm reset
//!     -> scrub the root key, return the SD card to 3.3 V signalling
//!     -> reset through the path proven on the target
//! and one place (`boot_init`) where the next boot reads that evidence
//! back and prints it (the audit entry follows once the audit chain is up,
//! see emit_boot_audit).  Decisions live in `fault_policy` (pure,
//! host-tested); this file is the MMIO half.
//!
//! Persistence (two copies — neither alone is proven on silicon):
//!   * `.noinit` RAM (`NOINIT_FAULT`): scratch word + 128-byte record.  It
//!     survives a QEMU guest reset (RAM is not cleared; .noinit is NOLOAD).
//!     On RK3588 a warm reset re-runs the DDR init blob — DRAM survival is
//!     board-verify (Board batch A3).
//!   * RK3588: PMU1GRF_OS_REG7 (0xFD58_A21C) holds the scratch word.
//!     PMU1GRF is held across the first global reset by PMU1GRF_SOC_CON7
//!     (wdt_regs::RESET_ROUTING, from TF-A system_reset_init()).
//!     board-verify: the rkbin DDR blob leaves os_reg[7] alone (A1/A3).
//!
//! Reset path:
//!   * QEMU virt: PSCI SYSTEM_RESET over HVC.
//!   * RK3588 + resident BL31: PSCI SYSTEM_RESET over SMC (TF-A
//!     rockchip_soc_soft_reset: PLLs to slow mode, then CRU_GLB_SRST_FST).
//!   * RK3588 without BL31 (image-orangepi-5b-llm: the skeleton ERETs
//!     straight into the kernel; an SMC has no handler), or if PSCI
//!     returns: write 0xFDB9 to CRU_GLB_SRST_FST — exactly Linux's
//!     rockchip_restart_notify (drivers/clk/rockchip/clk.c).
//!   * Last resort: spin with IRQs masked; the armed hardware watchdog
//!     (drivers::wdt) resets the SoC.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use crate::drivers::uart::Uart;
use crate::kernel::fault_policy::{
    self, BootCause, HwResetEvidence, ResetReason, ResetRecord, ScratchWord, RECORD_BYTES,
};

#[repr(C, align(64))]
struct NoinitFault {
    scratch: u32,
    _pad: [u8; 60],
    record: [u8; RECORD_BYTES],
}

// .noinit: not cleared by the BSS zero pass (same pattern and 8 KiB
// reservation as memory_agent's ring: 7184 + 192 bytes < 8192, enforced by
// the linker ASSERT in linker.ld / linker_rk3588.ld).
#[used]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".noinit")]
static mut NOINIT_FAULT: NoinitFault = NoinitFault {
    scratch: 0,
    _pad: [0; 60],
    record: [0; RECORD_BYTES],
};

static RESET_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static BL31_RESIDENT: AtomicBool = AtomicBool::new(false);
static LAST_CAUSE: AtomicU8 = AtomicU8::new(0);
static STREAK: AtomicU8 = AtomicU8::new(0);
static HW_RST_RAW: AtomicU32 = AtomicU32::new(0);
static PMU1_RST_RAW: AtomicU32 = AtomicU32::new(0);
static RECORD_VALID: AtomicBool = AtomicBool::new(false);
static mut BOOT_RECORD: [u8; RECORD_BYTES] = [0; RECORD_BYTES];

fn clean_noinit() {
    let base = core::ptr::addr_of!(NOINIT_FAULT) as usize;
    crate::arch::aarch64::clean_data_cache_range(base, base + core::mem::size_of::<NoinitFault>());
}

fn scratch_read() -> u32 {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // SAFETY: PMU1GRF is inside the Device-nGnRnE peripheral window of
        // the RK3588 identity map (vm.rs, [0xF000_0000, 4 GiB)).
        let hw = unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_OS_REG7) as *const u32).read_volatile() };
        if ScratchWord::decode(hw).is_some() {
            return hw;
        }
    }
    // SAFETY: .noinit is mapped Normal memory (vm::ensure_noinit_mapped);
    // raw-place read, no reference to the static mut is formed.
    unsafe { core::ptr::addr_of!(NOINIT_FAULT.scratch).read_volatile() }
}

fn scratch_write(word: u32) {
    // SAFETY: as scratch_read.
    unsafe { core::ptr::addr_of_mut!(NOINIT_FAULT.scratch).write_volatile(word) };
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // SAFETY: as scratch_read; os_reg[7] is a plain RW scratch register.
        unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_OS_REG7) as *mut u32).write_volatile(word) };
    }
    clean_noinit();
}

fn record_write(rec: &ResetRecord) {
    let bytes = rec.encode();
    // SAFETY: as scratch_read.
    unsafe { core::ptr::addr_of_mut!(NOINIT_FAULT.record).write_volatile(bytes) };
    clean_noinit();
}

fn record_take_noinit() -> Option<ResetRecord> {
    // SAFETY: as scratch_read.
    let bytes = unsafe { core::ptr::addr_of!(NOINIT_FAULT.record).read_volatile() };
    // Invalidate: a record is attributed to exactly one boot.
    unsafe { core::ptr::addr_of_mut!(NOINIT_FAULT.record).write_volatile([0u8; RECORD_BYTES]) };
    ResetRecord::decode(&bytes)
}

pub fn set_bl31_resident(resident: bool) {
    BL31_RESIDENT.store(resident, Ordering::Release);
}

pub fn bl31_resident() -> bool {
    BL31_RESIDENT.load(Ordering::Acquire)
}

pub fn last_boot_cause() -> BootCause {
    BootCause::from_u8(LAST_CAUSE.load(Ordering::Acquire))
}

pub fn last_reset_reason() -> Option<ResetReason> {
    match last_boot_cause() {
        BootCause::Reset(r) => Some(r),
        _ => None,
    }
}

pub fn boot_record() -> Option<ResetRecord> {
    if !RECORD_VALID.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: written once in boot_init before RECORD_VALID is released.
    let bytes = unsafe { core::ptr::addr_of!(BOOT_RECORD).read() };
    ResetRecord::decode(&bytes)
}

fn hardware_evidence() -> HwResetEvidence {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // SAFETY: CRU and PMU1GRF are in the Device window; reads only.
        let glb = unsafe { ((r::CRU_BASE + r::CRU_GLB_RST_ST) as *const u32).read_volatile() };
        let pmu1 = unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_RST_STS) as *const u32).read_volatile() };
        HW_RST_RAW.store(glb, Ordering::Relaxed);
        PMU1_RST_RAW.store(pmu1, Ordering::Relaxed);
        fault_policy::decode_glb_rst_st(glb)
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        HwResetEvidence::default()
    }
}

fn clear_hardware_evidence() {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        // board-verify (A5): U-Boot/TRM do not state whether GLB_RST_ST is
        // write-1-to-clear; writing ones to a read-only register is benign,
        // and `fault status` re-reads it so the batch shows what stuck.
        unsafe { ((r::CRU_BASE + r::CRU_GLB_RST_ST) as *mut u32).write_volatile(0xFFFF) };
    }
}

/// Read back why the previous boot ended, before anything can fault again.
/// Called once from kmain right before interrupts are enabled.
pub fn boot_init(uart: &mut Uart) -> BootCause {
    let prev = ScratchWord::decode(scratch_read());
    let hw = hardware_evidence();
    let cause = fault_policy::classify_boot(prev, hw);
    let streak = fault_policy::next_streak(prev, cause);
    LAST_CAUSE.store(cause.to_u8(), Ordering::Release);
    STREAK.store(streak, Ordering::Release);
    if let Some(rec) = record_take_noinit() {
        // Only a record that matches the persisted reason belongs to this
        // reset — never attribute a stale record to a watchdog/power event.
        if matches!(cause, BootCause::Reset(r) if r == rec.reason) {
            // SAFETY: single-threaded early boot; published by RECORD_VALID.
            unsafe { core::ptr::addr_of_mut!(BOOT_RECORD).write(rec.encode()) };
            RECORD_VALID.store(true, Ordering::Release);
        }
    }
    scratch_write(ScratchWord::running(streak).encode());
    clear_hardware_evidence();
    uart.write(b"nexusai: last reset: ");
    uart.write(cause.as_str().as_bytes());
    uart.write(b" streak=");
    uart.write_dec(streak as u32);
    uart.write(b" hw=0x");
    uart.write_hex_u64(HW_RST_RAW.load(Ordering::Relaxed) as u64);
    uart.write_line("");
    cause
}

/// Scrub secrets and return the SD card to 3.3 V before power-off/reset.
pub fn prepare_power_off() {
    crate::kernel::key_hierarchy::seal_root_key_for_shutdown();
    #[cfg(feature = "blk-tf-sdmmc")]
    let _ = crate::drivers::blk_dwmmc::try_prepare_for_reboot();
}

pub fn safe_reset(reason: ResetReason) -> ! {
    let mut rec = ResetRecord::empty(reason);
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    safe_reset_with(rec)
}

/// Persist `rec`, scrub, reset.  Allocation-free and lock-free: callable
/// from the panic handler, the exception handler and IRQ-masked contexts.
pub fn safe_reset_with(rec: ResetRecord) -> ! {
    crate::arch::aarch64::disable_interrupts();
    if RESET_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        // Re-entered from inside the reset path (a trap in the SD/PMIC
        // prepare, a panic in a formatter): the first entry already
        // persisted a reason — go straight to the hardware.
        platform_reset();
    }
    crate::drivers::uart::begin_panic_uart();
    let mut uart = Uart::new();
    let streak = STREAK.load(Ordering::Acquire);
    scratch_write(ScratchWord { reason: Some(rec.reason), streak }.encode());
    record_write(&rec);
    crate::kernel::key_hierarchy::seal_root_key_for_shutdown();
    #[cfg(feature = "blk-tf-sdmmc")]
    if !crate::drivers::blk_dwmmc::try_prepare_for_reboot() {
        uart.write_line(
            "nexusai: safe-reset: sd controller busy — card may stay at 1.8 V (power-cycle if the board does not return)",
        );
    }
    uart.write(b"nexusai: safe-reset reason=");
    uart.write(rec.reason.as_str().as_bytes());
    uart.write_line("");
    uart.flush_tx();
    if cfg!(feature = "fault-halt-debug") {
        uart.write_line("nexusai: fault-halt-debug build — halting instead of resetting");
        uart.flush_tx();
        crate::drivers::uart::end_panic_uart();
        loop {
            crate::arch::aarch64::wait_for_event();
        }
    }
    platform_reset()
}

fn platform_reset() -> ! {
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        if BL31_RESIDENT.load(Ordering::Acquire) {
            let _ = crate::kernel::psci::system_reset_request();
        }
        // SAFETY: CRU is in the Device window; this write resets the SoC.
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            ((r::CRU_BASE + r::CRU_GLB_SRST_FST) as *mut u32).write_volatile(r::GLB_SRST_FST_VALUE);
        }
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        let _ = crate::kernel::psci::system_reset_request();
    }
    loop {
        core::hint::spin_loop();
    }
}

fn split_word(s: &[u8]) -> (&[u8], &[u8]) {
    let s = trim(s);
    match s.iter().position(|&b| b == b' ') {
        Some(i) => (&s[..i], trim(&s[i + 1..])),
        None => (s, &[]),
    }
}

fn trim(s: &[u8]) -> &[u8] {
    let start = s.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(s.len());
    let end = s.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(start, |e| e + 1);
    &s[start..end]
}

pub fn handle_cli(args: &[u8], uart: &mut Uart) {
    let (sub, _rest) = split_word(args);
    match sub {
        b"" | b"status" => write_status(uart),
        _ => uart.write_line("fault: usage: fault [status]"),
    }
}

fn write_status(uart: &mut Uart) {
    uart.write(b"fault: last-reset=");
    uart.write(last_boot_cause().as_str().as_bytes());
    uart.write(b" streak=");
    uart.write_dec(STREAK.load(Ordering::Acquire) as u32);
    uart.write_line("");
    #[cfg(feature = "soc-rk3588")]
    {
        use crate::kernel::wdt_regs as r;
        uart.write(b"fault: hw glb_rst_st(boot)=0x");
        uart.write_hex_u64(HW_RST_RAW.load(Ordering::Relaxed) as u64);
        uart.write(b" glb_rst_st(now)=0x");
        uart.write_hex_u64(unsafe { ((r::CRU_BASE + r::CRU_GLB_RST_ST) as *const u32).read_volatile() } as u64);
        uart.write(b" glb_rst_con=0x");
        uart.write_hex_u64(unsafe { ((r::CRU_BASE + r::CRU_GLB_RST_CON) as *const u32).read_volatile() } as u64);
        uart.write(b" pmu1_rst_sts=0x");
        uart.write_hex_u64(PMU1_RST_RAW.load(Ordering::Relaxed) as u64);
        uart.write(b" os_reg7=0x");
        uart.write_hex_u64(unsafe { ((r::PMU1GRF_BASE + r::PMU1GRF_OS_REG7) as *const u32).read_volatile() } as u64);
        uart.write_line("");
    }
    match boot_record() {
        Some(rec) => {
            uart.write(b"fault: record reason=");
            uart.write(rec.reason.as_str().as_bytes());
            uart.write(b" core=");
            uart.write_dec(rec.core as u32);
            uart.write(b" esr=0x");
            uart.write_hex_u64(rec.esr);
            uart.write(b" elr=0x");
            uart.write_hex_u64(rec.elr);
            uart.write(b" far=0x");
            uart.write_hex_u64(rec.far);
            uart.write(b" line=");
            uart.write_dec(rec.line);
            uart.write(b" file_hash=0x");
            uart.write_hex_u64(rec.file_hash as u64);
            uart.write(b" msg=");
            uart.write(rec.msg());
            uart.write_line("");
        }
        None => uart.write_line("fault: record none"),
    }
    let path: &[u8] = if !cfg!(feature = "soc-rk3588") {
        b"psci"
    } else if bl31_resident() {
        b"psci+cru-glb-srst"
    } else {
        b"cru-glb-srst"
    };
    uart.write(b"fault: reset-path=");
    uart.write(path);
    if !cfg!(feature = "soc-rk3588") || bl31_resident() {
        uart.write(b" psci_version=0x");
        uart.write_hex_u64(crate::kernel::psci::version() as u32 as u64);
    }
    uart.write_line("");
}
```

In `src/kernel/mod.rs`, directly after `pub mod error;`, add `pub mod fault;`. This leaves `pub mod fault;` before `pub mod fault_policy;`.

- [ ] **Step 7: Rewrite `src/kernel/power.rs`.** Replace the whole file with:

```rust
//! Scheduled power actions (`reboot` / `shutdown`).
//!
//! 2026-09-29 (FAULT): the SP805 "watchdog" that lived here is gone.  It was
//! never armed (no caller), and its base 0x0901_0000 is the PL031 RTC on QEMU
//! virt (qemu hw/arm/virt.c VIRT_RTC — arming it would have written RTCLR)
//! and plain DRAM on RK3588.  The real watchdogs are drivers::wdt, owned by
//! kernel::fault.  `reboot` goes through kernel::fault::safe_reset(Operator),
//! which persists the reason and uses the reset path proven on the target;
//! the 2026-09-14 reset_va/bl31_map/psci-version probes were retired after
//! a932dda root-caused the SMC abort (BL31 carve-out mapped at EL1).

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::kernel::psci;

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum PowerAction {
    None = 0,
    Shutdown = 1,
    Reboot = 2,
}

static ACTION: AtomicU8 = AtomicU8::new(PowerAction::None as u8);
static DEADLINE_TICKS: AtomicU64 = AtomicU64::new(0);

pub fn schedule_shutdown(delay_ticks: u64) {
    let now = crate::arch::aarch64::counter_value();
    DEADLINE_TICKS.store(now + delay_ticks, Ordering::Release);
    ACTION.store(PowerAction::Shutdown as u8, Ordering::Release);
}

pub fn schedule_reboot(delay_ticks: u64) {
    let now = crate::arch::aarch64::counter_value();
    DEADLINE_TICKS.store(now + delay_ticks, Ordering::Release);
    ACTION.store(PowerAction::Reboot as u8, Ordering::Release);
}

pub fn cancel() {
    ACTION.store(PowerAction::None as u8, Ordering::Release);
}

/// Main-loop hook: fire a scheduled action once its deadline passes.
pub fn poll() {
    let action_raw = ACTION.load(Ordering::Acquire);
    if action_raw == PowerAction::None as u8 {
        return;
    }
    if crate::arch::aarch64::counter_value() < DEADLINE_TICKS.load(Ordering::Acquire) {
        return;
    }
    match action_raw {
        1 => shutdown_now(),
        2 => crate::kernel::fault::safe_reset(crate::kernel::fault_policy::ResetReason::Operator),
        _ => {}
    }
}

fn shutdown_now() {
    let mut uart = crate::drivers::uart::Uart::new();
    // PSCI SYSTEM_OFF needs an EL3 runtime.  The image-orangepi-5b-llm
    // chain has none (the skeleton ERETs straight into the kernel), and an
    // SMC there has no handler — refuse instead of hanging (review
    // platform-boot-time-power-07: `shutdown` was as unverified as `reboot`).
    #[cfg(feature = "soc-rk3588")]
    if !crate::kernel::fault::bl31_resident() {
        uart.write_line(
            "nexusai: shutdown unsupported on this boot chain (no resident BL31 for PSCI SYSTEM_OFF); use `reboot`, or remove power",
        );
        ACTION.store(PowerAction::None as u8, Ordering::Release);
        return;
    }
    crate::kernel::fault::prepare_power_off();
    uart.write_line("nexusai: system power off now");
    uart.flush_tx();
    psci::system_off();
}
```

In `src/main.rs`, replace the comment above `kernel::power::poll();` in the main loop ("Power poll runs every iteration to service the watchdog and check scheduled shutdown/reboot deadlines.") with:

```rust
        // Scheduled `reboot` / `shutdown` deadlines.  The hardware watchdog
        // is NOT petted here — kernel::fault pets it from the timer IRQ,
        // gated on main-loop progress (FAULT 2026-09-29).
```

- [ ] **Step 8: Wire up kmain.** In `src/main.rs`:

(a) In the measured-boot `match kernel::boot_measurement::MeasurementHandoff::decode(&block)`, inside `Ok(handoff) => {`, add this as the first statement:

```rust
                // FAULT: PSCI is only usable when BL31 is resident; the
                // image-orangepi-5b-llm chain has no EL3 runtime.
                kernel::fault::set_bl31_resident(handoff.bl31_present);
```

(b) Directly before `arch::aarch64::enable_interrupts();` followed by `boot_info(&mut uart, "nexusai: interrupts enabled");` (~line 2192), insert:

```rust
    // FAULT (2026-09-29): read back why the previous boot ended (persisted
    // reset record + SoC reset status) before anything can fault again,
    // then mark this boot RUNNING.  Review platform-boot-time-power-v05.
    kernel::fault::boot_init(&mut uart);
```

- [ ] **Step 9: Add the CLI verb.** In `src/kernel/cli.rs`:

(a) In `CLI_COMMAND_NAMES`, after `b"shutdown",` (line 2261), add `b"fault",`.

(b) In the delegation-tier function, change the `if name == b"watch" || name == b"reboot" || name == b"shutdown"` condition (line 16268) so it also includes `|| name == b"fault"`. `fault` is Staged, like `reboot`: an agent must never inject faults or read crash records unattended.

(c) In the dispatch chain, directly before `} else if name == b"reboot" {` (line 45929), add:

```rust
    } else if name == b"fault" {
        crate::kernel::fault::handle_cli(args, uart);
```

- [ ] **Step 10: Run the QEMU test and confirm it passes.** Run `make test-fault-response`. Expected output includes `test-fault-response: operator_reboot: PASS` and `test-fault-response: PASS`. On failure, `.state/fault-serial.log` holds the transcript. If the second boot shows `last reset: cold-power-on`, QEMU cleared guest RAM on reset; report that to the owner as a blocker rather than weakening the assertion.

- [ ] **Step 11: Run the regression gates.** Run `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo build --target aarch64-unknown-none --features board-orangepi-5b`, then `make test-cli`. Expected: two `Finished`, then `test-cli: PASS`.

- [ ] **Step 12: Commit.**

```bash
git -C /path/to/nexusai-os add src/kernel/fault.rs src/kernel/power.rs src/kernel/psci.rs src/kernel/mod.rs src/drivers/blk_dwmmc.rs src/main.rs src/kernel/cli.rs Cargo.toml Makefile tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "feat(fault): persisted reset reason, safe_reset with CRU fallback, fault status

reboot now persists reason=operator (PMU1GRF_OS_REG7 on RK3588 + .noinit),
seals the root key, returns the SD card to 3.3 V and resets via PSCI
(BL31 chain) or CRU GLB_SRST_FST (no-BL31 chain / PSCI fallback).  The
next boot prints 'last reset: <cause>'.  Removes the never-armed SP805
driver, whose base is the QEMU PL031 RTC.  make test-fault-response.
Review: core-kernel-11, platform-boot-time-power-07/v05,
reliability-resilience-03.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 5: Allocation-free panic path into `safe_reset`, OOM and nested-panic safe

**Files:**
- Modify: `src/kernel/fault_policy.rs` (append `StackText`), `src/kernel/fault.rs` (add `on_panic`, the `inject` function, extend `handle_cli`), `src/main.rs` (`#[panic_handler]`, lines 4186-4226), `tools/qemu_fault_test.py`
- Test: `tests/kernel_unit_tests.rs`, `make test-fault-response`

**Interfaces:**
- Consumes: Task 4.
- Produces: `fault_policy::StackText<N>`, `fault::on_panic(&PanicInfo) -> !`, `fault inject {panic|oom|nested|clear-streak}` (only with `fault-injection`).

- [ ] **Step 1: Write the failing host test.** Append to `mod fault_policy_tests` in `tests/kernel_unit_tests.rs`:

```rust
    #[test]
    fn fault_policy_stack_text_truncates_without_alloc() {
        use core::fmt::Write;
        let mut t: StackText<16> = StackText::new();
        write!(t, "PANIC at {}:{}", "src/kernel/fault.rs", 42).unwrap();
        assert_eq!(t.as_bytes(), b"PANIC at src/ker");
        assert!(t.truncated());
        let mut s: StackText<64> = StackText::new();
        write!(s, "{}", "short").unwrap();
        assert_eq!(s.as_bytes(), b"short");
        assert!(!s.truncated());
    }
```

- [ ] **Step 2: Add the failing QEMU scenarios.** In `tools/qemu_fault_test.py`, add these functions before `SCENARIOS`, and add the entries `("panic", scenario_panic), ("oom", scenario_oom), ("nested_panic", scenario_nested_panic),` after the `operator_reboot` entry:

```python
def clear_streak(guest):
    guest.drain()
    guest.send("fault inject clear-streak")
    guest.expect("fault: streak cleared", 20)


def scenario_panic(guest):
    clear_streak(guest)
    guest.send("fault inject panic")
    guest.expect("PANIC raw loc=", 20)
    guest.expect("PANIC msg: fault-injection: operator-requested panic", 20)
    guest.expect("nexusai: safe-reset reason=panic", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=panic streak=1")
    guest.expect("msg=fault-injection: operator-requested panic", 10)


def scenario_oom(guest):
    clear_streak(guest)
    guest.send("fault inject oom")
    guest.expect("PANIC msg: memory allocation of", 20)
    guest.expect("nexusai: safe-reset reason=panic", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=panic")


def scenario_nested_panic(guest):
    clear_streak(guest)
    guest.send("fault inject nested")
    guest.expect("PANIC nested", 20)
    guest.expect("nexusai: safe-reset reason=panic", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=panic")
```

- [ ] **Step 3: Run the tests and watch them fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin fault_policy`. Expected: compile error, `cannot find struct StackText`. Then run `make test-fault-response FAULT_TEST_ARGS="--only panic"`. Expected: `panic: FAIL (timed out … 'fault: streak cleared')`.

- [ ] **Step 4: Implement `StackText`.** Append to `src/kernel/fault_policy.rs`:

```rust
/// Fixed-capacity `core::fmt::Write` sink for the panic path: formatting a
/// PanicInfo into it never touches the heap, so a panic raised while the
/// allocator lock is held (or an allocation failure) cannot hang or recurse
/// in the formatter (review core-kernel-v03, APPX core-kernel-v04).
pub struct StackText<const N: usize> {
    buf: [u8; N],
    len: usize,
    truncated: bool,
}

impl<const N: usize> StackText<N> {
    pub const fn new() -> Self {
        Self { buf: [0; N], len: 0, truncated: false }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

impl<const N: usize> core::fmt::Write for StackText<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = N - self.len;
        let take = s.len().min(room);
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        if take < s.len() {
            self.truncated = true;
        }
        Ok(())
    }
}
```

- [ ] **Step 5: Implement `on_panic` and injection.** Add to `src/kernel/fault.rs`:

```rust
static PANIC_DEPTH: AtomicU32 = AtomicU32::new(0);

/// The whole #[panic_handler] (main.rs keeps only its raw 'P' breadcrumb).
/// No heap, no locks: a nested panic (panic inside Display, OOM while the
/// allocator lock is held) skips formatting and resets.
pub fn on_panic(info: &core::panic::PanicInfo) -> ! {
    crate::arch::aarch64::disable_interrupts();
    let depth = PANIC_DEPTH.fetch_add(1, Ordering::AcqRel);
    crate::drivers::uart::begin_panic_uart();
    let mut uart = Uart::new();
    let mut rec = ResetRecord::empty(ResetReason::Panic);
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    if depth > 0 {
        uart.write_line("\r\nPANIC nested (panic inside the panic path) — resetting without formatting");
        rec.set_msg(b"nested panic");
        safe_reset_with(rec)
    }
    uart.write(b"\r\nPANIC raw loc=");
    if let Some(loc) = info.location() {
        uart.write(loc.file().as_bytes());
        uart.write(b":");
        uart.write_dec(loc.line());
        rec.line = loc.line();
        rec.file_hash = fault_policy::fnv1a32(loc.file().as_bytes());
    }
    uart.write_line("");
    let mut text: fault_policy::StackText<192> = fault_policy::StackText::new();
    let _ = core::fmt::write(&mut text, format_args!("{}", info.message()));
    uart.write(b"PANIC msg: ");
    uart.write(text.as_bytes());
    uart.write_line("");
    rec.set_msg(text.as_bytes());
    safe_reset_with(rec)
}

#[cfg_attr(not(feature = "fault-injection"), allow(dead_code))]
fn parse_u64(s: &[u8]) -> Option<u64> {
    let s = trim(s);
    if s.is_empty() {
        return None;
    }
    let mut v: u64 = 0;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(v)
}

#[cfg(feature = "fault-injection")]
fn inject(args: &[u8], uart: &mut Uart) {
    let (kind, rest) = split_word(args);
    let _ = parse_u64(rest);
    match kind {
        b"panic" => panic!("fault-injection: operator-requested panic"),
        b"oom" => {
            // Same path a real allocation failure takes: the stable no_std
            // default alloc-error handler panics.
            let layout = core::alloc::Layout::from_size_align(1usize << 40, 16)
                .unwrap_or(core::alloc::Layout::new::<u64>());
            alloc::alloc::handle_alloc_error(layout)
        }
        b"nested" => {
            struct Boom;
            impl core::fmt::Display for Boom {
                fn fmt(&self, _f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    panic!("fault-injection: panic inside the panic formatter")
                }
            }
            panic!("{}", Boom)
        }
        b"clear-streak" => {
            STREAK.store(0, Ordering::Release);
            scratch_write(ScratchWord::running(0).encode());
            uart.write_line("fault: streak cleared");
        }
        _ => uart.write_line("fault: inject <panic|oom|nested|clear-streak>"),
    }
}
```

Replace `handle_cli` in `src/kernel/fault.rs` with:

```rust
pub fn handle_cli(args: &[u8], uart: &mut Uart) {
    let (sub, rest) = split_word(args);
    match sub {
        b"" | b"status" => write_status(uart),
        #[cfg(feature = "fault-injection")]
        b"inject" => inject(rest, uart),
        _ => {
            let _ = rest;
            uart.write_line(if cfg!(feature = "fault-injection") {
                "fault: usage: fault [status] | fault inject <kind>"
            } else {
                "fault: usage: fault [status]"
            })
        }
    }
}
```

- [ ] **Step 6: Delegate the panic handler.** In `src/main.rs`, replace the body of `fn panic(info: &PanicInfo) -> !` (from `let mut uart = drivers::uart::Uart::new();` through the final `loop { core::hint::spin_loop(); }`) so that the function reads:

```rust
#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Raw, core::fmt-free breadcrumb FIRST. The pretty printer below uses
    // alloc::format! — the exact machinery currently frozen in the rk3588
    // input bug — so without this line a panic during that freeze (or any
    // future fmt/alloc breakage) dies with zero output.
    #[cfg(feature = "soc-rk3588")]
    unsafe {
        core::ptr::write_volatile(0xFEB5_0000 as *mut u32, b'P' as u32);
    }
    // FAULT (2026-09-29): allocation-free formatting, persisted reset record,
    // safe reset (review core-kernel-03/v03, reliability-resilience-02,
    // audit-logging-observability-09).  The audit entry is written on the
    // NEXT boot from the persisted record (fault::emit_boot_audit) — the old
    // log_security() here was queued and never flushed.
    kernel::fault::on_panic(info)
}
```

The breadcrumb comment above mentions `alloc::format!`. Update its second sentence to "The formatter in kernel::fault::on_panic is allocation-free, but this raw byte still proves the handler was entered even if the UART lock is wedged." Keep the first sentence and the date.

- [ ] **Step 7: Run all the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin fault_policy`. Expected: `16 passed`. Then run `make test-fault-response`. Expected: `operator_reboot: PASS`, `panic: PASS`, `oom: PASS`, `nested_panic: PASS`, `test-fault-response: PASS`.

- [ ] **Step 8: Commit.**

```bash
git -C /path/to/nexusai-os add src/kernel/fault_policy.rs src/kernel/fault.rs src/main.rs tests/kernel_unit_tests.rs tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "feat(fault): allocation-free panic handler that persists and resets

Panic formatting goes into a fixed stack buffer; a nested panic (or an
OOM panic) skips formatting.  Every panic persists file hash, line and
message, then takes safe_reset.  fault inject panic|oom|nested under the
test-only fault-injection feature.
Review: core-kernel-v03, APPX core-kernel-v04, reliability-resilience-02.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 6: Fatal traps, SError and native MicroPython fatals route to `safe_reset`; boot.S stops silently skipping traps

**Files:**
- Modify: `src/boot.S` (lines 319-348 and 395-427), `src/kernel/interrupts.rs` (the `CORE=` print ~lines 180-182; the tail at 498-505), `src/arch/aarch64.rs` (after `restore_daif`), `src/kernel/fault.rs` (`note_core_faulted`, `faulted_core_mask`, `nexusai_fatal`, SError handling in `boot_init`, injection arms), `src/main.rs` (`kmain_secondary` after `kernel::vm::bootstrap_secondary();`), `micropython_port/nexusai_mp.c` (lines 263-300 and 1050-1057), `tools/qemu_fault_test.py`
- Test: `make test-fault-response`, `make test-python` (MicroPython regression)

**Interfaces:**
- Consumes: Tasks 4-5.
- Produces: `fault::{note_core_faulted, faulted_core_mask}`, `extern "C" fn nexusai_fatal(kind: u32, detail: u64) -> !`, `aarch64::{serror_pending, unmask_serror}`, `fault inject {brk|abort}`.

- [ ] **Step 1: Add the failing QEMU scenarios.** In `tools/qemu_fault_test.py`, add the following and the entries `("brk", scenario_brk), ("data_abort", scenario_data_abort),` after `nested_panic`:

```python
def scenario_brk(guest):
    # LLVM lowers UB traps and aborts to BRK; boot.S used to SKIP them and
    # resume at LR (review core-kernel-06).  Now fatal.
    clear_streak(guest)
    guest.send("fault inject brk")
    guest.expect("TRAP_EC=0x3c", 20)
    guest.expect("nexusai: safe-reset reason=fatal-trap", 30)
    boot(guest)
    status_expect(guest, "fault: last-reset=fatal-trap")
    guest.expect("esr=0x00000000F2000001", 10)


def scenario_data_abort(guest):
    clear_streak(guest)
    guest.send("fault inject abort")
    guest.expect("TRAP_EC=0x25", 20)
    guest.expect("nexusai: safe-reset reason=fatal-trap", 30)
    boot(guest)
    status_expect(guest, "fault: last-reset=fatal-trap")
    guest.expect("far=0x0000008000000000", 10)
```

- [ ] **Step 2: Run it and watch it fail.** Run `make test-fault-response FAULT_TEST_ARGS="--only brk"`. Expected: `brk: FAIL`. The CLI prints the usage line, because `brk` is not an injection kind yet.

- [ ] **Step 3: Narrow the boot.S recovery set.** In `src/boot.S` `exception_current_el_spx_entry`, replace everything from `    cmp     x16, #0x3C` down to and including `    b       .Lxcpt_recover_unknown_ec` (lines 322-348) with:

```asm
    // FAULT (2026-09-29, review core-kernel-06): only three same-EL
    // synchronous exceptions are recoverable, and none of them hides a bug:
    //   0x07 FP/SIMD access trap  -> enable CPACR.FPEN, retry the insn
    //   0x01 trapped WFI/WFE      -> skip the hint (ELR+4; never LR)
    //   0x33 software step        -> clear SS, resume
    // Everything else — BRK 0x3C (LLVM's UB-trap/abort lowering), BKPT
    // 0x38, trapped MSR/MRS 0x18 (a skipped read leaves its destination
    // stale), CP15/LDC 0x03/0x05/0x06, FP exceptions 0x08/0x2C, breakpoint
    // 0x31, watchpoint 0x35, unknown ECs — is FATAL: full dump, persisted
    // reset record, kernel::fault::safe_reset.  The old skip-and-resume-at-LR
    // heuristic let corrupted execution continue silently.
    cmp     x16, #0x07
    b.eq    .Lxcpt_recover_fp_enable          // FP/SIMD access trap — enable and retry
    cmp     x16, #0x01
    b.eq    .Lxcpt_recover_skip_hint          // Trapped WFI/WFE — skip the hint only
    cmp     x16, #0x33
    b.eq    .Lxcpt_recover_swstep             // SW step same EL — clear SS and resume
    b       .Lxcpt_no_lowptr_recover
```

Then replace everything from `.Lxcpt_recover_advance_elr:` down to and including the two lines `.Lxcpt_recover_unknown_ec:` … `    b       .Lxcpt_no_lowptr_recover` (lines 395-427) with:

```asm
.Lxcpt_recover_skip_hint:
    // Trapped WFI/WFE: the hint has no architectural side effect to lose,
    // so resume at the next instruction.
    mrs     x16, elr_el1
    add     x16, x16, #4
    msr     elr_el1, x16
    ldr     x18, [sp, #16]
    ldp     x16, x17, [sp], #32
    eret
```

The `.Lxcpt_data_abort_path` … `.Lxcpt_recover_nontxt_marker:` label block that branches to `.Lxcpt_no_lowptr_recover` stays unchanged. Verify with `grep -n 'advance_elr\|recover_unknown_ec\|recover_skip_one\|recover_done' src/boot.S`. Expected: no output.

- [ ] **Step 4: Add the SError helpers.** In `src/arch/aarch64.rs`, after `pub fn restore_daif`, add:

```rust
/// ISR_EL1.A (bit 8): an SError is pending on this core.
pub fn serror_pending() -> bool {
    let isr: u64;
    // Safety: ISR_EL1 read, EL1-permitted, no side effects.
    unsafe {
        core::arch::asm!("mrs {0}, isr_el1", out(reg) isr, options(nomem, nostack, preserves_flags));
    }
    isr & (1 << 8) != 0
}

/// Clear PSTATE.A so asynchronous external aborts are TAKEN (vector 0x380 ->
/// exception_no_recover_entry -> fatal dump -> safe_reset) instead of pended
/// forever (review APPX core-kernel-v02: boot.S masks D/A/I/F at entry and
/// enable_interrupts only ever cleared I+F).
pub fn unmask_serror() {
    // Safety: DAIF write, EL1-permitted.
    unsafe {
        core::arch::asm!("msr daifclr, #0b0100", options(nomem, nostack, preserves_flags));
        core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
    }
}
```

- [ ] **Step 5: Add the fault core additions.** Add to `src/kernel/fault.rs`:

```rust
static FAULTED_CORES: AtomicU32 = AtomicU32::new(0);
static SERROR_LEFT_MASKED: AtomicBool = AtomicBool::new(false);

/// Called by exception_default_handler before it resets (or, in
/// fault-halt-debug builds, parks) — lets llm_workers abandon a job a dead
/// worker can never finish (review reliability-resilience-10).
pub fn note_core_faulted(core: usize) {
    if core < 32 {
        FAULTED_CORES.fetch_or(1u32 << core, Ordering::AcqRel);
    }
}

pub fn faulted_core_mask() -> u32 {
    FAULTED_CORES.load(Ordering::Acquire)
}

/// C entry for unrecoverable native faults in the MicroPython port
/// (`nlr_jump_fail`, `nexusai_assert_fail`) — review APPX
/// reliability-resilience-v05: they used to spin in WFI with no output.
/// kind: 1 = nlr_jump_fail, 2 = assert.  detail: NLR value / source line.
#[no_mangle]
pub extern "C" fn nexusai_fatal(kind: u32, detail: u64) -> ! {
    crate::arch::aarch64::disable_interrupts();
    let mut rec = ResetRecord::empty(ResetReason::Panic);
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    rec.far = detail;
    let what: &[u8] = match kind {
        1 => b"micropython nlr_jump_fail",
        2 => b"micropython assert",
        _ => b"native fatal",
    };
    rec.set_msg(what);
    crate::drivers::uart::begin_panic_uart();
    let mut uart = Uart::new();
    uart.write(b"\r\nFATAL native: ");
    uart.write(rec.msg());
    uart.write(b" detail=0x");
    uart.write_hex_u64(detail);
    uart.write_line("");
    safe_reset_with(rec)
}

fn serror_init(uart: &mut Uart) {
    if crate::arch::aarch64::serror_pending() {
        // An SError latched before this point (e.g. an early MMIO probe of
        // an unclocked block) would fire the instant we unmask, and would
        // then fire on every boot: leave A masked, say so, keep booting.
        SERROR_LEFT_MASKED.store(true, Ordering::Release);
        uart.write_line("nexusai: serror: pending at boot (ISR_EL1.A=1) — left masked; see `fault status`");
    } else {
        crate::arch::aarch64::unmask_serror();
        uart.write_line("nexusai: serror: unmasked (asynchronous external aborts are fatal)");
    }
}
```

In `boot_init`, directly before the final `cause` expression, add `serror_init(uart);`. In `write_status`, before the `let path` line, add:

```rust
    let serror: &[u8] = if SERROR_LEFT_MASKED.load(Ordering::Acquire) {
        b"masked-pending-at-boot"
    } else {
        b"unmasked"
    };
    uart.write(b"fault: serror=");
    uart.write(serror);
    uart.write(b" faulted_cores=0x");
    uart.write_hex_u64(faulted_core_mask() as u64);
    uart.write_line("");
```

In `inject`, add these arms before the `_ =>` arm, and change the usage text to `"fault: inject <panic|oom|nested|brk|abort|clear-streak>"`:

```rust
        b"brk" => {
            // SAFETY: deliberate BRK #1 — ESR 0xF2000001, now fatal.
            unsafe { core::arch::asm!("brk #0x1") };
        }
        b"abort" => {
            // 0x80_0000_0000 is just past the 39-bit TTBR0 range (T0SZ=25):
            // a translation-fault data abort on QEMU and RK3588 alike.
            // SAFETY: deliberately faulting read.
            let _ = unsafe { core::ptr::read_volatile(0x0000_0080_0000_0000usize as *const u64) };
        }
```

- [ ] **Step 6: Route the exception handler.** In `src/kernel/interrupts.rs` `exception_default_handler`:

(a) Replace `uart.write_dec((core_id & 0xFF) as u32);` with:

```rust
    // Logical core id (Aff0|Aff1): RK3588 numbers cores in Aff1, so the
    // raw `mpidr & 0xFF` printed CORE=0 for every core on the board.
    uart.write_dec(crate::arch::aarch64::get_core_id() as u32);
```

(b) Replace the tail, from `    // Release the UART gate so a surviving primary …` to the end of the function, with:

```rust
    // FAULT (2026-09-29): a fatal trap is a defined fault response, not a
    // park (review core-kernel-03, reliability-resilience-02,
    // audit-logging-observability-09).  Every EC — not only the data aborts
    // the memory agent captured above — lands in the persisted reset record;
    // the next boot prints and audits it.  fault-halt-debug builds park
    // inside safe_reset_with after releasing the UART, so a surviving
    // primary keeps its console (the pre-2026-09-29 behaviour).
    let mut rec = crate::kernel::fault_policy::ResetRecord::empty(
        crate::kernel::fault_policy::ResetReason::FatalTrap,
    );
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    rec.esr = esr;
    rec.elr = elr;
    rec.far = far;
    crate::kernel::fault::note_core_faulted(rec.core as usize);
    crate::kernel::fault::safe_reset_with(rec)
}
```

The `b .Lhang` after `bl exception_default_handler` in `src/boot.S` stays. It is unreachable now, but it is still the correct fallback.

- [ ] **Step 7: Unmask SError on the secondaries.** In `src/main.rs` `kmain_secondary`, directly after `kernel::vm::bootstrap_secondary();`, add:

```rust
    // FAULT (2026-09-29, APPX core-kernel-v02): take SErrors on this core
    // too, unless one is already latched (see fault::serror_init).
    if !arch::aarch64::serror_pending() {
        arch::aarch64::unmask_serror();
    }
```

- [ ] **Step 8: Route the MicroPython fatals.** In `micropython_port/nexusai_mp.c`:

(a) Directly after the line `extern void nexusai_uart_write_bytes(const unsigned char *buf, unsigned int len);` (line 254), add:

```c
// FAULT (2026-09-29): unrecoverable native faults persist a reset record and
// take the kernel's safe-reset path (kernel::fault::nexusai_fatal) instead of
// spinning in WFI with no output (review APPX reliability-resilience-v05).
extern void nexusai_fatal(unsigned int kind, unsigned long long detail) __attribute__((noreturn));
```

(b) In `nexusai_assert_fail`, replace the final `for (;;) { __asm__ volatile("wfi"); }` with `nexusai_fatal(2u, (unsigned long long)line);`. Also update the function's header comment: the WFI halt becomes "then hands over to the kernel's safe-reset path".

(c) Replace the whole `nlr_jump_fail` function with:

```c
// Called by the NLR system when a jump fails fatally (no matching handler).
__attribute__((noreturn)) void nlr_jump_fail(void *val) {
    nexusai_fatal(1u, (unsigned long long)(uintptr_t)val);
}
```

- [ ] **Step 9: Run the tests and confirm they pass.** Run `make test-fault-response`. Expected: every earlier scenario plus `brk: PASS` and `data_abort: PASS`. Then run `make test-python`, which rebuilds MicroPython with the new C symbol reference. Expected: its usual PASS summary. Then run `cargo build --target aarch64-unknown-none --features board-orangepi-5b`. Expected: `Finished`.

- [ ] **Step 10: Commit.**

```bash
git -C /path/to/nexusai-os add src/boot.S src/kernel/interrupts.rs src/arch/aarch64.rs src/kernel/fault.rs src/main.rs micropython_port/nexusai_mp.c tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "fix(traps): BRK/trapped-sysreg/FP traps are fatal; traps, SErrors and MP fatals reset

boot.S recovers only FP-enable, WFI/WFE-hint and single-step; the silent
skip-and-resume-at-LR path is gone.  exception_default_handler records
ESR/ELR/FAR for every EC and takes safe_reset.  SError is unmasked
unless already pending at boot.  nlr_jump_fail/assert route to
nexusai_fatal.  CORE= now prints the logical core id on RK3588.
Review: core-kernel-06, APPX core-kernel-v02, APPX reliability-resilience-v05.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 7: Hardware watchdog: RK3588 DW-WDT and QEMU i6300esb, armed at boot, petted from the timer IRQ only on proven progress

**Files:**
- Create: `src/drivers/wdt.rs`
- Modify: `src/drivers/mod.rs` (after `pub mod vta_insn;`, line 159), `src/drivers/pci.rs` (after `write_u16`, line 212), `src/kernel/fault.rs` (petting state, `arm_watchdog`, `on_timer_irq`, `note_main_loop_progress`, `note_checkpoint`, `end_boot_phase`, `watchdog_armed`, `boot_init`, status, injection), `src/kernel/interrupts.rs` (timer branch, lines 125-128), `src/main.rs` (main-loop entry ~4065 and loop top), `tools/qemu_fault_test.py`
- Test: `make test-fault-response`

**Interfaces:**
- Consumes: Tasks 2, 4, 6.
- Produces: `drivers::wdt::{Backend, probe, arm, pet, armed, backend, timeout_ms, pet_count, take_previous_reset_was_watchdog}`, `pci::PciDevice::write_u8`, `fault::{arm_watchdog, on_timer_irq, note_main_loop_progress, note_checkpoint, end_boot_phase, watchdog_armed, INTERIM_PYTHON_BUSY_PETS}`, `fault inject {hang-irqoff|hang-irqon|busy <s>|stall-secs <s>}`.

- [ ] **Step 1: Add the failing QEMU scenarios.** In `tools/qemu_fault_test.py`, add the following and the entries `("long_busy_no_reset", scenario_long_busy_no_reset), ("watchdog_irqs_masked", scenario_watchdog_irqs_masked), ("watchdog_main_loop_stall", scenario_watchdog_main_loop_stall),` after `data_abort`:

```python
def scenario_long_busy_no_reset(guest):
    # 40 s blocked inside one CLI command (IRQs live) is legitimate work:
    # longer than the 20 s watchdog, shorter than MAIN_LOOP_STALL_SECS.
    if not guest.seen("nexusai: watchdog: i6300esb armed timeout_ms=20000"):
        raise AssertionError("watchdog was not armed at boot")
    guest.drain()
    guest.send("fault inject busy 40")
    guest.expect("fault: busy done", 90)
    status_expect(guest, "fault: watchdog=i6300esb armed=1")


def scenario_watchdog_irqs_masked(guest):
    clear_streak(guest)
    guest.send("fault inject hang-irqoff")
    guest.expect("fault: hanging core 0 with IRQs masked", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=watchdog")


def scenario_watchdog_main_loop_stall(guest):
    clear_streak(guest)
    guest.send("fault inject stall-secs 5")
    guest.expect("fault: main-loop stall window=5 s", 20)
    guest.send("fault inject hang-irqon")
    guest.expect("fault: hanging core 0 with IRQs live", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=watchdog")
```

- [ ] **Step 2: Run it and watch it fail.** Run `make test-fault-response FAULT_TEST_ARGS="--only long_busy_no_reset"`. Expected: `FAIL (watchdog was not armed at boot)`.

- [ ] **Step 3: Add `PciDevice::write_u8`.** In `src/drivers/pci.rs`, after `pub fn write_u16`, add:

```rust
    /// Byte-wide config write.  Some devices decode config registers by
    /// access size — QEMU's i6300esb honours its lock register (0x68) only
    /// for 1-byte writes (hw/watchdog/wdt_i6300esb.c).
    pub fn write_u8(&self, offset: usize, value: u8) {
        // Safety: see write_u16; single byte inside the 4096-byte window.
        unsafe {
            write_volatile((self.config_address() + offset) as *mut u8, value);
        }
    }
```

- [ ] **Step 4: Create `src/drivers/wdt.rs`.**

```rust
//! Hardware watchdog backends (FAULT workstream, 2026-09-29).
//!
//! RK3588: the non-secure DesignWare WDT at 0xFEAF_0000 (register facts in
//! kernel::wdt_regs, shared with the first stage, which already armed it at
//! TOP 15 ≈ 89 s; the kernel re-programs TOP 13 ≈ 22.4 s).  WDT_EN cannot
//! be cleared by software once set (dw_wdt.c stop() needs a reset line), so
//! every kernel that boots after the skeleton MUST pet it.  Reset routing
//! (CRU_GLB_RST_CON, SGRF wdt reset enable) is done at EL3 by the skeleton
//! and again by TF-A BL31.  board-verify: Board batch A1/A5.
//!
//! QEMU virt: the Intel 6300ESB PCI watchdog (`-device i6300esb`), programmed
//! per qemu hw/watchdog/wdt_i6300esb.c.  QEMU virt has NO SP805 — 0x0901_0000
//! is the PL031 RTC — which is why power.rs's SP805 driver was deleted.
//! Without the device (make run, HVF) there is no hardware watchdog and
//! kernel::fault says so at boot.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    None = 0,
    DwWdt = 1,
    I6300esb = 2,
}

impl Backend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DwWdt => "dw-wdt",
            Self::I6300esb => "i6300esb",
        }
    }
}

static BACKEND: AtomicU8 = AtomicU8::new(Backend::None as u8);
static ARMED: AtomicBool = AtomicBool::new(false);
static TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);
static PETS: AtomicU32 = AtomicU32::new(0);

pub fn backend() -> Backend {
    match BACKEND.load(Ordering::Acquire) {
        1 => Backend::DwWdt,
        2 => Backend::I6300esb,
        _ => Backend::None,
    }
}

pub fn armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

pub fn timeout_ms() -> u32 {
    TIMEOUT_MS.load(Ordering::Acquire)
}

pub fn pet_count() -> u32 {
    PETS.load(Ordering::Relaxed)
}

pub fn probe() -> Backend {
    let b = imp::probe();
    BACKEND.store(b as u8, Ordering::Release);
    b
}

/// QEMU: read-and-clear the i6300esb "previous reboot was the watchdog"
/// flag.  RK3588: always false (the evidence is CRU_GLB_RST_ST).
pub fn take_previous_reset_was_watchdog() -> bool {
    imp::take_previous_reset_was_watchdog()
}

/// Arm (or re-program) the watchdog; returns the effective timeout.
pub fn arm(timeout_ms: u32) -> Option<u32> {
    if backend() == Backend::None {
        return None;
    }
    let effective = imp::arm(timeout_ms);
    TIMEOUT_MS.store(effective, Ordering::Release);
    ARMED.store(true, Ordering::Release);
    Some(effective)
}

#[inline]
pub fn pet() {
    if ARMED.load(Ordering::Relaxed) {
        imp::pet();
        PETS.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(feature = "soc-rk3588")]
pub fn comp_params_1() -> u32 {
    imp::comp_params_1()
}

#[cfg(feature = "soc-rk3588")]
mod imp {
    use super::Backend;
    use crate::kernel::wdt_regs as r;

    #[inline(always)]
    unsafe fn w(off: usize, v: u32) {
        ((r::WDT_NS_BASE + off) as *mut u32).write_volatile(v)
    }

    #[inline(always)]
    unsafe fn rd(off: usize) -> u32 {
        ((r::WDT_NS_BASE + off) as *const u32).read_volatile()
    }

    pub fn probe() -> Backend {
        // Ungate pclk/tclk BEFORE the first WDT access: an MMIO access to an
        // unclocked RK3588 block stalls the bus with no abort (2026-07-02
        // GPIO4 freeze, blk_dwmmc.rs power_cycle_card).
        // SAFETY: CRU CLKGATE_CON15 is in the Device window; HIWORD write.
        unsafe { ((r::CRU_BASE + r::CRU_CLKGATE_CON15) as *mut u32).write_volatile(r::WDT0_CLK_UNGATE) };
        Backend::DwWdt
    }

    pub fn take_previous_reset_was_watchdog() -> bool {
        false
    }

    pub fn arm(timeout_ms: u32) -> u32 {
        let top = r::dw_wdt_top_for_ms(timeout_ms, r::DW_WDT_CLK_HZ);
        // SAFETY: WDT MMIO in the Device window; sequence per Linux
        // dw_wdt_start(): TORR, kick, CR (EN, RMOD=0 = reset on expiry).
        unsafe {
            w(r::WDT_TORR, r::torr_value(top));
            w(r::WDT_CRR, r::DW_WDT_KICK);
            let cr = rd(r::WDT_CR);
            w(r::WDT_CR, (cr & !r::WDT_CR_RMOD) | r::WDT_CR_EN);
        }
        r::dw_wdt_period_ms(top, r::DW_WDT_CLK_HZ) as u32
    }

    #[inline]
    pub fn pet() {
        // SAFETY: WDT MMIO; the kick value restarts the counter.
        unsafe { w(r::WDT_CRR, r::DW_WDT_KICK) }
    }

    pub fn comp_params_1() -> u32 {
        // SAFETY: read-only ID register.
        unsafe { rd(r::WDT_COMP_PARAMS_1) }
    }
}

#[cfg(not(feature = "soc-rk3588"))]
mod imp {
    use super::Backend;
    use crate::drivers::pci::PciDevice;
    use crate::kernel::fault_policy as fp;
    use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    // qemu include/hw/pci/pci_ids.h: PCI_VENDOR_ID_INTEL, PCI_DEVICE_ID_INTEL_ESB_9.
    const VENDOR_INTEL: u16 = 0x8086;
    const DEVICE_6300ESB: u16 = 0x25AB;
    // qemu hw/watchdog/wdt_i6300esb.c register map.
    const ESB_CONFIG_REG: usize = 0x60;
    const ESB_LOCK_REG: usize = 0x68;
    const ESB_TIMER1_REG: usize = 0x00;
    const ESB_TIMER2_REG: usize = 0x04;
    const ESB_RELOAD_REG: usize = 0x0C;
    const ESB_WDT_ENABLE: u8 = 1 << 1;
    /// CONFIG: reboot enabled (bit5=0), 1 kHz scale (bit2=0), stage-1 IRQ off (0b11).
    const ESB_CONFIG_REBOOT_1KHZ_NOIRQ: u16 = 0x0003;
    const ESB_UNLOCK1: u16 = 0x80;
    const ESB_UNLOCK2: u16 = 0x86;
    const ESB_WDT_RELOAD: u16 = 1 << 8;
    const ESB_WDT_TIMEOUT_FLAG: u16 = 1 << 9;

    static BAR: AtomicUsize = AtomicUsize::new(0);
    static BUS: AtomicU8 = AtomicU8::new(0);
    static DEV: AtomicU8 = AtomicU8::new(0);
    static FUNC: AtomicU8 = AtomicU8::new(0);

    fn dev() -> PciDevice {
        PciDevice {
            bus: BUS.load(Ordering::Relaxed),
            device: DEV.load(Ordering::Relaxed),
            function: FUNC.load(Ordering::Relaxed),
            vendor_id: VENDOR_INTEL,
            device_id: DEVICE_6300ESB,
            class_code: 0,
            subclass: 0,
        }
    }

    unsafe fn w16(off: usize, v: u16) {
        ((BAR.load(Ordering::Relaxed) + off) as *mut u16).write_volatile(v)
    }

    unsafe fn w32(off: usize, v: u32) {
        ((BAR.load(Ordering::Relaxed) + off) as *mut u32).write_volatile(v)
    }

    unsafe fn r16(off: usize) -> u16 {
        ((BAR.load(Ordering::Relaxed) + off) as *const u16).read_volatile()
    }

    /// Every timer/reload write must be preceded by the 0x80, 0x86 unlock.
    unsafe fn unlock() {
        w16(ESB_RELOAD_REG, ESB_UNLOCK1);
        w16(ESB_RELOAD_REG, ESB_UNLOCK2);
    }

    pub fn probe() -> Backend {
        let mut found: Option<PciDevice> = None;
        crate::drivers::pci::enumerate_devices(|d| {
            if d.vendor_id == VENDOR_INTEL && d.device_id == DEVICE_6300ESB {
                found = Some(d);
                false
            } else {
                true
            }
        });
        let Some(d) = found else {
            return Backend::None;
        };
        let Some(bar) = crate::drivers::pci::alloc_and_program_bar0(&d) else {
            return Backend::None;
        };
        BUS.store(d.bus, Ordering::Relaxed);
        DEV.store(d.device, Ordering::Relaxed);
        FUNC.store(d.function, Ordering::Relaxed);
        BAR.store(bar, Ordering::Release);
        Backend::I6300esb
    }

    pub fn take_previous_reset_was_watchdog() -> bool {
        if BAR.load(Ordering::Acquire) == 0 {
            return false;
        }
        // SAFETY: BAR0 programmed inside the PCI MMIO window by probe().
        unsafe {
            let fired = r16(ESB_RELOAD_REG) & ESB_WDT_TIMEOUT_FLAG != 0;
            if fired {
                unlock();
                w16(ESB_RELOAD_REG, ESB_WDT_TIMEOUT_FLAG);
            }
            fired
        }
    }

    pub fn arm(timeout_ms: u32) -> u32 {
        let preload = fp::esb_preload_for_stage_ms(timeout_ms / 2);
        let d = dev();
        d.write_u16(ESB_CONFIG_REG, ESB_CONFIG_REBOOT_1KHZ_NOIRQ);
        // SAFETY: BAR0 MMIO as above.
        unsafe {
            unlock();
            w32(ESB_TIMER1_REG, preload);
            unlock();
            w32(ESB_TIMER2_REG, preload);
            unlock();
            w16(ESB_RELOAD_REG, ESB_WDT_RELOAD);
        }
        // Enable, NOT locked: a later arm() may re-program it.
        d.write_u8(ESB_LOCK_REG, ESB_WDT_ENABLE);
        fp::esb_total_ms(preload)
    }

    pub fn pet() {
        // SAFETY: BAR0 MMIO as above.
        unsafe {
            unlock();
            w16(ESB_RELOAD_REG, ESB_WDT_RELOAD);
        }
    }
}
```

In `src/drivers/mod.rs`, after `pub mod vta_insn;`, add `pub mod wdt;`.

- [ ] **Step 5: Add petting state and policy to the fault core.** Add to `src/kernel/fault.rs`. Also add `AtomicU64` to the `core::sync::atomic` import line, so it reads `use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};`.

```rust
/// SVC-owned switch (C-SVC): once SVC's service_pump calls note_checkpoint
/// from the MicroPython VM hook, SVC sets this to false and "the interpreter
/// is busy" stops being sufficient proof of life.  Until then a foreground
/// Python/GUI session (which blocks core 0's loop for hours by design) would
/// otherwise be reset.  Owner decision #3.
pub const INTERIM_PYTHON_BUSY_PETS: bool = true;

static BOOT_PHASE: AtomicBool = AtomicBool::new(true);
static BOOT_START: AtomicU64 = AtomicU64::new(0);
static LAST_MAIN_LOOP: AtomicU64 = AtomicU64::new(0);
static LAST_CHECKPOINT: AtomicU64 = AtomicU64::new(0);
static LAST_PET: AtomicU64 = AtomicU64::new(0);
static LAST_DECISION: AtomicU8 = AtomicU8::new(0);
static STALL_SECS: AtomicU64 = AtomicU64::new(fault_policy::MAIN_LOOP_STALL_SECS);

pub fn watchdog_armed() -> bool {
    crate::drivers::wdt::armed()
}

fn arm_watchdog(uart: &mut Uart) {
    let now = crate::arch::aarch64::counter_value();
    BOOT_START.store(now, Ordering::Release);
    LAST_MAIN_LOOP.store(now, Ordering::Release);
    if cfg!(feature = "fault-halt-debug") {
        uart.write_line("nexusai: watchdog: NOT armed (fault-halt-debug build)");
        return;
    }
    match crate::drivers::wdt::arm(fault_policy::WATCHDOG_TIMEOUT_MS) {
        Some(ms) => {
            uart.write(b"nexusai: watchdog: ");
            uart.write(crate::drivers::wdt::backend().as_str().as_bytes());
            uart.write(b" armed timeout_ms=");
            uart.write_dec(ms);
            uart.write_line("");
        }
        None => uart.write_line(
            "nexusai: watchdog: no hardware watchdog on this machine (QEMU without -device i6300esb) — hangs are NOT auto-recovered",
        ),
    }
}

/// Core-0 timer IRQ hook (500 Hz).  At most one pet per PET_INTERVAL_MS, and
/// only when fault_policy::pet_decision sees proof of progress (review
/// core-kernel-03: "petted only from a verified-healthy heartbeat").
pub fn on_timer_irq() {
    if !crate::drivers::wdt::armed() {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let interval = freq / 1000 * fault_policy::PET_INTERVAL_MS;
    if now.saturating_sub(LAST_PET.load(Ordering::Relaxed)) < interval {
        return;
    }
    let checkpoint = LAST_CHECKPOINT.load(Ordering::Relaxed);
    let inputs = fault_policy::PetInputs {
        now,
        freq_hz: freq,
        boot_phase: BOOT_PHASE.load(Ordering::Relaxed),
        boot_start: BOOT_START.load(Ordering::Relaxed),
        last_main_loop: LAST_MAIN_LOOP.load(Ordering::Relaxed),
        last_checkpoint: if checkpoint == 0 { None } else { Some(checkpoint) },
        python_busy: crate::kernel::python::interpreter_busy(),
        interim_python_ok: INTERIM_PYTHON_BUSY_PETS,
        reset_in_progress: RESET_IN_PROGRESS.load(Ordering::Relaxed),
        stall_secs: STALL_SECS.load(Ordering::Relaxed),
    };
    let decision = fault_policy::pet_decision(&inputs);
    LAST_DECISION.store(decision as u8, Ordering::Relaxed);
    if decision == fault_policy::PetDecision::Pet {
        crate::drivers::wdt::pet();
        LAST_PET.store(now, Ordering::Relaxed);
    }
}

#[inline]
pub fn note_main_loop_progress(now_ticks: u64) {
    LAST_MAIN_LOOP.store(now_ticks, Ordering::Relaxed);
}

/// C-SVC: service_pump reports progress made while core 0's loop is blocked.
pub fn note_checkpoint(source: fault_policy::ProgressSource, now_ticks: u64) {
    let _ = source;
    LAST_CHECKPOINT.store(now_ticks.max(1), Ordering::Relaxed);
}

/// kmain reached its main loop: from now on progress must be proven.
pub fn end_boot_phase(now_ticks: u64) {
    LAST_MAIN_LOOP.store(now_ticks, Ordering::Release);
    BOOT_PHASE.store(false, Ordering::Release);
}
```

Replace `hardware_evidence()`'s `#[cfg(not(feature = "soc-rk3588"))]` block with:

```rust
    #[cfg(not(feature = "soc-rk3588"))]
    {
        HwResetEvidence {
            watchdog: crate::drivers::wdt::take_previous_reset_was_watchdog(),
            ..HwResetEvidence::default()
        }
    }
```

Replace `boot_init` with this version. The watchdog is probed before classification so the QEMU flag is visible, and armed last:

```rust
pub fn boot_init(uart: &mut Uart) -> BootCause {
    let _ = crate::drivers::wdt::probe();
    let prev = ScratchWord::decode(scratch_read());
    let hw = hardware_evidence();
    let cause = fault_policy::classify_boot(prev, hw);
    let streak = fault_policy::next_streak(prev, cause);
    LAST_CAUSE.store(cause.to_u8(), Ordering::Release);
    STREAK.store(streak, Ordering::Release);
    if let Some(rec) = record_take_noinit() {
        if matches!(cause, BootCause::Reset(r) if r == rec.reason) {
            // SAFETY: single-threaded early boot; published by RECORD_VALID.
            unsafe { core::ptr::addr_of_mut!(BOOT_RECORD).write(rec.encode()) };
            RECORD_VALID.store(true, Ordering::Release);
        }
    }
    scratch_write(ScratchWord::running(streak).encode());
    clear_hardware_evidence();
    uart.write(b"nexusai: last reset: ");
    uart.write(cause.as_str().as_bytes());
    uart.write(b" streak=");
    uart.write_dec(streak as u32);
    uart.write(b" hw=0x");
    uart.write_hex_u64(HW_RST_RAW.load(Ordering::Relaxed) as u64);
    uart.write_line("");
    serror_init(uart);
    arm_watchdog(uart);
    cause
}
```

In `write_status`, before the `let path` line, add:

```rust
    uart.write(b"fault: watchdog=");
    uart.write(crate::drivers::wdt::backend().as_str().as_bytes());
    uart.write(b" armed=");
    uart.write_dec(crate::drivers::wdt::armed() as u32);
    uart.write(b" timeout_ms=");
    uart.write_dec(crate::drivers::wdt::timeout_ms());
    uart.write(b" pets=");
    uart.write_dec(crate::drivers::wdt::pet_count());
    uart.write(b" decision=");
    uart.write(fault_policy::PetDecision::from_u8(LAST_DECISION.load(Ordering::Relaxed)).as_str().as_bytes());
    uart.write(b" boot_phase=");
    uart.write_dec(BOOT_PHASE.load(Ordering::Relaxed) as u32);
    uart.write(b" stall_secs=");
    uart.write_dec(STALL_SECS.load(Ordering::Relaxed) as u32);
    uart.write_line("");
    #[cfg(feature = "soc-rk3588")]
    {
        uart.write(b"fault: dw-wdt comp_params_1=0x");
        uart.write_hex_u64(crate::drivers::wdt::comp_params_1() as u64);
        uart.write_line(" (bit6 USE_FIX_TOP expected set)");
    }
```

In `inject`, add these arms before `_ =>` and update the usage text to `"fault: inject <panic|oom|nested|brk|abort|hang-irqoff|hang-irqon|busy <s>|stall-secs <s>|clear-streak>"`. Delete the `let _ = parse_u64(rest);` line, which is no longer needed.

```rust
        b"hang-irqoff" => {
            uart.write_line("fault: hanging core 0 with IRQs masked — expect a watchdog reset");
            uart.flush_tx();
            crate::arch::aarch64::disable_interrupts();
            loop {
                core::hint::spin_loop();
            }
        }
        b"hang-irqon" => {
            uart.write_line("fault: hanging core 0 with IRQs live — expect a watchdog reset after stall-secs");
            uart.flush_tx();
            loop {
                core::hint::spin_loop();
            }
        }
        b"busy" => {
            let secs = parse_u64(rest).unwrap_or(30);
            let freq = crate::arch::aarch64::counter_frequency_hz();
            let end = crate::arch::aarch64::counter_value().saturating_add(secs.saturating_mul(freq));
            while crate::arch::aarch64::counter_value() < end {
                core::hint::spin_loop();
            }
            uart.write_line("fault: busy done");
        }
        b"stall-secs" => {
            let secs = parse_u64(rest).unwrap_or(fault_policy::MAIN_LOOP_STALL_SECS).max(1);
            STALL_SECS.store(secs, Ordering::Release);
            uart.write(b"fault: main-loop stall window=");
            uart.write_dec(secs as u32);
            uart.write_line(" s");
        }
```

- [ ] **Step 6: Wire the IRQ and the main loop.** In `src/kernel/interrupts.rs` `irq_current_el_spx_handler`, in the `if aarch64::get_core_id() == 0 {` block, after `deadman_tick();` add:

```rust
                // FAULT: IRQ-side watchdog pet, gated on proven progress.
                crate::kernel::fault::on_timer_irq();
```

In `src/main.rs`: directly before the `loop {` of the primary main loop (after the `draw_login_screen` block, ~line 4065), add:

```rust
    // FAULT: kmain is done; from here the watchdog is petted only while the
    // loop below keeps completing iterations (MAIN_LOOP_STALL_SECS).
    kernel::fault::end_boot_phase(timer.ticks());
```

Inside the loop, directly after `let busy_start = arch::aarch64::counter_value();`, add:

```rust
        kernel::fault::note_main_loop_progress(busy_start);
```

- [ ] **Step 7: Run the tests and confirm they pass.** Run `make test-fault-response`. Expected: all earlier scenarios plus `long_busy_no_reset: PASS`, `watchdog_irqs_masked: PASS` and `watchdog_main_loop_stall: PASS`. The boot log contains `nexusai: watchdog: i6300esb armed timeout_ms=20000`. Then run `make test-cli` (no i6300esb there). Expected: `test-cli: PASS`, and `.state/serial.log` contains `nexusai: watchdog: no hardware watchdog on this machine`. Then run `cargo build --target aarch64-unknown-none --features board-orangepi-5b`. Expected: `Finished`.

- [ ] **Step 8: Commit.**

```bash
git -C /path/to/nexusai-os add src/drivers/wdt.rs src/drivers/mod.rs src/drivers/pci.rs src/kernel/fault.rs src/kernel/interrupts.rs src/main.rs tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "feat(wdt): RK3588 DW-WDT + QEMU i6300esb, armed at boot, petted only on progress

The watchdog is armed in kmain before IRQs are enabled and petted from
the core-0 timer IRQ at most once per second, only while the main loop
completes iterations (180 s budget), during the 300 s boot phase, or
(interim, until SVC's VM hook) while the interpreter is busy.  Hangs
with IRQs masked or live both reset; a 40 s legitimate command does not.
Review: core-kernel-03, platform-boot-time-power-05,
reliability-resilience-01, drivers-hardware-v01, audit-logging-observability-09.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 8: Boot-loop guard, defined safe hold (incl. HIPAA seed gate), healthy-uptime streak clear, next-boot audit

**Files:**
- Modify: `src/kernel/fault.rs` (`safe_hold`, `boot_init`, `note_main_loop_progress`, `emit_boot_audit`), `src/kernel/audit.rs` (lines 104-105 and 146), `src/kernel/python.rs` (line 7785), `src/main.rs` (seed gate ~2460-2472; after the memory-agent `init_boot_state` block ~2573), `Makefile` (new `test-fault-seed-gate`), `tools/qemu_fault_test.py`
- Test: `make test-fault-response`, `make test-fault-seed-gate`

**Interfaces:**
- Consumes: Tasks 1, 4, 7.
- Produces: `fault::{safe_hold, emit_boot_audit}`, `AuditAction::SystemReset = 29`.

- [ ] **Step 1: Add the failing QEMU scenario.** In `tools/qemu_fault_test.py`, add the following and append `("boot_loop_safe_hold", scenario_boot_loop_safe_hold),` as the **last** entry of `SCENARIOS` (the guest stays in safe hold afterwards):

```python
def scenario_boot_loop_safe_hold(guest):
    clear_streak(guest)
    for n in (1, 2):
        guest.send("fault inject panic")
        guest.expect("nexusai: safe-reset reason=panic", 20)
        boot(guest)
        status_expect(guest, f"fault: last-reset=panic streak={n}")
    guest.send("fault inject panic")
    guest.expect("nexusai: safe-reset reason=panic", 20)
    guest.expect("nexusai: SAFE-HOLD cause=boot-loop last=panic streak=3", BOOT_TIMEOUT)
    # The hold pets the watchdog itself: no reset for > one 20 s period.
    guest.expect_absent(BANNER, 30)
```

Add to the `Makefile` after `test-fault-response`:

```make
# FAULT (2026-09-29): an image WITHOUT a provisioned FS seed must enter the
# documented seed-gate safe hold (HIPAA default), not a bare wfe.  Rebuilds
# the default ELF unprovisioned; the next test-* target rebuilds it back.
.PHONY: test-fault-seed-gate
test-fault-seed-gate:
	@env -u NEXUSAI_FS_KEY_SEED_PATH -u NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu FAULT_FEATURE=fault-injection >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_fault_test.py --kernel $(KERNEL_ELF) --log $(STATE_DIR)/fault-seed-gate.log --seed-gate
```

- [ ] **Step 2: Run them and watch them fail.** Run `make test-fault-response FAULT_TEST_ARGS="--only boot_loop_safe_hold"`. Expected: `FAIL (timed out … SAFE-HOLD …)`, because the third panic simply reboots. Then run `make test-fault-seed-gate`. Expected: `test-fault-seed-gate: FAIL (timed out … 'nexusai: SAFE-HOLD cause=seed-gate')`, because the gate still prints `FATAL — HIPAA mode …` and parks in `wfe`.

- [ ] **Step 3: Add the audit action.** In `src/kernel/audit.rs`, after `MfaLockout = 28,` add:

```rust
    /// Previous boot ended in a reset or safe hold (FAULT 2026-09-29; UCF
    /// AVL-001, IEC 62304 §9).  `data_hash` = boot-cause code | streak << 8 |
    /// (RK3588 CRU_GLB_RST_ST & 0xFFFF) << 16 — never message text (a panic
    /// message could echo request data).
    SystemReset = 29,
```

In `as_str`, after `Self::MfaLockout => "MFA_LOCKOUT",` add `Self::SystemReset => "SYSTEM_RESET",`. In `src/kernel/python.rs`, after `crate::kernel::audit::AuditAction::MfaLockout => 28,` add `crate::kernel::audit::AuditAction::SystemReset => 29,`.

- [ ] **Step 4: Implement safe hold, boot-loop guard, healthy clear and boot audit.** Add to `src/kernel/fault.rs`:

```rust
static HEALTHY_MARKED: AtomicBool = AtomicBool::new(false);

/// Defined safe state for failures a reset cannot fix (HIPAA seed gate; a
/// boot loop).  Services are never started; the watchdog is petted from
/// here (a known state, not a hang); a status line repeats every 30 s so an
/// operator attaching later still sees why.  Exits only by power cycle or
/// reflash.  Review platform-boot-time-power-19.
pub fn safe_hold(cause: fault_policy::HoldCause) -> ! {
    crate::arch::aarch64::disable_interrupts();
    if let fault_policy::HoldCause::SeedGate = cause {
        let streak = STREAK.load(Ordering::Acquire);
        scratch_write(ScratchWord { reason: Some(ResetReason::SeedGate), streak }.encode());
    }
    crate::kernel::key_hierarchy::seal_root_key_for_shutdown();
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let mut next_pet = 0u64;
    let mut next_msg = 0u64;
    loop {
        let now = crate::arch::aarch64::counter_value();
        if now >= next_pet {
            crate::drivers::wdt::pet();
            next_pet = now.saturating_add(freq);
        }
        if now >= next_msg {
            let mut uart = Uart::new();
            uart.write(b"nexusai: SAFE-HOLD cause=");
            uart.write(cause.as_str().as_bytes());
            match cause {
                fault_policy::HoldCause::SeedGate => {
                    uart.write_line(" — HIPAA mode requires a provisioned root seed; reflash a provisioned image (HANDBOOK: Fault response)");
                }
                fault_policy::HoldCause::BootLoop { last, streak } => {
                    uart.write(b" last=");
                    uart.write(last.as_str().as_bytes());
                    uart.write(b" streak=");
                    uart.write_dec(streak as u32);
                    uart.write_line(" — services not started; power-cycle to retry, or reflash (HANDBOOK: Fault response)");
                }
            }
            next_msg = now.saturating_add(30u64.saturating_mul(freq));
        }
        core::hint::spin_loop();
    }
}

/// Once, after the audit chain is up: audit why the previous boot ended
/// (review audit-logging-observability-09, platform-boot-time-power-v05,
/// reliability-resilience-v06).
pub fn emit_boot_audit(uart: &mut Uart, now_ticks: u64) {
    let cause = last_boot_cause();
    let streak = STREAK.load(Ordering::Acquire);
    let fault = cause.is_fault();
    let data_hash = (cause.to_u8() as u32)
        | ((streak as u32) << 8)
        | ((HW_RST_RAW.load(Ordering::Relaxed) & 0xFFFF) << 16);
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::SystemReset,
        "system",
        if fault {
            crate::kernel::audit::AuditResult::Failure
        } else {
            crate::kernel::audit::AuditResult::Success
        },
        data_hash,
    );
    let detail = match boot_record() {
        Some(rec) => alloc::format!(
            "cause={} streak={} core={} esr=0x{:x} elr=0x{:x} far=0x{:x} line={} file_hash=0x{:08x}",
            cause.as_str(), streak, rec.core, rec.esr, rec.elr, rec.far, rec.line, rec.file_hash
        ),
        None => alloc::format!("cause={} streak={} record=none", cause.as_str(), streak),
    };
    crate::kernel::logging::log_security(
        now_ticks,
        "kernel",
        "previous-reset",
        "system",
        if fault {
            crate::kernel::logging::LogOutcome::Failure
        } else {
            crate::kernel::logging::LogOutcome::Info
        },
        &detail,
    );
    #[cfg(feature = "memory-agent")]
    {
        let pending = crate::kernel::memory_agent::pending_count();
        if pending > 0 {
            uart.write(b"nexusai: memory-agent: ");
            uart.write_dec(pending as u32);
            uart.write_line(" captured fault record(s) from earlier boots pending review (surfaced at the console)");
            crate::kernel::logging::log_security(
                now_ticks,
                "kernel",
                "fault-records-pending",
                "memory-agent",
                crate::kernel::logging::LogOutcome::Failure,
                &alloc::format!("pending={}", pending),
            );
        }
    }
    let _ = uart;
}
```

Replace `note_main_loop_progress` with:

```rust
#[inline]
pub fn note_main_loop_progress(now_ticks: u64) {
    LAST_MAIN_LOOP.store(now_ticks, Ordering::Relaxed);
    if !HEALTHY_MARKED.load(Ordering::Relaxed) {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        let up = now_ticks.saturating_sub(BOOT_START.load(Ordering::Relaxed));
        if freq != 0 && up >= fault_policy::HEALTHY_UPTIME_SECS.saturating_mul(freq) {
            HEALTHY_MARKED.store(true, Ordering::Relaxed);
            if STREAK.swap(0, Ordering::AcqRel) != 0 {
                scratch_write(ScratchWord::running(0).encode());
            }
        }
    }
}
```

In `boot_init`, replace the final `cause` expression (after `arm_watchdog(uart);`) with:

```rust
    if fault_policy::boot_loop_tripped(streak) {
        safe_hold(fault_policy::HoldCause::BootLoop { last: cause, streak });
    }
    cause
```

- [ ] **Step 5: Wire kmain.** In `src/main.rs`:

(a) In the HIPAA seed gate, replace the `loop { unsafe { core::arch::asm!("wfe", …); } }` that follows the `nexusai: FATAL — HIPAA mode requires a provisioned root seed; halting` line with:

```rust
                // FAULT (2026-09-29, review platform-boot-time-power-19): a
                // defined safe hold — reason persisted (a later warm reset
                // still explains itself), watchdog petted, status repeated
                // every 30 s — instead of a bare wfe.  A reset cannot help:
                // the seed is baked into the image.
                kernel::fault::safe_hold(kernel::fault_policy::HoldCause::SeedGate);
```

(b) Directly after the `#[cfg(feature = "memory-agent")] if fault_ring_ready { kernel::memory_agent::init_boot_state(); }` block (~line 2573), add:

```rust
    // FAULT: audit why the previous boot ended (reset record + reset status
    // + pending memory-agent fault records).
    kernel::fault::emit_boot_audit(&mut uart, timer.ticks());
```

- [ ] **Step 6: Run the tests and confirm they pass.** Run `make test-fault-response`. Expected: every scenario, ending with `boot_loop_safe_hold: PASS` and `test-fault-response: PASS`. Then run `make test-fault-seed-gate`. Expected: `test-fault-seed-gate: PASS`. Then run `make test-cli`, which rebuilds with the seed. Expected: `test-cli: PASS`. Then run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin fault_policy`. Expected: `16 passed`.

- [ ] **Step 7: Commit.**

```bash
git -C /path/to/nexusai-os add src/kernel/fault.rs src/kernel/audit.rs src/kernel/python.rs src/main.rs Makefile tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "feat(fault): boot-loop safe hold, seed-gate safe hold, next-boot reset audit

Three consecutive fault resets (or the HIPAA seed gate) enter a defined
safe hold: reason persisted, watchdog petted, status every 30 s.  The
streak clears after 300 s of healthy uptime, an operator reboot or a
power cycle.  Every boot audits why the previous one ended
(AuditAction::SystemReset) and surfaces pending memory-agent records.
Review: platform-boot-time-power-19/v05, reliability-resilience-v06,
audit-logging-observability-09.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 9: Supervisor integration: unconditional tick, honest heartbeats, listener/console services, escalation, mandatory tasks

**Files:**
- Modify: `src/main.rs` (constants 148-149; tasks 262-424, 435-455, 535-651, 671-699; boot lines 2594-2598; OTA ~3561; registrations 3571-3648), `src/kernel/fault.rs` (status lines, `escalate` injection), `tools/qemu_fault_test.py`
- Test: `make test-fault-response`, `make test-cli`

**Interfaces:**
- Consumes: Tasks 3, 4, 5.
- Produces: the supervisor as wired in production. `fault inject escalate`.

- [ ] **Step 1: Add the failing QEMU scenario.** In `tools/qemu_fault_test.py`, add the following, and insert `("supervisor_escalation", scenario_supervisor_escalation),` in `SCENARIOS` immediately **before** the `boot_loop_safe_hold` entry:

```python
def scenario_supervisor_escalation(guest):
    status_expect(guest, "fault: svc service-io state=running")
    clear_streak(guest)
    guest.send("fault inject escalate")
    guest.expect("nexusai: safe-reset reason=supervisor-escalation", 20)
    boot(guest)
    status_expect(guest, "fault: last-reset=supervisor-escalation")
    guest.expect("msg=service-io", 10)
```

- [ ] **Step 2: Run it and watch it fail.** Run `make test-fault-response FAULT_TEST_ARGS="--only supervisor_escalation"`. Expected: `FAIL (timed out … 'fault: svc service-io state=running')`.

- [ ] **Step 3: Add the status lines and injection.** In `src/kernel/fault.rs` `write_status`, before the `let path` line, add:

```rust
    for service in crate::kernel::supervisor::ALL_SERVICES {
        uart.write(b"fault: svc ");
        uart.write(service.as_str().as_bytes());
        uart.write(b" state=");
        uart.write(crate::kernel::supervisor::state(service).as_str().as_bytes());
        uart.write(b" restarts=");
        uart.write_dec(crate::kernel::supervisor::restart_count(service));
        if crate::kernel::supervisor::stall_exempt(service) {
            uart.write(b" exempt=1");
        }
        uart.write_line("");
    }
```

In `inject`, add this arm before `_ =>`. Also add `escalate` to the usage text.

```rust
        b"escalate" => {
            let now = crate::arch::aarch64::counter_value();
            if crate::kernel::supervisor::inject_fault(crate::kernel::supervisor::ServiceId::ServiceIo, now) {
                uart.write_line("fault: service-io marked Faulted — expect supervisor escalation");
            } else {
                uart.write_line("fault: service-io not Running/Starting; nothing injected");
            }
        }
```

- [ ] **Step 4: Rework the tasks in `src/main.rs`.**

(a) Delete the constants `SUPERVISOR_FAULT_INJECT_EVERY` and `SUPERVISOR_RESTART_OBS_EVERY` (lines 148-149).

(b) In `task_heartbeat_primary`, directly after `kernel::metrics::record_snapshot();`, add:

```rust
    // Telemetry's heartbeat comes from the telemetry work itself (it used to
    // be self-issued by task_supervisor — review core-kernel-v01).
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::Telemetry, context.now_ticks);
```

(c) Replace the body of `task_heartbeat_secondary` with:

```rust
fn task_heartbeat_secondary(context: &mut TaskContext) {
    // Per-core liveness only.  Pulsing CoreScheduler from here (the old
    // code) kept core 0 looking alive while it was frozen — review
    // reliability-resilience-v03.  Reachable only with smp-secondary-tasks.
    kernel::supervisor::core_heartbeat(arch::aarch64::get_core_id() as usize, context.now_ticks);
    if ENABLE_RUNTIME_HEARTBEAT_LOGS && context.run_count % LOG_HEARTBEAT_SECONDARY_EVERY == 0 {
        append_runtime_log_line(context.now_ticks, "nexusai: scheduler heartbeat secondary");
    }
}
```

(d) In `task_npu_service`, replace the opening gate plus `kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::NpuRuntime, context.now_ticks);` with the block below. The first line of the remaining body is `let telemetry_now = drivers::npu::telemetry();`. Keep the rest of the function unchanged.

```rust
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        // Deliberately idle while Python owns the machine: tell the
        // supervisor instead of letting the silence read as a stall (the
        // old fix was to switch the whole stall watchdog off during GUI
        // sessions — review audit-logging-observability-v03).
        kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::NpuRuntime, true);
        return;
    }
    kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::NpuRuntime, false);
    let telemetry_now = drivers::npu::telemetry();
    kernel::metrics::record_npu_sample(
        telemetry_now.inflight_job_id != 0 || telemetry_now.queue_depth > 0,
    );
    // Heartbeat AFTER the work (review core-kernel-v01).
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::NpuRuntime, context.now_ticks);
```

Then delete the now-duplicated original `let telemetry_now = …;` and `record_npu_sample(…);` lines that followed.

(e) In `task_llm_runtime`, replace the two early-return gates with:

```rust
    if !kernel::llm_runtime::feature_available() {
        kernel::supervisor::set_state(kernel::supervisor::ServiceId::LlmRuntime, kernel::supervisor::ServiceState::Stopped);
        return;
    }
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::LlmRuntime, true);
        return;
    }
    kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::LlmRuntime, false);
```

(f) Make the same change in `task_agent_control`, with `kernel::agent_control::feature_available()` and `ServiceId::AgentControl`.

(g) Replace `task_supervisor` and delete `task_supervisor_fault_injection` (the whole `#[cfg(feature = "fault-injection")] #[cold] fn task_supervisor_fault_injection …` item left by Task 3):

```rust
fn task_supervisor(context: &mut TaskContext) {
    // Runs UNCONDITIONALLY (review audit-logging-observability-v03): tick()
    // is lock-free atomics, and the blackout rule inside it already copes
    // with a main loop Python blocked.  Only the log lines below allocate,
    // so only they are gated on the interpreter/GUI state.
    let freq_hz = arch::aarch64::counter_frequency_hz();
    let summary = kernel::supervisor::tick(context.now_ticks, freq_hz);
    if summary.restart_mask != 0 {
        for service in kernel::supervisor::ALL_SERVICES {
            if summary.restart_mask & service.bit() == 0 {
                continue;
            }
            if let Some(hook) = kernel::supervisor::restart_hook(service) {
                if !hook(context.now_ticks) {
                    kernel::supervisor::report_fault(service);
                }
            }
        }
    }
    if summary.escalation {
        // A critical service (listeners, console, core scheduler) is
        // quarantined: the device can no longer do its job.  Defined
        // response = persisted reason + safe reset (review
        // platform-boot-time-power-12, audit-logging-observability-10).
        let mut rec = kernel::fault_policy::ResetRecord::empty(
            kernel::fault_policy::ResetReason::SupervisorEscalation,
        );
        for service in kernel::supervisor::ALL_SERVICES {
            if summary.escalation_mask & service.bit() != 0 {
                rec.set_msg(service.as_str().as_bytes());
                break;
            }
        }
        kernel::fault::safe_reset_with(rec);
    }
    if kernel::python::interpreter_busy() || kernel::python::foreground_gui_session_active() {
        return;
    }
    if summary.stalls_detected > 0 {
        append_runtime_log_line(context.now_ticks, "nexusai: supervisor stall watchdog triggered");
    }
    if summary.restarted > 0 {
        append_runtime_log_line(context.now_ticks, "nexusai: supervisor restarted service via hook");
    }
    if summary.newly_quarantined_mask != 0 {
        append_runtime_log_line(context.now_ticks, "nexusai: supervisor service quarantined (degraded)");
    }
    if summary.blackout_ticks != 0 {
        append_runtime_log_line(context.now_ticks, "nexusai: supervisor blackout (main loop blocked) — heartbeats rebased");
    }
    if summary.stalled_core_mask != 0 && context.run_count % 64 == 0 {
        append_runtime_log_line(context.now_ticks, "nexusai: supervisor secondary core stalled");
    }
}
```

(h) In `task_console_io`, rename `_context` to `context` and add as the last line (after `console_heartbeat_tick();`):

```rust
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::ConsoleIo, context.now_ticks);
```

(i) In `task_service_io`, replace the `return;` inside the opening gate with:

```rust
        // Gated by design while Python/GUI owns core 0 (SVC workstream removes
        // this gate); exempt, not silent.
        kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::ServiceIo, true);
        return;
```

and directly after `kernel::camstream::poll();` add:

```rust
    // Every listener got a poll round: that is ServiceIo's proof of life.
    kernel::supervisor::set_stall_exempt(kernel::supervisor::ServiceId::ServiceIo, false);
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::ServiceIo, context.now_ticks);
```

(j) In `build_secondary_service_scheduler`, replace `if heartbeat && npu && llm { Some(scheduler) }` with:

```rust
    if heartbeat && npu && llm {
        kernel::supervisor::expect_core_heartbeat(core_id as usize, now_ticks);
        Some(scheduler)
```

(k) Replace the boot line block `boot_info(&mut uart, "nexusai: supervisor fault injection hooks enabled",);` with:

```rust
    #[cfg(feature = "fault-injection")]
    boot_info(&mut uart, "nexusai: fault-injection build (test only — never ship)");
```

(l) After the OTA confirm `match kernel::ota_doorbell::confirm_pending_boot() { … }` block, add:

```rust
    // OtaManager is event-driven (never stall-monitored): its boot work is
    // done; a report_fault above keeps it Faulted -> Quarantined (degraded).
    kernel::supervisor::heartbeat(kernel::supervisor::ServiceId::OtaManager, now_ticks);
```

(m) Mandatory registrations. Add this helper near `task_supervisor`:

```rust
/// Registration of a task the device cannot function without (review
/// core-kernel-v04): failure is a boot fault, not a log line.  The panic
/// resets; if it recurs (deterministic), the boot-loop guard parks the
/// device in safe hold after three attempts.
fn register_mandatory(result: Result<(), ()>, task: &'static str) {
    if result.is_err() {
        panic!("mandatory scheduler task registration failed: {}", task);
    }
}
```

Then change the registrations of `task_console_io`, `task_heartbeat_primary`, `task_supervisor` and `task_service_io` from `if scheduler.add_…(…).is_err() { uart.write_line("nexusai: scheduler add failed (…)"); }` to `register_mandatory(scheduler.add_…(…), "<task name>");`, keeping the arguments and the `#[cfg(not(feature = "splash_screen_only"))]` attributes. For example:

```rust
    #[cfg(not(feature = "splash_screen_only"))]
    register_mandatory(
        scheduler.add_periodic_on_cpu(task_console_io, now_ticks, 0, freq / 500, kernel::scheduler::CPU0),
        "task_console_io",
    );
    register_mandatory(scheduler.add_periodic(task_heartbeat_primary, now_ticks, 0, freq / 4), "task_heartbeat_primary");
    register_mandatory(scheduler.add_periodic(task_supervisor, now_ticks, freq / 10, freq / 10), "task_supervisor");
```

Delete the `task_supervisor_fault_injection` registration block entirely.

- [ ] **Step 5: Run the tests and confirm they pass.** Run `make test-fault-response`. Expected: all scenarios, including `supervisor_escalation: PASS`, then `boot_loop_safe_hold: PASS`. Then run `make test-cli` and `make test-agent-workflows`. Expected: both PASS; the second guards against agent-task regressions from the exemption changes. Then run `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`. Expected: no errors.

- [ ] **Step 6: Commit.**

```bash
git -C /path/to/nexusai-os add src/main.rs src/kernel/fault.rs tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "feat(supervisor): unconditional tick, honest heartbeats, listener/console escalation

The supervisor now ticks during Python/GUI sessions.  Heartbeats come from
the work (Telemetry after snapshots, NPU after telemetry, ServiceIo after
a full listener round, ConsoleIo per console tick), never from the
supervisor.  Gated tasks are stall-exempt instead of silent.  A
quarantined critical service resets with reason supervisor-escalation.
Mandatory task registration failure is a boot fault.  The
fault-injection task and u64::MAX cadence are gone.
Review: core-kernel-v01/v04/v05, platform-boot-time-power-12,
audit-logging-observability-10/v03, reliability-resilience-04/v03.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 10: SMP liveness: a dead worker can no longer hang core 0; readiness handshake

**Files:**
- Modify: `src/kernel/llm_workers.rs` (lines 258-381), `src/kernel/smp.rs` (append), `src/main.rs` (cpu_on loop 1706-1790; release block 4008-4017; new fn `report_smp_online`), `src/kernel/fault.rs` (injection), `tools/qemu_fault_test.py`
- Test: `tests/kernel_unit_tests.rs` (`smp_health`), `make test-fault-response`

**Interfaces:**
- Consumes: Tasks 2, 6.
- Produces: `llm_workers::{assigned_count, parallel_disabled}`, `smp::SmpHealth`, `fault inject worker-trap`.

- [ ] **Step 1: Write the failing tests.** Append to `tests/kernel_unit_tests.rs`:

```rust
#[cfg(test)]
mod smp_health_tests {
    use super::smp_under_test::SmpHealth;

    #[test]
    fn smp_health_detects_missing_cores_and_workers() {
        let ok = SmpHealth { started: 7, entered: 7, workers_expected: 4, workers_online: 4 };
        assert!(!ok.degraded());
        assert!(SmpHealth { entered: 6, ..ok }.degraded());
        assert!(SmpHealth { workers_online: 3, ..ok }.degraded());
        assert!(!SmpHealth { started: 0, entered: 0, workers_expected: 0, workers_online: 0 }.degraded());
    }
}
```

In `tools/qemu_fault_test.py`, add the following and insert `("smp_online", scenario_smp_online), ("worker_trap", scenario_worker_trap),` before `boot_loop_safe_hold`:

```python
def scenario_smp_online(guest):
    if not guest.seen("nexusai: smp online entered=3/3 workers=0/0"):
        raise AssertionError("no smp readiness report for -smp 4")


def scenario_worker_trap(guest):
    # A separate 8-core guest: cores 4..7 become LLM matvec workers.  A trap
    # on a worker must reset the SYSTEM (recorded core != 0), not leave core
    # 0 waiting on a tile forever (review reliability-resilience-10).
    other = Guest(CONTEXT["kernel"], CONTEXT["log"], smp=8)
    try:
        boot(other)
        if not other.seen("workers=4/4"):
            raise AssertionError("8-core guest did not bring up 4 LLM workers")
        other.drain()
        other.send("fault inject worker-trap")
        other.expect("TRAP_EC=0x3c", 30)
        other.expect("nexusai: safe-reset reason=fatal-trap", 30)
        boot(other)
        line = status_expect(other, "fault: last-reset=fatal-trap")
        rec = other.expect("fault: record reason=fatal-trap core=", 10)
        if "core=0 " in rec:
            raise AssertionError(f"trap attributed to core 0: {rec} (after {line})")
    finally:
        other.close()
```

- [ ] **Step 2: Run them and watch them fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin smp_health`. Expected: `cannot find struct SmpHealth`. Then run `make test-fault-response FAULT_TEST_ARGS="--only smp_online"`. Expected: FAIL.

- [ ] **Step 3: Implement `SmpHealth`.** Append to `src/kernel/smp.rs`:

```rust
/// Secondary bring-up outcome, compared at boot after the release barrier
/// (review platform-boot-time-power-17: a core that PSCI accepted but that
/// never reached Rust used to go unnoticed).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct SmpHealth {
    /// PSCI CPU_ON calls that returned success.
    pub started: u32,
    /// Secondaries that reached kmain_secondary after MMU-on.
    pub entered: u32,
    pub workers_expected: u32,
    pub workers_online: u32,
}

impl SmpHealth {
    pub fn degraded(&self) -> bool {
        self.entered < self.started || self.workers_online < self.workers_expected
    }
}
```

- [ ] **Step 4: Bound the waits in `llm_workers`.** In `src/kernel/llm_workers.rs`:

(a) After `static WORKER_COUNT: AtomicUsize = AtomicUsize::new(0);`, add:

```rust
/// Latched when a worker core faulted mid-job (FAULT 2026-09-29): the
/// parallel path stays off for the rest of this boot; every caller already
/// falls back to its sequential kernel on Err (npu.rs:1193,
/// llm_engine.rs:3378/8301, vga.rs).
static PARALLEL_DISABLED: AtomicBool = AtomicBool::new(false);

pub fn parallel_disabled() -> bool {
    PARALLEL_DISABLED.load(Ordering::Acquire)
}

/// Cores assigned as matvec workers at boot.
pub fn assigned_count() -> usize {
    WORKER_CORES
        .iter()
        .filter(|s| s.load(Ordering::Acquire) != NO_CORE)
        .count()
}

/// Assigned workers the exception handler has marked faulted.
fn dead_worker_count() -> usize {
    let faulted = crate::kernel::fault::faulted_core_mask();
    WORKER_CORES
        .iter()
        .filter(|s| {
            let c = s.load(Ordering::Acquire);
            c != NO_CORE && (c as u32) < 32 && faulted & (1u32 << c) != 0
        })
        .count()
}

#[cold]
fn stalled_job_escalation(msg: &'static [u8]) -> ! {
    let mut rec = crate::kernel::fault_policy::ResetRecord::empty(
        crate::kernel::fault_policy::ResetReason::SupervisorEscalation,
    );
    rec.set_msg(msg);
    crate::kernel::fault::safe_reset_with(rec)
}

/// A worker died holding a tile: its output rows will never be written.
/// Withdraw the job, wait (bounded) for the LIVE workers to leave, latch
/// the parallel path off and let the caller recompute sequentially.
fn abandon_job(job: &Job, dead: usize) -> Result<(), ()> {
    PARALLEL_DISABLED.store(true, Ordering::Release);
    ACTIVE_JOB.store(core::ptr::null_mut(), Ordering::Release);
    let start = arch::aarch64::counter_value();
    let stall = crate::kernel::fault_policy::PARALLEL_STALL_SECS
        .saturating_mul(arch::aarch64::counter_frequency_hz());
    loop {
        let waited = arch::aarch64::counter_value().saturating_sub(start);
        match crate::kernel::fault_policy::drain_verdict(
            job.in_flight.load(Ordering::Acquire),
            dead,
            waited,
            stall,
        ) {
            crate::kernel::fault_policy::WorkerWait::Done
            | crate::kernel::fault_policy::WorkerWait::AbandonDeadWorkers => break,
            crate::kernel::fault_policy::WorkerWait::Wait => core::hint::spin_loop(),
            crate::kernel::fault_policy::WorkerWait::Stalled => {
                stalled_job_escalation(b"llm_workers: drain stalled after worker fault")
            }
        }
    }
    PARALLEL_FOR_LOCK.store(false, Ordering::Release);
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("nexusai: llm_workers: worker core faulted — parallel path disabled for this boot, falling back to single-core");
    Err(())
}
```

(b) In `parallel_for`, change `if workers == 0 || total_units < min_parallel || units_per_tile == 0 {` to:

```rust
    if workers == 0 || total_units < min_parallel || units_per_tile == 0 || parallel_disabled() {
```

(c) Replace the completed-tiles wait (`const SPIN_BEFORE_WFE: usize = 8192;` stays, together with its comment) from `while job_ref.completed_tiles.load(Ordering::Acquire) < total_tiles {` to the end of that loop with:

```rust
    let wait_start = arch::aarch64::counter_value();
    let stall_ticks = crate::kernel::fault_policy::PARALLEL_STALL_SECS
        .saturating_mul(arch::aarch64::counter_frequency_hz());
    loop {
        match crate::kernel::fault_policy::worker_wait_verdict(
            job_ref.completed_tiles.load(Ordering::Acquire),
            total_tiles,
            dead_worker_count(),
            arch::aarch64::counter_value().saturating_sub(wait_start),
            stall_ticks,
        ) {
            crate::kernel::fault_policy::WorkerWait::Done => break,
            crate::kernel::fault_policy::WorkerWait::Wait => {}
            crate::kernel::fault_policy::WorkerWait::AbandonDeadWorkers => {
                return abandon_job(job_ref, dead_worker_count());
            }
            crate::kernel::fault_policy::WorkerWait::Stalled => {
                // A live but silent worker (e.g. wedged on an unpowered NPU
                // island — the AXI-stall class): recomputing would race its
                // late writes into `ctx`, so this is an escalation, not a
                // fallback (review APPX core-kernel-v03).
                stalled_job_escalation(b"llm_workers: parallel_for stalled > 30 s")
            }
        }
        for _ in 0..SPIN_BEFORE_WFE {
            if job_ref.completed_tiles.load(Ordering::Acquire) >= total_tiles {
                break;
            }
            core::hint::spin_loop();
        }
        if job_ref.completed_tiles.load(Ordering::Acquire) >= total_tiles {
            break;
        }
        arch::aarch64::wait_for_event();
    }
```

(d) Replace the final in_flight drain loop (`while job_ref.in_flight.load(Ordering::Acquire) != 0 { … }`) with the same bounded pattern:

```rust
    let drain_start = arch::aarch64::counter_value();
    loop {
        match crate::kernel::fault_policy::drain_verdict(
            job_ref.in_flight.load(Ordering::Acquire),
            dead_worker_count(),
            arch::aarch64::counter_value().saturating_sub(drain_start),
            stall_ticks,
        ) {
            crate::kernel::fault_policy::WorkerWait::Done
            | crate::kernel::fault_policy::WorkerWait::AbandonDeadWorkers => break,
            crate::kernel::fault_policy::WorkerWait::Wait => {}
            crate::kernel::fault_policy::WorkerWait::Stalled => {
                stalled_job_escalation(b"llm_workers: in_flight drain stalled > 30 s")
            }
        }
        for _ in 0..SPIN_BEFORE_WFE {
            if job_ref.in_flight.load(Ordering::Acquire) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        if job_ref.in_flight.load(Ordering::Acquire) == 0 {
            break;
        }
        arch::aarch64::wait_for_event();
    }
    if dead_worker_count() > 0 {
        PARALLEL_DISABLED.store(true, Ordering::Release);
    }
```

The straggler loop at the top (`while job.in_flight.load(Ordering::Acquire) != 0 { core::hint::spin_loop(); }`, line 301) is now unreachable after a worker death, because `parallel_disabled()` returns first. Keep it.

- [ ] **Step 5: Add the readiness report.** In `src/main.rs`:

(a) Before `for i in 1..=boot_cores {` in kmain, add `let mut cpu_on_ok: u32 = 0;`. In the success branch, directly after `let prefix = b"nexusai: psci cpu_on success for core ";`, add `cpu_on_ok += 1;`.

(b) Add this function near `release_secondary_boot`:

```rust
/// Bounded readiness handshake after releasing the secondaries (review
/// platform-boot-time-power-17).  500 ms is ~100x the observed bring-up.
fn report_smp_online(uart: &mut drivers::uart::Uart, started: u32) {
    let freq = arch::aarch64::counter_frequency_hz();
    let deadline = arch::aarch64::counter_value().saturating_add(freq / 2);
    let workers_expected = kernel::llm_workers::assigned_count() as u32;
    while arch::aarch64::counter_value() < deadline {
        let entered = SECONDARY_ENTER_COUNT.load(Ordering::Acquire) as u32;
        if entered >= started && kernel::llm_workers::worker_count() as u32 >= workers_expected {
            break;
        }
        core::hint::spin_loop();
    }
    let health = kernel::smp::SmpHealth {
        started,
        entered: SECONDARY_ENTER_COUNT.load(Ordering::Acquire) as u32,
        workers_expected,
        workers_online: kernel::llm_workers::worker_count() as u32,
    };
    uart.write(b"nexusai: smp online entered=");
    uart.write_dec(health.entered);
    uart.write(b"/");
    uart.write_dec(health.started);
    uart.write(b" workers=");
    uart.write_dec(health.workers_online);
    uart.write(b"/");
    uart.write_dec(health.workers_expected);
    uart.write_line("");
    if health.degraded() {
        uart.write_line("nexusai: smp DEGRADED — a core accepted PSCI CPU_ON but never reached Rust or never registered as an LLM worker; parallel paths use only the cores that did");
        kernel::logging::log_system(
            arch::aarch64::counter_value(),
            "smp-degraded",
            kernel::logging::LogOutcome::Failure,
            "secondary-not-online",
        );
    }
}
```

(c) In the `if boot_cores > 0 { release_secondary_boot(); … }` block, add `report_smp_online(&mut uart, cpu_on_ok);` as the last statement inside it.

- [ ] **Step 6: Add the worker-trap injection.** In `src/kernel/fault.rs` `inject`, add this arm before `_ =>` and add `worker-trap` to the usage text:

```rust
        b"worker-trap" => {
            unsafe fn trap_on_worker(_ctx: *const (), _start: usize, _end: usize) {
                if crate::arch::aarch64::get_core_id() != 0 {
                    // SAFETY: deliberate BRK on a worker core.
                    unsafe { core::arch::asm!("brk #0x2") };
                } else {
                    crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 10);
                }
            }
            // SAFETY: the kernel touches no memory; ctx is never dereferenced.
            let r = unsafe { crate::kernel::llm_workers::parallel_for(64, 1, 2, core::ptr::null(), trap_on_worker) };
            uart.write_line(if r.is_ok() {
                "fault: worker-trap job completed (no worker claimed a tile)"
            } else {
                "fault: worker-trap job fell back (parallel path unavailable)"
            });
        }
```

- [ ] **Step 7: Run all the tests and confirm they pass.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin smp_health`. Expected: `1 passed`. Then run `make test-fault-response`. Expected: `smp_online: PASS`, `worker_trap: PASS`, and everything else PASS. Then run `make test-llm-selftest`. Expected: PASS, so the parallel path still works when no core faults.

- [ ] **Step 8: Commit.**

```bash
git -C /path/to/nexusai-os add src/kernel/llm_workers.rs src/kernel/smp.rs src/main.rs src/kernel/fault.rs tests/kernel_unit_tests.rs tools/qemu_fault_test.py
git -C /path/to/nexusai-os commit -m "fix(smp): bounded parallel_for waits, dead-worker abandon, readiness report

parallel_for no longer waits forever.  A faulted worker core (marked by
the exception handler) makes core 0 abandon the job, latch the parallel
path off and recompute sequentially.  A live-but-silent worker for 30 s
escalates to a safe reset.  Boot prints 'smp online entered=N/M
workers=W/X' and flags a degraded bring-up.
Review: reliability-resilience-10, APPX core-kernel-v03,
platform-boot-time-power-17.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 11: First stage: reset routing, armed DW-WDT, defined HALT, reset-status print

**Files:**
- Modify: `boot/rk3588-skeleton/Cargo.toml` (`[features]`), `boot/rk3588-skeleton/src/main.rs` (module list lines 6-19; the start of the `#[cfg(feature = "boot-kernel")] unsafe {` block ~1112; the HALT sites at 1152, 1204, 1217, 1240, 1283, 1298, 1454, 1470, 1494, 1516, 1528; `#[panic_handler]` at 3614), `Makefile` (skeleton build lines 4798, 4856, 4936, 5057; new vars), `tests/kernel_unit_tests.rs` (the `mod skel` mount at 31084)
- Test: host (`skel_wdt`), plus a skeleton cross-build

**Interfaces:**
- Consumes: Task 2 `wdt_regs.rs`.
- Produces: skeleton feature `hw-watchdog`, Makefile `SKELETON_WDT`/`SKEL_WDT_ARGS`, skeleton `halt() -> !`.

- [ ] **Step 1: Write the failing host test.** In `tests/kernel_unit_tests.rs`, add to the `mod skel { … }` mount block:

```rust
    #[path = "../boot/rk3588-skeleton/src/wdt_regs.rs"]
    pub mod wdt_regs;
```

Then append:

```rust
#[test]
fn skel_wdt_first_stage_timeout_outlives_kernel_takeover() {
    // The first stage arms TOP 15; the kernel re-arms TOP 13 in kmain
    // before IRQs.  The first-stage window must exceed a worst-case SD load
    // of a 64 MiB kernel at the 24.75 MHz PIO clock (~12 MB/s => ~6 s)
    // plus hashing, BL31 and early kmain.
    use skel::wdt_regs::{dw_wdt_period_ms, DW_WDT_CLK_HZ, SKELETON_TOP};
    assert!(dw_wdt_period_ms(SKELETON_TOP, DW_WDT_CLK_HZ) > 60_000);
    // Same bytes through both mounts (skeleton path and kernel path).
    assert_eq!(skel::wdt_regs::RESET_ROUTING, wdt_regs_under_test::RESET_ROUTING);
}
```

- [ ] **Step 2: Run it and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin skel_wdt`. The test itself could pass as soon as it compiles (the file exists from Task 2). Confirm it compiles and passes, and treat this step as the regression pin for the skeleton constants. The failing half is Step 4's build.

- [ ] **Step 3: Implement.** In `boot/rk3588-skeleton/Cargo.toml` `[features]`, after `verified-boot = ["boot-kernel"]`, add:

```toml
# FAULT (2026-09-29): arm the RK3588 DW-WDT (TOP 15, ~89 s) and program
# TF-A's global-reset routing before loading anything, so a hang anywhere
# in first stage / BL31 / early kmain resets the board and the A/B tries
# counter advances without an operator.  Enabled by the Makefile unless
# SKELETON_WDT=0 (fault-halt-debug bring-up images only).
hw-watchdog = ["boot-kernel"]
```

In `boot/rk3588-skeleton/src/main.rs`, add `mod wdt_regs;` after `mod verify;` (line 13), then add near `rd32`/`wr32`:

```rust
/// Fail-closed stop for the first stage (FAULT 2026-09-29, review
/// platform-boot-time-power-06 / APPX storage-fs-ota-v01).  With
/// `hw-watchdog` the armed DW-WDT turns every HALT into a reset within
/// ~89 s, so the BCB tries counter advances and the other slot gets its
/// turn; without it the board parks as before.
fn halt() -> ! {
    uart::puts("\nHALT");
    #[cfg(feature = "hw-watchdog")]
    uart::puts(" (hardware watchdog armed: the board resets within ~90 s)");
    uart::puts("\n");
    loop {
        unsafe { core::arch::asm!("wfe") }
    }
}
```

At the start of the `#[cfg(feature = "boot-kernel")] unsafe {` block, directly after `uart::puts("\nfirst-stage: loading NexusAI kernel from SD (DWMMC) ...\n");`, insert:

```rust
        #[cfg(feature = "hw-watchdog")]
        {
            // Reset evidence as the BootROM/DDR blob left it (the kernel
            // reads the same registers; comparing the two localises who
            // clears them — Board batch A1).
            uart::puts("first-stage: GLB_RST_ST=");
            uart::put_hex(rd32(wdt_regs::CRU_BASE + wdt_regs::CRU_GLB_RST_ST));
            uart::puts(" PMU1GRF_OS_REG7=");
            uart::put_hex(rd32(wdt_regs::PMU1GRF_BASE + wdt_regs::PMU1GRF_OS_REG7));
            uart::puts("\n");
            // TF-A system_reset_init() routing, at EL3, on BOTH chains (the
            // image-orangepi-5b-llm chain never runs BL31).
            for &(addr, val) in wdt_regs::RESET_ROUTING.iter() {
                wr32(addr, val);
            }
            wr32(wdt_regs::CRU_BASE + wdt_regs::CRU_CLKGATE_CON15, wdt_regs::WDT0_CLK_UNGATE);
            wr32(wdt_regs::WDT_NS_BASE + wdt_regs::WDT_TORR, wdt_regs::torr_value(wdt_regs::SKELETON_TOP));
            wr32(wdt_regs::WDT_NS_BASE + wdt_regs::WDT_CRR, wdt_regs::DW_WDT_KICK);
            wr32(wdt_regs::WDT_NS_BASE + wdt_regs::WDT_CR, wdt_regs::WDT_CR_EN);
            uart::puts("first-stage: hardware watchdog armed (TOP=15, ~89 s)\n");
        }
```

Replace every HALT site with `halt()`:
- The sequence `uart::puts("\nHALT\n"); loop { core::arch::asm!("wfe") }` becomes `halt();` (sites 1152, 1204, 1240, 1283, 1298, 1454, 1494, 1516, 1528).
- `uart::puts("sdmmc: bad kernel header\nHALT\n"); loop { … }` (1217) becomes `uart::puts("sdmmc: bad kernel header"); halt();`.
- The bad-BL31-header message at 1470: drop its trailing `\nHALT\n` and follow it with `halt();`.
- Replace the `#[panic_handler]` body with `halt()`, keeping the signature `fn panic(_info: &PanicInfo) -> !`.

Verify with `grep -n 'HALT\\n' boot/rk3588-skeleton/src/main.rs`. Expected: no output.

In the `Makefile`, next to `LLM_BOARD_FEATURE ?=` (line 4892), add:

```make
# FAULT (2026-09-29): the first stage arms the RK3588 DW-WDT (~89 s) and
# TF-A's reset routing before loading the kernel.  SKELETON_WDT=0 builds it
# without — ONLY for FAULT_FEATURE=fault-halt-debug bring-up images, where a
# halted kernel must stay halted for inspection.
SKELETON_WDT ?= 1
SKEL_WDT_ARGS := $(if $(filter 1,$(SKELETON_WDT)),--features hw-watchdog,)
export SKELETON_WDT
```

In the four recipes at lines 4798, 4856, 4936 and 5057, append ` $(SKEL_WDT_ARGS)` to `cd boot/rk3588-skeleton && cargo build --release --features boot-kernel…`. Example: `cd boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot $(SKEL_WDT_ARGS)`.

- [ ] **Step 4: Build and test.** Run `cd /path/to/nexusai-os/boot/rk3588-skeleton && cargo build --release --features boot-kernel,hw-watchdog`. Expected: `Finished`. This fails before Step 3 with `unknown feature hw-watchdog`. Then run `cd /path/to/nexusai-os/boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot,hw-watchdog`. Expected: `Finished`. Then run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin skel_`. Expected: every `skel_*` and `bl31_params_*` test passes.

- [ ] **Step 5: Commit.**

```bash
git -C /path/to/nexusai-os add boot/rk3588-skeleton/Cargo.toml boot/rk3588-skeleton/src/main.rs Makefile tests/kernel_unit_tests.rs
git -C /path/to/nexusai-os commit -m "feat(skeleton): arm DW-WDT + TF-A reset routing before load; HALT is a defined stop

The first stage programs TF-A's system_reset_init() routing at EL3 (both
boot chains), arms the RK3588 DW-WDT at ~89 s and prints GLB_RST_ST and
PMU1GRF_OS_REG7.  Every HALT goes through halt(), which the armed
watchdog turns into a reset.  SKELETON_WDT=0 is for fault-halt-debug
bring-up only.  All registers board-verify.
Review: platform-boot-time-power-06, APPX storage-fs-ota-v01,
APPX platform-boot-time-power-v06, board-support-15.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 12: Truthful docs and the UCF control

**Files:**
- Modify: `HANDBOOK.md` (lines 331-332; add a section), `README.md` (lines 56, 60-61, 1038-1039), `SECURITY.md` (new section before `## Known Limitations`, line 81), `docs/architecture/system-overview.md` (line 28), `AGENTS.md` (danger-flag list), `docs/compliance/UCF_CONTROLS.yaml` (new control before the `# Sandbox & isolation (SP-2)` banner)
- Generated: `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/IEC62304_TRACEABILITY.csv`, `docs/compliance/ISO27001_SOA.md`, `docs/compliance/RISK_TREATMENT_PLAN.md`
- Test: `python3 tools/compliance/ucf_export.py --check`

**Interfaces:**
- Consumes: Tasks 4-11.
- Produces: UCF control AVL-001.

- [ ] **Step 1: Confirm the check passes before any edit.** Run `python3 tools/compliance/ucf_export.py --check`. Expected: `OK: <n> controls, … validated.` If TRUTH's C-UCFCHECK has landed and the check now fails on pre-existing controls, record that and continue; this task must not add new failures.

- [ ] **Step 2: Update HANDBOOK.md.** Replace the two rows at `HANDBOOK.md:331-332` with:

```markdown
| `reboot [delay-secs]` | Schedule a reboot. Persists `reason=operator`, returns the SD card to 3.3 V, resets via PSCI (BL31 images) or the CRU global soft reset (`image-orangepi-5b-llm`, no BL31). The next boot prints `nexusai: last reset: operator`. |
| `shutdown [delay-secs]` | Schedule a power-off via PSCI SYSTEM_OFF. **Unsupported on the no-BL31 chain** (`image-orangepi-5b-llm`): it prints a refusal; remove power instead. |
| `fault [status]` | Why the previous boot ended (`last-reset=`), the persisted reset record (core, ESR/ELR/FAR, panic location), watchdog state, supervisor service states. Staged tier: never agent-executable. |
```

Then add a new subsection at the end of the console-operations chapter that contains these rows (directly after the "Mutating commands" table):

```markdown
### Fault response (2026-09-29)

- **Panic, fatal trap, SError, native MicroPython fatal**: the kernel prints a dump, persists a reset record (PMU1GRF_OS_REG7 + `.noinit` on RK3588, `.noinit` in QEMU), scrubs the root key and resets. The next boot prints `nexusai: last reset: <cause> streak=<n>` and writes a `SYSTEM_RESET` audit entry.
- **Hang**: a hardware watchdog (RK3588 DW-WDT at 0xFEAF0000, ~22 s; QEMU `-device i6300esb`) resets the device if core 0's main loop stops completing iterations for 180 s, or at once if IRQs are masked. A foreground Python/GUI session counts as progress until the service-pump work lands.
- **Critical service quarantined** (network/medical listeners, console, core scheduler): reset with `reason=supervisor-escalation`.
- **Boot loop**: after 3 consecutive fault resets the device enters **SAFE-HOLD** (`nexusai: SAFE-HOLD cause=boot-loop …` every 30 s; no services). Power-cycle to retry; reflash if it recurs.
- **HIPAA seed gate**: an image without a provisioned root seed enters `SAFE-HOLD cause=seed-gate`. Reflash a provisioned image.
- **SD card in UHS mode**: a watchdog reset cannot return the card to 3.3 V from software. If the board does not come back after a watchdog reset, unplug power for ~10 s (see the FAULT plan's board check A5 for the verified behaviour).
```

- [ ] **Step 3: Update README.md.** Replace line 56 (`- Init/supervisor service lifecycle scaffold with restart backoff`) with `- Service supervisor: stall detection, restart hooks, quarantine, critical-service escalation to a safe reset`. Replace lines 60-61 with `- Defined fault response: persisted reset reason, hardware watchdog (RK3588 DW-WDT / QEMU i6300esb), boot-loop safe hold (fault-injection verbs exist only in test builds)`. In the boot-line list, replace `- \`nexusai: supervisor fault injection hooks enabled\`` with `- \`nexusai: last reset: <cause> streak=<n> hw=0x…\``, followed by `- \`nexusai: watchdog: <backend> armed timeout_ms=<ms>\``.

- [ ] **Step 4: Update SECURITY.md.** Before `## Known Limitations`, insert:

```markdown
## Fault Response (2026-09-29)

- Panics are formatted without the heap and a nested panic skips formatting; every panic, fatal synchronous exception (BRK, trapped system-register access, FP exception, aborts) and SError persists a reset record and resets. Only FP-enable, WFI/WFE hint skip and single-step are recovered in place.
- A hardware watchdog is armed on every boot by the RK3588 first stage and re-armed by the kernel. It is petted from the timer IRQ only while the main loop proves progress.
- Three consecutive fault resets, or HIPAA mode without a provisioned seed, park the device in a documented safe hold: no network services, root key scrubbed, watchdog petted, status every 30 s.
- The next boot audits why the previous one ended (`SYSTEM_RESET`, cause + reset status, no message text).
- `fault inject …` verbs exist only in `fault-injection` test builds and are Staged-tier (never agent-executable).
```

- [ ] **Step 5: Update the architecture overview and AGENTS.md.** In `docs/architecture/system-overview.md` line 28, replace `2. Fault flow: panic/fault -> serial log -> watchdog/restart policy (future)` with `2. Fault flow: panic/trap/SError/hang -> dump + persisted reset record -> safe reset (PSCI or CRU) or safe hold -> next boot prints + audits the cause (kernel::fault, drivers::wdt)`. In `AGENTS.md`, under "Danger flags", add:

```markdown
- `fault-halt-debug` — panics/traps HALT instead of resetting and the kernel
  never arms the watchdog; bring-up debugging only, pair with
  `SKELETON_WDT=0` on RK3588. `fault-injection` — test-only `fault inject`
  verbs; never in a shipped image.
```

- [ ] **Step 6: Add the UCF control.** In `docs/compliance/UCF_CONTROLS.yaml`, directly before the comment banner `# Sandbox & isolation (SP-2)`, insert:

```yaml
- id: AVL-001
  title: Defined fault response — watchdog, persisted crash record, safe reset / safe hold
  family: Availability & Fault Response
  type: corrective
  owner: platform-engineering
  description: |
    Every kernel fault (panic, fatal trap, SError, native interpreter fatal,
    hang, quarantined critical service, boot loop, HIPAA seed gate) takes a
    defined response: persist the reason where it survives a warm reset,
    then reset through the path proven on the target or enter a documented
    safe hold; the next boot prints and audits the cause.
  frameworks:
    iso_14971: ["7.1", "7.2"]
    iec_62304: ["7.2.2", "9.1"]
    soc2: [A1.2]
  implementation: |
    src/kernel/fault.rs + src/kernel/fault_policy.rs (reset record, safe_reset,
    safe_hold, boot classification, IRQ-side watchdog petting);
    src/drivers/wdt.rs (RK3588 DW-WDT, QEMU i6300esb);
    boot/rk3588-skeleton/src/wdt_regs.rs (first-stage arming + TF-A reset
    routing); src/kernel/supervisor.rs (critical-service escalation).
  test_procedure: |
    1. cargo test --test kernel_unit_tests --target aarch64-apple-darwin fault_policy
    2. make test-fault-response && make test-fault-seed-gate
    3. Board batch A/B in docs/superpowers/plans/2026-09-29-gap-fault-response.md
  evidence_artifact:
    - "tools/qemu_fault_test.py transcript (.state/fault-serial.log)"
    - "Board batch transcripts (archived by SOAK)"
  frequency: per-release
  automation_status: semi-automated
  customer_inheritable: false
  current_state:
    status: partial
    notes: "QEMU-verified (make test-fault-response, make test-fault-seed-gate). RK3588 board verification pending (FAULT plan board batch A/B). Flip to implemented only with archived board transcripts."
    references: ["src/kernel/fault.rs", "src/kernel/fault_policy.rs", "src/drivers/wdt.rs", "tools/qemu_fault_test.py"]
  remediation:
    sub_project: SP-2
    target_quarter: 2026-Q4
    effort_pd: 3
```

- [ ] **Step 7: Validate and regenerate.** Run `python3 tools/compliance/ucf_export.py --check`. Expected: `OK: <n+1> controls …`. Then run `python3 tools/compliance/ucf_export.py --emit`. Expected: `Emitted cross-walk views.` Then run `git -C /path/to/nexusai-os status --short -- 'COMPLIANCE_*' docs/compliance/`. Expected: only generated files and `UCF_CONTROLS.yaml` changed.

- [ ] **Step 8: Commit.**

```bash
git -C /path/to/nexusai-os add HANDBOOK.md README.md SECURITY.md AGENTS.md docs/architecture/system-overview.md docs/compliance/UCF_CONTROLS.yaml docs/compliance/COMPLIANCE_SOC2_CONTROLS.md docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/ISO27001_SOA.md docs/compliance/RISK_TREATMENT_PLAN.md
git -C /path/to/nexusai-os commit -m "docs(fault): document the fault response; add UCF AVL-001 (partial)

HANDBOOK reboot/shutdown caveats, fault status and safe-hold procedure;
README and SECURITY no longer claim fault-injection hooks or a future
watchdog; system-overview fault flow; AGENTS danger flags.  AVL-001 stays
'partial' until the board batch transcripts are archived.
Review: reliability-resilience-04, platform-boot-time-power-07.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Board verification batch

The batch needs two flashes. Run them in this order, on a serial console (`docs/ORANGEPI_5B_BOARD.md`, picocom at 1500000). Before each flash, run `make test-fault-response` on the same commit and require a PASS. Archive every transcript under `.state/board-evidence/fault-2026-09-29/` for SOAK and TRUTH.

### Flash A: daily chain (no BL31, single core, LLM)

Build it with `make image-orangepi-5b-llm FAULT_FEATURE=fault-injection` (with `SKELETON_WDT=1`, the default), then flash it with `make flash-orangepi-5b-llm`. Start from a cold boot: unplug for 10 s, then plug in.

| # | Action | Expected | If it fails |
| --- | --- | --- | --- |
| A1 | Cold boot. Read the first-stage and kernel logs. | `first-stage: GLB_RST_ST=… PMU1GRF_OS_REG7=00000000`, then `first-stage: hardware watchdog armed (TOP=15, ~89 s)`. Later: `nexusai: last reset: cold-power-on streak=0 hw=0x…`, `nexusai: serror: unmasked …`, `nexusai: watchdog: dw-wdt armed timeout_ms=22369`, `NexusAI OS: uart cli ready`. | `OS_REG7 != 0` on a cold boot: the rkbin DDR blob uses os_reg[7], so pick another register (owner decision 7). No `armed`, or the board resets in about 89 s: the WDT clock or base is wrong, so check wdt_regs against the TRM. `serror: pending at boot`: an early probe latched an SError; record ESR from `fault status` and hand it to BOARD. |
| A2 | `fault status` | `fault: last-reset=cold-power-on streak=0`, then `fault: hw glb_rst_st(boot)=0x… glb_rst_con=0x000000000000FFDF … os_reg7=0x000000004E58A500`, `fault: dw-wdt comp_params_1=0x…` (bit 6 set), `fault: watchdog=dw-wdt armed=1 timeout_ms=22369 pets=<rising> decision=pet boot_phase=0`, `fault: reset-path=cru-glb-srst`. | `glb_rst_con` ≠ `…FFDF`: the EL3 routing write did not stick (SGRF secure access), so the WDT may not reset the SoC. `pets` not rising: the IRQ hook is not wired. |
| A3 | `reboot` | `nexusai: safe-reset reason=operator`, then the board comes back **without a power cycle**. Then `fault status` shows `last-reset=operator streak=0` and `glb_rst_st(boot)` with bit 0 or 1 set. | No return: the CRU `GLB_SRST_FST` write did not reset, or the SD card is stuck at 1.8 V. Check whether a UART breadcrumb appeared. `last-reset=unexpected-reset`: OS_REG7 and `.noinit` were both lost across the global reset, so take owner decision 7. |
| A4 | `fault inject panic` | `PANIC raw loc=src/kernel/fault.rs:…`, `PANIC msg: fault-injection: operator-requested panic`, `safe-reset reason=panic`, the board returns, and `fault status` shows `last-reset=panic streak=1` and `msg=fault-injection: operator-requested panic`. | `record none` with the right `last-reset`: `.noinit` DRAM does not survive; OS_REG7 alone carries the reason (acceptable, note in AVL-001). |
| A5 | `fault inject clear-streak`, then `fault inject hang-irqoff`, then wait 60 s | The board resets within about 25 s and returns without a power cycle. `fault status` shows `last-reset=watchdog` and `glb_rst_st(boot)` with bit 4 or 5 set. Run `fault status` again: `glb_rst_st(now)` shows whether the `0xFFFF` write cleared it. | **No return after a watchdog reset**: the SD card is stuck at 1.8 V, so take owner decision 5. Returns but `last-reset=unexpected-reset`: the GLB_RST_ST bit layout differs from the U-Boot generic header, so record the raw value and fix `decode_glb_rst_st`. |
| A6 | `fault inject clear-streak`, then `fault inject panic` three times, re-running it after each return | After the 3rd, `nexusai: SAFE-HOLD cause=boot-loop last=panic streak=3 …`, repeated every 30 s, with no reset for 2 minutes. Then unplug for 10 s and plug in: a normal boot with `last reset: cold-power-on`. | A reset during the hold: the hold loop does not pet. |
| A7 | Normal work. `llm status`; a 60 s `llm infer` session; run a GUI Python app for 5 minutes; `fault inject busy 60`. | No reset. `fault status` keeps `decision=pet`. | A reset during the LLM auto-load at boot: the boot phase overran 300 s, or a long IRQs-masked section exists (`last-reset=watchdog` with `boot_phase=1`). Capture it and hand it to AI. |
| A8 | After A3/A5, run `llm infer "hello"` | A sane answer: after a warm reset, NPU/PMIC state must not poison inference. | Garbage or a hang: the per-boot one-shots need a cold boot. Record it and hand it to SOAK (PMIC readback) and AI. This bears on owner decision 5. |
| A9 | `shutdown` | `nexusai: shutdown unsupported on this boot chain …`, and the device keeps running. | Anything else: the BL31 detection is wrong. |

### Flash B: BL31 + SMP chain

Build it with `make image-orangepi-5b-bl31 FAULT_FEATURE=fault-injection`, then flash it with `make flash-orangepi-5b-llm FLASH_IMG=.state/rk3588-boot/nexusai-5b-bl31.img`.

| # | Action | Expected | If it fails |
| --- | --- | --- | --- |
| B1 | Boot, then `fault status` | `nexusai: smp online entered=7/7 workers=4/4` (or the counts `cpu_on` reported), `fault: reset-path=psci+cru-glb-srst psci_version=0x…` (a positive value). | An SMC abort again: the a932dda fix regressed, so collect `TRAP_EC`/ESR. |
| B2 | `reboot` | `safe-reset reason=operator`, then a return through PSCI with no power cycle. This is the first board confirmation of the a932dda fix. | No return: PSCI SYSTEM_RESET does nothing. The CRU fallback should still fire. If not, report it. |
| B3 | `fault inject clear-streak`, then `fault inject hang-irqoff` | A watchdog reset under the TF-A-programmed routing, then `last-reset=watchdog`. | As A5. |
| B4 | `fault inject worker-trap` (only if B1 shows workers ≥ 1) | `TRAP_EC=0x3c` from a core ≠ 0, then `safe-reset reason=fatal-trap`, a return, and `fault: record … core=<4..7>`. | A hang with no reset: the secondary's `safe_reset` path is broken, so capture the UART. |
| B5 | `shutdown` | The board powers off (PSCI SYSTEM_OFF). The LEDs state whether the PMIC cut the rails. | Not off, or a hang: record it and hand it to SOAK (RK806 power-off path). |

When A1-A9 and B1-B5 pass, flip AVL-001 `current_state.status` to `implemented`, list the transcript paths in `references`, run `ucf_export.py --emit`, and commit. TRUTH then updates RISK_FILE H-03.

## Handoffs and out of scope

- **TRUTH:** rewrite `docs/compliance/RISK_FILE_14971.md` H-03 measure 2 (lines 176-179). Before the board batch: "Watchdog + crash capture + safe reset are implemented and QEMU-verified (UCF AVL-001, partial); RK3588 verification pending — residual risk NOT yet reduced by this measure." After the batch: cite AVL-001 as implemented. Also remove the phantom control ids that H-03 cites (TEST-001, LOG-001 is real). `docs/compliance/SIEM_ALERT_RULES.md:156` AVAIL-003 should key on the `SYSTEM_RESET` audit action and the `previous-reset` security log line.
- **SVC:** `service_pump` calls `fault::note_checkpoint(ProgressSource::…, now)` from every origin. After the MicroPython VM hook lands, set `fault::INTERIM_PYTHON_BUSY_PETS = false` and add a QEMU scenario: a 200 s Python busy loop with the VM hook still pets, while a C-level hang inside a native module resets. SVC also removes the `task_service_io` gate, and with it the ServiceIo stall exemption.
- **OTA:** consume `safe_reset(ResetReason::OtaRollback)`, `last_reset_reason()`, `watchdog_armed()` and `supervisor::heartbeat(ServiceId::OtaManager, now)`. The first stage now arms the WDT on **every** boot (`hw-watchdog`), so OTA-11 does not need its own probation arming; it should include `wdt_regs.rs` (not `wdt.rs`). A probationary boot whose previous reset was `Watchdog`, `Panic` or `FatalTrap` must not confirm. Board check A5 answers OTA's B-8 and decision 6.
- **SOAK:** thermal (TSADC, clock-boost throttling), which is the thermal half of board-support-15, plus the TSADC shut iomux line deliberately omitted from `RESET_ROUTING`, the RK806 power-off path for `shutdown` on the no-BL31 chain, PMIC rail state after a warm reset (A8), and archiving the board transcripts.
- **TIME:** QEMU's 0x0901_0000 is the PL031 RTC. The deleted SP805 driver would have written RTCLR, and nothing else touches it now. Reset records carry counter ticks only; C-TIME wall-clock stamps on the audit entry come from the audit layer.
- **AUDIT:** `AuditAction::SystemReset = 29` was added. The audit persistence and export work must carry it. The panic path no longer writes `log_security`, because the next-boot entry replaces it.
- **AI:** register real `supervisor::register_restart_hook` hooks for `LlmRuntime` and `NpuRuntime` only with a tested re-init (today `llm_runtime::init` resets config, which is not a restart). Also review A7 and A8.
- **AGENT:** register a hook for `AgentControl` under the same rule. The agent must never be able to run `fault …` (it is Staged tier).
- **BOARD:** if A1 shows `serror: pending at boot`, root-cause the early SError. Owner decision 2 (a maintenance console in safe hold) also belongs to BOARD/CONSOLE's rescue work (board-07).
- **CI:** add `make test-fault-response` to the QEMU CI job, and the `fault_policy`, `wdt_regs`, `supervisor_policy`, `smp_health` and `skel_` host filters to the host-test job.
- **Out of scope:** a PMIC hardware reset path; an EL0/IRQ-context stack for the fault path (KERNEL); making `tools/board_llm_firstboot_test.py` use `reboot` instead of a power cycle (do it after B2/A3 pass).

## Open decisions for the owner

1. **Policy for a fatal trap on a secondary core.** Options: reset the whole system (this plan's default), or degrade (park the core, disable the parallel path, keep running). *Recommendation:* reset. A trapped core may have corrupted shared memory, and in the halt-debug build the degrade path still exists for debugging.
2. **Console during safe hold.** This plan's hold is a UART status line with no console. *Recommendation:* ship it now. A read-only maintenance console belongs to the CONSOLE/BOARD rescue work.
3. **`MAIN_LOOP_STALL_SECS = 180` and the interim Python-busy petting until SVC lands.** *Recommendation:* accept both. Without the interim rule, every clinical GUI session longer than 20 s would reset the device. The residual gap (a hang inside Python is caught only if IRQs get masked) closes with SVC's VM hook.
4. **First-stage watchdog on every 5B image, with `SKELETON_WDT=0` only for `fault-halt-debug` images.** *Recommendation:* yes. It is the only protection for hangs in the skeleton, in BL31 and before kmain.
5. **Watchdog reset with the SD card in UHS 1.8 V** (settled by A5). If the board does not return, the options are: (a) accept a manual power cycle after watchdog resets; (b) keep the card at 3.3 V high-speed on clinical images (about half the SD read speed); (c) rely on the reset-output routing to have the RK806 restore rails. *Recommendation:* try (c) first, since the skeleton already enables the reset output. Fall back to (b) for clinical images if A5 fails.
6. **`shutdown` on the no-BL31 chain** stays unsupported (refused with a message) until SOAK provides an RK806 power-off. *Recommendation:* accept.
7. **Scratch register choice** (PMU1GRF_OS_REG7). If A1 shows the DDR blob writes it, or A3 shows it does not survive, *recommendation:* rely on `.noinit` alone where A4 proves DRAM survives, and otherwise try PMU1GRF os_reg[6], re-running A1/A3.
