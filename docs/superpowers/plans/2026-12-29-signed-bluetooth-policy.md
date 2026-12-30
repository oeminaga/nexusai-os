# Signed Bluetooth Policy Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A management profile signed by the hospital switches Bluetooth on or off, lists sensors staff may pair, and sets one of three security levels.

**Architecture:** Format and every decision live in the pure crate `nxmdm` (`bluetooth.rs`). The crate `nxbt` can end a pairing that would have no six-digit code. New kernel glue `bt_policy.rs` stores the policy and is asked by `bt_svc.rs`, which console and Python both go through.

**Tech Stack:** Rust 1.95 (`no_std` + `alloc`), Python 3 host tools, QEMU harness, axum/sqlx service in `server/certsvc`.

**Spec:** `docs/superpowers/specs/2026-12-29-signed-bluetooth-policy-design.md`

## Global Constraints

- Levels are `high`, `standard`, `basic`; left out = `standard`. At most 8 listed sensors.
- A device without a policy behaves exactly as today, and its report has no new line.
- The agent, scripts and SSH never pair. `bt forget` always needs an Admin.
- LE Secure Connections and 16-byte keys at every level.
- No sensor address in an audit row, log line or report.
- `mdm.state` keeps its present format.
- `crates/nxmdm`: no clock, no I/O, no new dependency. `crates/nxbt`: no `unsafe`, no allocation.
- Do not run `cargo fmt` over files with unrelated changes. Commit only your own hunks.
- Work in a worktree, not in the shared checkout.

## Review Focus

- A listed **random** address typed by hand before any scan: `parse_addr` assumes a public address, so it would count as unlisted. Expected: recognised as listed (Task 4).
- Reading right after `bt connect` at `high`, before the saved pairing has encrypted the link: wait, do not refuse (Task 4).
- The policy file is damaged while the device is off: at boot the radio stays off and the console says why (Task 3).
- `bluetooth off` arrives under an open app: the sensor keeps working, nothing new connects, the radio stops at the idle prompt (Task 4).
- A sensor saved without a code before the device went to `high`: its saved pairing gives no access, and the message says to forget it and pair again (Task 4).

## Files

| File | Responsibility |
|---|---|
| Create `crates/nxmdm/src/bluetooth.rs` | Policy types, line parser, rules, stored file, report words |
| Modify `crates/nxmdm/src/{lib,profile,state,report}.rs` | Use them |
| Modify `tools/nxmdm.py`, `tests/fixtures/mdm/`, `tests/python/test_nxmdm.py` | Host mirror |
| Modify `crates/nxbt/src/{smp,host}.rs` | Code requirement |
| Create `src/kernel/bt_policy.rs` | Load, store, undo, in force |
| Modify `src/kernel/{bt_svc,bt_cli,bt_ffi,mdm_svc,cli,fs_write_policy}.rs`, `src/main.rs` | Gate and wiring |
| Create `tools/qemu_harness/scenarios/bt_policy.py`; modify `mdm_stage.py`, `Makefile` | QEMU test |
| Modify `server/certsvc/src/{mdm,mdm_admin}.rs` | Approval page, report |

---

### Task 0: Radio test on the board (gate, needs a person)

- [ ] **Step 1:** `make flash BOARD=orangepi-5-plus BT=1`, then `bt status`, `bt scan 5`, `bt connect #1`, `bt chars 0` on the serial console.
- [ ] **Step 2:** Save the output to `docs/evidence/board/2026-12-29-bt-usb-g1.md`, without sensor addresses.

If the radio does not come up, stop and ask the owner whether Tasks 1 to 6 go ahead. They can be built and tested in QEMU without it.

---

### Task 1: Format and rules (`nxmdm`) and the host tool

