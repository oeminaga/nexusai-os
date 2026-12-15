# I²C and SPI access for apps and operators — design

Date: 2026-11-04. Status: draft for operator review.
Scope: project 1 of 2. Bluetooth (16550 HCI transport, firmware patch load,
host stack) is project 2 and gets its own design.

## Intent

The kernel already drives I²C and SPI, but only for its own chips (PMIC, NPU
rail, audio codec, RTC). Nobody can talk to a sensor, display or flash chip
wired to the board's pin header. This project lets two audiences do that:

- **Apps** (MicroPython scripts) through a `machine.I2C` / `machine.SPI` API
  that looks like stock MicroPython, so existing driver code for common
  sensors ports with little change.
- **Operators** at the console through `i2c` and `spi` verbs, for bring-up and
  diagnosis without writing a script.

The deployment posture is medical/HIPAA, so "usable" must not mean "any script
can reprogram the PMIC".

## Goals

1. Apps can use the header I²C and SPI buses with the stock MicroPython method
   names and semantics (subset listed below).
2. Operators can scan, read and write those buses from the console.
3. Kernel-owned chips (PMIC on I2C0 and SPI2, NPU rail on I2C2 0x42, codec and
   RTC on I2C6) can never be written by an app, and never be written by the
   console verbs.
4. Concurrent access is safe: an app transaction cannot interleave with a
   kernel transaction on the same controller.
5. Every failure is reported (NAK, timeout, bus busy, denied). Nothing fails
   silently.
6. Enabling a bus, and app use of a bus, show up in the audit chain.

## Non-goals

- Bluetooth (project 2).
- A `machine.Pin` / GPIO API. The GPIO driver exists, but a pin API is a
  separate follow-on. Because of that, SPI chip-select is the controller's
  native CS0/CS1 only, not an arbitrary GPIO.
- Interrupts, DMA, I²C target (slave) mode, 10-bit addressing, SoftI2C/SoftSPI,
  9/16-bit SPI frames, LSB-first.
- Boards other than the Orange Pi 5B. The bus table is per board (see
  *Board profile*), so other boards are a data addition later. *(Design
  call.)* The 5B table is compiled in only under `board-orangepi-5b`. Every
  other build, QEMU and the other RK3588 boards included, gets an empty table:
  the API and verbs exist, `bus list` says "no buses on this board", and every
  open/verb fails with "no such bus".

## Anti-goals (would be a failure even if it works)

- Any path from an app or console verb that can write a kernel-owned chip.
  A bad PMIC or NPU-rail write can over-volt or brick the board.
- A header bus that is live by default. Its pins may be wired to something
  else, so the operator turns each one on deliberately.
- Per-transaction audit rows. A sensor polled at 100 Hz would flood the chain.
- A second, parallel I²C/SPI driver. Extend `i2c_rk3588.rs` and
  `spi_rk3588.rs`.

## Current state (from the 2026-11-04 recon)

- `src/drivers/i2c_rk3588.rs`: 7-bit master; only `write_reg`/`read_reg` with
  a 1-byte register; max 30/32 bytes (no FIFO refill); fixed 400 kHz;
  spin-count timeouts; `CON_MODE_RX_ONLY` defined but unused; no zero-length
  write, so no address probe or scan.
- `src/drivers/spi_rk3588.rs`: any controller base; modes 0–3; full-duplex,
  `write_then_read`; 8-bit MSB-first; native CS0/CS1; **returns no error**
  (on a dead link `rx` keeps its pre-filled bytes).
- `src/drivers/spi_flash.rs` is unused and targets the wrong controller
  (DW_apb_ssi). It is out of scope; leave it.
- No locking: `I2cBus` and `SpiMaster` are `Copy` handles built per call.
- `cru_rk3588::enable_i2c(bus)` likely ungates the **wrong bits for buses
  1–5** (it uses CLKGATE_CON10 bits 0–4; mainline `clk-rk3588.c` has PCLK at
  CON10 bits 8–12 and CLK at CON11 bits 0–4, with matching soft resets).
  Bus 2 probably works only because firmware leaves it on. Buses 6–8 get no
  soft-reset deassert.
- Pinmux is hand-written per pin group. There is no generic iomux helper and
  no generic `enable_spi(n)` (only SPI0 and the RK806 SPI2 bring-up).
