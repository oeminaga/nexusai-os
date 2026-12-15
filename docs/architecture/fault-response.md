# Fault response (FAULT workstream, 2026-09-29)

Operator view of how NexusAI OS reacts to kernel faults. Control: UCF
AVL-001. Implementation: `src/kernel/fault.rs`, `src/kernel/fault_policy.rs`,
`src/drivers/wdt.rs`, `boot/rk3588-skeleton/src/wdt_regs.rs`,
`src/kernel/supervisor.rs`.

## Console

| `reboot [delay-secs]` | Schedule a reboot. Persists `reason=operator`, returns the SD card to 3.3 V, resets via the CRU global soft reset on RK3588 (PSCI SYSTEM_RESET first only in `psci-system-reset` builds, because the SMC aborted on the 5B chain, board 2026-10-09) and via PSCI on QEMU. The next boot prints `nexusai: last reset: operator`. |
| `shutdown [delay-secs]` | Schedule a power-off via PSCI SYSTEM_OFF. **Unsupported on a boot chain without BL31**: it prints a refusal; remove power instead. (When this was written `image-orangepi-5b-llm` had no BL31; every current 5B image recipe builds with BL31.) |
| `fault [status]` | Why the previous boot ended (`last-reset=`), the persisted reset record (core, ESR/ELR/FAR, panic location), watchdog state, supervisor service states. Staged tier: never agent-executable. |

## Behaviour

- **Panic, fatal trap, SError, native MicroPython fatal**: the kernel prints a dump, persists a reset record (PMU1GRF_OS_REG7 + `.noinit` on RK3588, `.noinit` in QEMU), scrubs the root key and resets. The next boot prints `nexusai: last reset: <cause> streak=<n>` and writes a `SYSTEM_RESET` audit entry.
- **Hang**: a hardware watchdog (RK3588 DW-WDT at 0xFEAF0000, ~22 s; QEMU `-device i6300esb`) resets the device if core 0's main loop stops completing iterations for 180 s, or at once if IRQs are masked. A foreground Python/GUI session counts as progress until the service-pump work lands.
- **Critical service quarantined** (network/medical listeners, console, core scheduler): reset with `reason=supervisor-escalation`.
- **Boot loop**: after 5 consecutive fault resets (above the 3 OTA probation boots, so a failed update still rolls back) the device enters **SAFE-HOLD** (`nexusai: SAFE-HOLD cause=boot-loop …` every 30 s; no services). Power-cycle to retry; reflash if it recurs.
- **HIPAA seed gate**: an image without a provisioned root seed enters `SAFE-HOLD cause=seed-gate`. Reflash a provisioned image.
- **SD card in UHS mode**: a watchdog reset cannot return the card to 3.3 V from software. If the board does not come back after a watchdog reset, unplug power for ~10 s (see the FAULT plan's board check A5 for the verified behaviour).

## Test builds

`fault inject <panic|oom|nested|brk|abort|hang-irqoff|hang-irqon|busy <s>|stall-secs <s>|escalate|worker-trap|clear-streak>`
exists only in `fault-injection` builds (`make test-fault-response`,
`make test-fault-seed-gate`). `fault-halt-debug` builds halt instead of
resetting (bring-up only; pair with `SKELETON_WDT=0` on RK3588).
