# Safety link, host side: first slice (design)

Date: 2026-11-21. Sub-project 3 of
`docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md` (section 5.6, 5.7),
first slice. Approved by the operator 2026-11-21 ("great, commit, merge and push") on the scope
below.

## 1. Intent

The safety MCU decides the alarms and the numbers. This slice makes the NexusAI host show what
the MCU says, end to end, and report back what it drew, so the MCU's host watch can pass. It is
pure software and is proved in QEMU against `tools/safety_mcu_emu`, which runs the real alarm
core.

## 2. Goals, non-goals, anti-goals

Goals

- A kernel link service: the host end of `nxsafe-link`, behind a new feature `safety-link`.
- MCU numerics reach `vitals_bus` as `Origin::Device` on the local bed.
- For device-origin readings the monitoring screen draws the MCU's strings verbatim, and the
  alarm bar shows the MCU's alarm list only.
- A heartbeat every 100 ms that carries what the screen was handed: sequence numbers, how many
  alarms fitted, which numerics were shown, the display token and a frame counter.
- Audited link and alarm events (new audit action 36 `SafetyLink`).
- One QEMU test: link up, numbers from the MCU, asystole on the screen, display-failure alarm on
  the MCU when the monitoring window closes.

Non-goals (later slices)

- The settings propose and CONFIRM flow.
- A dedicated core for the link service.
- Key provisioning, attestation of MCU firmware, MCU images in OTA.
- Waveforms from the MCU (the alarm core does not send `Wave` yet; wave boxes show no signal).
- FHIR / HL7 / 11073 export and recordings sourced from device readings.
- Splitting `medimg` behind its own feature (it is used from `python.rs`, `cli.rs`, `camstream`,
  `llm_remote`; that refactor is its own change). `icu-monitor` leaves `dicom` out today.
- `TimeSync`, `AiAdvisory`.

Anti-goals

- The host must never decide that an alarm exists, change an alarm's text or priority, or drop
  one silently. A string the host cannot draw as sent is reported as NOT shown.
- No link key in a board image by accident: the bench feature `safety-link-qemu` (transport and
  test key together) refuses to compile with `soc-rk3588`.

## 3. Approaches considered

1. **Render from the bus only.** Publish MCU values to `vitals_bus` and let the existing widget
   code format them. Rejected: the host would format numbers and evaluate limits itself, so the
   display token could not cover what is on screen, and two formatters could disagree.
2. **A separate "device" screen.** A new fixed screen drawn only from MCU frames. Rejected: it
   throws away the presets, `medical_policy` and the NXUI screens (system design 5.7).
3. **Chosen: MCU strings through the existing widgets.** `vital`, `vital_group` and `alarm_bar`
   keep their layout code. When a signal's reading comes from the MCU, the widget's value text,
   unit, colour and note come from the MCU's frame, and the same fit functions that drive the
   draw decide what goes into the heartbeat report. The bus still gets the values, for trends,
   `vitals show` and later export.

## 4. Design

### 4.1 Pieces

| Piece | Kind | Responsibility |
|---|---|---|
| `kernel/safety_stream.rs` | pure leaf | Frames on a byte stream: `u16` little-endian length, then the frame. Resynchronises on garbage. Shared with the emulator by `#[path]`. |
| `kernel/safety_host.rs` | pure leaf | `HostLink<P>`: the `Endpoint` in host role, handshake retry, heartbeat timing, the `DeviceView` (latest alarms, numerics, technical status), events for the audit trail, and the render report with its token. |
| `kernel/safety_link_svc.rs` | glue | The lock, the transport, the kernel `Platform` (HMAC-SHA-256, RNG), bus publishing, audit rows, `safety status`. |
| `drivers/safety_uart.rs` | driver | Polled PL011 at `0x0904_0000`, the second UART of QEMU `virt` (feature `safety-link-qemu`). Stands in for the board's SPI link. No transport exists on RK3588 yet; the service says so. |
| `kernel/ui_engine.rs` | change | Device-origin rendering and the render report. |
| `tools/safety_mcu_emu` | change | `--unix <socket>` transport and a `DISPLAY_FAIL on/off` line on stderr. |

### 4.2 Stream framing

The emulator already writes `u16` length + frame. On a UART the reader can start mid-stream, so
the deframer accepts a candidate only if its length is a legal frame length and the two bytes
after the length are the frame magic; a complete candidate that fails `frame::decode` (CRC and
header checks) costs one byte and a `resyncs` count. Nothing here is trusted: the endpoint
still judges every frame.

### 4.3 Host link state machine

- Idle: send `Hello` at once, then every 1 s until established.
- Established: heartbeat every `HEARTBEAT_PERIOD_MS` (100 ms). `PeerReset` (the MCU answered
  `Nak(NoSession)`) starts a new handshake at once.
- Silent for more than `DISPLAY_FAIL_MS` (2 s) while established: the view is marked not live
  and the host starts handshaking again. Silent for more than `PEER_SILENT_MS` (500 ms): the
  view is marked not live.
- Every authenticated `AlarmState`, `Numerics` and `TechStatus` replaces that part of the view.
  `SettingsEcho` and `Wave` are accepted and ignored in this slice.

"Not live" means: the screen shows `---` for device numerics with the note `NO LINK`, and the
alarm bar shows `NO DATA FROM SAFETY MCU` in the high-priority colour instead of the last alarm
list. That line is a host status, not a patient alarm: the MCU's own speaker and lamps carry
the alarms when the host or link is gone. A stale alarm list is never shown as current.

