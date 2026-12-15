# Sensor developer framework

Date: 2026-11-30. Status: DRAFT for owner review. The bus side (section 2)
and the NXSS protocol core in both its binary and its text form (section 4,
`src/kernel/nxss_proto.rs`, `nxss_text.rs`, `nxss_host.rs`, reference sensor
`nxss_emu.rs`) are implemented and tested
against an emulated sensor and, over a UART in QEMU, against the external
reference sensor (`make test-sensor-uart`). The Orange Pi 5B header UART
transport is implemented but not yet run on a board; there is no USB
transport yet, and paths A and C are not built.

For: developers of a sensor product who want it to plug into NexusAI OS and
feed the monitor templates without writing a NexusAI driver.

The protocol itself is specified in
`docs/architecture/nxss-sensor-protocol.md` (NXSS 1). That document is the
standard; this one is the guide.

## Start here: the developer kit

| You want to | Use |
|---|---|
| read the rules | `docs/architecture/nxss-sensor-protocol.md` |
| see which inputs exist | `python3 tools/nxss_check.py --catalog` |
| write firmware in C | `tools/nxss_kit/nxss_sensor.h` + `example_oximeter.c` |
| see a full sensor in Python | `tools/nxss_ref_sensor.py` |
| check your sensor | `python3 tools/nxss_check.py --port <device>` |
| have an AI assistant do the porting | `.agents/skills/nxss-sensor/` (a skill and five ready prompts) |
| start a project for Claude Code, Cursor, Copilot or Codex | `python3 nxss_new.py <name> --inputs ...` in the built kit: conformant firmware plus `AGENTS.md`, `CLAUDE.md`, Cursor and Copilot rules and Claude Code commands |
| hand all of this to a vendor | `make nxss-kit` -> `dist/nxss-kit-1.zip` (MIT, open source) |

## 1. The idea

(On a device, `monitor <template> sources` shows which inputs a screen needs
and what feeds each, so an operator can see which sensor is still missing.)

NexusAI ships three universal drivers. A sensor product fits one of them and
then needs only a small data file (a profile), never kernel code.

| Path | Your product is | You deliver | Host driver |
|---|---|---|---|
| A | an IEEE 11073 personal health device | nothing, or a mapping line | the 11073 manager (exists) |
| B | a device with its own microcontroller | firmware that speaks NXSS + a profile | one NXSS driver |
| C | a bare I2C/SPI chip with linear output | a register-map profile | one register-map interpreter |

Choose the first path that fits. Path A is the standard; use it when you can.
Path B is the normal choice for a new product. Path C is for simple chips
only.

## 2. What every path feeds

A monitor template is a frontend. Its widgets name inputs
(`vital src=spo2`, `wave src=pleth`) and read them from the signal bus. Your
sensor publishes those same inputs. The list of inputs is the signal catalog,
`.agents/nexusai/medical/signals.json`: id, kind (numeric, group, wave),
unit, and for waves the sample rate and range.

Rules the host enforces for every sensor reading:

- It is displayed, never limit-checked, and never raises an alarm.
- The screen footer says `UNVERIFIED SOURCE`; an exported record says
  `SENSOR - UNVERIFIED`.
- A reading that stops arriving shows `---`, never the last value.
- A sensor may only feed inputs that exist in the catalog. A new kind of
  measurement needs a catalog entry first, which the device owner reviews.

Your side of the contract:

- Send values in the catalog's unit, or declare your unit and a linear scale
  so the host converts.
- Never send a guessed value. Report "no finger", "lead off" or "not ready"
  as a status instead.
- Do all signal processing in the sensor (for example SpO2 from raw light
  values). The host does not run sensor algorithms.

## 3. Path A — IEEE 11073

Speak ISO/IEEE 11073-20601 with the device specialization for your product
(pulse oximeter, blood pressure, thermometer, and so on) to the NexusAI
11073 manager (TLS, port 11073).

The host maps 11073 nomenclature codes to catalog inputs with a data table:

```json
{ "mdc": "MDC_PULS_OXIM_SAT_O2",   "feeds": "spo2", "unit": "%" }
{ "mdc": "MDC_PULS_OXIM_PULS_RATE", "feeds": "pr",   "unit": "1/min" }
```

If your product only uses codes already in the table, you deliver nothing.
Otherwise you propose table lines.

To build on the host (NEW): the mapping table
`.agents/nexusai/medical/sources/mdc_map.json`, and the bridge from
`ieee11073d` to `vitals::sensor_publish`.

## 4. Path B — NXSS, the NexusAI sensor stream

A small framed protocol over a byte stream: USB CDC-ACM (a virtual serial
port) or a UART on the header. The sensor describes itself; the host needs
no knowledge of the product.

### Frame

```
0x4E 0x58 | type u8 | seq u8 | len u16 LE | payload[len] | crc32c u32 LE
```

CRC-32C over type..payload, the same polynomial the safety link uses.
Maximum payload 1024 bytes. A frame with a bad CRC is dropped and counted.

