# Sensor sources — implementation instructions

Date: 2026-11-30. Status: DRAFT for owner review. Built 2026-11-30: step 1 (bus origin, no alarms, tag), the NXSS protocol core + host session + emulated sensor, and a first slice of steps 4-5 (one source, `vitals source list|add|confirm|cancel|remove`, QEMU `make test-sensor-source`). Also built: the NXSS text line form (`nxss_text.rs`) and the saved binding (`sensor_bind.rs`, `/etc/agentic/medical/sources.conf`, restored at boot only when the same sensor answers). Also built: a byte-stream `Link` in `sensor_svc` with the QEMU bench UART (`sensor-uart-qemu`), unplug/replug resume, and the external reference sensor `tools/nxss_ref_sensor.py` (`make test-sensor-uart`). Also built, board-unverified: the 5B header UARTs (`BusKind::Uart`, `cru_rk3588::enable_uart`, `drivers/uart_dw.rs`, gate G1 in `docs/evidence/board/2026-11-30-sensor-uart-g1.md`), and the pure USB serial leaf `usb_cdc_acm.rs`. Also built: the console sensor wizard (`sensor_wizard.rs`, `vitals source wizard`, QEMU-tested in `make test-sensor-uart`). Also built (2026-12-01): sensor profiles - vendor-written wiring steps in `assets/sensor_profiles.json`, validated by `sensor_profile.rs` and `nxss_check.py --profile`, shown by the wizard only when signed by the owner. Not built: the xHCI glue for CDC ACM (claim the interface, SET_LINE_CODING + DTR, bulk IN/OUT polled from `usb_xhci::poll`, disconnect -> `no data`, a `Link::Usb`), interrupt-driven UART receive, profiles, more than one source, wizard, register-map and 11073 paths.
Design: `docs/superpowers/specs/2026-11-30-sensor-wizard-design.md`.

This document says how to implement a sensor that feeds the monitor
templates. Items marked NEW do not exist yet; everything else names code that
is in the tree today.

## 1. The chain

```
sensor hardware
   | wire: I2C / SPI header bus, USB, UART, or network (IEEE 11073)
hardware configuration   which bus, address, speed, pins, USB ids   (data)
   |
driver                   reads raw bytes from the transport         (Rust)
   |
decoder                  raw bytes -> catalog unit, x10 integers    (Rust, pure)
   |
source service           polls drivers, publishes, tracks health    (Rust glue)
   |
vitals_bus               one slot per catalog signal
   |
template (frontend)      `vital src=spo2`, `wave src=pleth`
```

A template is never changed to connect a sensor. Work stops at the bus.

## 2. Rules every sensor implementation must keep

1. Publish only catalog ids (`.agents/nexusai/medical/signals.json`), in the
   catalog's unit, `kind` and, for waves, `rate_hz`. Numerics are x10
   integers (`36.8` -> `368`); wave samples are `i16` with the catalog
   `range` mapped onto the full i16 span (the producer maps, the bus does not).
2. Publish with the NEW origin `Origin::Sensor`. `Origin::Device` stays
   reserved for the safety MCU.
3. A `Sensor` reading never raises an alarm and is never limit-checked.
4. Never publish a guessed value. No finger, lead off, checksum error or
   timeout publishes a quality (`LeadOff`) or nothing at all; the bus then
   shows `Stale` after the catalog's `stale_ms` and the screen shows `---`.
5. No allocation and no filesystem I/O on the publish path; `try_lock` only
   (same contract as `vitals::device_publish`).
6. No kernel-owned bus (I2C0/I2C2/I2C6/SPI2). Header buses only, through
   `hw_bus`, and only after the operator enabled the bus.
7. One input on one bed has one source. Binding a sensor stops the simulator
   for that bed.

## 3. Step-by-step

### Step 1 — bus origin and the no-alarm rule

Files: `src/kernel/vitals_bus.rs`, `src/kernel/vitals.rs`,
`src/kernel/ui_engine.rs`, `tests/medical_gui_tests.rs`.

- Add `Origin::Sensor` to `vitals_bus::Origin`. Fix every `match` the
  compiler then reports (`vitals.rs` prints `sim` / `device`; add `sensor`).
- NEW `vitals::sensor_publish(bed, now_ms, f)`: a copy of `device_publish`
  that takes the bed number, is not feature-gated on `safety-link`, and stops
  that bed's simulator.