**Files:** Create `crates/nxmdm/src/bluetooth.rs`; modify `lib.rs`, `profile.rs`, `state.rs`, `report.rs`, `tools/nxmdm.py`. Test: `crates/nxmdm/tests/rules.rs`, `tests/python/test_nxmdm.py`, `tests/fixtures/mdm/`. Fix the `Device` literal in `src/kernel/mdm_svc.rs` so the kernel builds.

**Interfaces (Produces):**

```rust
pub const MAX_SENSORS: usize = 8;
pub enum Level { Basic, Standard, High }            // derives Ord in this order; Default = Standard; word()
pub struct Sensor { pub random: bool, pub address: [u8; 6] }  // address as written, first pair first
pub struct Policy { pub on: bool, pub level: Level, pub sensors: Vec<Sensor> }
pub enum Change { Set(Policy), Unmanaged }
pub enum No { NotListed, NeedsAdmin, NeedsCode, AdminOffOnly }
pub enum Code { Required, Optional }

impl Policy {
    pub fn lists(&self, s: &Sensor) -> bool;
    pub fn may_pair(&self, s: &Sensor, admin: bool) -> Result<Code, No>;
    pub fn may_connect(&self, s: &Sensor) -> Result<(), No>;
    pub fn may_use(&self, encrypted: bool, authenticated: bool) -> Result<(), No>;
    pub fn may_switch_on(&self) -> Result<(), No>;
}
pub struct Stored { pub seq: u64, pub policy: Policy }  // serialize() -> String, parse(&str) -> Option<Self>
pub enum InReport { InForce { on: bool, level: Level, listed: usize }, Damaged }
```

`Profile.bluetooth: Option<Change>`, `Device.has_bluetooth: bool`, `Facts.bluetooth` and `Report.bluetooth: Option<InReport>`, `Refusal::NoBluetooth` = `MD14` / `no-bluetooth`.

- [ ] **Step 1: Write the failing rule test** in `rules.rs`

```rust
#[test]
fn who_may_pair_connect_and_use_at_each_level() {
    use nxmdm::bluetooth::{Code::*, Level::*, No::*, Policy, Sensor};
    let on_list = Sensor { random: false, address: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff] };
    let same_digits_random = Sensor { random: true, ..on_list };
    let p = |level| Policy { on: true, level, sensors: vec![on_list] };
    // level, listed: staff / Admin, unlisted: staff / Admin
    for (level, ls, la, us, ua) in [
        (High, Ok(Required), Ok(Required), Err(NotListed), Err(NotListed)),
        (Standard, Ok(Required), Ok(Optional), Err(NeedsAdmin), Ok(Optional)),
        (Basic, Ok(Optional), Ok(Optional), Err(NeedsAdmin), Ok(Optional)),
    ] {
        let p = p(level);
        assert_eq!(p.may_pair(&on_list, false), ls);
        assert_eq!(p.may_pair(&on_list, true), la);
        assert_eq!(p.may_pair(&same_digits_random, false), us);
        assert_eq!(p.may_pair(&same_digits_random, true), ua);
    }
    assert_eq!(p(High).may_connect(&same_digits_random), Err(NotListed));
    assert_eq!(p(High).may_use(true, false), Err(NeedsCode));
    assert_eq!(p(High).may_use(false, true), Err(NeedsCode));
    assert_eq!(p(High).may_use(true, true), Ok(()));
    assert_eq!(p(High).may_switch_on(), Err(AdminOffOnly));
    for l in [Standard, Basic] {
        assert_eq!(p(l).may_connect(&same_digits_random), Ok(()));
        assert_eq!(p(l).may_use(false, false), Ok(()));
        assert_eq!(p(l).may_switch_on(), Ok(()));
    }
}
```

- [ ] **Step 2: Add the fixtures.** Each is `ok_min.conf` plus these lines. The Rust and Python fixture tests take the expected code from the file name.

