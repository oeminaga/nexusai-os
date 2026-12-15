# Prompt: turn my datasheet into an NXSS channel table

---

Attached: the datasheet (or register description) of my sensor, the NXSS 1
standard `nxss-sensor-protocol.md`, and the output of
`python3 tools/nxss_check.py --catalog`.

For every quantity the sensor outputs, give me one table row:

| quantity | catalog input id | catalog unit | my unit | conversion | scale_exp | raw integer range | kind | rate |

Rules:
- Use only input ids that appear in the catalog listing I attached, with the
  kind and unit shown there. If a quantity has no matching input, write
  `NO INPUT` in that row and list it at the end under "catalog requests".
  Never substitute a similar input.
- If my unit differs from the catalog unit, give the exact conversion
  formula and say where rounding happens.
- Choose `scale_exp` so the sensor's real resolution is kept and the raw
  value fits a 32-bit signed integer. Show the arithmetic for one example
  value.
- For a waveform, the rate must equal the catalog rate. If my sensor samples
  at another rate, say that resampling in the firmware is required and at
  what ratio; do not declare a rate I do not produce.
- For a group input (for example blood pressure), list the parts in the
  catalog's order.

Then list every condition in the datasheet under which an output is not a
valid measurement (start-up time, saturation, contact detection, error
flags) and the NXSS status code for each.

Mark anything you inferred rather than read in the datasheet as "assumed".