- No `machine` module. The port has `bytearray` but no `memoryview`/`struct`.
- The sandbox has no hardware capability. AuditAction's next free value is 33.

## Design

### Bus policy (one pure leaf module, host-tested)

Name: `src/kernel/hw_bus_policy.rs` (builder may rename). It holds the
per-board table and answers "may caller X do operation Y on bus Z / address
A". Each bus entry has:

- kind (I²C or SPI), controller index, pinmux group, and for SPI the CS lines;
- owner: `Kernel` (never app-usable, console read-only) or `Header`;
- conflicts with other buses that share pins.

*(Design call.)* Kernel buses are closed to the new paths entirely: apps
can't open them and the `i2c`/`spi` verbs refuse them, reads and scans
included. A scan sends a quick-write to every address, and some PMIC and
regulator registers clear on read, so even "read-only" access isn't safe.
The existing purpose-built verbs (`npu rail`, RTC, audio) stay the diagnostic
tools for those chips. `bus list` still shows kernel buses, marked
`kernel`, so the operator can see why they're unavailable.

### Board profile: Orange Pi 5B

| Bus | Owner | Pins (per mainline DTS pinctrl) | Note |
|---|---|---|---|
| I2C0 | Kernel | — | RK806/vdd_cpu regulators |
| I2C2 | Kernel | GPIO0_B7/C0 | NPU rail RK8602 @0x42 |
| I2C6 | Kernel | — | ES8388 codec, HYM8563 RTC |
| SPI2 | Kernel | — | RK806 PMIC |
| I2C1 | Header | i2c1m2: GPIO0_D4/D5, func 9 | |
| I2C3 | Header | i2c3m0: GPIO1_C1/C0, func 9 | shares pins with SPI4 |
| I2C5 | Header | i2c5m3: GPIO1_B6/B7, func 9 | |
| SPI4 | Header | spi4m0: GPIO1_C2/C1/C0, CS0 C3, CS1 C4, func 8 | shares pins with I2C3 |
| SPI0 | Header | spi0m2: GPIO1_B1–B3, func 8 | |

**Builder must confirm** the pin-to-physical-header mapping against the
Orange Pi 5B user manual before shipping the table. The repo doesn't
document it, and one in-tree comment ("I2C2 exposed on 40-pin header")
is wrong for the 5B. If a group isn't actually on the header, drop it from the
table.

### Enabling a header bus (operator, persisted)

- All header buses are **off on a fresh install**. Nothing is live until an
  operator (or a Full-autonomy agent, see *Agent access*) enables it.
- `bus list` shows every bus, owner, state, pins and conflicts.
- `bus enable <name> [freq=<hz>]` / `bus disable <name>` set the state. Enable
  refuses if a conflicting bus is on.
- State persists in a kernel-written file under `/etc/agentic/` (same pattern
  as `fs_acl.conf`). Each change is an audited `ConfigChange` row.
- **Operator decision:** enabled buses are re-applied at boot, so an installed
  sensor keeps working across reboots. Each re-apply writes an audit row
  (`ConfigChange`, outcome Success, resource names the bus and "boot").
  If a re-apply fails (conflict, clock/pinmux error), the bus stays off and the
  failure is audited and shown as a boot status note.
- *(Design call.)* `bus enable`/`bus disable` require
  `rbac::Permission::ModifyConfig` for the session user, the same check
  `security_config.rs` uses for configuration changes. Denials are audited
  `Denied`. The `i2c`/`spi` transfer verbs follow the existing console
  convention (no per-verb RBAC; the console is an authenticated root session).
- Enabling sets pinmux, ungates clocks and deasserts resets. Disabling returns
  the pins to GPIO input.

### Locking

- Each controller gets one lock in the driver layer. Every user takes it for a
  whole transaction: kernel callers (RTC, codec, NPU boost, PMIC) and the new
  paths alike. A spin mutex is fine; transactions are short. The lock must not
  be held across a scheduler yield.
- An app that holds a bus object doesn't hold the lock. Only an in-flight
  transaction does.

### Driver work

I²C (`i2c_rk3588.rs`):
- raw write of N bytes, including **zero bytes** (address probe for `scan`);
- raw read with no register phase (`CON_MODE_RX_ONLY`);
- write-then-read with repeated start, and 8- or 16-bit memory addresses
  (MRXRADDR supports up to 3 bytes);
