# I²C/SPI App and Operator Access Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let MicroPython apps (`machine.I2C`/`machine.SPI`), console operators (`bus`/`i2c`/`spi` verbs) and the agent control plane (tier-gated) use the Orange Pi 5B header I²C/SPI buses, while kernel-owned buses stay closed.

**Architecture:** A pure, host-tested policy leaf (`hw_bus_policy.rs`) owns the board table, conflict/ownership rules, the delegation-tier and autonomy decisions, and the conf-file format. A kernel service (`hw_bus.rs`) owns enable/disable state, persistence, boot re-apply, RBAC/audit and the per-controller locks, and is the single entry point used by both the CLI verbs and the FFI. The drivers gain raw/repeated-start/chunked I²C transfers and SPI error returns; `cru_rk3588.rs` gets correct I²C clock bits, a generic iomux helper and `enable_spi(n)`.

**Tech Stack:** Rust `no_std` kernel (toolchain 1.95.0), MicroPython v1.22.2 port (C glue in `micropython_port/nexusai_mp.c`), host tests in `tests/kernel_unit_tests.rs`, QEMU scenarios in `tools/qemu_harness/scenarios/`.

**Spec:** `docs/superpowers/specs/2026-11-04-i2c-spi-app-access-design.md`

## Global Constraints

- Prompts/tools/skills stay data; this project adds none.
- Bus table is compiled only under `feature = "board-orangepi-5b"`; every other build has an empty table and reports "no buses on this board" / "no such bus".
- Kernel buses I2C0, I2C2, I2C6, SPI2 are refused by every new path (apps, all `i2c`/`spi` verbs incl. scan and read, every autonomy tier). `bus list` still shows them as `kernel`.
- Header buses: I2C1 (i2c1m2 GPIO0_D4/D5 func 9), I2C3 (i2c3m0 GPIO1_C1/C0 func 9), I2C5 (i2c5m3 GPIO1_B6/B7 func 9), SPI4 (spi4m0 GPIO1_C2/C1/C0, CS0 C3, CS1 C4, func 8), SPI0 (spi0m2 GPIO1_B1–B3, func 8). I2C3 and SPI4 conflict.
- Fresh install: all header buses off. Enabled state persists in `/etc/agentic/hw_bus.conf` (kernel-written) and is re-applied at boot, each re-apply audited; a failed re-apply leaves the bus off, audited, with a boot status note.
- `bus enable`/`bus disable` require `rbac::Permission::ModifyConfig`; denials audited `Denied`.
- Delegation tiers: `bus list` Advisory; `i2c scan`, `i2c read` Staged; `bus enable`, `bus disable`, `i2c write`, `spi xfer` Full.
- Agent-origin scripts: open + I²C read need Staged; any I²C write or any SPI transfer needs Full. Operator-run scripts are not autonomy-gated.
- New capability `HwBus = 9`, granted in `register_default_script`. New `AuditAction::HwBusAccess = 33`, written once per app bus open (not per transfer). Console writes emit a `ConfigChange` row with bus and address.
- Errors: `OSError` with `ENODEV` (no such/disabled/kernel bus), NAK per stock `machine_i2c` (`ENODEV` on address NAK, `EIO` on data NAK), `ETIMEDOUT`, `EBUSY`, `EPERM`; `ValueError` for bad args (`bits != 8`, `firstbit != MSB`, oversize buffer).
- `MICROPY_PY_STRUCT 1` and `MICROPY_PY_BUILTINS_MEMORYVIEW 1`; `*_into` methods accept `bytearray` and `memoryview`.
- `machine` exports only `I2C`, `SPI` (plus `SPI.MSB` constant).
- Pin-to-physical-header mapping must be confirmed against the Orange Pi 5B user manual before Task 1 is committed; drop any group not on the header.
- Keep existing dated incident comments; new security-relevant code cites its control (SOC 2 CC8.1 for config changes, IEC 62304 §5.5.2 for driver changes, ISO 14971 for the risk entry).
- Never write a host-test replica of kernel logic; mount the real module via `#[path]`.

## Review Focus