- `ui_engine`: where a widget evaluates a limit for a bus reading, skip the
  evaluation when `bus.origin(i) == Some(Origin::Sensor)` and draw the tag
  `UNVERIFIED SOURCE` in the place the `SIMULATED` tag uses today. The alarm
  bar must not list a sensor-origin signal.
- `vitals::export` writes `SENSOR - UNVERIFIED` per reading.
- Host tests: a sensor-origin value below the low limit yields no violation;
  the tag text is present; a stale sensor reading reads `Stale`.

### Step 2 — hardware configuration (data + parser)

Files: NEW `src/kernel/sensor_profile.rs` (pure leaf), NEW data directory
`.agents/nexusai/medical/sources/`, `tools/build_agentic_bundle.py`.

One file per supported sensor, `<id>.json` (id at most 24 characters):

```json
{
  "id": "max30102",
  "label": "MAX30102 pulse oximeter (I2C)",
  "transport": "i2c",
  "hw": { "bus": "i2c5", "addr": "0x57", "freq_hz": 400000 },
  "driver": "max30102",
  "feeds": ["spo2", "pr", "pleth"],
  "steps": [
    { "text": "Power the board off.", "check": "none" },
    { "text": "Wire VIN to pin 1 (3.3 V), GND to pin 6, SDA to pin 3, SCL to pin 5.", "check": "none" },
    { "text": "Power on, then run: bus enable i2c5", "check": "bus_enabled" },
    { "text": "The sensor must answer at address 0x57.", "check": "i2c_ack" },
    { "text": "Put a finger on the sensor.", "check": "reading_ok spo2" }
  ],
  "review": { "signer": "", "date": "" }
}
```

The pin numbers above are an EXAMPLE of the format, not verified wiring: the
real text is taken from the board pinout and `hw_bus_policy::table_5b()` and
is reviewed before it ships.

`hw` per transport:

| transport | fields |
|---|---|
| `i2c` | `bus` (a header bus name from `hw_bus_policy::table()`), `addr`, `freq_hz` |
| `spi` | `bus`, `cs`, `baud`, `mode` |
| `usb-serial` | `vid`, `pid`, `baud` |
| `uart` | `port`, `baud`, `parity` |
| `ieee11073` | `device_type` (the 11073 specialization) |

Parser rules (stable error codes, mirrored in the packer as the medical
catalog is today):

- `feeds` ids must exist in the catalog -> `unknown-signal`.
- `hw.bus` must be a header bus -> `kernel-bus`; values must pass
  `valid_i2c_freq` / `valid_spi_args`.
- `driver` must be a compiled-in driver name -> `unknown-driver`.
- `check` must be one of the fixed check names -> `bad-check`.
- An empty `review` is accepted by the parser but the wizard refuses to bind
  it outside a lab build -> `unreviewed`.

Host tests: one good file, one failure per code.

### Step 3 — universal drivers first (owner, 2026-11-30)

Sensor vendors must not need a NexusAI driver. Build the three universal
drivers of `docs/development/sensor-developer-framework.md` before any
per-product driver, in this order:

1. NXSS stream driver (`nxss_proto.rs` pure parser + fuzz target, UART and
   USB CDC-ACM transports, QEMU emulator, `tools/nxss_check.py`,
   `tools/nxss_ref/`).
2. Register-map interpreter (`sensor_regmap.rs`, pure, fake-bus host tests).
3. IEEE 11073 bridge (`mdc_map.json` + `ieee11073d` -> `sensor_publish`).

A per-product Rust driver (the rest of this step) is the exception, for a
product none of the three can serve.

### Step 3b — per-product driver and decoder (exception path)

Files: NEW `src/drivers/sensors/<name>.rs` (I/O), NEW
`src/kernel/sensor_decode_<name>.rs` (pure leaf), host tests.

Split every sensor in two:

- Decoder (pure, host-tested): `fn decode(raw: &[u8], out: &mut Sample) ->
  Result<(), DecodeErr>` where `Sample` holds numerics as x10 `i32`, wave
  samples as `i16`, and a `Quality`. All unit conversion, checksum and range
  rejection lives here. Tests use captured byte fixtures under
  `tests/fixtures/sensors/<name>/`.
- Driver (I/O): implements the NEW trait

