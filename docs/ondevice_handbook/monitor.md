# Monitor

## What is the monitor

The monitor is the patient-monitor display of this OS: full-screen monitor
screens (ICU bedside, anesthesia, central station, NICU, ventilator, ECG,
ultrasound, forms) that show vital signs such as heart rate, SpO2, blood
pressure and temperature. It is display-only, shows simulated data unless a
sensor is connected, footer "NOT FOR PRIMARY MONITORING", not board-verified.

## How to use the monitor

- `monitor list` lists every monitor screen (48 monitoring, 22
  ultrasound/video presets, 30 forms).
- `monitor icu_bedside demo` opens the ICU bedside monitor with a demo
  scenario; ESC closes it. `demo` runs the preset's demo scenario while it
  is open.
- Others: `monitor central_station demo` (4 beds), `monitor nicu_monitor demo`.
- `monitor last` reopens the previous monitor screen.

## Change a monitor screen

- `monitor anesthesia_or add cvp, drop bis, bigger spo2` changes a monitor
  template with plain words.
- `monitor recovery room` picks a monitor template from words.
- `monitor save <name>` keeps your monitor under `/var/medical/presets`.
- Refused: unknown signal, widened alarm limit, missing alarm bar.
- Settings: `monitor settings` or `medical config show|set <key> <value>|
  reset [key]`. Units (`units.pressure|co2|temperature|glucose`) and
  `display.*` change only what is shown; `limit.<signal>.lo|hi` may only be
  tightened. Needs ModifyConfig; applies when a screen is next opened.

## Data for the monitor

- `vitals sim start <scenario> [bed=N]`, `vitals sim stop [bed=N]`,
  `vitals status`, `vitals show <id>`, `vitals event <label> [bed=N]`.
  Beds 0..8; scenarios in `/etc/agentic/medical/scenarios`.
- No running source shows `---` with `NO SIGNAL`, never a frozen value.
- `vitals export [bed=N] <case>` writes `/var/medical/records/<case>.txt`
  (audited; the case name must not identify the patient).
- `monitor video 4k 60 | status | off` runs the demo video stream.

## Connect sensors to the monitor

Type `vitals source wizard` (or ask "how to connect a sensor"). It asks the
port and the product, shows reviewed wiring (3.3 V only), enables the port,
finds the sensor and connects it only after you type yes.

- `vitals source add [port]` looks for a sensor; `confirm` connects and
  saves it (it reconnects after a reboot only if the same sensor answers);
  `remove` forgets it; `list` shows state; `watch on` announces a plugged-in
  sensor by itself (off by default).
- Orange Pi 5B: `bus enable uart0` first. The header UART is not yet
  verified on a board.
- `monitor <template> sources` lists what the screen needs and what feeds
  each input.
- A connected sensor shows as UNVERIFIED SOURCE and never raises an alarm.
