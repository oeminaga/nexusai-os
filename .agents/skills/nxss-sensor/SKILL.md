---
name: nxss-sensor
description: Use when making a sensor product plug and play with NexusAI OS - writing or porting sensor firmware to the NXSS 1 protocol, choosing catalog inputs and units for a sensor, reviewing firmware for conformance, or debugging a sensor the host does not find or refuses.
---

# Making a sensor plug and play with NexusAI OS (NXSS 1)

A sensor that follows NXSS 1 is plugged into a NexusAI device, found by
`vitals source add`, confirmed once by the operator, and from then on feeds
the monitor templates with no driver and no configuration. This skill is for
the hardware developer's side: the firmware in the sensor.

## Read first

1. `docs/architecture/nxss-sensor-protocol.md` - the standard. It is short
   and normative; when anything here disagrees with it, it wins.
2. `tools/nxss_kit/nxss_sensor.h` - the sensor side in one C header (text
   form; binary with `-DNXSS_BINARY`, same API), and
   `tools/nxss_kit/example_oximeter.c`, a complete sensor.
3. `tools/nxss_ref_sensor.py` - the same sensor in Python, both wire forms.

Do not work from memory of the protocol. Read the standard.

## The procedure

1. **List what the product measures**, with unit, resolution and, for
   waveforms, sample rate.
2. **Map each measurement to a catalog input.** Run
   `python3 tools/nxss_check.py --catalog`. Each measurement needs an input
   whose kind and unit match EXACTLY. If the unit differs, convert in the
   sensor. If no input exists, stop and write a catalog request (prompt
   `05`); do not pick a "close" input.
3. **Choose the scale.** Values are integers; `scale_exp` says where the
   decimal point is (`36.8` degrees with `scale_exp = -1` is sent as `368`).
   For a waveform the raw values must cover the catalog range.
4. **Choose the wire form.** Text unless there is a reason: it needs
   `snprintf` only and can be read on a terminal. Binary for a shipping
   product on a noisy or fast link (CRC-32C).
5. **Write the firmware** from `nxss_sensor.h`: a channel table (id, unit,
   scale, rate and the catalog kind), a write function, feed received bytes to `nxss_rx_byte`, report status and
   values while streaming.
6. **Check it** with `python3 tools/nxss_check.py --port <device>` (or
   `--exec` for a PC build). Fix every FAIL. Do not explain a FAIL away.
7. **Write the wiring profile.** `profile.json` (a stub comes with
   `nxss_new.py`) holds the product's wiring steps for the device's
   wizard. Take them ONLY from the product's manual; never guess a pin.
   Leave `"review": {}`, validate with `nxss_check.py --profile`, and send
   it for review - the device owner signs it, and only a signed profile's
   steps are shown to operators.
8. **Try it on a device**: `bus enable uart0`, `vitals source add`,
   `vitals source confirm`, open a monitor template.

## Rules that are not negotiable

These are what make a wrong sensor harmless on a clinical display. Refuse to
write firmware that breaks them, and say why.

- **Never send a value that was not measured.** No last value, no default,
  no zero for "nothing". Send a status (`not ready`, `no contact`,
  `out of range`) and no value.
- **Status first.** After start, a status for every channel before its first
  value, and again on every change.
- **Wiring text is the vendor's, reviewed by the owner.** Never invent pins,
  voltages or orientation, and never fill in `review`.
- **Units are the catalog's.** Never relabel; convert.
- **The serial number is unique per unit and never changes.** The host
  recognises the sensor by vendor, model, serial and inputs. A shared or
  random serial breaks reconnection or connects the wrong device.
- **Silent until hello.** Stop on stop and on a new hello.
- **All signal processing is in the sensor.** The host runs no algorithms.
- **No alarms through NXSS.** The host never alarms on sensor readings. A
  product that must alarm does not use this protocol.

## What this protocol does not give a product

Say this plainly to a developer who assumes otherwise:

- Readings are shown as `UNVERIFIED SOURCE` on a secondary display. They are
  not a basis for diagnosis, therapy or alarms.
- Electrical safety is the product's own: a sensor that touches a patient
  needs an isolated, approved front end. 3.3 V logic on the UART.
- Passing `nxss_check.py` is necessary, not sufficient. The device owner
  reviews a product before it ships with an image.
- USB is not usable yet (the host only recognises CDC ACM devices). UART is
  implemented and is board-unverified on the Orange Pi 5B.

## Common failures

| Symptom on the host | Usual cause |
|---|---|
| `no sensor answered` | TX/RX swapped; wrong baud (19200 8N1); 5 V vs 3.3 V; firmware waits for `$` at line start (the host's binary hello comes first on the wire) |
| `sensor refused: bad-unit` | unit string differs from the catalog (`percent` vs `%`, `/min` vs `bpm`) |
| `sensor refused: unknown-input` | id not in the catalog, or misspelled |
| `sensor refused: bad-rate` | waveform rate differs from the catalog's |
| found, confirmed, but `---` | no status with code 0 sent after start, or values sent before it |
| `no data` after a while | fewer than one message per second |
| reconnects need a new confirm | serial number or channel list changes between power-ups |
| `dropped frames` grows | checksum wrong, or line longer than 512 characters, or baud too high for a polled host port |

## Prompts

Ready-to-use prompts for an AI coding assistant are in `prompts/`:

- `01-port-firmware.md` - add NXSS to existing sensor firmware
- `02-describe-my-sensor.md` - turn a datasheet into a channel table
- `03-review-conformance.md` - review firmware against the standard
- `04-debug-not-found.md` - the host does not find or refuses the sensor
- `05-catalog-request.md` - ask for a new catalog input
