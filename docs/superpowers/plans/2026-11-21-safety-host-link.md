# Safety link, host side (first slice): implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this
> plan task-by-task (native execution, one whole-branch review at the end).

**Goal:** the NexusAI host shows the safety MCU's numbers and alarms and reports what it drew.

**Architecture:** two pure leaves (`safety_stream`, `safety_host`) hold all logic and are tested
on the host against the real alarm core; thin kernel glue adds the lock, UART, crypto, bus and
audit; `ui_engine` renders MCU strings and builds the render report.

**Tech stack:** Rust `no_std` + `alloc`, `nxsafe-link`, QEMU `virt` second PL011, Python QEMU
harness.

**Spec:** `docs/superpowers/specs/2026-11-21-safety-host-link-design.md`

## Global Constraints

- Feature `safety-link` gates every kernel line; default builds are unchanged.
- `safety-link-qemu` must not compile with `soc-rk3588`.
- The host never creates, edits or drops an alarm; a string not drawn as sent is not reported.
- Every lock in `safety_link_svc::tick` is `try_lock`.
- Audit action values are append-only: `SafetyLink = 36`.
- Host tests run with `--target aarch64-apple-darwin` (host tuple).

## Review Focus

1. A heartbeat built from a view that advanced after the render: the report must carry the
   sequence numbers of what was rendered, not the latest.
2. Link silent, then back: no stale alarm list shown as current in between.
3. Garbage and partial bytes on the UART: no panic, no stall, bounded memory.
4. A numeric whose value does not fit its tile (`###`): its bit must be clear.
5. Re-entry: `tick` called from a pump nested inside a holder of `VITALS` or the service lock.

---

### Task 1: stream framing (`src/kernel/safety_stream.rs`)

**Interfaces — produces:**
`pub const MAX_STREAM: usize` ; `pub fn encode(frame: &[u8], out: &mut [u8]) -> Option<usize>` ;
`pub struct Deframer` with `new()`, `push(&mut self, bytes: &[u8]) -> usize` (bytes taken),
`pop(&mut self, out: &mut [u8; MAX_FRAME]) -> Option<usize>`, `resyncs(&self) -> u32`.

- [ ] Tests in `tests/medical_gui_tests.rs` (`mod safety_stream_tests`): whole frame; frame
  split one byte at a time; two frames in one push; garbage before a frame; a candidate with a
  bad CRC is skipped and the next frame still arrives; a length above `MAX_FRAME` is skipped;
  `push` never takes more than the buffer has room for.
- [ ] Implement; run `cargo test --target aarch64-apple-darwin --test medical_gui_tests safety_stream`.
- [ ] Commit.

### Task 2: host link model (`src/kernel/safety_host.rs`)

**Interfaces — produces:**
`DevNumeric`, `DevAlarm`, `DeviceView { live, ever_up, alarm_seq, total_active,
pause_remaining_s, alarms, block_seq, numerics, tech, peer }`, `RenderReport`,
`ReportBuilder::new(&DeviceView)`, `.numeric(entry: usize)`, `.alarms(shown: u8)`,
`.finish(frame_counter: u32) -> RenderReport`; `HostEvent`;
`HostLink<P>::new(platform, key: Option<[u8;32]>, identity)`,
`.on_frame(&mut self, frame: &[u8], now_ms: u64, tx: &mut dyn FnMut(&[u8]), ev: &mut Vec<HostEvent>)`,
`.tick(now_ms, tx, ev)`, `.set_report(RenderReport)`, `.view() -> &DeviceView`, `.stats()`,
`.state()`; `group_text_strs(layout: &str, parts: &[&str]) -> String`;
`alarms_verbatim(view) -> usize` helpers as needed by Task 5.

- [ ] Tests in `tools/safety_mcu_emu/tests/host_link_tests.rs`, against `Emu` (real core):
  handshake reaches established and the view holds nine numerics with the MCU's text; asystole
  timeline puts the asystole alarm first in the view; a correct report every 100 ms keeps the
  MCU's display-failure alarm off past the boot grace; no report raises it; a report naming a
  numeric whose text was altered (token over other text) raises it; silence marks the view not
  live and `LinkDown` is emitted once; a fresh `Emu` (MCU restart) is re-handshaken; no key =
  never sends.
- [ ] Implement; `cd tools/safety_mcu_emu && cargo test`.
- [ ] Mount the leaf in `tests/medical_gui_tests.rs` with one two-endpoint handshake test.
- [ ] Commit.

### Task 3: emulator transport

- [ ] `safety_mcu_emu --unix <path> <scenario> [timeline]`: connect to a Unix socket and use
  `safety_stream` in both directions; stdin/stdout stays the default.
- [ ] stderr line `DISPLAY_FAIL on|off` on change.
- [ ] `make test-safety-mcu-emu` green. Commit.

### Task 4: kernel glue

- [ ] `Cargo.toml`: `nxsafe-link` optional dependency; features `safety-link`,
  `safety-link-qemu`, `icu-monitor`; `tools/ci/feature_matrix.json` gains `icu-monitor`.
- [ ] `drivers/safety_uart.rs` (non-`soc-rk3588`): `init()`, `read(&mut [u8]) -> usize`,
  `write(&[u8])`.
- [ ] `audit.rs`: `SafetyLink = 36` / `SAFETY_LINK`; `python.rs` match arm; test in
  `tests/real_modules.rs` beside the `UsbExport` one.
- [ ] `safety_link_svc.rs`: `tick()`, `view_snapshot() -> Option<DeviceView>`,
  `set_report(RenderReport)`, `device_active() -> bool`, `status_lines(&mut Vec<String>)`.
- [ ] `vitals.rs`: `device_publish(...)` with `try_lock`; `sim_start` refusal on bed 0.
- [ ] `svc.rs` hook; `cli.rs` verb `safety status`; help line; `console_predicates` if the verb
  list is checked there.
- [ ] `cargo check --target aarch64-unknown-none --no-default-features`, the same with
  `--features safety-link`, and the default build. Commit.

### Task 5: screen

- [ ] `ui_engine.rs` (cfg `safety-link`): device-driven `vital` / `vital_group`, MCU alarm list
  on the alarm bar, not-live state, render report after each refresh.
- [ ] Build with `safety-link-qemu`. Commit.

### Task 6: QEMU test, docs, CI

- [ ] `tools/qemu_harness/scenarios/safety_link.py` + `make test-safety-host-link`.
- [ ] `docs/architecture/safety-host-link.md`, AGENTS.md, HANDBOOK verb line if the handbook
  size test allows (it is already red; do not grow it).
- [ ] Full host suite, `make test-safety-link`, `make test-safety-mcu-emu`, the new QEMU test.
- [ ] Commit; final review; one fix pass.
