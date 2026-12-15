# Safety link, host side

How NexusAI OS talks to the ICU monitor's safety MCU. System design:
`docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md`; this slice:
`docs/superpowers/specs/2026-11-21-safety-host-link-design.md`. Protocol:
`docs/architecture/safety-link-protocol.md`. MCU side:
`docs/architecture/safety-mcu-alarm-core.md`.

Status: QEMU bench only. No board has the MCU, a transport or a link key yet.

## The rule

The safety MCU decides the alarms and the numbers. The host shows them and reports back what it
showed. The host never creates, edits, reorders or silently drops an alarm, never formats a
device value on its `vital` / `vital_group` tiles and never judges a device value against a
limit. If the host cannot show something
exactly as sent, it says so, and the MCU raises its own display-failure alarm.

## Pieces

| File | What it does |
|---|---|
| `src/kernel/safety_stream.rs` | Frames on a byte stream (`u16` length + frame), re-synchronising. Used by the kernel and by `tools/safety_mcu_emu`. Pure. |
| `src/kernel/safety_host.rs` | `HostLink`: the `nxsafe-link` endpoint in host role, handshake retry, 100 ms heartbeat, `DeviceView` (the MCU's latest alarms, numerics, technical status), `tile`, `ReportBuilder`. Pure. |
| `src/kernel/safety_link_svc.rs` | The lock, the transport, kernel HMAC-SHA-256 and RNG, bus publishing, audit rows, `safety status`. |
| `src/drivers/safety_uart.rs` | Polled PL011 at `0x0904_0000` (QEMU `virt`'s second UART). Bench only. |
| `src/kernel/ui_engine.rs` | Device-driven `vital` / `vital_group` tiles, the MCU's alarm list on `alarm_bar`, the render report. |

## Features

| Feature | Gives |
|---|---|
| `safety-link` | The service, with no transport and no key: the link stays down and `safety status` says why. |
| `safety-link-qemu` | QEMU bench: the second PL011 as transport and the emulator's all-zero key. Does not compile with `soc-rk3588` or any `board-*` feature. |
| `icu-monitor` | `safety-link` + `fhir-r4` + `hl7-v2` + `mllp` + `ieee-11073`. No `dicom`. |

## Life of a link

1. Idle: the host sends `Hello` every second.
2. Established: a heartbeat every 100 ms. Each `AlarmState`, `Numerics` and `TechStatus` frame
   replaces that part of the view.
3. Freshness is judged per kind: an alarm list older than 500 ms, or a numerics block older
   than 1.5 s, is forgotten even while other frames keep the link alive.
4. MCU silent for 500 ms: the view is **not live** and everything known is forgotten. Device tiles show `---` with `NO LINK`, and
   the alarm bar shows `NO DATA FROM SAFETY MCU` instead of the last list.
5. MCU silent for 2 s, or it answers "no session": a new handshake. A new session starts from
   an empty view, so nothing of a restarted MCU's old state is shown.

## What the screen shows for a device signal

From the first session of a boot on, a signal in the link table is drawn from the MCU's frames
only, on the local bed:

- value and unit: the MCU's strings. A group joins its parts' strings (`120/80 (93)`).
- colour and note: the MCU's alarm on that signal, if any.
- alarm bar: the MCU's list first, in the MCU's order, on screens that show the local bed.
  Simulator-origin entries, if any other bed has them, come after.

Only `vital`, `vital_group` and `alarm_bar` work this way. Trends, tables, bar ranges and deltas
read the bus, so they show the MCU's values formatted by the host, are not part of the render
report, and go stale by the bus's own timing rather than at once.

The values also go to the local bed's bus as `Origin::Device`, for trends and `vitals show`.
While the link is up, `vitals sim start` on the local bed answers `device-source-active`.

## The render report

Each refresh of a monitoring window builds one report, with the same functions the draw uses:

- an alarm counts when it fits the alarm bar whole;
- a numeric counts when its tile is visible and its value fits without falling back to `###`;
- a string counts only if the device font draws it as sent (`font_safe`);
- the sequence numbers are those of the snapshot that was rendered.

One window owns the report at a time; a second window's report is ignored until the owner has
stopped for 500 ms. A report that is not renewed for 500 ms (window closed, GUI frozen) is no
longer claimed: the heartbeat then shows nothing and its frame counter stands still. A new
session never reuses the old session's report.

The heartbeat carries the report. The MCU checks it (`crates/nxsafe-core/src/hostwatch.rs`):
frame counter moving, sequences current, enough alarms shown, every required numeric shown,
token equal. With no monitoring window open the report shows nothing and the MCU raises its
display-failure alarm after its boot grace.

Not covered: a window drawn over the monitoring window, and pixels after the renderer. The MCU's
own trusted display bounds both for HR, SpO2 and the alarm category.

## Where it runs

`safety_link_svc::tick()` is called from `svc::service_pump` on every origin, before the
idle-plan return. Core 0 only. It takes locks with `try_lock` only and does no filesystem I/O;
the vitals catalog is loaded by the first monitoring window or `vitals` / `safety` verb, and
numerics are not published to the bus before that. Lock order: link service, then `VITALS`.

After a host stall (more than 200 ms between two ticks) silence and freshness are not judged
for 300 ms, so the backlog on the wire is read before the MCU is called silent.

A core-0 stretch that does not pump for more than 500 ms makes the MCU distrust the display; 2 s
raises its display-failure alarm. A dedicated core for the link is the planned fix.

## Audit

`AuditAction::SafetyLink` = 36 (`SAFETY_LINK`), resource `safety_link/<event>`:

| Event | `data_hash` | Result |
|---|---|---|
| `up` | MCU firmware version | Failure when the catalog digests differ |
| `down` | 0 | Failure |
| `alarm` | sequence (low 24 bits), top priority in the high byte | Success |
| `lost` | frames lost; at most one row per second | Failure |

Alarm text is never hashed in: it can carry values.

## Console

`safety status` prints the link state, the MCU's firmware and catalog match, frame counters,
the last numerics block, the last render report and the MCU's alarm list. There is no verb that
pauses, acknowledges or changes an alarm: the link has no such message.

## Tests

- `tools/safety_mcu_emu/tests/host_link_tests.rs`: `HostLink` against the real alarm core
  (`make test-safety-mcu-emu`).
- `tests/medical_gui_tests.rs`: the deframer, and the parity of `font_safe` and
  `group_text_strs` with `vitals_bus`.
- `make test-safety-host-link`: the kernel in QEMU against the emulator over the second UART.
  Wall-clock timed against the MCU's 30 s boot grace, so it is not part of `test-qemu-ci`.

## Not built yet

Settings propose and CONFIRM, a dedicated core, key provisioning and attestation, MCU images in
OTA, waveforms from the MCU, exports and recordings from device readings, the `medimg` feature
split, `TimeSync` and `AiAdvisory`.