- FIFO refill so a transfer isn't capped at 32 bytes;
- a frequency parameter (100 kHz and 400 kHz at minimum) instead of a
  fixed divider;
- time-based timeouts from the generic timer instead of spin counts; keep
  the `recover()` path on timeout.

SPI (`spi_rk3588.rs`):
- return a `Result`: a timeout or a busy flag that never clears is an error;
- keep `transfer_cfg` and the RK806 path unchanged in behaviour.

Clocks and pinmux (`cru_rk3588.rs`):
- fix `enable_i2c` for buses 1–5 against mainline `clk-rk3588.c` /
  `rst-rk3588.c` and add the missing soft-reset deassert for 6–8. Re-check
  that the I2C2 NPU-rail path still works after the fix;
- add a generic `set_iomux(bank, pin, func)` that encodes the bank-0 PMU/BUS
  split already described in the comments there, and use it for the new
  groups. Existing hand-written helpers can stay;
- add `enable_spi(n)` for SPI0 and SPI4: CLKSEL source, PCLK/CLK gate, reset.
  SPI4's bits are inferred (CON14 bit 10 / bit 15) and must be checked
  against mainline before use.
- add the SPI4 base `0xFECB_0000` (and SPI0 if missing) to `kernel/memory.rs`.

### App API: `machine.I2C`, `machine.SPI`

A native `_machine` C module in `micropython_port/nexusai_mp.c` (same pattern
as `_gui.draw_barcode`), Rust FFI in a new `src/kernel/hw_bus_ffi.rs`, and a
`micropython_port/machine.py` shim embedded via `gen_headers.py` and the
virtual-module table.

The supported subset uses stock MicroPython semantics:

```python
from machine import I2C, SPI
i2c = I2C(1, freq=400_000)          # id is the bus name's number, e.g. I2C1
i2c.scan()                          # -> list of 7-bit addresses that ACK
i2c.readfrom(addr, n)               # -> bytes
i2c.readfrom_into(addr, buf)
i2c.writeto(addr, buf)              # -> number of ACKed bytes
i2c.readfrom_mem(addr, memaddr, n, addrsize=8)
i2c.readfrom_mem_into(addr, memaddr, buf, addrsize=8)
i2c.writeto_mem(addr, memaddr, buf, addrsize=8)

spi = SPI(4, baudrate=1_000_000, polarity=0, phase=0, cs=0)
spi.read(n, write=0x00)
spi.readinto(buf, write=0x00)
spi.write(buf)
spi.write_readinto(wbuf, rbuf)
spi.deinit()
```

- `cs=` is a NexusAI extension (stock MicroPython uses a `Pin`). It picks the
  native CS line, asserted for the length of one call.
- Errors raise `OSError` with stock errno values: `ENODEV` (no such bus, bus
  disabled, or kernel-owned), `EIO`/`ENODEV` on NAK as stock does,
  `ETIMEDOUT`, `EBUSY`, `EPERM` (capability denied). `ValueError` for bad
  arguments (bits ≠ 8, firstbit ≠ MSB, buffer too large).
- `bits` and `firstbit` are accepted only with their default value.
- `machine.I2C`/`machine.SPI` are the only names in `machine` for now. Other
  stock names (`Pin`, `freq`, `reset`) are not provided, so `import machine`
  doesn't pretend to offer them.

### `struct` and `memoryview`

**Operator decision:** in scope. Set `MICROPY_PY_STRUCT 1` and
`MICROPY_PY_BUILTINS_MEMORYVIEW 1` in `micropython_port/mpconfigport.h` so
stock sensor drivers port with little change. `readfrom_into`,
`readfrom_mem_into`, `readinto` and `write_readinto` accept a `memoryview`
slice as well as a `bytearray`. Report the image-size change, and run
`make test-python` and `make test-gui-python` to check nothing regressed
(names, GC). If something regresses, stop and report it rather than dropping
the change.

### Permissions and audit

- New sandbox capability `HwBus = 9`. Update the `< 32` guard, `all()`, and
  the capability docs. Each FFI entry calls `check_or_audit(HwBus, "ffi_hw_bus")`.