### Messages

| type | direction | meaning |
|---|---|---|
| `HELLO` | host -> sensor | protocol version the host speaks |
| `DESCRIPTOR` | sensor -> host | who the sensor is and what it sends |
| `START` / `STOP` | host -> sensor | begin / end streaming |
| `DATA` | sensor -> host | one channel's values |
| `STATUS` | sensor -> host | channel or device condition |

There is no message that changes a clinical setting on the sensor.

### Descriptor

```
protocol_version u8
vendor, model, serial, firmware      (length-prefixed UTF-8, max 32 each)
channel_count u8
per channel:
  channel u8
  input id            catalog id, e.g. "spo2"
  kind u8             0 numeric, 1 group, 2 wave
  unit                e.g. "%"  (must be the catalog unit or a listed alternative)
  scale_exp i8        value = raw * 10^scale_exp
  rate_hz u16         waves only; must equal the catalog rate
  sample u8           0 = i16, 1 = i32
```

### Data and status

```
DATA:    channel u8 | t_ms u32 (sensor clock) | count u16 | samples...
STATUS:  channel u8 (0xFF = whole device) | code u8
         0 ok, 1 not ready, 2 lead off / no contact, 3 out of range,
         4 low battery, 5 self-test failed
```

Numerics are sent at least once per second while valid. Waves are sent in
batches of at most 100 ms.

### Plug and play

1. The sensor is plugged in. USB: it enumerates as CDC-ACM.
2. The host sends `HELLO`; the sensor answers `DESCRIPTOR`.
3. The host checks every channel against the catalog and refuses the sensor
   with a named reason if one does not match (`unknown-input`, `bad-unit`,
   `bad-rate`).
4. The host tells the operator a sensor was found and which template inputs
   it can feed. Nothing is shown until the operator confirms the binding;
   the confirmation is audited.
5. The host sends `START`. Unplugging ends the stream; the inputs go `---`.

### What you deliver

- Firmware that implements the five messages. `tools/nxss_ref_sensor.py` is
  a complete reference sensor in about 200 lines of Python, in both wire
  forms; run it against a serial port to see the exchange. `tools/nxss_kit/nxss_sensor.h` is the same in one
  dependency-free C header.
- A profile file with the wizard steps for your product (section 6).
- A passing run of the conformance tool, `tools/nxss_check.py`: it plays
  the host over a serial port and checks silence before hello, the
  description against the catalog, status before values, rates, stop and
  the repeated description.

Built on the host: the protocol (`nxss_proto.rs`, `nxss_text.rs`), the
session (`nxss_host.rs`) and the service, tested against the reference
sensor over a UART in QEMU (`make test-sensor-uart`). On the Orange Pi 5B the
header UARTs `uart0` and `uart3` are implemented but not yet run on a board
(`bus enable uart0`, then `vitals source add uart0-text`; 3.3 V, 8N1,
19200 baud by default, up to 115200). Still to build: the USB transport and
a fuzz target.

USB: build the sensor as a standard CDC ACM device (what a microcontroller
with native USB presents). That is the one USB serial form NexusAI will
drive; the host side so far only recognises it. USB-to-serial bridge chips
(CP210x, FTDI, CH34x, PL2303) are named to the operator but not supported.

What a sensor must also handle, because the host does it:

- After a silence of 3 s the host says hello again. Answer with the same
  description and the host resumes without asking the operator. A different
  description on the same wire is refused until the operator confirms it.
- After a host reboot the saved sensor is reconnected the same way, whenever
  it is plugged in.

### Text form: the fastest way in

The same stream can be written as checksummed ASCII lines in the NMEA 0183
style, so a first prototype needs `printf` and a serial terminal, not a
frame encoder. It is implemented (`src/kernel/nxss_text.rs`) and goes
through the same catalog check, scaling and no-alarm rule.

```
$NXI,1,Acme,Ox1,0001*hh        identity: version, vendor, model, serial
$NXC,0,spo2,%,0*hh             channel: number, catalog id, unit, scale exponent
$NXC,1,nibp,mmHg,0*hh          a group: the catalog says it has 3 parts
$NXC,2,pleth,a.u.,-3,100*hh    a wave adds its sample rate
$NXE*hh                        end of the description
$NXD,0,97*hh                   data: channel, value
$NXD,1,120,80,93*hh            a group sends all its parts in one line
$NXD,2,0,250,500,750,1000*hh   a wave sends a batch
$NXS,0,2*hh                    status: channel (255 = device), code
```

Host to sensor: `$NXH,1*hh` (hello), `$NXG*hh` (go), `$NXP*hh` (stop).
`hh` is the XOR of every byte between `$` and `*`, as two hex digits. Lines
end with CR LF and are at most 512 characters. The kind of a channel is not
sent: the host takes it from the catalog.

Arduino-style sketch of the whole sensor side:

