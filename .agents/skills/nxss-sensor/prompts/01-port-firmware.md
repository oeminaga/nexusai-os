# Prompt: add NXSS to my sensor firmware

Fill in the brackets, attach the three files named below, and give the whole
text to your AI coding assistant.

---

You are helping me make my sensor plug and play with NexusAI OS using the
NXSS 1 protocol. Attached: `nxss-sensor-protocol.md` (the standard),
`nxss_sensor.h` (the sensor side in one C header) and `example_oximeter.c`
(a complete example). Read all three before writing anything. Do not rely on
what you remember about any similar protocol.

My product:
- What it measures: [each measurement, its unit, resolution, and for a
  waveform its sample rate]
- Microcontroller and toolchain: [e.g. STM32G0, arm-none-eabi-gcc, bare metal]
- Link to the host: [UART on pins X/Y at 3.3 V / USB CDC ACM]
- How my firmware reads a measurement today: [function names or a short excerpt]
- How it knows a measurement is NOT valid: [no finger, warming up, range
  error, self-test - and how the code sees each]
- Where the unit's serial number comes from: [e.g. MCU unique ID, EEPROM]

The catalog inputs I will feed (from `nxss_check.py --catalog`):
[paste the matching lines]

Write:
1. The `nxss_channel` table, with the scale exponent for each channel and a
   one-line reason for it.
2. The write function for my link and the call to `nxss_rx_byte` in my
   receive path.
3. The streaming code: a status for every channel when streaming starts and
   on every change, then values.
4. The mapping from each of my "not valid" conditions to an NXSS status code.

Hard rules - if my existing code breaks one, tell me and fix it, do not work
around it:
- Never send a value that was not measured. When a measurement is not valid,
  send the status and no value.
- Units must equal the catalog units exactly. Convert in the firmware.
- The serial number must be unique per unit and the same at every power-up.
- Nothing is sent before the host says hello; streaming stops on stop and on
  a new hello.
- At least one message per second while streaming.

If one of my measurements has no matching catalog input, stop and say so. Do
not choose a similar input.

Finish with the exact command to check the result
(`python3 tools/nxss_check.py --port <device>`) and what each possible FAIL
would mean for my code.
