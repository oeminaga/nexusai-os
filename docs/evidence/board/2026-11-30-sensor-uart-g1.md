# Board gate G1 — header UART sensor (Orange Pi 5B)

Date written: 2026-11-30. Status: **BOARD-PENDING** — nothing below has been
run on a board. The code was written from the 5B device tree and the Linux
clock driver; QEMU cannot exercise it.

## What is under test

- `bus enable uart0|uart3` (`hw_bus`, `cru_rk3588::enable_uart`,
  `drivers/uart_dw.rs`): clock from the 24 MHz crystal, DesignWare UART
  8N1, pins to function 10.
- `vitals source add uart0-text` and the rest of the sensor path, which QEMU
  already covers (`make test-sensor-uart`).

## Unverified facts to confirm first

| Fact | Source | Risk if wrong |
|---|---|---|
| uart0m2 = GPIO4_A4 (RX), GPIO4_A3 (TX), function 10 | 5B DTS `uart0m2-xfer` | no data; pins stay harmless inputs/outputs of the UART |
| uart3m0 = GPIO1_C0 (RX), GPIO1_C1 (TX), function 10 | 5B DTS `uart3m0-xfer` | same; shares pins with i2c3 / spi4 (refused together) |
| RX/TX order within each pair | mainline pinctrl comments, from memory | swapped wires: no data; swap them |
| Which 26-pin header pins carry these GPIOs | NOT confirmed (see `hw_bus_policy.rs`) | wrong pins wired |
| UART0 base `0xFD890000`, UART3 base `0xFEB60000` | 5B DTS | `bus enable` reports "divisor did not read back" |
| Clock gates and resets | `clk-rk3588.c`, `got-rst-rk3588.c` (cited in `enable_uart`) | same error |

The board's signal level is 3.3 V. Do not connect a 5 V UART.

## Equipment

A USB-to-serial adapter (3.3 V) on a Mac or PC, three jumper wires (TX, RX,
GND), and `tools/nxss_ref_sensor.py`.

## Steps

1. Confirm from the board manual or silkscreen which header pins are
   GPIO4_A3 / GPIO4_A4 (uart0). Record them here.
2. Boot the 5B image. `bus list` shows `uart0 uart disabled` and
   `uart3 uart disabled (conflicts: i2c3,spi4)`.
3. `bus enable uart0` -> `bus: uart0 enabled at 19200 Hz`. A "divisor did
   not read back" or "line control write refused" message is a FAIL of the
   clock or base facts above: stop and record it.
4. With nothing wired: `vitals source add` ->
   `vitals: no sensor answered on uart0` and `not enabled: uart3`, and the console stays usable.
5. Wire adapter TX -> board RX, adapter RX -> board TX, GND -> GND. On the
   Mac: `stty -f /dev/tty.usbserial-XXXX 19200 raw` then
   `python3 tools/nxss_ref_sensor.py --port /dev/tty.usbserial-XXXX --wire text`.
6. `vitals source add` -> `vitals: found NexusAI Ref oximeter
   serial REF-0001 on uart0`. If nothing answers, swap TX and RX once and retry;
   record which order worked.
7. `vitals source confirm`, wait 3 s, `vitals status` -> `spo2 97 % ok
   sensor`, `pr 72 bpm ok sensor`.
8. `monitor icu_bedside` -> SpO2 and the pleth trace show the sensor's
   values; the footer includes `UNVERIFIED SOURCE`; no alarm. Leave it open
   two minutes, close, then `vitals source list`: record
   `dropped frames`, `values` and `receiver overruns`. Pass = overruns 0.
9. Stop the Python sensor: within about 3 s the list says `no data` and the
   screen shows `---`. Start it again: `streaming` returns with no command.
10. Repeat 5-8 with `--wire binary` and plain `vitals source add`
    (after `vitals source remove`): the form is detected.
11. `bus disable uart0` while streaming -> the source goes `no data`.
12. Optional: `bus enable uart0 freq=115200` and repeat step 8 to measure
    how many overruns the polled receiver takes with a screen open. This
    number decides whether interrupt-driven receive is needed.
13. Reboot with the binding saved and the bus enabled (needs a provisioned
    storage key): the sensor reconnects by itself.

## Result

Not run.