| File | Lines |
|---|---|
| `ok_bt_high.conf` | `bluetooth on`, `bluetooth level high`, `bluetooth allow aa:bb:cc:dd:ee:ff`, `bluetooth allow c4:11:22:33:44:55 random` |
| `ok_bt_off.conf` | `bluetooth off` |
| `ok_bt_unmanaged.conf` | `bluetooth unmanaged` |
| `md03_bt_word.conf` | `bluetooth on`, `bluetooth level strict` |
| `md04_bt_upper.conf` | `bluetooth on`, `bluetooth allow AA:bb:cc:dd:ee:ff` |
| `md04_bt_private.conf` | `bluetooth on`, `bluetooth allow 44:11:22:33:44:55 random` |
| `md05_bt_noswitch.conf` | `bluetooth level high` |
| `md05_bt_twice.conf` | `bluetooth on`, the same `allow` line twice |
| `md05_bt_mixed.conf` | `bluetooth unmanaged`, `bluetooth on` |
| `md06_bt_nine.conf` | `bluetooth on`, nine different `allow` lines |
| `md12_bt.conf` | `device *`, `bluetooth off` |

A fixed random address has its two top bits set (first pair `c0` to `ff`). Line order inside the block is free.

- [ ] **Step 3: Write the failing state, file and report tests** in `rules.rs`

- `a_bluetooth_block_needs_a_device_that_has_it_and_remembers`: `judge` gives `Forgets` with `keeps_state: false`, and `NoBluetooth` with `has_bluetooth: false`; the same `seq` again gives `Ok(false)`.
- `the_state_file_does_not_mention_bluetooth`: `apply(&profile).serialize()` contains no `bluetooth`.
- `a_policy_file_is_whole_or_nothing`: `Stored` round-trips for each level with 0 and 8 sensors; every shorter prefix of the text, and the text with a line appended, parse to `None`.
- `a_report_without_a_policy_is_as_before`: `Facts.bluetooth: None` writes no `bluetooth` line; `InForce` writes `bluetooth on high listed 2`; `Damaged` writes `bluetooth damaged` and `compliant no`; `report::parse` reads all three back.

- [ ] **Step 4: Run** `cargo test --locked --target host-tuple -p nxmdm`. Expected: does not compile, `bluetooth` missing.
- [ ] **Step 5: Implement.** The stored file is `nxbt-policy 1`, `seq <n>`, then the profile's own `bluetooth` lines in canonical order (switch, level, sensors), then `end`. Reuse the profile's line parser for it. `judge` checks `NoBluetooth` before `Forgets`.
- [ ] **Step 6: Mirror in `tools/nxmdm.py`.** `parse()` returns `"bluetooth": None | "unmanaged" | {"on": bool, "level": str, "sensors": [str]}`. `render(..., bluetooth: dict | str | None = None)`. Options of `new`: `--bluetooth on|off|unmanaged`, `--bluetooth-level`, repeatable `--bluetooth-allow "ADDR[ random]"`. `check` prints the block; `parse_report` and the notes of `fleet` know the line. Python test: `render` with each option parses back to the same values.
- [ ] **Step 7: Run** `cargo test --locked --target host-tuple -p nxmdm && .venv/bin/python3 -m pytest -q tests/python/test_nxmdm.py && make build`. Expected: all pass.
- [ ] **Step 8: Commit** `feat(mdm): Bluetooth lines and their rules in management profiles`

---

### Task 2: Pairing that insists on a code (`nxbt`)

**Files:** Modify `crates/nxbt/src/smp.rs` (`start`, `step` at `WaitRsp`, `reason`), `host.rs` (`pair`), the caller in `bt_svc.rs`. Test: `crates/nxbt/tests/stack.rs`.

**Interfaces (Produces):** `Host::pair(&mut self, conn: u8, need_code: bool, env: &mut Env) -> Result<(), Refused>`; `smp_reason::CODE_REQUIRED: u8 = 0xF9`.

