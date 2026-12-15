# USB MTP Board Transport Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the plan-2 export service reachable over a real cable on the Orange Pi 5B. The work covers four things. The USB-C data port must switch role without ever back-driving VBUS. The OTG0 DWC3 must run in device mode and enumerate as an MTP device. MTP runs over its bulk endpoints. A sign-in window appears on the board's screen when a PC is plugged in.

**Architecture:** Every rule and byte format stays in pure, host-tested leaves:

| Leaf | Holds |
| --- | --- |
| `usb_role.rs` | role and VBUS state machine |
| `fusb302_logic.rs` | Type-C controller register decode |
| `usb_gadget_desc.rs` | descriptors and the EP0 request decoder |
| `dwc3_gadget_proto.rs` | TRB, event and endpoint-command encodings |
| `mtp_bulk.rs` | container assembly and ZLP rule |
| `usb_share_ui.rs` | sign-in form and status texts |

Three thin MMIO/I2C drivers sit on top: `typec_fusb302.rs`, `usb_dwc3_gadget.rs`, and the role glue in `usb_role_svc.rs`. They drive the plan-2 `mtp_proto::Responder` and `usb_export`. The QEMU gates prove everything above the registers. Three recorded board gates prove the rest, and device-mode code never runs on silicon before the VBUS gate (G1) has passed.

**Tech Stack:** `no_std` Rust; the existing `i2c_rk3588::with_bus` on I2C6 (shared with the RTC and the ES8388), `gpio_rk3588`, the `usb_xhci` DMA helpers, NXUI native actions (`ui_runtime::Handler`, `ui_engine::run_action`), `tools/qemu_harness` with `qmp.type_text`.

**Spec:** `docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md` §1, §2, §5 (screen sign-in) and Testing (board). This is plan 3 of 3. Plan 1 (users) landed at 534cad29, plan 2 (service) at c2995594. Read `src/kernel/usb_export.rs` and `src/kernel/mtp_proto.rs` first; this plan consumes them.

## Global Constraints

- Everything stays behind feature `usb-mtp` (default off, not added to any board bundle in this plan). Without it, boot and every verb behave exactly as today, including the unconditional `enable_otg_vbus` at `main.rs` ~2303 and in `input usb-start` (`cli.rs` ~32941).
- **VBUS rule:** with `usb-mtp`, GPIO3_C0 (`vbus_typec`) is driven high only by `usb_role_svc`, only when `usb_role` decides `vbus = true`. Both existing direct calls become `#[cfg(not(feature = "usb-mtp"))]`. VBUS is never switched on while the Type-C controller reports VBUS already present on the line (`STATUS0.VBUSOK`).
- **Safety order:** VBUS off is applied immediately (no debounce) and always before any controller role change. VBUS on is applied only after the same decision has been seen on 2 consecutive ticks.
- Type-C controller: FUSB302 on **I2C6, address 0x22** (vendor DT `usbc0`; I2C6 is already used by `rtc_hym8563` at 0x51 and the ES8388 at 0x10). Access goes through `i2c_rk3588::with_bus(6, …)` under the bus lock, the same way `rtc_hym8563::on_bus` does. It is polled (interrupt pin GPIO0_D3 unused in v1) every 200 ms.
- Controller: usbdrd3 OTG0 at `RK3588_USB3_OTG0_BASE` = 0xFC00_0000, USB 2.0 High-Speed only, U2-only PIPE→UTMI config from `bring_up_otg` kept.
- USB identity: VID `0x1209` / PID `0x0001` (pid.codes test PID; a production PID is an open item, listed in the handbook). Manufacturer `NexusAI`, product `NexusAI Recordings`, interface string `MTP`, serial = 16 uppercase hex characters from the first 8 bytes of SHA-256 over the device identifier the kernel already reports (find the existing accessor, e.g. in `attestation.rs`; if none returns a value, use `0000000000000000`).
- Descriptors: bcdUSB 0x0200, bMaxPacketSize0 64, bcdDevice 0x0100, one configuration (value 1, bmAttributes 0xC0 self-powered, bMaxPower 0: the board never draws from the PC), one interface (class 0x06, subclass 0x01, protocol 0x01, iInterface 4), endpoints `0x01` bulk OUT, `0x81` bulk IN (512 at HS, 64 at FS), `0x82` interrupt IN (wMaxPacketSize 64, bInterval 6). Microsoft OS 1.0: string index 0xEE = `MSFT100` with vendor code `0x01`; extended compat ID (bmRequestType 0xC0, bRequest 0x01, wIndex 0x0004), 40 bytes, function 0, compatibleID `MTP`.
- MTP class requests on EP0: 0x64 Cancel, 0x66 Device Reset, 0x67 Get Device Status. Anything else on the class/vendor path STALLs.
- Events (interrupt IN): `StoreAdded` 0x4004 after a session starts, `StoreRemoved` 0x4005 after it ends, param 1 = `STORAGE_ID` 0x00010001, container type 4, transaction id 0.
- A session ends with `EndReason::Unplugged` on DWC3 disconnect, USB reset while a session is live, or VBUSOK falling. Idle/max expiry is also checked from a 1 s tick.
- The sign-in window verifies credentials **in the kernel** (native NXUI actions). The password and code never enter Python, the console, or the log, and the password/code fields are cleared before the action returns.
- Register values below come from the Synopsys DWC3 databook and the FUSB302 datasheet. They match Linux `drivers/usb/dwc3/{core,gadget}.h` and `drivers/usb/typec/tcpm/fusb302_reg.h`. Cite the databook/datasheet in comments as the host driver does; cross-check each constant against those headers before the first board run.
- `cli.rs`, `main.rs`, `Cargo.toml`, `Makefile` may carry other sessions' uncommitted edits. Stage only your own hunks (`git add -p`), never `git add -A`.

