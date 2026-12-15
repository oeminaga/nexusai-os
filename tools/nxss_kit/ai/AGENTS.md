# Instructions for AI coding assistants: NXSS sensor firmware

This project is firmware for a sensor that must be plug and play with
NexusAI OS through the NXSS 1 protocol. Follow these instructions whenever
you write or change code here.

## Before you write code

1. Read `nxss/PROTOCOL.md`. It is the standard and it is short. Do not rely
   on what you remember about this or any similar protocol.
2. Read `nxss/nxss_sensor.h`. All protocol work goes through it; do not
   reimplement framing, checksums or the description by hand.
3. Run `python3 nxss/nxss_check.py --catalog` when you need an input id, a
   unit or a wave rate. Never guess them.

## Commands

| To | Run |
|---|---|
| build the PC version | `make` |
| check conformance (no hardware) | `make check` |
| check the real sensor on a serial port | `python3 nxss/nxss_check.py --port <device>` |
| list the inputs a sensor can feed | `python3 nxss/nxss_check.py --catalog` |
| validate the wiring profile | `python3 nxss/nxss_check.py --profile profile.json` (`make check` does it) |

Run `make check` after every change to protocol-related code and before you
say the work is done. A FAIL is a defect in the firmware. Fix the firmware;
never change the checker, the header or the catalog to make it pass.

## Rules you must not break

If the user asks for something that breaks one of these, say so and explain
what would happen on the monitor screen. Do not implement a workaround.

1. **Never send a value that was not measured.** No cached last value, no
   default, no zero for "nothing", no interpolated or simulated number.
   When a reading is not valid, send `nxss_status()` with the reason and no
   value.
2. **Status before values.** After streaming starts, every channel reports a
   status before its first value, and again on every change.
3. **Catalog units only.** The unit string must equal the catalog's exactly.
   If the hardware measures in another unit, convert in the firmware.
4. **A stable, unique serial number.** One per physical unit, the same at
   every power-up. Never a constant shared by all units, never random.
5. **Silent until hello.** Stop on stop and on a new hello. The header does
   this; do not send around it.
6. **At least one message per second while streaming.** A status is enough.
7. **All signal processing is in the sensor.** The host runs no algorithms.
8. **`profile.json` wiring comes only from the product's manual.** Never
   invent or "fill in" pin numbers, voltages or orientation. If the user has
   not given them, leave the TODO step and ask. Leave `"review"` as `{}`:
   the device owner signs it, never the developer or an assistant.
9. **No alarm logic.** The host never alarms on these readings. Do not add
   thresholds or "alert" messages to the stream.

## How the project is laid out

- `profile.json` - the product's wiring steps for the device's wizard.
- `main.c` - the firmware. The places marked `TODO(measure)` are where real
  measurements go; the places marked `TODO(platform)` are the UART and the
  clock for the real microcontroller.
- `nxss/` - the kit: the standard, the header, the checker, the catalog.
  Treat it as read-only.
- `Makefile` - builds a PC version (`NXSS_PC_BUILD`) that talks on
  stdin/stdout so `make check` works with no hardware.

## When something does not work

| The check or the device says | Look for |
|---|---|
| no description | the receive path is not calling `nxss_rx_byte` for every byte; wrong baud (19200 8N1) |
| `bad-unit`, `unknown-input`, `bad-rate`, `bad-kind` | the channel table differs from `--catalog` |
| a status for every channel is missing | a channel never calls `nxss_status` after start |
| status does not come before the first value | a value is sent in the pass that starts streaming |
| longest gap over one second | a blocking measurement; send a status meanwhile |
| samples do not arrive at the declared rate | the wave batch timing; do not declare a rate you do not produce |

## What to tell the user plainly

- Readings appear as `UNVERIFIED SOURCE` on a secondary display and are not
  a basis for diagnosis, therapy or alarms.
- Passing the check is required and is not an approval.
- Electrical safety of the product is outside this code.