- [ ] **Step 1: Write the failing test** `a_required_code_ends_just_works_before_a_key`: peer `io: 3`, `need_code = true`. Assert `PairingFailed { reason: CODE_REQUIRED }`, no `Paired` event, that the host sent no Public Key PDU (`0x0C`) and did send Pairing Failed `0x03`. With peer `io: 1` the pairing completes and is authenticated. With `need_code = false` and `io: 3` it still completes unauthenticated.
- [ ] **Step 2: Run** `make test-bt-host`. Expected: does not compile.
- [ ] **Step 3: Implement.** Check right after `self.method` is set and before `p256_keypair`. The peer gets reason `AUTH_REQUIREMENTS` (0x03) while the event carries `CODE_REQUIRED`, so the console can tell the two apart. Pass `false` in `bt_svc.rs` for now.
- [ ] **Step 4: Run** `make test-bt-host`. Expected: pass, no clippy warning.
- [ ] **Step 5: Commit** `feat(bt): a pairing can require a six-digit code`

---

### Task 3: Store the policy and apply it from a profile

**Files:** Create `src/kernel/bt_policy.rs` (feature `bluetooth`); modify `src/kernel/mod.rs`, `mdm_svc.rs` (`check`, `report_text`), `fs_write_policy.rs`, `bt_svc.rs` (`boot_init`), `main.rs`.

**Interfaces:**
- Consumes: Task 1 types.
- Produces:

```rust
pub const POLICY_PATH: &str = "/etc/agentic/bt/policy.conf";
pub enum InForce { None, Damaged, Policy(nxmdm::bluetooth::Policy) }
pub fn boot_load();                                   // before mdm_svc::boot_init
pub fn in_force() -> InForce;                         // RAM only, callable from every pump
pub struct Undo;                                      // the old policy file and the old bt.conf
pub fn store(change: &Change, seq: u64) -> Result<Undo, ()>;
pub fn undo(old: Undo);
pub fn activate(change: &Change);                     // RAM, after mdm.state is saved
pub fn repair(change: &Change, seq: u64) -> bool;     // only when Damaged; leaves bt.conf alone
pub fn in_report() -> Option<nxmdm::bluetooth::InReport>;
```

- [ ] **Step 1: Order in `mdm_svc::check`:** `judge` accepted, then `bt_policy::store` (policy file, then `bt.conf`), then `save(&new)`, then `activate`. When `store` or `save` fails: `undo`, then `refuse_state`. `Change::Unmanaged` removes the policy file and writes `bt.conf` = off.
- [ ] **Step 2: Repair:** in the `Ok(false)` branch, when `in_force()` is `Damaged` and the profile has a `Set` block, call `repair` and write the report.
- [ ] **Step 3: Boot:** no file = `None`; a file that exists and does not parse = `Damaged`. In `bt_svc::boot_init`, `Damaged` leaves the radio off and returns the note `bt: off: the signed policy cannot be read; run mdm apply`. With a policy, the image default (`BT=1`) is not used.
- [ ] **Step 4:** Add `POLICY_PATH` to the list of files only the kernel writes (`KERNEL_ONLY_WRITE_FILES`), with an assertion beside the existing ones that a console write is refused.
- [ ] **Step 5: Audit** one row in the wording `bluetooth <level> <on|off> listed <n>`, or `bluetooth unmanaged`, through `mdm_svc::log_audit`.
- [ ] **Step 6: Build with and without the feature:** `make build DEV_FEATURE=bt-sim,lab-no-mfa,fault-injection` and `make build`. Expected: both succeed; without the feature `has_bluetooth` is false. Run `make test-mdm`: unchanged pass.
- [ ] **Step 7: Commit** `feat(bt): keep the signed Bluetooth policy and apply it from a profile`

Behaviour is proved in QEMU in Task 5.

---

### Task 4: Enforce it

**Files:** Modify `src/kernel/bt_svc.rs`, `bt_cli.rs`, `bt_ffi.rs`, `cli.rs` (`mdm_tick`).