### 4.4 What the screen draws for device readings

A widget is device-driven when the link has ever been established this boot, the signal is in
the link table and the widget is on the local bed. Then:

- value text and unit: the MCU's `text` and `unit`, verbatim. A group joins its parts' texts
  with the layout's separators (`120/80 (93)`).
- colour and note: if the MCU's alarm list has a non-technical alarm for that signal, the
  alarm's priority colour and text; otherwise the signal colour. A non-OK quality shows the
  quality tag as the note.
- no host limit evaluation at all for these widgets.
- alarm bar: the MCU's alarms in the MCU's order, before any simulator-origin entries.

### 4.5 Render report

Built once per monitor refresh, from the same functions the draw uses:

- `alarms_shown`: how many MCU alarms `alarm_fit` fits in the alarm bar's rectangle. Zero when
  the screen has no alarm bar or the window is not drawn natively.
- `shown_mask`: bit *i* set when numeric entry *i* of the current block is shown by a widget
  whose whole value fits (`fit_scale` did not fall back to `###`).
- an entry counts only if `display_safe(text) == text`, for alarms and numerics alike.
- `token`: `nxsafe_link::token::display_token` over those.
- `frame_counter`: incremented on every refresh.

A window drawn by a Python renderer, or one with no device tile and no alarm bar, reports
nothing. Another window drawn over the monitoring window is not detected (the window manager's
occlusion is not tracked).

With no monitoring window open the host still heartbeats, with a report that shows nothing and
a frame counter that does not move. The MCU then raises its display-failure alarm, which is the
correct outcome for a monitor with no monitoring screen.

### 4.6 Bus publishing

Each `Numerics` block publishes its entries to bed 0 as `Origin::Device` with the wire quality
mapped to `Quality`. Signals the live catalog does not have are skipped and counted. While the
link is established `vitals sim start` on the local bed is refused (`device-source-active`).

### 4.7 Key and identity

`safety-link-qemu` (QEMU only, compile error with `soc-rk3588`) brings the second-PL011
transport and the all-zero key the emulator defaults to. The two travel together because the
port only exists when QEMU is given a second `-serial`, and touching it otherwise is an external
abort. Without the feature there is no transport and no key: the service stays down and
`safety status` says `no transport on this build`. Identity: kernel version word, zero
hash, `generated::CATALOG_DIGEST`.

### 4.8 Where it runs

`safety_link_svc::tick()` is called from `svc::service_pump` before the idle-plan return, like
the Type-C role tick, so it runs from the main loop, the MicroPython hook, GUI idle waits and
the LLM per-layer callback. Core 0 only. Every lock is taken with `try_lock`; a busy tick is
skipped, never blocked. Lock order: link service, then `VITALS`. The NXUI engine copies the
view before it takes `VITALS`.

### 4.9 Audit

Action 36 `SAFETY_LINK`, resource `safety_link/<event>`: `up` (data = firmware version; result
Failure when the catalog digest differs), `down`, `alarm` (one row per change of the MCU's
alarm sequence: data = sequence, low 24 bits, with the top priority in the high byte),
`lost` (frames lost, rate-limited to one row per second). Alarm text is not hashed in: it can
carry values.

## 5. Testing

- Host tests (in `tests/medical_gui_tests.rs`, which already mounts the vitals leaves and links
  `nxsafe-link`): the deframer (split frames, garbage, bad CRC, oversize length), and
  `HostLink` driven against the real `nxsafe_core::engine::Core`: handshake, view contents,
  heartbeat accepted by the MCU's host watch, not-live on silence, re-handshake after an MCU
  restart, a report with an altered string failing the watch.
- QEMU: `make test-safety-host-link` (scenario `safety_link`): described in section 2.
- `make test-safety-mcu-emu` keeps passing with the emulator changes.

## 6. Calls made in this design (correct any)

- Second PL011 as the QEMU transport; SPI on the board is a later slice.
- Pump-driven, not a dedicated core.
- Device alarms keep the MCU's order on the alarm bar.
- A host-side `NO DATA FROM SAFETY MCU` line when the link is not live.
- `vitals sim start` on the local bed is refused while the link is up.
- The audit `alarm` row carries no text.

## 7. Left to the builder and open risks

- The live catalog on the device (`/etc/agentic/medical/signals.json`) can differ from the one
  the table was generated from; the handshake compares the compiled digest only.
- Pump-driven heartbeats can miss the 500 ms window under long non-pumping work; the dedicated
  core is the fix and is the next availability step.
- The token proves the strings handed to the renderer, not the pixels (system design section 9).

## 8. Final review, 2026-11-21 (fixed after the first merge)

- **Stale content shown as current (critical).** "Current" was decided per link. It is now per
  kind: an alarm list older than 500 ms or a numerics block older than 1.5 s is forgotten, and
  going not-live forgets both.
- **Report outliving its screen.** A report lapses 500 ms after its last renewal and is never
  carried into a new session.
- **Several windows.** One window owns the report at a time; the MCU's alarms are shown only on
  screens of the local bed.
- **Bench feature on non-RK3588 boards.** `safety-link-qemu` now refuses every board feature.
- **Scope of "verbatim".** Only `vital`, `vital_group` and `alarm_bar` draw the MCU's strings;
  other widgets read the bus. The documents now say so.