## Plan rulings (deviations or gaps in the spec, decided here)

- **The spec says "Disabled = the port stays in Host role exactly as today". This plan instead reads it as: never device mode, while the VBUS rule still applies.** A PC attached with sharing disabled gets `Idle` (host controller, VBUS off), not VBUS on. This is strictly safer than today and matches the anti-goal. Cost if wrong: none for PCs. A USB-C device without Rd (non-compliant cable) gets no power on a `usb-mtp` image.
- **Controller absent at boot → `Fallback` (today's behavior, VBUS on), as the spec says.** Read errors after a successful probe are different: hold the current role and never switch VBUS on. After 10 consecutive errors (2 s), go to `Degraded` (VBUS off, host mode, MTP unavailable, reason in `usb role`). Cost if wrong: a flaky I2C6 makes the port unpowered until reboot.
- **The storage appears after sign-in by a `StoreAdded` event, not by re-enumeration.** A soft reconnect would raise a USB reset, which ends the session by rule. Cost if wrong: if Windows ignores the event, Explorer shows an empty device until F5/refresh, or the board falls back to a reset-tolerant reconnect. G3 checks this explicitly.
- **Closing the sign-in window ends the session (`Stopped`).** A screen board never has an invisible live session. Headless boards keep `usb share start|stop`. Cost if wrong: the clinician must keep the window open for the transfer, which is the intent.
- **Plan 2's blocking `stream_object` gains a resumable cursor (`open_object` / `read_next`), and `stream_object` is rebuilt on it.** The gadget serves one chunk per poll, so a multi-GB copy never stalls the cooperative loop. The audit-before-first-byte rule is unchanged.

## Review Focus

1. **I2C6 contention.** An RTC read or the ES8388 hold the I2C6 lock when the role tick fires. The tick must skip that round (it counts as neither a read error nor a role change), not block or degrade. Task 1 `busy_is_not_an_error`; Task 2's `read()` returns `Busy` when `with_bus` cannot take the lock.
2. **The sign-in window is a foreground GUI session.** The gadget and role ticks must keep running while it is open, or the PC's enumeration times out exactly when the clinician is typing. Task 5 hooks every `usb_xhci::poll()` site; G2 step "enumerate with the window open".
3. **A DRP laptop, or a powered hub that sources VBUS while presenting Rd.** It must never get our VBUS when VBUSOK is already high. Task 1 `vbus_present_blocks_host` covers all prior states.
4. **A host that sends a data-out phase** (e.g. `SendObjectInfo` followed by a 5 MB `SendObject`) must be drained without buffering it and answered `Operation_Not_Supported`. It must not desync the next command. Task 4 `oversized_data_container_is_discarded_then_next_command_parses`.
5. **A cable pulled mid-`GetObject`.** The cursor stops, the session ends `unplugged` with the bytes actually delivered, and the next plug starts clean (Responder reset, no stale TRBs). Task 5 disconnect path + G3 step "unplug mid-transfer".

---

### Task 1: `usb_role.rs`: role and VBUS state machine (pure)

**Files:**
- Create: `src/kernel/usb_role.rs`, `tests/usb_role_tests.rs`
- Modify: `Cargo.toml` (`[[test]] usb_role_tests`, `required-features = ["host-unit-tests"]`), `src/kernel/mod.rs` (`#[cfg(feature = "usb-mtp")] pub mod usb_role;`)

**Interfaces:**
- Produces:
  - `pub enum Cc { Absent, ReadError, Busy, Open, SourceFound, SinkFound, Audio }`. `SourceFound` = we see Rd (a peripheral; we are source). `SinkFound` = we see Rp (a PC/charger; we are sink).
  - `pub struct Input { pub cc: Cc, pub vbus_present: bool, pub sharing_enabled: bool }`
  - `pub enum Role { Fallback, Idle, Host, Device, Blocked, Degraded }` with `fn label(self) -> &'static str` (`fallback|idle|host|device|blocked|degraded`)
  - `pub enum Act { VbusOff, StopGadget, ReleaseHost, StartHost, VbusOn, StartGadget }`
  - `pub struct RoleMachine` with `pub const fn new() -> Self` (role `Idle`, vbus off, never probed) and `pub fn step(&mut self, i: Input) -> Vec<Act>`, `pub fn role(&self) -> Role`, `pub fn vbus(&self) -> bool`, `pub fn errors(&self) -> u32`
  - `pub const DEGRADE_AFTER: u32 = 10;`
- Decision table: `Absent` before any successful read → `Fallback`/vbus on. `Open`|`Audio` → `Idle`. `SourceFound` && !vbus_present → `Host`/on. `SourceFound` && vbus_present → `Blocked`. `SinkFound` && sharing → `Device`. `SinkFound` && !sharing → `Idle`. `Busy` → no change, no error count. `ReadError` → no change, errors+1, at `DEGRADE_AFTER` → `Degraded`. `Degraded` is terminal until `new()`. `Absent` after a successful read counts as `ReadError`.
- Action order on a transition: leaving `Host`/`Fallback` → `[VbusOff, ReleaseHost, …]`; leaving `Device` → `[StopGadget, …]`; entering `Host` → `[…, VbusOn, StartHost]`; entering `Device` → `[…, StartGadget]`. A decision with vbus off applies at once; one with vbus on needs the same decision on 2 consecutive `step`s.

- [ ] **Step 1: Write the failing tests** in `tests/usb_role_tests.rs` (mount by `#[path = "../src/kernel/usb_role.rs"]`):
  - `vbus_only_in_host_or_fallback`: exhaustive over every `Cc` × `vbus_present` × `sharing` × every reachable prior role (drive the machine there first), two steps each; assert `m.vbus()` implies `role ∈ {Host, Fallback}`.
  - `vbus_present_blocks_host`: from every prior role, `SourceFound` + `vbus_present` twice → `Blocked`, `vbus() == false`, and no `VbusOn` in any returned action list.
  - `vbus_off_precedes_role_change`: Host → `SinkFound`+sharing returns exactly `[VbusOff, ReleaseHost, StartGadget]`.
  - `vbus_on_needs_two_ticks`: Idle + one `SourceFound` → `[]`, role still Idle; second → `[VbusOn, StartHost]`.
  - `off_is_immediate`: Host + one `Open` → `[VbusOff, ReleaseHost]`.
  - `sink_with_sharing_disabled_is_idle` and `sharing_disabled_while_device_stops_gadget` (Device + `SinkFound`, sharing false → `[StopGadget]`, Idle).
  - `fallback_only_before_first_read`: `Absent` first → Fallback/on. After one `Open`, `Absent` ×10 → Degraded, vbus off, never Fallback.
  - `read_error_in_device_never_powers` and `busy_is_not_an_error` (`Busy` ×20 → errors 0, role unchanged).
- [ ] **Step 2: Run** `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test usb_role_tests`. Expected: FAIL to compile (module missing).
- [ ] **Step 3: Implement `src/kernel/usb_role.rs`** per the Interfaces block (pure, `alloc` only, dated header comment citing spec §1 and anti-goal 1).
- [ ] **Step 4: Run the same command.** Expected: all pass.
- [ ] **Step 5: Commit** `usb_role: power-safe Type-C role/VBUS state machine (pure, host-tested)`.

### Task 2: FUSB302 driver, role glue, VBUS gate, `usb role` verb

**Files:**
- Create: `src/drivers/fusb302_logic.rs` (pure), `src/drivers/typec_fusb302.rs`, `src/kernel/usb_role_svc.rs`, `tests/fusb302_tests.rs`
- Modify: `src/drivers/mod.rs`, `src/kernel/mod.rs`, `src/drivers/usb2phy_rk3588.rs` (add `disable_otg_vbus()` and `otg_vbus_gate_on() -> bool`, a GPIO output-level readback), `src/drivers/usb_xhci.rs` (add `pub fn release_controller(base: usize)`), `src/main.rs` (~2303: cfg-gate the direct call; main-loop tick), `src/kernel/cli.rs` (`input usb-start` cfg-gate ~32941; `usb role` verb), `src/kernel/usb_export_cli.rs` (`role` family), `Cargo.toml` (`[[test]] fusb302_tests`), `Makefile` (`image-orangepi-5b-mtp`: `image-orangepi-5b` with `BOARD_FEATURE=board-orangepi-5b,single_core,usb-mtp`), `tools/ci/feature_matrix.json` (`{"id": "5b-usb-mtp", "mode": "check", "args": ["--features", "board-orangepi-5b,usb-mtp"]}`)

**Interfaces:**
- Consumes: Task 1 `RoleMachine`, `Input`, `Cc`, `Act`; `usb_export::status().enabled`; `usb_export::stop`.
- Produces:
  - `fusb302_logic`: register constants `DEVICE_ID 0x01, SWITCHES0 0x02, MEASURE 0x04, CONTROL2 0x08, MASK 0x0A, POWER 0x0B, RESET 0x0C, MASKA 0x0E, MASKB 0x0F, STATUS1A 0x3D, INTERRUPTA 0x3E, STATUS0 0x40`. `pub fn id_ok(dev_id: u8) -> bool` (version nibble `0x8..=0xB`). `pub fn togss(status1a: u8) -> Cc` (bits [5:3]: `0b001|0b010` → `SourceFound`, `0b101|0b110` → `SinkFound`, `0b111` → `Audio`, else `Open`). `pub fn vbusok(status0: u8) -> bool` (bit 7). `pub fn switches_for(cc: Cc, cc2: bool) -> u8` (sink: `PDWN1|PDWN2` + `MEAS_CCx`; source: `PU_ENx` + `MEAS_CCx`). `pub const TOGGLE_DRP: u8 = 0x03` (CONTROL2 TOGGLE | MODE=DRP). `pub const POWER_ALL: u8 = 0x0F`, `pub const SW_RESET: u8 = 0x01`.
  - `typec_fusb302`: `pub fn probe() -> Result<u8, Fusb302Error>` (reset, power, mask all, read id), `pub fn read() -> Cc` plus `pub fn vbus_present() -> bool` (returns `Busy` when `with_bus` cannot take the lock). It owns the toggle → attached-sink/attached-source → detach cycle: sink detach = VBUSOK low twice, source detach = `STATUS0.COMP` open twice, following Linux `fusb302.c` `togdone_snk/src`.
  - `usb_role_svc`: `pub fn tick()` (200 ms rate limit, applies `Act`s: `VbusOff` → `disable_otg_vbus`, `ReleaseHost` → `usb_xhci::release_controller(OTG0)`, `StartHost` → `start_and_enable_slot(OTG0)`, `StartGadget`/`StopGadget` → Task 5, `VbusOn` → `enable_otg_vbus` **only if** `!vbus_present()` re-read in the same tick). Also `pub fn status_lines() -> Vec<String>`. Before `VbusOn` and after every `VbusOff`, assert the gate readback and log `usb: vbus gate mismatch` on disagreement.
  - `usb role` (open verb, read-only, allowed over SSH): prints `usb: role <label> vbus <on|off> line <present|absent> cc <...> controller <fusb302 id 0xNN|absent> errors <n>`.

- [ ] **Step 1: Write the failing tests** in `tests/fusb302_tests.rs`: `id_ok_accepts_versions_a_to_c` (0x81, 0x91, 0xA1, 0xB2 ok; 0x00, 0xFF, 0x71 not), `togss_decodes_every_code` (all 8 codes of bits [5:3], other bits set to noise), `vbusok_bit7`, `switches_sink_pulls_down_both_and_measures` / `switches_source_pulls_up_one` (exact bytes for cc1/cc2).
- [ ] **Step 2: Run** `… --test fusb302_tests`. Expected: FAIL to compile.
- [ ] **Step 3: Implement** `fusb302_logic.rs`, then `typec_fusb302.rs`, `usb_role_svc.rs`, `release_controller` (clear the `HOTPLUG_BASES` slot, drop `ACTIVE_XHCI[i]` and its HID endpoints, `USBCMD.RUN=0`, wait `USBSTS.HCH` ≤ 20 ms), the GPIO helpers, the cfg-gates, and the tick in the main loop next to `usb_xhci::poll()` under `all(feature = "usb-mtp", feature = "board-orangepi-5b")`. At boot (where `enable_otg_vbus` was), call `usb_role_svc::init(&mut uart)`, which prints `usb: role switch fusb302 id 0xNN` or `usb: role switch absent - otg0 vbus on as before (mtp unavailable)`. With `input usb-start` under `usb-mtp`, print `input: otg0 vbus is managed by the role switch (usb role)` instead of touching the GPIO.
- [ ] **Step 4: Run** `… --test fusb302_tests` (pass), `cargo check --target aarch64-unknown-none --features board-orangepi-5b,usb-mtp`, `cargo check --target aarch64-unknown-none --features board-orangepi-5b` (no `usb-mtp`: unchanged behavior), `cargo check --target aarch64-unknown-none --no-default-features`. Expected: all clean.
- [ ] **Step 5: Commit** `usb role: FUSB302 CC/VBUS reading, role glue, VBUS gated by the role machine (usb-mtp)`.

**Board gate G1 (STOP: the human runs this; do not start the gadget on silicon (Task 5) until it passes).** On a `make image-orangepi-5b-mtp` card, record results in `docs/evidence/board/2026-11-xx-usb-mtp-g1.md`:
1. Boot with nothing on the data port: `usb role` shows `controller fusb302 id 0x8?-0xB?`, `role idle vbus off`. If `absent`, stop and report: the port mapping assumption is wrong.
2. Meter on the data port's VBUS with nothing attached: < 0.5 V.
3. USB-C keyboard or Type-C-to-A adapter + stick: `role host vbus on` within 1 s; device works. Unplug: `role idle vbus off`.
4. Cable to a PC, sharing disabled: `role idle`, line `present`. Meter reads the PC's 5 V only. Repeat with `usb share enable`: `role device vbus off`. (The gadget is not started yet in G1: Task 5 code may be present but `StartGadget` is a no-op until G1 is signed off. Gate it on a build flag `NEXUSAI_USB_GADGET=1`, default 0, removed after G2.)

### Task 3: `usb_gadget_desc.rs`: descriptors and EP0 decoder (pure)

**Files:**
- Create: `src/drivers/usb_gadget_desc.rs`, `tests/usb_gadget_desc_tests.rs`
- Modify: `src/drivers/mod.rs`, `Cargo.toml`

**Interfaces:**
- Produces:
  - `pub enum Speed { High, Full }`, `pub struct Identity<'a> { pub serial: &'a str }`
  - `pub fn device(id: &Identity) -> [u8; 18]`, `pub fn qualifier() -> [u8; 10]`, `pub fn config(speed: Speed, other: bool) -> Vec<u8>` (39 bytes; `other` = OTHER_SPEED_CONFIGURATION type 7 with the other speed's packet sizes), `pub fn string(index: u8, id: &Identity) -> Option<Vec<u8>>` (0 = LANGID 0x0409, 1-4, 0xEE = `MSFT100` + vendor code 0x01 + pad), `pub fn ms_compat_id() -> [u8; 40]`
  - `pub struct Setup { pub request_type: u8, pub request: u8, pub value: u16, pub index: u16, pub length: u16 }`, `pub fn parse_setup(b: &[u8; 8]) -> Setup`
  - `pub enum Ep0 { In(Vec<u8>), Status, SetAddress(u8), SetConfig(u8), ClearHalt(u8), MtpCancel, MtpReset, MtpStatus, Stall }` and `pub fn decide(s: &Setup, speed: Speed, id: &Identity, configured: bool) -> Ep0`. IN replies are truncated to `wLength`. `GET_STATUS` → `[1,0]` (self-powered). `GET_CONFIGURATION` → current. `SET_INTERFACE` alt 0 → Status, otherwise Stall.

- [ ] **Step 1: Write the failing tests**: `device_descriptor_bytes` (full 18 bytes, VID 0x1209 PID 0x0001), `config_hs_and_fs_packet_sizes` (512 vs 64 at the bulk wMaxPacketSize offsets; total length 39; interface class 6/1/1), `other_speed_config_swaps`, `string_utf16_and_langid`, `msft100_string_and_compat_id` (exact 40 bytes, `MTP\0\0\0\0\0` at offset 18), `truncates_to_wlength`, `get_descriptor_unknown_index_stalls`, `class_requests_map` (0x21/0x64 → MtpCancel, 0x21/0x66 → MtpReset, 0xA1/0x67 → MtpStatus, 0xA1/0x65 → Stall), `vendor_wrong_windex_stalls`.
- [ ] **Step 2: Run** `… --test usb_gadget_desc_tests`. Expected: FAIL to compile.
- [ ] **Step 3: Implement** per Interfaces (values from Global Constraints; USB 2.0 §9.4/§9.6, MS OS 1.0 descriptor spec).
- [ ] **Step 4: Run.** Expected: pass.
- [ ] **Step 5: Commit** `usb gadget: MTP device descriptors, MS OS 1.0 compat ID, EP0 decoder (pure)`.

### Task 4: MTP over bulk: packet layer, resumable reads, events, tick

**Files:**
- Create: `src/kernel/mtp_bulk.rs` (pure), `src/kernel/usb_mtp_transport.rs`, `tests/mtp_bulk_tests.rs`
- Modify: `src/kernel/mtp_proto.rs` (add `pub fn encode_event(code: u16, params: &[u32]) -> Vec<u8>` and `pub const EV_STORE_ADDED: u16 = 0x4004; pub const EV_STORE_REMOVED: u16 = 0x4005;`), `tests/mtp_proto_tests.rs`, `src/kernel/usb_export.rs`, `src/main.rs` (1 s `usb_export::tick()` under `usb-mtp`, all boards incl. QEMU), `src/kernel/mod.rs`, `Cargo.toml`

**Interfaces:**
- Consumes: plan 2 `mtp_proto::{Responder, Reply, DataPhase, data_header}`, `usb_export::View`.
- Produces:
  - `mtp_bulk`: `pub const MAX_CONTAINER: usize = 64 * 1024;`, `pub enum Out { Container(Vec<u8>), Discarded }`, `pub enum BulkError { ShortContainer, BadLength }`, `pub struct OutAssembler` with `new()`, `push(&mut self, pkt: &[u8], mps: usize) -> Result<Option<Out>, BulkError>` (lengths > `MAX_CONTAINER` are counted down without buffering, then yield `Discarded`; a short packet before the declared length → `ShortContainer` and reset; declared length < 12 → `BadLength`), `pub fn needs_zlp(total_len: u64, mps: usize) -> bool`.
  - `usb_export`: `pub struct ObjectCursor`, `pub fn open_object(handle: u32, offset: u64, len: u64) -> Result<ObjectCursor, ExportError>` (performs the existing `begin_transfer` audit), `pub fn read_next(c: &mut ObjectCursor, buf: &mut [u8]) -> Result<usize, ExportError>`. `stream_object` is rebuilt on these with identical behavior. `pub fn take_event() -> Option<u16>`: `start_session` queues `EV_STORE_ADDED`, `end` queues `EV_STORE_REMOVED`, queue depth 4, oldest dropped. `pub fn tick()`: 1 s rate limit, runs `check_expiry`.
  - `usb_mtp_transport`: `pub fn on_bulk_out(pkt: &[u8], mps: usize)` feeds the assembler, then `Responder::handle`, and queues the reply. `pub fn next_in(buf: &mut [u8]) -> Option<(usize, bool /*end of transfer*/)>` emits the data header + `read_next` chunks, then the response. `pub fn next_event() -> Option<Vec<u8>>`. `pub fn reset()`. On a cursor error mid-object, the transport marks both bulk endpoints for stall (`pub fn stall_requested() -> bool`), and `MtpStatus` reports `0x2002`. `MtpCancel` drops the current data phase. `MtpReset` resets the Responder (session closed).
  - Loopback (`usb share selftest`): sends every command through `on_bulk_out` in 512-byte packets and reassembles IN through `next_in`, instead of calling `Responder::handle` directly. Prints the existing lines plus `mtp-selftest: packet layer ok` and `mtp-selftest: event StoreAdded` when it drains one.

- [ ] **Step 1: Write the failing tests** in `tests/mtp_bulk_tests.rs`: `single_packet_command`, `container_split_across_packets` (a 1100-byte container in 512/512/76), `exact_multiple_needs_zlp` (1024 @ 512 → true; 1023 → false; 0 → true), `short_packet_before_length_is_error_then_recovers`, `bad_length_rejected`, `oversized_data_container_is_discarded_then_next_command_parses` (5 MB declared, fed in 512-byte packets, then a 12-byte command → `Discarded` then `Container`). In `tests/mtp_proto_tests.rs`: `encode_event_store_added` (16 bytes: len 16, type 4, code 0x4004, tid 0, param 0x00010001).
- [ ] **Step 2: Run** `… --test mtp_bulk_tests --test mtp_proto_tests`. Expected: FAIL to compile.
- [ ] **Step 3: Implement** `mtp_bulk.rs`, `encode_event`, the cursor/event/tick additions, the transport, and the loopback switch.
- [ ] **Step 4: Run** the host tests (pass), then `make test-usb-mtp` after adding `packet layer ok` and `event StoreAdded` to `tools/qemu_harness/scenarios/usb_mtp.py` expectations. Expected: PASS with every existing plan-2 check unchanged.
- [ ] **Step 5: Commit** `usb mtp: bulk packet layer, resumable object cursor, StoreAdded/Removed events, expiry tick`.

### Task 5: DWC3 device-mode driver

**Files:**
- Create: `src/drivers/dwc3_gadget_proto.rs` (pure), `src/drivers/usb_dwc3_gadget.rs`, `tests/dwc3_gadget_proto_tests.rs`
- Modify: `src/drivers/mod.rs`, `src/drivers/usb2phy_rk3588.rs` (device-mode bvalid/vbusvalid handling for u2phy0), `src/kernel/usb_role_svc.rs` (`StartGadget`/`StopGadget`), `src/main.rs` (gadget poll at **every** `usb_xhci::poll()` call site: ~602, ~660, ~4989), `Cargo.toml`

**Interfaces:**
- Consumes: Task 3 `decide`, `Ep0`, `Speed`; Task 4 `usb_mtp_transport::{on_bulk_out, next_in, next_event, reset, stall_requested}`, `mtp_bulk::needs_zlp`.
- Produces:
  - `dwc3_gadget_proto`: register offsets `DCFG 0xC700, DCTL 0xC704, DEVTEN 0xC708, DSTS 0xC70C, DALEPENA 0xC720, DEPCMDPAR2(n) 0xC800+0x10n, DEPCMDPAR1 +4, DEPCMDPAR0 +8, DEPCMD +0xC, GEVNTADRLO 0xC400, GEVNTADRHI 0xC404, GEVNTSIZ 0xC408, GEVNTCOUNT 0xC40C`. `GCTL_PRTCAP_DEVICE = 2 << 12`, `DCTL_RUN_STOP = 1 << 31`, `DCTL_CSFTRST = 1 << 30`, DCFG speed HS = 0. Commands `SETEPCONFIG 1, SETTRANSFRESOURCE 2, SETSTALL 4, CLEARSTALL 5, STARTTRANSFER 6, ENDTRANSFER 8, DEPSTARTCFG 9`, `CMDACT 1 << 10`.
    - `pub struct Trb { pub bpl: u32, pub bph: u32, pub size: u32, pub ctrl: u32 }`, `pub fn trb(addr: u64, len: u32, kind: TrbKind, last: bool, ioc: bool) -> Trb`, with `TrbKind { Normal = 1, Setup = 2, Status2 = 3, Status3 = 4, Data = 5 }`, HWO bit 0, LST bit 1, ISP bit 10, IOC bit 11.
    - `pub enum Event { Disconnect, Reset, ConnectDone, LinkChange, Ep { phys: u8, kind: EpEvent, status: u8 }, Other(u32) }` with `EpEvent { XferComplete = 1, XferInProgress = 2, XferNotReady = 3, CmdComplete = 7 }` and `pub fn decode(raw: u32) -> Event`. `pub fn phys(ep: u8, dir_in: bool) -> u8` (2·ep + in).
    - `pub fn ep_config_params(phys: u8, kind: EpType, mps: u16, interval: u8) -> [u32; 3]`.
  - `usb_dwc3_gadget`: `pub fn start(uart)`, `pub fn stop()`, `pub fn poll()`, `pub fn configured() -> bool`. The event buffer is 4 KiB and TRB rings come from the same < 4 GiB DMA allocation path `usb_xhci` uses for its rings, with the same cache maintenance. EP0 runs the three-stage control state machine. Bulk OUT keeps one 16 KiB TRB armed. Bulk IN serves one ≤ 64 KiB chunk per poll and appends a ZLP when `mtp_bulk::needs_zlp`. Interrupt IN sends a queued event.
  - Disconnect, `Reset` while `usb_export::status().user.is_some()`, or the role leaving `Device` → `usb_export::stop(EndReason::Unplugged)` + `usb_mtp_transport::reset()`.
  - Start sequence: `ReleaseHost` already done → core soft reset → `PRTCAP_DEVICE` → `DCTL_CSFTRST` (wait clear ≤ 50 ms) → event buffer → `DCFG` HS → `DEPSTARTCFG` → EP0 OUT/IN config + transfer resource → arm setup TRB → `DEVTEN` (disconnect, reset, connect-done) → `RUN_STOP`. Stop = clear `RUN_STOP`, wait `DSTS.DEVCTRLHLT` (bit 22) ≤ 50 ms, free nothing (buffers are reused next start).
  - PHY: in device mode u2phy0 must see the PC's VBUS (bvalid). Use the GRF override as the vendor `phy-rockchip-inno-usb2.c` rk3588 OTG port config does, cite it, and restore the host config on `stop()`.

- [ ] **Step 1: Write the failing tests** in `tests/dwc3_gadget_proto_tests.rs`: `trb_bits` (HWO|LST|IOC|kind<<4, size masked to 24 bits), `decode_device_events` (raw words for disconnect `0x0000_0001`, reset `0x0000_0101`, connect-done `0x0000_0201`), `decode_ep_events` (phys 3 XferComplete raw `(1<<6)|(3<<1)`; XferNotReady; CmdComplete), `phys_numbering`, `ep_config_bulk_in_512` (exact three params as Linux `dwc3_gadget_set_ep_config` builds them for EP1 IN bulk 512).
- [ ] **Step 2: Run** `… --test dwc3_gadget_proto_tests`. Expected: FAIL to compile.
- [ ] **Step 3: Implement** `dwc3_gadget_proto.rs`, then the driver, the PHY handling, the `StartGadget`/`StopGadget` actions (behind `NEXUSAI_USB_GADGET=1` until G2) and the poll hooks.
- [ ] **Step 4: Run** the test (pass) and the three `cargo check` lines from Task 2. Expected: clean.
- [ ] **Step 5: Commit** `usb gadget: DWC3 OTG0 device mode (HS), EP0 enumeration, bulk/interrupt endpoints (board-only)`.

**Board gate G2 (STOP: the human runs this).** Build with `NEXUSAI_USB_GADGET=1`, `usb share enable`, cable to a Linux PC: `lsusb` shows `1209:0001 NexusAI NexusAI Recordings`. `lsusb -v` shows the interface 6/1/1 and endpoints 0x01/0x81/0x82. Repeat with `usb share window` open on the board's screen: the device still enumerates. Windows Device Manager lists it under Portable Devices with no driver install. Record in `docs/evidence/board/2026-11-xx-usb-mtp-g2.md`. Then remove the `NEXUSAI_USB_GADGET` gate in a follow-up commit.

### Task 6: Sign-in window

**Files:**
- Create: `src/kernel/usb_share_ui.rs` (pure), `assets/usb/usb_share.nxui`, `tests/usb_share_ui_tests.rs`, `tools/qemu_harness/scenarios/usb_signin.py`
- Modify: `src/kernel/ui_markup.rs` (handlers `usbsignin`, `usbstop`), `src/kernel/ui_runtime.rs` (`Action::UsbSignIn`, `Action::UsbStop`), `src/kernel/ui_engine.rs` (run the actions; refresh the window's labels at most once a second while it is the registered USB window; on close end the session), `src/kernel/usb_export_cli.rs` (`usb share window`, local console only), `src/kernel/usb_role_svc.rs` (on entering `Device` with sharing enabled: queue the window if a display is active, otherwise status note `usb: PC attached - sign in with usb share start --by <user> <password> <code>`), `src/kernel/cli.rs` (a pending-launch flag mirroring `CLI_PENDING_GENERATED_GUI_LAUNCH`, consumed at the idle prompt as a local-console `usb share window`; HELP_USB row), `Makefile` (`test-usb-signin`, added to `test-qemu-ci`), `Cargo.toml`

**Interfaces:**
- Consumes: `user_cli::sign_in`, `usb_export::{start_session, stop, status, note_denied, mode}`, `ExportError::message`.
- Produces:
  - `usb_share_ui`: `pub fn check_form(user: &str, password: &str, code: &str) -> Result<(), &'static str>` (user 1-32 chars; password non-empty; code exactly 6 ASCII digits; messages `Enter your username.`, `Enter your password.`, `The code is the 6 digits from your authenticator.`), `pub fn passphrase_text(p: &str) -> String` (`Passphrase for the .zip files: <p>`), `pub fn status_texts(s: &usb_export::Status) -> (String, String, String)` = (`#status`, `#counter`, `#badge`):
    - no session: `Sign in to share the export folder with the PC.`, empty, badge.
    - session: `Sharing with the PC as <user>.`, `<files> files, <MB> MB sent`, badge.
    - badge: `PLAIN EXPORT - files leave this device unencrypted` in plain mode, otherwise empty.
  - Window `assets/usb/usb_share.nxui` (embedded with `include_str!`), ids `#user`, `#password` (`kind=password`), `#code`, `#status`, `#passphrase`, `#counter`, `#badge`; buttons `Sign in` `on=usbsignin`, `Stop` `on=usbstop`, `Close`.
  - `UsbSignIn`:
    1. Read the fields in the engine and clear `#password` and `#code`.
    2. Run `check_form`.
    3. Call `sign_in(Some((user, pw, code)))`. On failure, `note_denied(user, "credentials")`.
    4. Call `start_session`.
    5. Set `#status`, `#passphrase` and `#counter`. The passphrase is never printed to the UART.
  - `UsbStop` calls `stop(EndReason::Stopped)` and clears `#passphrase`.

- [ ] **Step 1: Write the failing tests** in `tests/usb_share_ui_tests.rs`: `form_rules` (each message; `12345` and `12345a` rejected; 33-char user rejected), `status_texts_no_session_session_plain` (exact strings, MB = bytes / 1 048 576 with one decimal), `passphrase_text_exact`. In the NXUI host tests (`tests/nxui_tests.rs`), add `usb_share_doc_parses` (the asset passes `ui_markup` validation; `#password` has `kind=password`; handlers resolve to the new variants).
- [ ] **Step 2: Run** `… --test usb_share_ui_tests --test nxui_tests`. Expected: FAIL.
- [ ] **Step 3: Implement** the leaf, the asset, the handlers/actions, `usb share window` (refused off the local console and for agents with the existing messages), the attach-time queueing and the idle-prompt consumer.
- [ ] **Step 4: Write `usb_signin.py`** using `user_helpers` (bootstrap admin, clinician with a known TOTP secret, host-side code) and `qmp.type_text`. Steps:
  1. Boot a `usb-mtp` build with `display-virtio-gpu`, `rec export` one file, then `usb share enable`.
  2. Open `usb share window` and type the user, the password and a wrong code, then press Sign in. Close the window with ESC. `log show event` has `session_denied`.
  3. Reopen the window and sign in with the right code. `usb share status` (from the console after ESC) shows `last ended: stopped`, and the event log has `session_start` then `session_end`.
  4. Grep the whole serial log: neither the password nor the passphrase alphabet group pattern `[0-9a-hjkmnp-tv-z]{5}(-[0-9a-hjkmnp-tv-z]{5}){5}` appears.

  Run `make test-usb-signin`. Expected: PASS. Then run `make test-usb-mtp` and `make test-nxui`. Expected: PASS.
- [ ] **Step 5: Commit** `usb share: on-screen sign-in window (native NXUI actions), attach-time launch`.

### Task 7: Board checklist and docs

**Files:**
- Modify: `HANDBOOK.md` ("Copying recordings to a PC": plug-in flow, the screen window, `usb role`, Windows/Linux/macOS (OpenMTP) steps, the test PID note), `AGENTS.md` (extend the USB recording export bullet: plan 3 files, `make test-usb-signin`, board gates), `docs/compliance/UCF_CONTROLS.yaml` (USB-001 evidence: new tests and the G1–G3 records), `docs/compliance/risks.yaml` (R-039 mitigation text: role machine, `vbus_present_blocks_host`, `vbus_only_in_host_or_fallback`, G1 meter record), then `python3 tools/compliance/ucf_export.py --emit`
- Create: `docs/evidence/board/2026-11-xx-usb-mtp-g3.md` (template now, filled by the human)

- [ ] **Step 1:** Run `python3 tools/compliance/ucf_export.py --check` after the edits, then `cargo test --locked --target <host> --tests`, logging to a file and reading the tail. Expected: UCF clean. The suite passes except the three known pre-existing failures (`handbook_tests::corpus_fits_index_with_headroom` and the two racy `real_modules` audit tests). If the handbook edit makes `corpus_fits_index_with_headroom` worse, trim the new section rather than raise the budget.
- [ ] **Step 2: Commit** `usb mtp: handbook plug-in flow, compliance evidence pointers`.

**Board gate G3 (STOP: the human runs this; record each line in the G3 file):**
1. Measure VBUS with a PC attached and sharing enabled. Reading = the PC's 5 V, `usb role` shows `vbus off`.
2. Plug in a Windows 11 PC. The sign-in window opens on the board. Sign in and copy the passphrase.
3. Explorer shows "NexusAI Recordings" and its storage appears without a replug (StoreAdded ruling; if it needs F5, note it).
4. Copy one `.zip` off and open it in 7-Zip with the passphrase. The content's sha256 equals `rec exported`.
5. Try to delete, rename and copy into the device from Explorer. All three are refused.
6. On Linux, run `mtp-files` and `mtp-getfile`, then `gio mount -l` / Files.
7. Pull the cable mid-transfer. The event log shows `session_end unplugged` with partial bytes. Replugging starts clean and asks for sign-in again.
8. Idle for 10 min. The session ends `idle` and Explorer loses the storage.
9. Run `audit verify`. It passes.

After G3 passes, the follow-on (not this plan) adds `usb-mtp` to the 5B bundle.
