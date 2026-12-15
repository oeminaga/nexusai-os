# NXSS 1 — the NexusAI sensor plug-and-play protocol

Version 1, 2026-11-30. License: MIT (as the sensor developer kit); the
standard may be implemented by anyone without permission. Status: implemented on the host and tested against a
reference sensor in QEMU (`make test-sensor-uart`); not yet run on a board.

This is the standard a sensor follows to be plugged into a NexusAI OS device
and feed its monitor templates with no driver and no configuration on the
device. It is the normative text; `docs/development/sensor-developer-framework.md`
is the guide with examples.

The words MUST, MUST NOT, SHOULD and MAY are requirements on a conforming
sensor or host.

## 1. Model

- The **host** is the NexusAI device. The **sensor** is the product being
  plugged in. One sensor per port.
- The host owns a **signal catalog**: the list of inputs a monitor template
  can show (`spo2`, `pleth`, `nibp`, ...), each with a kind, a unit and, for
  waveforms, a sample rate and a range.
- A sensor **describes itself**: who it is and which catalog inputs it
  measures. The host accepts the description only if every input matches
  the catalog. The host never learns a product; it only checks a
  description.
- An accepted sensor is shown to the operator, who confirms it once. After
  that the same sensor reconnects by itself whenever it is plugged in.

## 2. What "plug and play" means here

1. The operator plugs the sensor in. No port name, no protocol choice, no
   baud negotiation.
2. The host says hello on every enabled sensor port, in both wire forms:
   at once when the operator runs `vitals source add`, or by itself every
   two seconds while no sensor is connected if the operator turned the
   watch on (`vitals source watch on`; off by default, the choice is saved).
3. The sensor answers with its description; the host detects the wire form
   from the answer.
4. The host announces what was found and what it will feed.
5. The operator confirms. The binding is saved.
6. From then on: unplug, replug, host reboot — the sensor reconnects with
   no operator action, as long as it is the same sensor (section 8).

The one operator action in step 5 is deliberate and is not removable: a
device that appears on a wire is not trusted to put numbers on a clinical
display until a person has seen what it claims to be.

## 3. Transports

| Transport | Physical | Status |
|---|---|---|
| UART | 3.3 V logic, 8 data bits, no parity, 1 stop bit, no flow control | host built; board unverified |
| USB | CDC ACM (a virtual serial port), any speed setting | host recognises the device; data path not built |

UART speed: the host port runs at 19200 baud unless the operator enabled it
at another rate (9600, 19200, 38400, 57600, 115200). A sensor MUST support
19200 baud and SHOULD ship configured for it. There is no in-band speed
change.

Everything from section 4 on is independent of the transport: a byte stream
in each direction.

## 4. Wire forms

A sensor implements ONE of the two forms. The host implements both and
detects which one the sensor uses.

### 4.1 Binary

```
0x4E 0x58 | type u8 | seq u8 | len u16 LE | payload[len] | crc u32 LE
```

- `crc` is CRC-32C (Castagnoli, reflected, initial value and final XOR
  `0xFFFFFFFF`) over `type` through the end of `payload`. Check value:
  CRC-32C of ASCII `123456789` is `0xE3069283`.
- `len` MUST NOT exceed 1024.
- `seq` increments per frame sent, wrapping; the receiver does not act on it.
- Types: 1 HELLO, 2 DESCRIPTOR, 3 START, 4 STOP, 5 DATA, 6 STATUS.

### 4.2 Text

```
$<sentence>*hh<CR><LF>
```

- `hh` is the XOR of every byte between `$` and `*`, as two hexadecimal
  digits (either case accepted, upper case sent).
- Printable ASCII only. At most 512 characters between `$` and `*hh`.
- Sentences: `NXH` hello, `NXI` identity, `NXC` channel, `NXE` end of
  description, `NXG` go (start), `NXP` stop, `NXD` data, `NXS` status.

### 4.3 Both forms on one wire

During discovery the host sends hello in both forms, binary first. A sensor
MUST ignore bytes that are not a valid message of its own form. A text
sensor MUST find its sentence by the `$` that starts it, not by line start.

A receiver MUST drop a frame or line that fails its check and continue with
the next one. It MUST NOT use any part of a failed message.

