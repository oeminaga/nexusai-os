# Fault response

## What happens on a fault

- Panic, fatal trap, SError, native MicroPython fatal: the kernel prints a
  dump, persists a reset record (core, ESR/ELR/FAR, panic location and
  message), scrubs the root key and RESETS. It does not halt.
- Hang: a hardware watchdog (RK3588 DW-WDT, ~22 s; QEMU `i6300esb`) resets
  the device if core 0's main loop stops completing iterations for 180 s,
  or at once if IRQs are masked.
- Critical service quarantined (network/medical listeners, console, core
  scheduler): reset with `reason=supervisor-escalation`.
- Boot loop: after 5 consecutive fault resets (above the 3 OTA probation
  boots, so a bad update still rolls back first) the device enters
  SAFE-HOLD: `nexusai: SAFE-HOLD cause=boot-loop ...` every 30 s, no
  services. Power-cycle to retry; reflash if it recurs.
- Unprovisioned root seed (HIPAA seed gate): `SAFE-HOLD cause=seed-gate`.
  Reflash a provisioned image.

## Reading the panic banner

```text
PANIC raw loc=src/kernel/foo.rs:123
PANIC msg: <panic message>
```

`loc` is the source file and line; `msg` is the formatted panic text
(truncated to 192 bytes). `PANIC nested` means the panic path itself
panicked — the device resets without formatting.

After the reset the next boot prints:

```text
nexusai: last reset: <cause> streak=<n> hw=0x<raw>
```

Causes: `panic`, `fatal-trap`, `watchdog`, `supervisor-escalation`,
`operator`, `ota-rollback`, `seed-gate`, `cold-power-on`,
`unexpected-reset`, `thermal-reset`. `streak` counts consecutive fault
resets (boot-loop guard). A `SYSTEM_RESET` audit entry is written too.

## Console

- `fault` / `fault status` — last-reset cause and streak, the persisted
  record (`reason core esr elr far line file_hash msg`), watchdog state
  (armed, timeout, pets, decision, stall_secs), supervisor service states
  and the reset path. Staged tier: never agent-executable.
- `reboot [delay-secs]` — operator reset; next boot shows
  `last reset: operator`.
- `shutdown [delay-secs]` — PSCI power-off. Unsupported on the no-BL31
  chain (`image-orangepi-5b-llm`): it refuses; remove power instead.

## SD card gotcha (RK3588)

A watchdog reset cannot return a UHS-mode SD card to 3.3 V from software.
If the board does not come back after a watchdog reset, unplug power for
~10 s.

## Test builds only

`fault inject <panic|oom|nested|brk|abort|hang-irqoff|hang-irqon|busy <s>|
stall-secs <s>|escalate|worker-trap|clear-streak>` exists only in
`fault-injection` builds. `fault-halt-debug` builds HALT instead of
resetting and never arm the watchdog (bring-up only). Neither ships.