- Grant `HwBus` to the default console-script set
  (`register_default_script`), with a rationale comment like the existing
  FsWrite one: the capability says "may use a hardware bus at all", the
  operator's `bus enable` decides which, and the autonomy tier decides what an
  agent may do (see *Agent access*). If agent scripts run under a different
  capability set, grant it there too, with the tier checks still applied.
- New `AuditAction::HwBusAccess = 33` (enum, name match, and the u8 map in
  `python.rs`). It is written once when an app opens a bus object (who, which
  bus, freq), **not** per transaction. Denials go through the existing
  `CapabilityDeny` / `Denied` outcomes.
- Console `i2c`/`spi` lines are already audited by `audit_console_command`.
  Writes additionally emit a `ConfigChange` row with the bus and address, so a
  write to an external device is traceable.

### Console verbs

```
bus list
bus enable <bus> [freq=<hz>]      bus disable <bus>
i2c scan <bus>
i2c read  <bus> <addr> <n> [reg=<r>] [addrsize=8|16]
i2c write <bus> <addr> <hex-bytes> [reg=<r>] [addrsize=8|16]
spi xfer  <bus> <cs> <hex-bytes> [rx=<n>] [mode=0-3] [hz=<n>]
```

Kernel buses: every verb is refused (see *Bus policy*).

### Agent access

**Operator decision:** the agent control plane gets full access, gated by
autonomy tier. Add the verbs to `console_delegation_required_tier()` in
`cli.rs`:

| Verb | Required tier |
|---|---|
| `bus list` | Advisory |
| `i2c scan`, `i2c read` | Staged |
| `bus enable`, `bus disable`, `i2c write`, `spi xfer` | Full |

Agent-synthesized scripts follow the same split through `machine`. Opening a
bus and reading need Staged; any I²C write or SPI transfer needs Full, checked
in the FFI the way `ffi_llm_autonomy_allows` gates other actions. (SPI is
always full-duplex, so every SPI transfer counts as a write.) The default
autonomy mode is Staged, so out of the box an agent can read sensors on
enabled buses but can't write or enable one. Scripts the operator runs
directly are not autonomy-gated. Kernel buses stay closed at every tier. Add a
host test for the tier table. Output is hex dumps; errors print the reason (NAK at byte k,
timeout, disabled, protected). Add the verbs to help and the README CLI
reference.

## Tests

- Host tests (extend an existing `[[test]]` crate, e.g.
  `tests/kernel_unit_tests.rs`, and mount the real modules):
  - bus policy: owner and conflict rules, kernel buses refused for every
    operation, empty table on non-5B builds;
  - the delegation tier for each new verb;
  - iomux offset/value computation for banks 0–4;
  - I²C transaction splitting across the 32-byte FIFO, and the clock divider
    for 100/400 kHz;
  - SPI error path (timeout → `Err`).
- QEMU (empty table): a small scenario showing `import machine` works,
  `I2C(1)` raises `OSError(ENODEV)`, `bus list` prints "no buses on this
  board", `i2c scan 1` fails cleanly, and `struct.unpack` plus a
  `memoryview` slice work. Per the lean-testing preference, one focused scenario, not a
  matrix.
- Board (Orange Pi 5B), operator-run: after the `enable_i2c` clock fix, the
  `npu rail` read still works (regression check for I2C2), the RTC still
  reads, and audio still plays. Then `i2c scan` and a read on one header
  I²C device, and an SPI loopback (MOSI wired to MISO) on SPI4 or a real SPI
  device.

## Documentation

- `docs/python_api/machine.md`, one page in the existing per-module style,
  including the `cs=` extension and the supported subset.
- `HANDBOOK.md`: bus enable/disable, console verbs, safety rules. It is at the
  RAG budget limit, so keep this short and link to the API page.
- `README.md` CLI reference, and the AGENTS.md drivers paragraph.
- A risk-register entry (ISO 14971) for "external device on header bus
  misbehaves / app writes wrong device", with the kernel-bus protection as the
  control. Regenerate the UCF exports if a control is added.

## Left to the builder

- Module and file names, the internal shape of the policy table, and where
  the lock type lives.
- Exact errno mapping for NAK (follow what stock MicroPython's `machine_i2c`
  does).
- Whether `bus enable` applies immediately or needs a reboot for buses that
  were in use. Immediate is preferred.
- Spin mutex vs IRQ-safe lock, based on whether any I²C user runs in IRQ
  context today.