1. **A transfer that times out mid-way leaves the bus wedged** (SDA held low). Expect the next call to succeed after `recover()`; covered by Task 3 `timeout_triggers_recover_once` on the transfer planner.
2. **Enabling SPI4 while I2C3 is enabled (or vice versa), including at boot from a hand-edited/corrupt conf file.** Expect refusal, bus stays off, audited; covered by Task 1 `conf_parse_rejects_conflicting_pair` and Task 5 boot re-apply.
3. **Kernel caller (RTC read, NPU boost) running while an app holds a transfer.** Expect serialisation, never interleaving; covered by Task 3 requiring every in-tree caller to go through `with_bus`, checked by `grep` in Task 3 Step 6.
4. **Buffer larger than the 32-byte FIFO, and zero-length reads/writes.** Expect chunked success for large; zero-length write = probe; zero-length read = `ValueError`; covered by Task 3 `plan_chunks_*`.
5. **The `enable_i2c` clock fix regressing the I2C2 NPU-rail and I2C6 RTC/codec paths.** Expect unchanged behaviour; covered by Task 2 bit-table test against mainline values and the Task 8 board checklist.

---

## File Structure

| File | Responsibility |
|---|---|
| `src/kernel/hw_bus_policy.rs` (new, pure) | Bus table, ownership/conflict rules, delegation tier, autonomy decision, conf parse/serialize |
| `src/drivers/iomux_rk3588.rs` (new, pure + one MMIO fn) | `iomux_writes(bank,pin,func)` computation; `set_iomux` |
| `src/drivers/cru_rk3588.rs` | Fixed `enable_i2c`, new `enable_spi`, pure `i2c_clock_bits` |
| `src/drivers/i2c_rk3588.rs` | Raw/repeated-start/chunked transfers, freq, time-based timeout, per-bus lock |
| `src/drivers/spi_rk3588.rs` | `Result` returns, per-controller lock |
| `src/kernel/memory.rs` | `RK3588_SPI4_BASE`, `RK3588_SPI0_BASE` check |
| `src/kernel/hw_bus.rs` (new) | Enabled state, persistence, boot re-apply, RBAC/audit, transfer API |
| `src/kernel/cli.rs` | `bus`/`i2c`/`spi` verbs, delegation-tier arms |
| `src/kernel/sandbox/capability.rs`, `sandbox/mod.rs` | `HwBus` |
| `src/kernel/audit.rs`, `src/kernel/python.rs` | `HwBusAccess`; script-origin flag |
| `src/kernel/hw_bus_ffi.rs` (new) | `extern "C"` FFI for `_machine` |
| `micropython_port/nexusai_mp.c`, `machine.py`, `gen_headers.py`, `mpconfigport.h` | `_machine` module, shim, struct/memoryview |
| `tests/kernel_unit_tests.rs` | Host tests mounting the pure modules |
| `tools/qemu_harness/scenarios/hw_bus.py`, `Makefile` | `make test-hw-bus` |
| Docs | `docs/python_api/machine.md`, `HANDBOOK.md`, `README.md`, `AGENTS.md`, risk register |

---

### Task 1: Pure bus policy leaf

**Files:**
- Create: `src/kernel/hw_bus_policy.rs`
- Modify: `src/kernel/mod.rs` (declare module)
- Test: `tests/kernel_unit_tests.rs` (new `#[path = "../src/kernel/hw_bus_policy.rs"] mod hw_bus_policy_under_test;` + tests)