## 5. Messages

### 5.1 Hello (host to sensor)

Binary: type 1, payload = one byte, the protocol version (`1`).
Text: `$NXH,1*hh`.

A sensor that does not support the version MUST stay silent.

### 5.2 Description (sensor to host)

Binary, type 2 payload:

```
version u8                      (1)
vendor, model, serial, firmware each: length u8 (0..32) + printable ASCII
channel_count u8                (1..32)
per channel:
  channel u8                    sensor's own number, unique
  id      length + ASCII        catalog input id
  kind u8                       0 numeric, 1 group, 2 wave
  unit    length + ASCII        MUST equal the catalog unit exactly (below)
  scale_exp i8                  -6..6; value = raw * 10^scale_exp
  rate_hz u16 LE                waves: MUST equal the catalog rate; else 0
  sample u8                     0 = int16 LE, 1 = int32 LE
```

Text:

```
$NXI,1,<vendor>,<model>,<serial>*hh
$NXC,<channel>,<id>,<unit>,<scale_exp>[,<rate_hz>]*hh      one per channel
$NXE*hh
```

In text the kind is not sent; the host takes it from the catalog. Vendor,
model and serial MUST NOT contain a comma.

**Units on the wire.** Descriptions are printable ASCII. A unit is written
as the catalog shows it, except: the degree sign is `deg` (`degC`), the
micro sign is `u` (`uV`, `uS`), and an input with no unit is `1`.
`nxss_check.py --catalog` prints every unit in this spelling.

`serial` MUST be unique per physical unit and stable for its life. The host
uses vendor + model + serial + the list of inputs to recognise the sensor
again.

### 5.3 Start and stop (host to sensor)

Binary types 3 and 4, empty payload. Text `$NXG*hh`, `$NXP*hh`.

A sensor MUST NOT send data or status before start, and MUST stop after
stop or after a new hello.

### 5.4 Status (sensor to host)

Binary type 6: `channel u8 | code u8`. Text `$NXS,<channel>,<code>*hh`.
Channel 255 means the whole device.

| code | meaning | host shows |
|---|---|---|
| 0 | ok, measuring | values |
| 1 | not ready (warming up, searching) | `---` |
| 2 | no contact / lead off | `---` with the lead-off tag |
| 3 | out of measuring range | `---` |
| 4 | low battery, still measuring | values |
| 5 | self-test failed | `---` |

After start a sensor MUST send a status for every channel before its first
value, and again whenever the state changes. Until a channel has reported
code 0 or 4 the host discards its values.

### 5.5 Data (sensor to host)

Binary type 5: `channel u8 | t_ms u32 LE | count u16 LE | count samples`.
Text `$NXD,<channel>,<value>[,<value>...]*hh` with decimal integers.

- Numeric channel: one or more values; the host uses the last. At least one
  per second while measuring.
- Group channel: exactly one value per part, in catalog order (`nibp`:
  systolic, diastolic, mean).
- Wave channel: consecutive samples at the declared rate, at most 256 per
  message and at most 100 ms per message.
- `t_ms` is the sensor's own clock and is informational. The host
  timestamps with its own clock.

A sensor MUST NOT send a value it did not measure. No last-known value, no
default, no zero in place of a missing reading: send a status instead.

## 6. What the host checks

A description is refused as a whole, with one of these codes, if any channel
fails:

| code | reason |
|---|---|
| `bad-version` | version is not 1 |
| `bad-descriptor` | malformed, truncated, too many channels |
| `unknown-input` | id is not in the catalog |
| `bad-kind` | kind differs from the catalog |
| `bad-unit` | unit differs from the catalog |
| `bad-rate` | wave rate differs from the catalog |
| `bad-scale` | scale exponent outside -6..6 |
| `dup-channel` | a channel number used twice |
| `dup-input` | two channels feed the same input |
| `sensor-changed` | after a silence, a different description answered |

Values that do not fit are dropped and counted, never adjusted: a group with
the wrong number of parts, a value that overflows after scaling, a wave
batch that is too long. Wave samples outside the catalog range are clamped
to the range.

## 7. Life cycle

Sensor:

```
power up -> IDLE
IDLE      on hello(1)       -> send description, stay IDLE
IDLE      on start          -> STREAMING, send status for every channel
STREAMING on stop or hello  -> IDLE (after hello, send description)
```

