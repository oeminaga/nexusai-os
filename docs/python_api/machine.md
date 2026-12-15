# `machine` — I2C and SPI on the Orange Pi 5B header buses

- **Source:** `micropython_port/machine.py`
- **Import:** `import machine` or `from machine import I2C, SPI`
- **Native FFI:** `_machine` (`src/kernel/hw_bus_ffi.rs`)
- **Category:** Hardware
- **Design:** `docs/superpowers/specs/2026-11-04-i2c-spi-app-access-design.md`

## Overview

A stock-MicroPython-shaped subset of `machine.I2C` and `machine.SPI` over the
header buses of the Orange Pi 5B. Only `I2C` and `SPI` exist in `machine`
(no `Pin`, `freq`, `reset`), so code that needs more fails at import instead
of pretending. `struct` and `memoryview` are enabled in the port, so stock
sensor drivers port with little change.

Off the 5B (QEMU, the other boards) the bus table is empty: `import machine`
works, and `machine.I2C(1)` raises `OSError(ENODEV)`.

## Getting a bus live

Header buses are **off on a fresh install**. An operator enables each one at
the console, and the state persists in `/etc/agentic/hw_bus.conf` and is
re-applied at boot.

| Bus | Owner | Pins (mainline DTS pinctrl) | Note |
|---|---|---|---|
| i2c0, i2c2, i2c6, spi2 | kernel | n/a | PMIC, NPU rail, codec/RTC. **Closed to apps and to every console verb**, including scan and read |
| i2c1 | header | GPIO0_D4/D5 (i2c1m2) | |
| i2c3 | header | GPIO1_C1/C0 (i2c3m0) | shares pins with spi4 |
| i2c5 | header | GPIO1_B6/B7 (i2c5m3) | |
| spi4 | header | GPIO1_C2/C1/C0, CS0 C3, CS1 C4 (spi4m0) | shares pins with i2c3; **cs=0 (GPIO1_C3) has no vendor overlay: board-verify** |
| spi0 | header | GPIO1_B1-B3 (spi0m2) | |

**The mapping from these GPIO names to physical header pin numbers is
UNCONFIRMED (board-verify).** Check it against the board silkscreen or the
Orange Pi 5B manual before wiring anything.

Enabling a bus whose pins conflict with an enabled bus (i2c3 and spi4) is
refused.

### Console verbs

```
bus list
bus enable <bus> [freq=<hz>]      bus disable <bus>
i2c scan <bus>
i2c read  <bus> <addr> <n> [reg=<r>] [addrsize=8|16]
i2c write <bus> <addr> <hex-bytes> [reg=<r>] [addrsize=8|16]
spi xfer  <bus> <cs> <hex-bytes> [rx=<n>] [mode=0-3] [hz=<n>]
```

Defaults: 100000 Hz (I2C), 1000000 Hz (SPI). Unknown `key=` options are
rejected. Kernel buses are refused for every verb. Off the 5B the verbs say
`no buses on this board`. `bus enable|disable` from the local serial console
is trusted (audited as principal 0); a remote (sshd) session needs the RBAC
`ModifyConfig` permission on a pinned user.

## Classes

### `I2C(id, freq=400000)`

`id` is the bus number (`I2C(1)` is `i2c1`) or its name. `freq` 1..1000000 Hz.

| Method | Notes |
|---|---|
| `scan()` | list of 7-bit addresses that ACK |
| `readfrom(addr, nbytes)` / `readfrom_into(addr, buf)` | |
| `writeto(addr, buf)` | returns `len(buf)` |
| `readfrom_mem(addr, memaddr, nbytes, addrsize=8)` | repeated start |
| `readfrom_mem_into(addr, memaddr, buf, addrsize=8)` | `buf` may be a `memoryview` |
| `writeto_mem(addr, memaddr, buf, addrsize=8)` | |

`addrsize` is 8 or 16. `stop=False` is not supported (`ValueError`).

### `SPI(id, baudrate=1000000, polarity=0, phase=0, bits=8, firstbit=SPI.MSB, cs=0)`

Full duplex. `baudrate` 1..100000000. `bits` and `firstbit` are accepted only
at their defaults (8, MSB).

`cs=0|1` is a **NexusAI extension**: the controller's native chip-select line,
asserted for the length of one call (stock MicroPython drives CS with a
`Pin`).

| Method | Notes |
|---|---|
| `read(nbytes, write=0x00)` | |
| `readinto(buf, write=0x00)` | |
| `write(buf)` | |
| `write_readinto(wbuf, rbuf)` | equal lengths |
| `deinit()` | later calls on the object fail with `OSError(EINVAL)` |

Transfers are capped at 4096 bytes (`ValueError`).

## Settings and errors

Bus objects hold no lock between calls. Every call re-checks that the bus is
still enabled, so `bus disable` takes effect on the next call, and each call
carries that object's own freq / baudrate / mode / cs, so two objects on one
bus never borrow each other's settings.

`OSError` errno values: `ENODEV` (19) no such bus, bus not enabled,
kernel-owned bus, or no ACK on the address; `EIO` (5) a data byte not ACKed;
`ETIMEDOUT` (110); `EBUSY` (16); `EPERM` (1) the script may not use a bus;
`EINVAL` for a stale object. `ValueError` for bad arguments.

## Permissions, tiers and audit

- The sandbox capability `HwBus` (9) is granted to the default script set.
- Scripts the operator runs directly are not autonomy-gated. Agent-origin
  scripts are: opening a bus and reading need autonomy **Staged**; any write
  or SPI transfer needs **Full**; **Off** denies. An I2C write+read counts as
  a read only when its write phase is 0 or 1 byte.
- Console delegation tiers: `bus list` Advisory; `i2c scan|read` Staged;
  `bus enable|disable`, `i2c write`, `spi xfer` Full.
- Audit: `HW_BUS_ACCESS` (34) once per object open, not per transaction;
  `ConfigChange` rows `hw_bus` (enable/disable), `hw_bus/boot` (boot
  re-apply) and `hw_bus/write` (writes).

**Known limit.** MicroPython globals persist across executions, so agent code
planted by monkeypatching shared module state can later run inside an
operator script with operator origin, and then skip the tier checks. See
risk R-036 / control HWB-001.

## Board checklist (operator-run, not yet done)

1. `npu rail` still reads a voltage (I2C2 after the clock fix), RTC time
   reads, audio plays (I2C6).
2. `bus list` shows the table; `bus enable spi4` while `i2c3` is on is refused.
3. `bus enable i2c1`, `i2c scan i2c1` finds a wired device, `i2c read`
   returns plausible data; reboot: still enabled, audit shows `hw_bus/boot`.
4. SPI4 with a MOSI-MISO jumper: `spi xfer spi4 0 a55a` returns `a5 5a`.
5. SPI4 `cs=0` (GPIO1_C3) works.
6. At autonomy Staged from an agent session: reads work, `writeto` raises
   `OSError(EPERM)`.
7. Header pin numbers confirmed against the board silkscreen or manual.

## Example

```python
from machine import I2C
import struct
i2c = I2C(1, freq=100000)        # after: bus enable i2c1
raw = i2c.readfrom_mem(0x48, 0x00, 2)
print(struct.unpack('>h', raw)[0] >> 4)
```