**Interfaces:**
- Consumes: `bt_policy::in_force()`, `Host::pair(conn, need_code, env)`.
- Produces: `BtError::Policy(No)`, `BtError::PolicyDamaged`; `bt_svc::pair(conn: u8, admin: Option<u32>) -> Result<Pairing, BtError>`; `bt_svc::policy_settle()`.

- [ ] **Step 1: Connect and pair.** `connect` asks `may_connect`; `pair` asks `may_pair` with the address the link really has, and passes `need_code = (code == Code::Required)`. Without a policy: `pair` needs `Some(admin)` and uses `need_code = false`, as today.
- [ ] **Step 2: One gate** `fn usable(conn: u8) -> Result<(), BtError>` in front of `gatt_run` and `write_command`. When the policy is `high` and a usable saved pairing exists, it waits up to 2 s for encryption before it refuses. Notifications are dropped in `Ctx::event` while `may_use` says no.
- [ ] **Step 3: Saved pairings.** `Ctx::bond` returns `None` at `high` for a bond that is unlisted or not authenticated. The file is not changed.
- [ ] **Step 4: The switch.** `bt on` asks `may_switch_on` before the sign-in is read. `bt off` works at every level. While the saved switch is off and the radio still runs for an open app, `connect` and `pair` answer `Off`.
- [ ] **Step 5: `policy_settle()`** closes links the policy does not allow and stops the radio when the saved switch is off, or starts it when it is on. `mdm_tick` calls it when nothing is in the foreground. It never runs from `mdm_sync::apply_here`.
- [ ] **Step 6: Typed addresses.** `parse_addr` takes the address kind from the policy when the six bytes are listed and no scan has heard the device.
- [ ] **Step 7: Console.** `bt pair <c>` without `--by` tries as staff. `bt status` shows `bt: policy high (profile 6), 2 sensors listed`, also while the radio is off. Fixed texts:

```
bt: refused by policy: this sensor is not listed
bt: refused by policy: this level needs a six-digit code
bt: refused by policy: an Admin has to pair this sensor (--by <admin> <password> <code>)
bt: refused by policy: at level high only a profile switches Bluetooth on
bt: refused: the signed Bluetooth policy cannot be read
bt: this sensor was paired without a code; an Admin can `bt forget` it, then pair again
```

`CODE_REQUIRED` at `standard` prints the Admin line, at `high` the code line.
- [ ] **Step 8: Python.** `BtError::Policy` and `PolicyDamaged` raise `bluetooth.Denied`. There is still no pairing function.
- [ ] **Step 9: Audit.** A pairing without sign-in: `paired by policy`, user `u32::MAX`. Refusals a script can repeat go through `refusal_svc::refused`, never `audit_log`.
- [ ] **Step 10: Run** `make test-bt`. Expected: unchanged pass, which proves a device without a policy behaves as before.
- [ ] **Step 11: Commit** `feat(bt): enforce the signed policy for console and Python`

---

### Task 5: QEMU test

**Files:** Create `tools/qemu_harness/scenarios/bt_policy.py`; modify `mdm_stage.py` (part `bt`), `Makefile` (`test-bt-policy`).

The target combines the keys and disk of `test-mdm` with `DEV_FEATURE=bt-sim,lab-no-mfa,fault-injection`, built with MicroPython, and runs twice: `NEXUSAI_BT_SIM_IO=1` (sensor with a code) and `=3` (without). The simulated sensor is `c0:ff:ee:00:00:01`; read its address kind from `bt scan` before writing the profiles.

- [ ] **Step 1: Profiles** signed for `ward3-bed2`, `seq` and signature counter rising: `high` listing the sensor, `high` listing another one, `standard` listing it, `basic` listing it, `off`, `unmanaged`.
- [ ] **Step 2: Assertions with a code (`IO=1`)**

