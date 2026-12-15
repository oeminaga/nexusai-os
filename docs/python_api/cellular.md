# `cellular` — cellular modem driver (SIM / eSIM)

- **Source:** `micropython_port/cellular.py`
- **Import:** `import cellular`
- **Native FFI:** none — this shim imports `_cellular`, which is not registered in `micropython_port/nexusai_mp.c`, and the shim is not embedded in the image (scaffold).
- **Category:** Networking

## Overview

**Scaffold — does not work on any image (2026-10-01).** The shim is written as a thin pass-through to a kernel cellular FFI module that this image does not register, and the shim itself is not embedded, so importing it fails. The method descriptions below document the intended interface only (cellular modems with physical SIM and eSIM, AT engine in the kernel; integer return codes mapped to `True`/`False`, identifiers as `str`, a single `RuntimeError` in `connect()`).

## Constants and module variables

### Status constants (modem state machine)

| Name | Value / Type | Meaning |
|---|---|---|
| `STAT_OFF` | `0` | Modem powered off |
| `STAT_POWERING_ON` | `1` | Modem is powering on |
| `STAT_SIM_READY` | `2` | SIM detected and ready |
| `STAT_SEARCHING` | `3` | Searching for a network |
| `STAT_REGISTERED` | `4` | Registered on the network |
| `STAT_CONNECTED` | `5` | Data connection established |
| `STAT_PDP_ACTIVE` | `6` | PDP context (data session) active |
| `STAT_SIM_LOCKED` | `7` | SIM is PIN-locked |
| `STAT_SIM_NOT_INSERTED` | `8` | No SIM inserted |
| `STAT_ERROR` | `9` | Modem error state |

### SIM type constants

| Name | Value / Type | Meaning |
|---|---|---|
| `SIM_PHYSICAL` | `0` | Physical SIM card |
| `SIM_ESIM` | `1` | eSIM |
| `SIM_NONE` | `2` | No SIM present |

### Network type constants

| Name | Value / Type | Meaning |
|---|---|---|
| `NET_LTE` | `0` | LTE |
| `NET_CAT_M1` | `1` | LTE Cat-M1 |
| `NET_NB_IOT` | `2` | NB-IoT |
| `NET_UMTS` | `3` | UMTS (3G) |
| `NET_EDGE` | `4` | EDGE (2.5G) |
| `NET_GPRS` | `5` | GPRS (2G) |
| `NET_UNKNOWN` | `6` | Unknown network type |

## Functions

### `get_chipset()`
- **Signature:** `get_chipset()`
- **Parameters:** none
- **Returns:** `str` — detected modem chipset name.
- **Errors:** none (kernel-side behavior on missing hardware is opaque to the shim).
- Intended as a convenience wrapper around the native chipset query; avoids creating a `CellularModem` instance.

### `print_status()`
- **Signature:** `print_status()`
- **Parameters:** none
- **Returns:** `None` (prints to console as a side effect).
- **Errors:** none.
- Prints raw modem status directly to the UART.

## Classes

### `CellularModem`

High-level cellular modem interface with SIM / eSIM support. Constructor takes no arguments and does not touch hardware — call `init()` before any other operation.

#### `__init__(self)`
- **Signature:** `CellularModem()`
- **Parameters:** none
- **Returns:** `CellularModem` instance with internal `_initialized` flag set to `False`.

#### `init(self)`
- **Signature:** `init()`
- **Parameters:** none
- **Returns:** `bool` — `True` if the modem initialized successfully.
- **Errors:** Returns `False` on FFI non-zero return (no exception).
- Powers on the modem, probes the chipset, and detects the SIM.

#### `connect(self)`
- **Signature:** `connect()`
- **Parameters:** none
- **Returns:** `bool` — `True` on success (network registration + PDP context activation).
- **Errors:** Raises `RuntimeError('modem not initialized — call init() first')` if `init()` has not succeeded.
- Registers on the network and activates a PDP context (data session).

#### `disconnect(self)`
- **Signature:** `disconnect()`
- **Parameters:** none
- **Returns:** `bool` — `True` on success.
- **Errors:** Returns `False` on FFI non-zero return.
- Deactivates the PDP context.