```c
void line(const char *body) {            // "$" body "*" checksum CR LF
  uint8_t x = 0;
  for (const char *p = body; *p; p++) x ^= (uint8_t)*p;
  Serial.printf("$%s*%02X\r\n", body, x);
}
// on "$NXH,1": describe yourself
line("NXI,1,Acme,Ox1,0001");
line("NXC,0,spo2,%,0");
line("NXE");
// after "$NXG": once per second while the finger is on
line("NXS,0,0");
line("NXD,0,97");
// finger off: say so, and send no value
line("NXS,0,2");
```

The 8-bit checksum is weaker than the binary frame's CRC-32C. Use text to
bring a sensor up; ship a product on the binary form.

## 5. Path C — register-map profile for bare chips

For an I2C or SPI chip whose output converts to the catalog unit with a
linear formula. The profile tells the universal interpreter what to write
and what to read. No code.

```json
{
  "id": "example_temp",
  "transport": "i2c",
  "hw": { "bus": "i2c5", "addr": "0x48", "freq_hz": 100000 },
  "identify": { "reg": "0x0F", "expect": "0x75" },
  "init": [ { "write": ["0x01", "0x60"] } ],
  "poll_ms": 1000,
  "read": { "reg": "0x00", "len": 2 },
  "fields": [
    { "feeds": "temp_skin", "offset": 0, "bits": 16, "signed": true,
      "endian": "big", "mul": 10, "div": 256, "add": 0,
      "valid": { "min": 150, "max": 450 } }
  ]
}
```

The addresses and numbers above only show the format.

- `mul` / `div` / `add` produce the catalog's x10 integer. A value outside
  `valid` is not published.
- `identify` must match before anything is published.
- Only header buses are allowed, and only after the operator enabled the bus
  (`bus enable <name>`). Kernel-owned buses are refused.
- Not possible on this path: chips that need an algorithm, calibration
  tables, interrupts or sample rates above the poll rate. Put a
  microcontroller in front and use path B.

To build on the host (NEW): `sensor_regmap.rs` (pure parser + interpreter,
host-tested with a fake bus) and its hook into the source service.

## 5b. More ways in (planned, not built)

Each of these reuses something NexusAI already has or a standard hardware
developers already know. They are listed so a developer can say which one
their product needs; none is implemented yet.

| Way in | For | Host side needed |
|---|---|---|
| HL7 v2 `ORU^R01` over MLLP | bedside monitors and gateways that already export HL7 results | map OBX identifiers to catalog inputs; the MLLP listener exists |
| JSON over HTTPS (mutual TLS) | Wi-Fi boards (ESP32 class) and gateways | a small ingest route; the HTTPS server and mTLS exist |
| Modbus RTU | industrial and laboratory sensors on RS-485 | a register-map profile like path C, over Modbus |
| USB HID sensor reports | USB sensors with no firmware of ours | a report-descriptor mapping; the HID host exists |

Every one of them ends in the same place: catalog inputs, published as
`UNVERIFIED SOURCE`, never alarmed.

## 6. The wiring profile (what the wizard shows)

The device's wizard (`vitals source wizard`) asks the operator which product
is being connected and, for a product with a REVIEWED profile, shows its
wiring steps. A product without one gets only the generic safety text: 3.3 V
only, TX to RX, grounds together, 19200 8N1, and the pinout is in the
product's manual.

You write a profile as an entry of the profile list (`profile.json` in a
project made by `nxss_new.py`):

```json
{
  "id": "acme_ox1",
  "label": "Acme Ox1 pulse oximeter",
  "vendor": "Acme",
  "model": "Ox1",
  "steps": ["Power the board off before wiring.", "..."],
  "review": {}
}
```

- `vendor` and `model` are exactly what your sensor sends in its description.
  If the sensor found is another product than the operator chose, the wizard
  says so.
- 1-8 steps, printable ASCII, at most 200 characters each. Only what your
  manual states; no guesses.
- Leave `review` empty. The device owner reviews the steps against your
  manual and signs (`{"signer": "...", "date": "YYYY-MM-DD"}`); until then
  the wizard says a profile exists but has not been reviewed and shows none
  of it.
- Check it: `python3 nxss_check.py --profile profile.json` (the same rules as
  the device). Send it for review as an entry for `assets/sensor_profiles.json`.

## 7. Electrical and regulatory limits

- A sensor that touches a patient needs an isolated, approved front end.
  This framework is software only and does not make a product safe to
  connect to a person.
- Readings shown through this framework are a secondary display. They are
  not a basis for diagnosis, therapy or alarms.
- Alarming devices use the safety MCU path
  (`docs/architecture/safety-link-protocol.md`), not this framework.

## 8. Checklist for a sensor developer

1. Find your measurements in the signal catalog. Missing ones: ask for a
   catalog entry.
2. Pick the path (A, then B, then C).
3. Path B: build on the reference firmware. Path C: write the register map.
4. Write the profile with the plug-in steps.
5. Run the conformance tool and attach its report.
6. Send the profile for review. After sign-off it ships in the image and the
   product is plug and play.