| Step | Expected |
|---|---|
| No policy | `bt pair 0` without `--by` is denied |
| `high`, listed | connect by typed address before any scan works; `bt chars 0` refused; staff pair with the typed `yes`; the record reads; disconnect, connect, read at once works |
| `high`, listed | `bt off --by` works; `bt on --by` refused |
| `high`, other sensor listed | connect refused, also with an Admin; the saved pairing is still in `bt bonds` |
| `off` while a Python app holds a link | the app reads on; a new connect is refused; the radio is off at the prompt |
| Restart | the policy is in force before the first `bt` line |
| Policy file damaged through a `fault inject bt-policy-damage` verb, restart | radio off with the note; `mdm apply` brings the policy back |
| `unmanaged` | radio off; `bt on --by` works; pairing needs an Admin again |

- [ ] **Step 3: Assertions without a code (`IO=3`)**

| Step | Expected |
|---|---|
| `standard`, listed | staff refused with the Admin line; with `--by` it pairs |
| then `high` | reading refused with the "paired without a code" line |
| `basic`, after `bt forget` | staff pair |

- [ ] **Step 4: Everywhere:** a Python read at `high` on an unpaired link raises `Denied`; `fault as-agent bt pair 0` is denied; `audit verify` passes; the sensor's address is in no audit or structured log line; `mdm report` has the `bluetooth` line only while there is a policy.
- [ ] **Step 5: Run** `make test-bt-policy test-bt test-mdm test-mdm-lock`. Expected: all pass.
- [ ] **Step 6: Commit** `test(bt): signed policy end to end in QEMU`

---

### Task 6: Certificate service

**Files:** Modify `server/certsvc/src/mdm_admin.rs` (`in_words`, `details`, `ReportView`), `mdm.rs` (`outcome`). Tests: inline tests beside them.

**Interfaces (Produces):** `pub fn in_words(profile: &Profile, now: Option<Level>) -> Vec<Line>`; `now` is the level in the board's last report.

- [ ] **Step 1: Write the failing test** `bluetooth_is_read_in_plain_words`. Expected lines:
  - `Switches Bluetooth on, security level high` / `Switches Bluetooth off, security level high`
  - `Staff may pair the sensor aa:bb:cc:dd:ee:ff` (with ` (random address)` when so)
  - marked careful: `Level basic: staff may pair the listed sensors without a six-digit check`
  - marked careful: `LOWERS the Bluetooth security level from high to standard`
  - marked careful: `Ends the Bluetooth policy of this device`
  - marked careful: every `bluetooth off`, because it disconnects sensors
- [ ] **Step 2: Implement.** `details` gains `"bluetooth"` (level, switch, number of sensors). `outcome` appends `; bluetooth <report words>` only when the report has the line, so existing devices do not show a change. `ReportView` gets a note with the line, and one for `Damaged`.
- [ ] **Step 3: Run** `make test-certsvc`, then `make test-mdm-sync` (Docker). Expected: pass.
- [ ] **Step 4: Commit** `feat(certsvc): Bluetooth policy on the approval page and in reports`

---

### Task 7: Guides, compliance, final check

- [ ] **Step 1:** Update `docs/development/mdm.md`, `docs/development/bluetooth.md`, `docs/python_api/bluetooth.md`, `AGENTS.md`, `CHANGELOG.md`. State every limit of section 8 and the order of section 9 of the spec. Say "QEMU-tested, board-untested" unless Task 0 passed.
- [ ] **Step 2:** Add a control to `UCF_CONTROLS.yaml` and a risk to `risks.yaml`, each with the next free number, risk status open. Do not mark it accepted: that is the owner's decision. Run `python3 tools/compliance/ucf_export.py --emit`, then `--check`.
- [ ] **Step 3: Full check:** `cargo fmt --check`, `cargo test --locked --target host-tuple --tests`, `make test-bt-host test-bt test-bt-policy test-mdm test-mdm-lock`, the clippy command from `AGENTS.md`.
- [ ] **Step 4: Commit** `docs: signed Bluetooth policy`

**Rollout:** deploy the certificate service before any device image that carries this.
