# NXSS sensor developer kit

Everything a hardware developer needs to make a sensor plug and play with
NexusAI OS. No NexusAI source code is required.

**License: MIT** (see `LICENSE`), open source, free for commercial and
closed-source products. The kit is meant to be compiled into a sensor's own
firmware, so it is deliberately more permissive than NexusAI OS itself
(GPL-2.0-only): you can ship your firmware under any license you like. The
only condition is to keep the copyright and license notice with the files
you copy. The NXSS standard in `PROTOCOL.md` may be implemented by anyone,
in any language, without asking.

## What plug and play means

Your sensor describes itself (who it is, what it measures). A NexusAI device
checks that description against its list of inputs, shows it to the
operator, and after one confirmation shows your readings on its monitor
screens. After that the sensor reconnects by itself when it is plugged in.
No driver is written for your product, on your side or ours.

## Contents

| File | What it is |
|---|---|
| `LICENSE` | MIT. |
| `PROTOCOL.md` | NXSS 1, the standard. Short. Read it first. |
| `catalog.json` | The inputs a sensor can feed (id, kind, unit, rate). |
| `nxss_sensor.h` | The sensor side in one C header. No dependencies. Text form; `-DNXSS_BINARY` for the binary form. |
| `example_oximeter.c` | A complete sensor built on the header. |
| `nxss_ref_sensor.py` | The same sensor in Python, text and binary forms. |
| `nxss_check.py` | Plays the NexusAI device and checks your sensor. |
| `nxss_new.py` | Starts a firmware project that passes the check, set up for AI coding tools. |
| `ai/AGENTS.md` | The rules every AI coding assistant is given. |
| `skill/` | A skill and five prompts for an AI coding assistant. |

## Quick start (no hardware, five minutes)

```
cc -O2 -o example_oximeter example_oximeter.c
python3 nxss_check.py --exec ./example_oximeter
```

Every line should say PASS. Change a unit in the example and run it again to
see what a failure looks like. Build with `-DNXSS_BINARY` to get the same
sensor in the binary form; the device detects which form a sensor speaks.

## Start a project with an AI coding assistant

```
python3 nxss_new.py my_sensor --vendor Acme --model Ox1 --inputs spo2,pr,pleth --scale pleth=-3
cd my_sensor && make check
```

This creates firmware that already passes the check: every channel reports
"not ready" until you fill in its measurement, and the units, kinds and
rates in its channel table come from the catalog. The folder is set up for
AI coding tools:

| Tool | What it reads |
|---|---|
| Claude Code | `CLAUDE.md`, the skill in `.claude/skills/`, and the commands `/nxss-measure <input>`, `/nxss-check`, `/nxss-review` |
| Cursor | `.cursor/rules/nxss.mdc` |
| GitHub Copilot | `.github/copilot-instructions.md` |
| Codex and others | `AGENTS.md` |

They all get the same rules: read the standard first, never send a value
that was not measured, never edit the checker to make it pass, and run
`make check` before saying the work is done.

Open the folder in your tool and ask for one measurement at a time, for
example "wire the SpO2 reading from my MAX30102 driver into `measure_spo2`".

For firmware you already have: `python3 nxss_new.py --ai-only path/to/it`
adds the kit and the same instruction files without touching your code.

## Your own sensor

1. `python3 nxss_check.py --catalog` - find the inputs for what you measure.
   The unit must match exactly; convert in your firmware.
2. Copy `nxss_sensor.h` into your firmware. Fill the channel table, give it
   a function that writes bytes to your UART, and feed it the bytes you
   receive. `example_oximeter.c` marks the three places to change.
3. Connect the sensor to a PC with a 3.3 V USB-to-serial adapter:
   `stty -f /dev/tty.usbserial-XXXX 19200 raw` (Linux: `stty -F`), then
   `python3 nxss_check.py --port /dev/tty.usbserial-XXXX`.
4. Fix every FAIL.
5. On a NexusAI device: enable the sensor port, plug the sensor in, let the
   operator look for it (`vitals source add`) and confirm it. The device
   announces a sensor by itself only when its watch is switched on
   (`vitals source watch on`; off by default).

Or let an AI coding assistant do steps 1-4: give it `skill/SKILL.md` and the
prompt in `skill/prompts/01-port-firmware.md`.

## Four rules

1. Never send a value you did not measure. When there is no valid reading,
   send a status and no value.
2. Send a status for every channel before its first value.
3. Use the catalog's units exactly.
4. Give every unit its own serial number and never change it.

## What this does not give your product

- Readings are shown as `UNVERIFIED SOURCE` on a secondary display. They
  never raise an alarm on the NexusAI device and are not a basis for
  diagnosis or therapy.
- Electrical safety is yours. A sensor that touches a patient needs an
  isolated, approved front end. The UART is 3.3 V logic.
- Passing `nxss_check.py` is required, and is not an approval.
- UART only for now. USB (as a CDC ACM device) is planned.