Host:

```
SEARCH     send hello every 1 s
           description ok      -> FOUND      (operator sees it)
           description bad     -> REFUSED
FOUND      operator confirms   -> send start -> STREAMING
STREAMING  nothing for 3 s     -> NO DATA, send hello every 1 s
NO DATA    any valid message   -> STREAMING
           same description    -> send start -> STREAMING
           other description   -> REFUSED (sensor-changed)
```

Timing a sensor MUST meet: answer hello within 500 ms; while streaming send
at least one valid message per second (a status is enough), otherwise the
host declares no data after 3 s.

## 8. Reconnection without the operator

The host saves the confirmed sensor as vendor, model, serial and the ordered
list of inputs. It reconnects without asking only when all four match:

- after a silence on the wire (cable pulled, sensor power-cycled),
- after the host reboots, whenever the sensor answers, even much later.

Anything else on that port is left unconnected until the operator confirms
it. A firmware update that changes the list of inputs therefore needs one
new confirmation; one that does not, does not.

## 9. Rules that protect the display

These are enforced by the host and cannot be changed by a sensor:

- Sensor readings are shown with the screen marked `UNVERIFIED SOURCE` and
  exports marked `SENSOR - UNVERIFIED`.
- Sensor readings are never limit-checked and never raise an alarm. A
  product that must alarm uses the NexusAI safety link, not NXSS.
- A reading that stops arriving shows `---`, never the last value.
- A sensor cannot add an input, rename one, or change a unit. A new kind of
  measurement needs a catalog entry reviewed by the device owner first.
- There is no message from the host that changes a setting on the sensor.
- Connecting, removing and reconnecting a sensor are audited.

## 10. Versioning

- The version is the number in hello and in the description. This document
  is version 1.
- Within version 1 the host ignores message types and sentences it does not
  know, so a later minor addition does not break an older host.
- A change to the meaning of an existing field is a new version number. A
  host MAY say hello with several versions in turn; a sensor answers only
  the ones it supports.

## 11. Security

NXSS 1 has no authentication and no encryption. It assumes a short cable
inside the operator's physical control, which the threat model treats as
physical access. The checks in section 6 and the rules in
section 9 bound what a wrong or hostile device on that cable can do: it can
show plausible wrong numbers on inputs the operator confirmed for it, marked
unverified, and nothing else. It cannot raise or silence an alarm.

NXSS MUST NOT be carried over a network or a radio link as it is.

## 12. Conformance checklist for a sensor

1. Silent until hello; answers hello(1) with a description within 500 ms.
2. Every input id, unit, kind and wave rate matches the catalog.
3. Serial number unique per unit.
4. Status for every channel right after start and on every change.
5. No values while not measuring; no invented values ever.
6. At least one message per second while streaming.
7. Stops on stop and on a new hello.
8. Ignores bytes that are not its own wire form.
9. Works at 19200 baud, 8N1, 3.3 V (UART) or as CDC ACM (USB).
10. Passes `python3 tools/nxss_check.py`, which plays the host and checks
    items 1-8 against the signal catalog.

## 13. Reference implementations

- Sensor, C: `tools/nxss_kit/nxss_sensor.h` (one header, text form by
  default, binary with `NXSS_BINARY`) with `example_oximeter.c`.
- Sensor, Python: `tools/nxss_ref_sensor.py` (both forms).
- Conformance: `tools/nxss_check.py`.
- For AI coding assistants: the skill and prompts in
  `.agents/skills/nxss-sensor/`.

<!-- repo-only -->
In the NexusAI repository the host is `src/kernel/nxss_proto.rs`,
`nxss_text.rs`, `nxss_host.rs` and `sensor_svc.rs`; `src/kernel/nxss_emu.rs`
is an in-kernel emulated sensor; `make test-nxss-kit` and
`make test-sensor-uart` are the tests. The safety link is specified in
`docs/architecture/safety-link-protocol.md`; the threat model is
`SECURITY.md`.
<!-- /repo-only -->

Fixed text sentences, for a first test from a serial terminal:
`$NXH,1*43` (hello), `$NXG*51` (go), `$NXP*46` (stop).