```rust
pub trait SensorDriver {
    /// Configure the chip. Called once after binding and after a re-plug.
    fn init(&mut self, hw: &HwConfig) -> Result<(), SensorErr>;
    /// Non-blocking: read what is ready, at most `budget_us`.
    fn poll(&mut self, now_ms: u32, out: &mut Sample) -> Poll;
    /// Put the chip in its low-power state.
    fn stop(&mut self);
}
```

  I2C and SPI drivers call `hw_bus` (never the controller MMIO directly), so
  the ownership, pin-conflict and enable rules apply automatically. USB
  drivers follow the claim pattern of `usb_uvc.rs`. All register offsets are
  cited to the sensor datasheet in comments.
- Register the driver by name in one table, NEW
  `src/kernel/sensor_registry.rs`, so a profile's `"driver"` resolves.
- Feature-gate each driver (`sensor-<name>`); board bundles choose.

Add a `sim_loop` driver first: it has no hardware and replays a fixture.
It makes every later step testable under QEMU.

### Step 4 — source service

Files: NEW `src/kernel/sensor_bind.rs` (pure state machine), NEW
`src/kernel/sensor_svc.rs` (glue), `src/kernel/svc.rs` (pump hook).

- Binding = (profile id, bed, list of catalog ids actually fed). Stored in
  `/etc/agentic/medical/sources.conf`, kernel-written only, one audited
  ConfigChange row per add and remove.
- `sensor_svc::tick(now_ms)` runs from the service pump, like
  `safety_link_svc::tick`: for each binding call `driver.poll`, then
  `vitals::sensor_publish` with the decoded sample. Wave rates above the pump
  rate need the driver to buffer in the chip FIFO and publish batches with
  `publish_wave`.
- Health per binding: `ok`, `no data`, `bus error`, `unplugged`; three
  failed `init` attempts stop retrying until `vitals source test`.
- Bindings are restored at boot; a missing sensor is `unplugged`, not an
  error that blocks boot.

### Step 5 — commands

File: `src/kernel/cli.rs` (thin), logic in `sensor_bind.rs`.

```
vitals source list                      bindings and health
vitals source guides                    supported sensors
vitals source add <guide> [bed=N]       starts the wizard
vitals source test <guide>              runs the checks, binds nothing
vitals source remove <guide> [bed=N]
monitor <template> sources              each input and what feeds it
```

Human-only (no agent access, as `monitor settings`), ModifyConfig required,
added to `guided_flow_yields_to` and to the audit verb list.

### Step 6 — wizard

Files: NEW `src/kernel/sensor_wizard.rs` (pure), console front end in
`cli.rs`, NXUI window `assets/` + `ui.py` later.

State machine: `ChooseTemplate -> ShowInputs -> ChooseGuide -> Step(n) ->
LiveCheck -> Confirm -> Saved`, with `Cancel` from every state. A step with
a machine check advances only on pass and prints the reason on fail. The
console front end reuses the guided-flow framework; the NXUI window comes
after the console flow passes its QEMU test.

### Step 7 — documentation and tests

- `docs/medical-gui.md`: new section "Connecting a sensor"; remove the
  sentence that no sensor can be connected only when step 4 has run on a board.
- `docs/ondevice_handbook/medical.md`: replace the "not possible" line with
  `vitals source guides` / `vitals source add`.
- NEW `docs/development/sensor-drivers.md`: this document's sections 2-3 as
  the developer guide.
- `make test-sensor-source` (QEMU, `sim_loop` driver): bind, value appears
  on `icu_bedside` with the tag, no alarm below the limit, unplug -> `---`,
  rebind after reboot, audit rows.
- Re-bake the KV seed (new data under `.agents/nexusai/medical/`).

## 4. Adding one more sensor later (checklist)

1. Is every value it measures in the catalog? If not, add the signal as a
   `placeholder` and get it reviewed.
2. Write the decoder and its fixtures; host tests green.
3. Write the driver against `SensorDriver`; register it; add the feature.
4. Write the profile JSON with hardware config and steps; `make lint-agentic`.
5. Owner reviews the wiring text and signs `review`.
6. Board test: `vitals source test <guide>`, then bind and compare against a
   reference device. Record the result under `docs/evidence/board/`.

## 5. Before any real sensor ships

- Intended-use statement and ISO 14971 hazard entries for "unverified sensor
  shown on a secondary display" (owner).
- Electrical safety is outside this software: a sensor that touches a patient
  needs an isolated, approved front end. The wizard text must say so for
  every header-wired guide.