**Interfaces:**
- Produces:
  - `pub enum BusKind { I2c, Spi }`
  - `pub enum Owner { Kernel, Header }`
  - `pub struct PinFn { pub bank: u8, pub pin: u8, pub func: u8 }` (pin = 0..31 within bank, A0=0 … D7=31)
  - `pub struct BusDesc { pub name: &'static str, pub kind: BusKind, pub controller: u8, pub owner: Owner, pub pins: &'static [PinFn], pub cs_lines: u8, pub conflicts: &'static [&'static str] }`
  - `pub fn table() -> &'static [BusDesc]` (5B table under `board-orangepi-5b`, else `&[]`); `pub fn table_5b() -> &'static [BusDesc]` always compiled (for host tests)
  - `pub fn find_in(t: &[BusDesc], name: &str) -> Option<&BusDesc>`; names are lowercase `i2c1`, `spi4`, …; lookup is case-insensitive
  - `pub enum Denial { NoSuchBus, KernelOwned, Disabled, Conflict(&'static str), BadCs }`
  - `pub fn may_open(t: &[BusDesc], name: &str, enabled: &[&str]) -> Result<&BusDesc, Denial>`
  - `pub fn may_enable(t: &[BusDesc], name: &str, enabled: &[&str]) -> Result<&BusDesc, Denial>`
  - `pub enum Tier { Advisory, Staged, Full }` and `pub fn delegation_tier(verb: &[u8], sub: &[u8]) -> Option<Tier>` (`None` = not a bus verb)
  - `pub enum Op { Open, Read, Write }` and `pub fn agent_may(op: Op, tier: Tier) -> bool`
  - `pub fn conf_serialize(enabled: &[(&str, u32)]) -> String` and `pub fn conf_parse(t: &[BusDesc], text: &str) -> Result<Vec<(String, u32)>, &'static str>` — one line per bus, `<name> freq=<hz>`; `#` comments; parse rejects unknown, kernel-owned, duplicate and conflicting entries

- [ ] **Step 1: Confirm header pins.** Check every Header row of the Global Constraints table against the Orange Pi 5B user manual's 26-pin header table. Record the physical pin numbers in a comment above `table_5b()`. If a group isn't on the header, drop it here and note it in the commit message.
- [ ] **Step 2: Write failing tests** in `tests/kernel_unit_tests.rs`:

```rust
#[test] fn hw_bus_kernel_buses_refused() {
    let t = hw_bus_policy_under_test::table_5b();
    for n in ["i2c0", "i2c2", "i2c6", "spi2"] {
        assert!(matches!(hw_bus_policy_under_test::may_open(t, n, &[n]), Err(Denial::KernelOwned)));
        assert!(matches!(hw_bus_policy_under_test::may_enable(t, n, &[]), Err(Denial::KernelOwned)));
    }
}
#[test] fn hw_bus_header_needs_enable() { /* may_open(t,"i2c1",&[]) == Err(Disabled); with &["i2c1"] Ok */ }
#[test] fn hw_bus_i2c3_spi4_conflict() { /* may_enable(t,"spi4",&["i2c3"]) == Err(Conflict("i2c3")) and reverse */ }
#[test] fn hw_bus_unknown_and_case() { /* "i2c9" NoSuchBus; "I2C1" finds i2c1 */ }
#[test] fn hw_bus_delegation_tiers() {
    use hw_bus_policy_under_test::{delegation_tier as d, Tier::*};
    assert_eq!(d(b"bus", b"list"), Some(Advisory));
    assert_eq!(d(b"i2c", b"scan"), Some(Staged));
    assert_eq!(d(b"i2c", b"read"), Some(Staged));
    for (v, s) in [(&b"bus"[..], &b"enable"[..]), (b"bus", b"disable"), (b"i2c", b"write"), (b"spi", b"xfer")] {
        assert_eq!(d(v, s), Some(Full));
    }
    assert_eq!(d(b"i2c", b"bogus"), Some(Full)); // unknown sub of a bus verb: strictest
    assert_eq!(d(b"ls", b""), None);
}
#[test] fn hw_bus_agent_may() { /* Open/Read: Staged true, Advisory false; Write: Full only */ }
#[test] fn hw_bus_conf_roundtrip() { /* serialize [("i2c1",400000),("spi4",1000000)] then parse == same */ }
#[test] fn conf_parse_rejects_conflicting_pair() { /* "i2c3 freq=100000\nspi4 freq=1000000\n" -> Err */ }
#[test] fn conf_parse_rejects_kernel_and_unknown() { /* "i2c0 ..." Err, "zz9 ..." Err, "# c\n\n" Ok(empty) */ }
```