#### `is_connected(self)`
- **Signature:** `is_connected()`
- **Parameters:** none
- **Returns:** `bool` — `True` if the modem has an active data connection (FFI returns `1`).

#### `status(self)`
- **Signature:** `status()`
- **Parameters:** none
- **Returns:** `int` — current modem status; compare against the `STAT_*` constants.

#### `status_name(self)`
- **Signature:** `status_name()`
- **Parameters:** none
- **Returns:** `str` — human-readable status label (`'off'`, `'powering-on'`, `'sim-ready'`, `'searching'`, `'registered'`, `'connected'`, `'pdp-active'`, `'sim-locked'`, `'sim-not-inserted'`, `'error'`), or `'unknown'` for unrecognized values.

#### `sim_type(self)`
- **Signature:** `sim_type()`
- **Parameters:** none
- **Returns:** `int` — detected SIM type; compare against the `SIM_*` constants.

#### `sim_type_name(self)`
- **Signature:** `sim_type_name()`
- **Parameters:** none
- **Returns:** `str` — `'physical'`, `'eSIM'`, `'none'`, or `'unknown'` for unrecognized values.

#### `signal(self)`
- **Signature:** `signal()`
- **Parameters:** none
- **Returns:** `int` — signal strength in dBm.

#### `ip(self)`
- **Signature:** `ip()`
- **Parameters:** none
- **Returns:** `str` — assigned IP address in dotted-decimal notation.

#### `network_config(self)`
- **Signature:** `network_config()`
- **Parameters:** none
- **Returns:** `tuple` of three `str` — `(ip, gateway, dns)` in dotted-decimal notation.

#### `imei(self)`
- **Signature:** `imei()`
- **Parameters:** none
- **Returns:** `str` — modem IMEI.

#### `iccid(self)`
- **Signature:** `iccid()`
- **Parameters:** none
- **Returns:** `str` — SIM ICCID.

#### `chipset(self)`
- **Signature:** `chipset()`
- **Parameters:** none
- **Returns:** `str` — detected chipset name.

#### `set_apn(self, apn)`
- **Signature:** `set_apn(apn)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `apn` | `str` | — | Access Point Name for the data connection (e.g. `'internet'`) |
- **Returns:** `bool` — `True` on success.
- **Errors:** Returns `False` on FFI non-zero return.
- Must be set before `connect()` for data connectivity.

#### `enter_pin(self, pin)`
- **Signature:** `enter_pin(pin)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `pin` | `str` | — | SIM PIN code |
- **Returns:** `bool` — `True` on success.
- **Errors:** Returns `False` on FFI non-zero return.
- Needed when `status()` is `STAT_SIM_LOCKED`.

#### `send_sms(self, number, message)`
- **Signature:** `send_sms(number, message)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `number` | `str` | — | Destination phone number in international format (e.g. `'+1234567890'`) |
  | `message` | `str` | — | SMS text body |
- **Returns:** `bool` — `True` on success.
- **Errors:** Returns `False` on FFI non-zero return.

#### `esim_count(self)`
- **Signature:** `esim_count()`
- **Parameters:** none
- **Returns:** `int` — number of downloaded eSIM profiles.

#### `esim_activate(self, index)`
- **Signature:** `esim_activate(index)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `index` | `int` | — | eSIM profile index (0-based) |
- **Returns:** `bool` — `True` on success.
- **Errors:** Returns `False` on FFI non-zero return.

#### `print_status(self)`
- **Signature:** `print_status()`
- **Parameters:** none
- **Returns:** `None` (prints to console as a side effect).
- Prints modem status to the console (same FFI call as the module-level `print_status()`).

#### `__repr__(self)`
- **Signature:** `__repr__()`
- **Parameters:** none
- **Returns:** `str` — e.g. `CellularModem(chipset=..., status=..., sim=...)` with human-readable status and SIM names.

## Example

From the module docstring:

```python
import cellular

modem = cellular.CellularModem()
modem.init()
modem.set_apn('internet')
modem.connect()

print(modem.is_connected())
print(modem.ip())
print(modem.signal())
print(modem.imei())
print(modem.iccid())

# eSIM profile management
print(modem.esim_count())
modem.esim_activate(0)

# SMS
modem.send_sms('+1234567890', 'Hello from NexusAI OS')

modem.disconnect()
```