- [ ] **Step 3: Run** `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --test kernel_unit_tests hw_bus` → FAIL (module missing).
- [ ] **Step 4: Implement** `hw_bus_policy.rs` per the Interfaces block. `no_std` + `alloc` only; no MMIO; no crate-internal imports, so the host mount compiles. Freq must be > 0; parse rejects `freq=0`.
- [ ] **Step 5: Run** the same command → PASS.
- [ ] **Step 6: Commit** `feat(hw-bus): pure bus policy table, tiers and conf format`.

---

### Task 2: Pinmux helper and clock fixes

**Files:**
- Create: `src/drivers/iomux_rk3588.rs`
- Modify: `src/drivers/cru_rk3588.rs:471-488` (`enable_i2c`), add `enable_spi`, add pure `i2c_clock_bits`; `src/drivers/mod.rs`; `src/kernel/memory.rs` (add `RK3588_SPI4_BASE: usize = 0xFECB_0000`; confirm `RK3588S_SPI0_BASE` = `0xFEB0_0000` per mainline DTS or fix)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `PinFn` (Task 1)
- Produces:
  - `pub fn iomux_writes(bank: u8, pin: u8, func: u8) -> [(usize, u32); 2]` — offsets relative to `IOC_BASE`; second entry `(0, 0)` when unused. Bank 0: func < 8 → one write to PMU2_IOC at `0x4000 + (pin/4)*4 - 0xC`; func ≥ 8 → PMU2 route value 8 plus BUS_IOC write of `func`. Banks 1–4: BUS_IOC `0x8000 + bank*0x20 + (pin/4)*4`, 4-bit field at `(pin%4)*4`, HIWORD mask `0xf << (16 + (pin%4)*4)`. (Derive the exact bank-0 offsets from the existing comments at `cru_rk3588.rs:363-404` and check them against `enable_i2c2_pins`.)
  - `pub fn set_iomux(p: PinFn)` (MMIO, `#[cfg(target_os = "none")]`)
  - `pub struct ClkBits { pub pclk: (usize, u32), pub clk: (usize, u32), pub srst_p: (usize, u32), pub srst: (usize, u32) }`; `pub fn i2c_clock_bits(bus: u8) -> Option<ClkBits>` for 1..=8
  - `pub fn enable_spi(n: u8) -> Result<(), &'static str>` for 0 and 4 (200 MHz source, PCLK + CLK gate, resets deasserted); returns `Err` for any other `n`

- [ ] **Step 1: Write failing tests:**
  - `iomux_matches_enable_i2c2_pins`: `iomux_writes(0, 15 /*B7*/, 9)` and `iomux_writes(0, 16 /*C0*/, 9)` equal the four literal writes in `enable_i2c2_pins`.
  - `iomux_bank1_field`: `iomux_writes(1, 17 /*C1*/, 9)[0] == (0x8000 + 0x20 + 0x10, (0xf << 20) | (9 << 4))`.
  - `i2c_clock_bits_match_mainline`: bus 1 → pclk (10,8), clk (11,0), srst_p (10,8), srst (11,0); bus 5 → (10,12),(11,4); bus 6 → pclk (10,13), clk (11,5). Look up the srst values for 6–8 in `.state/hdmi-ref/rst-rk3588.c` (or mainline `rst-rk3588.c`) and put those literals in the test, citing the line.
- [ ] **Step 2: Run** `cargo test … --test kernel_unit_tests iomux i2c_clock_bits` → FAIL.
- [ ] **Step 3: Implement** the pure fns, then rewrite `enable_i2c` to use `i2c_clock_bits` (gate both, deassert both resets). Keep the existing 2026-07-12 and mainline-citation comments; add a dated note on the bus 1–5 bit fix. Verify the SPI4 gate/reset/CLKSEL bits against `.state/hdmi-ref/clk-rk3588.c` before writing `enable_spi` (the spec's CON14 bit 10 / bit 15 is inferred).
- [ ] **Step 4: Run** tests → PASS; `cargo check --target aarch64-unknown-none --features board-orangepi-5b` → clean.
- [ ] **Step 5: Commit** `fix(cru): correct I2C1-5 clock/reset bits; add iomux helper and enable_spi`.

---

### Task 3: I²C driver: raw transfers, chunking, freq, timeout, lock

**Files:**
- Modify: `src/drivers/i2c_rk3588.rs`; every in-tree caller (`audio_es8388.rs`, `audio_es8316.rs`, `rtc_hym8563.rs`, `cru_rk3588.rs` rail helpers, `cli.rs` npu-rail fns)
- Test: `tests/kernel_unit_tests.rs` (mount `i2c_rk3588.rs`; gate its MMIO behind `#[cfg(target_os = "none")]` like `spi_rk3588.rs`)

**Interfaces:**
- Produces (pure, host-tested):
  - `pub fn clkdiv(src_hz: u32, scl_hz: u32) -> u32` — value for `CLKDIV`; `clkdiv(200_000_000, 400_000) == (249 << 16) | 249`
  - `pub fn plan_chunks(op_len: usize, fifo: usize) -> Vec<(usize, usize)>` — `(offset, len)` slices of ≤ `fifo` (32)
  - `I2cError` gains `Busy` and `BadArg`; `Nak` becomes `NakAddr` / `NakData`
- Produces (MMIO):
  - `I2cBus::init_freq(&self, scl_hz: u32)` (`init()` stays = 400 kHz)
  - `I2cBus::write(&self, addr: u8, data: &[u8]) -> Result<(), I2cError>` (empty `data` = address probe)
  - `I2cBus::read(&self, addr: u8, buf: &mut [u8]) -> Result<(), I2cError>` (empty buf → `BadArg`; uses `CON_MODE_RX_ONLY`)
  - `I2cBus::write_read(&self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), I2cError>` (repeated start; `wr.len()` 1..=3 via MRXRADDR bytes, used for 8/16-bit mem addresses)
  - `pub fn with_bus<R>(bus: u8, f: impl FnOnce(&I2cBus) -> R) -> Result<R, I2cError>` — one `spin::Mutex<()>` per controller (static array of 9); `try_lock` spin with a 50 ms deadline then `Busy`. Must not be held across a scheduler yield; check whether any caller runs in IRQ context and, if so, mask IRQs while held.
  - Timeouts: `wait_flag` uses `drivers::timer` ticks with a 25 ms deadline; on `Timeout` call `recover()` once before returning.

- [ ] **Step 1: Write failing tests:** `clkdiv_400k_and_100k` (100 kHz → 999), `plan_chunks_exact_and_tail` (`plan_chunks(70,32) == [(0,32),(32,32),(64,6)]`), `plan_chunks_zero` (`== []`), `plan_chunks_fifo_boundary` (`plan_chunks(32,32) == [(0,32)]`), `timeout_triggers_recover_once` — expose the decision as pure `pub fn on_wait_result(r: Result<(), I2cError>) -> (Result<(), I2cError>, bool /*recover*/)` and assert `(Err(Timeout), true)`, `(Err(NakAddr), false)`, `(Ok(()), false)`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** the pure fns and the MMIO methods. Keep `write_reg`/`read_reg` as thin wrappers over `write`/`write_read` so callers' behaviour is unchanged.
- [ ] **Step 4: Run** → PASS.
- [ ] **Step 5: Migrate every caller to `with_bus`.**
- [ ] **Step 6: Verify** `grep -rn 'I2cBus::new' src | grep -v i2c_rk3588.rs` is empty except `with_bus` internals; `cargo check --target aarch64-unknown-none --features board-orangepi-5b` clean.
- [ ] **Step 7: Commit** `feat(i2c): raw/repeated-start/chunked transfers, freq, timed timeouts, per-bus lock`.

---

### Task 4: SPI driver errors and lock

**Files:**
- Modify: `src/drivers/spi_rk3588.rs`, `src/drivers/rk806.rs` (callers)
- Test: `tests/kernel_unit_tests.rs` (existing `spi_rk3588_under_test` mount)

**Interfaces:**
- Produces:
  - `pub enum SpiError { Timeout, Busy, BadArg }`
  - `pub fn classify(peak_txflr: u32, busy_cleared: bool, rx_complete: bool) -> Result<(), SpiError>` (pure: `!busy_cleared || !rx_complete` → `Timeout`)
  - `SpiMaster::transfer_checked(&self, cs_bit: u8, baudr: u16, cfg: SpiConfig, tx: &[u8], rx: &mut [u8]) -> Result<(), SpiError>`; `cs_bit > 1` → `BadArg`; empty → `BadArg`
  - `pub fn with_spi<R>(base: usize, f: impl FnOnce(&SpiMaster) -> R) -> Result<R, SpiError>` — lock keyed by controller (SPI0/2/4), same deadline rule as I²C
  - Existing `transfer`/`transfer_cfg`/`write_then_read`/`transfer_diag` signatures unchanged (RK806 bring-up diagnostics depend on them); RK806 calls move inside `with_spi`.

- [ ] **Step 1: Failing test** `spi_classify`: `(_, false, _)` and `(_, true, false)` → `Err(Timeout)`, `(_, true, true)` → `Ok`.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement** (`xfer` must report whether RX completed). **Step 4: Run** → PASS; `cargo check --features board-orangepi-5b` clean.
- [ ] **Step 5: Commit** `feat(spi): checked transfer with error return; per-controller lock`.

---

### Task 5: `hw_bus` service: state, persistence, boot re-apply, RBAC, audit

**Files:**
- Create: `src/kernel/hw_bus.rs`
- Modify: `src/kernel/mod.rs`; boot init site (same place `fs_acl` loads; find with `grep -n fs_acl src/main.rs src/kernel/*.rs`)

**Interfaces:**
- Consumes: Task 1 policy, Task 2 `set_iomux`/`enable_i2c`/`enable_spi`, Task 3 `with_bus`, Task 4 `with_spi`
- Produces:
  - `pub fn list() -> Vec<BusStatus>`; `pub struct BusStatus { pub name: &'static str, pub kind: BusKind, pub owner: Owner, pub enabled: bool, pub freq: u32, pub conflicts: &'static [&'static str] }`
  - `pub fn enable(name: &str, freq: u32, user_id: u32) -> Result<(), Denial2>` / `pub fn disable(name: &str, user_id: u32) -> Result<(), Denial2>` — `Denial2 = Policy(Denial) | NotAuthorized | Hw(&'static str) | Persist(&'static str)`. Order: RBAC `ModifyConfig` → policy → hardware bring-up → persist → audit `ConfigChange` resource `"hw_bus"` with `data_hash = crc32(name)`. Disable returns pins to GPIO input (func 0).
  - `pub fn boot_reapply()` — read `/etc/agentic/hw_bus.conf`, `conf_parse`; on parse error audit Failure + `console_log::status_note` and apply nothing; else enable each entry (no RBAC check, kernel-internal), auditing each `ConfigChange` Success/Failure with resource `"hw_bus/boot"`.
  - `pub fn i2c(name: &str, f: impl FnOnce(&I2cBus) -> Result<R, I2cError>) -> Result<R, HwErr>` and `pub fn spi(name: &str, cs: u8, f: impl FnOnce(&SpiMaster, u16 /*baudr*/) -> Result<R, SpiError>) -> Result<R, HwErr>` — the single gate both CLI and FFI use; it re-checks `may_open` with the current enabled set. `HwErr = Policy(Denial) | I2c(I2cError) | Spi(SpiError)`.
  - Persistence via the same kernel-internal write path `fs_acl::persist` uses (bypasses the operator ACL by construction).

- [ ] **Step 1:** No new pure logic here (parse/rules are Task 1); implement per the Interfaces block.
- [ ] **Step 2: Verify** `cargo check --target aarch64-unknown-none --features board-orangepi-5b` and `--no-default-features` both clean (empty table path compiles).
- [ ] **Step 3: Commit** `feat(hw-bus): enable/disable service with persistence, boot re-apply, RBAC and audit`.

---

### Task 6: Console verbs and delegation tiers

**Files:**
- Modify: `src/kernel/cli.rs` (verb dispatch near the `barcode` arm ~55469; help table ~2532; `console_delegation_required_tier` ~20595)

**Interfaces:**
- Consumes: Task 5 API, Task 1 `delegation_tier`
- Produces the verbs exactly as the spec's *Console verbs* block. Parsing: `<addr>`/`reg=`/hex accept `0x` prefix; hex bytes as one run (`a0ff01`) or space-separated. Output: hex dump 16 bytes/line; scan prints a 0x08–0x77 grid. Errors print `i2c: <bus>: NAK at byte <k>` / `timeout` / `disabled (bus enable <bus>)` / `kernel-owned` / `no such bus` / `no buses on this board`.
- `i2c write` and `spi xfer` emit `ConfigChange` resource `"hw_bus/write"`, `data_hash = crc32("<bus>:<addr|cs>")`, Success/Failure.
- `bus enable`/`disable` pass the console session user to `hw_bus::enable` (same user source `security_config` callers use).
- In `console_delegation_required_tier`, first line: `if let Some(t) = hw_bus_policy::delegation_tier(name, sub) { return map(t); }`.

- [ ] **Step 1:** Implement; add the five verbs to help.
- [ ] **Step 2: Verify** build clean for `board-orangepi-5b` and default features; `cargo test … --test kernel_unit_tests hw_bus` still PASS.
- [ ] **Step 3: Commit** `feat(cli): bus/i2c/spi verbs with delegation tiers`.

---

### Task 7: Capability, audit action, FFI and `machine` module

**Files:**
- Modify: `src/kernel/sandbox/capability.rs` (`HwBus = 9`, guard → `HwBus`, `all()`), `src/kernel/sandbox/mod.rs` (grant + rationale comment per spec), `src/kernel/audit.rs` (`HwBusAccess = 33`, name `"HW_BUS_ACCESS"`), `src/kernel/python.rs:8353` (u8 map), `python.rs` (script-origin flag)
- Create: `src/kernel/hw_bus_ffi.rs`, `micropython_port/machine.py`
- Modify: `micropython_port/nexusai_mp.c` (`_machine` module after the `_gui` block), `micropython_port/gen_headers.py` (`('machine.py','machine_src')`), `nexusai_mp.c` VMOD table, `micropython_port/mpconfigport.h:78,117` → `(1)`
- Test: `tests/kernel_unit_tests.rs` (capability mount already at :8496)

**Interfaces:**
- Script origin: `pub fn sandbox_set_script_origin(agent: bool)` / `fn script_origin_is_agent() -> bool` in `python.rs` next to `sandbox_set_active_user_id` (`AtomicBool`, default false). Set `true` around agent-synthesized script runs and `agent_bridge_exec` (`cli.rs:29720`); find the synthesized-script launch sites with `grep -n 'synth' src/kernel/cli.rs | grep -i 'run\|exec'`; reset to false after.
- FFI (`hw_bus_ffi.rs`), all return `i32` ≥ 0 success / negative errno:
  - `nexusai_hw_i2c_open(name_ptr, name_len, freq) -> i32` (handle = table index; audits `HwBusAccess` once)
  - `nexusai_hw_i2c_scan(h, out_ptr, out_cap) -> i32` (count)
  - `nexusai_hw_i2c_xfer(h, addr, wr_ptr, wr_len, rd_ptr, rd_len) -> i32` (wr only / rd only / write_read)
  - `nexusai_hw_spi_open(name_ptr, name_len, baud, mode, cs) -> i32`
  - `nexusai_hw_spi_xfer(h, tx_ptr, rx_ptr, len) -> i32` (`tx` null → send `write` byte, passed as extra `fill: u32` arg)
  - Each entry: `check_or_audit(Capability::HwBus, "ffi_hw_bus")` → if `script_origin_is_agent()`, `agent_may(op, current tier)` (Off counts as no access) → `hw_bus::i2c/spi`. Errno: `NoSuchBus/KernelOwned/Disabled → ENODEV(19)`, `NakAddr → ENODEV`, `NakData → EIO(5)`, `Timeout → ETIMEDOUT(110)`, `Busy → EBUSY(16)`, capability/tier denial → `EPERM(1)`, `BadArg → EINVAL(22)`.
- C: `_machine` with `i2c_open, i2c_scan, i2c_xfer, spi_open, spi_xfer`; raise `OSError(-rc)`; accept any buffer-protocol object (`mp_get_buffer_raise`, `MP_BUFFER_RW` for read targets).
- `machine.py`: classes `I2C(id, freq=400000)` and `SPI(id, baudrate=1000000, polarity=0, phase=0, bits=8, firstbit=SPI.MSB, cs=0)` with exactly the methods in the spec; `id` int → `"i2c%d"`/`"spi%d"`; `readfrom_mem*` / `writeto_mem` build the 1- or 2-byte big-endian memaddr; `addrsize` not 8/16 → `ValueError`; `writeto` returns `len(buf)` on success.

- [ ] **Step 1: Failing test** `capability_hwbus_bit`: `Capability::HwBus as u8 == 9` and `CapabilitySet::all()` contains it.
- [ ] **Step 2: Run** → FAIL. **Step 3: Implement** everything above. **Step 4: Run** → PASS.
- [ ] **Step 5: Verify** `make build-with-micropython` succeeds; record the image size before/after the struct/memoryview flip in the commit message; `make test-python` and `make test-gui-python` pass. If either regresses, stop and report (don't revert the flip).
- [ ] **Step 6: Commit** `feat(machine): machine.I2C/SPI over HwBus capability; enable struct and memoryview`.

---

### Task 8: QEMU scenario, docs, risk entry, board checklist

**Files:**
- Create: `tools/qemu_harness/scenarios/hw_bus.py` (model on `open_builtin.py`), `docs/python_api/machine.md`
- Modify: `Makefile` (`test-hw-bus:` target modelled on `test-open-builtin` at :4139, `##` help comment; add to `test-qemu-ci`), `HANDBOOK.md` (short section linking to the API page; mind the RAG budget), `README.md` CLI reference, `AGENTS.md` drivers/testing paragraphs, `docs/python_api/README.md` index, risk register under `docs/compliance/` (new hazard "external header device misbehaves / app writes wrong device", control = kernel-bus closure + operator enable + tier gate); regenerate with `python3 tools/compliance/ucf_export.py --emit` if a control is added, then `--check`.

- [ ] **Step 1: Scenario** asserts, on a default QEMU build: `bus list` prints `no buses on this board`; `i2c scan 1` prints `no such bus` and the prompt returns; Python `import machine; machine.I2C(1)` raises `OSError` with errno 19; `import struct; struct.unpack('<h', b'\x01\x02') == (513,)`; `memoryview(bytearray(4))[1:3]` has length 2.
- [ ] **Step 2: Run** `make test-hw-bus` → PASS.
- [ ] **Step 3: Docs and risk entry**; `python3 tools/compliance/ucf_export.py --check` passes.
- [ ] **Step 4: Full gates:** `cargo fmt --check`; `cargo test --locked --target host-tuple --tests`; the AGENTS.md clippy command (no new correctness errors; `tools/ci/lint_ratchet.py` passes); `cargo check --target aarch64-unknown-none --no-default-features`; `--features board-orangepi-5b`.
- [ ] **Step 5: Commit** `test(hw-bus): QEMU scenario; docs and risk register entry`.
- [ ] **Step 6: Board checklist for the operator** (not run by the agent; put it in the final hand-off message): after flashing a 5B image —
  1. `npu rail` still reads a voltage (I2C2 after the clock fix); RTC time reads; audio plays (I2C6).
  2. `bus list` shows the table; `bus enable spi4` while `i2c3` is on is refused.
  3. `bus enable i2c1`, `i2c scan i2c1` finds a wired device; `i2c read` returns plausible data; reboot → still enabled, audit shows the `hw_bus/boot` row.
  4. SPI4 with MOSI→MISO jumper: `spi xfer spi4 0 a55a` returns `a5 5a`.
  5. In Python at autonomy Staged from an agent session: read works, `writeto` raises `OSError(EPERM)`.
