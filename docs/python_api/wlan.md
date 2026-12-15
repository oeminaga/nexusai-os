# `wlan` — WiFi network interface (Orange Pi 5 / RK3588)

- **Source:** `micropython_port/wlan.py`
- **Import:** `import wlan`
- **Native FFI:** `_wlan` (FFI to Rust `src/drivers/wifi_rk3588.rs`)
- **Category:** Networking

## Overview

`wlan` provides a `network.WLAN`-compatible API for WiFi connectivity on the
RK3588 platform (Orange Pi 5 family). It is a thin Python shim over the native
`_wlan` module, which bridges into the kernel's `wifi_rk3588` driver. The
module exposes a `WLAN` class plus convenience functions for chipset
identification and status printing. Per the kernel driver notes, WiFi support
is chipset-dependent: detection covers PCIe-attached AP6275P and SDIO chipsets
(rtl8852bs, ap6256, aic8800), with a `stub` fallback when no hardware is
present. Two `config()` parameters (`channel`, `rssi`) are unimplemented and
return `None` pending native getters.

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `IF_STA` | `0` (int) | Station mode (WiFi client) — default mode |
| `IF_AP` | `1` (int) | Access Point mode (hotspot) |
| `SEC_OPEN` | `0` (int) | No security (open network) |
| `SEC_WEP` | `1` (int) | WEP security |
| `SEC_WPA` | `2` (int) | WPA security |
| `SEC_WPA2` | `3` (int) | WPA2 security |
| `SEC_WPA3` | `4` (int) | WPA3 security |
| `SEC_WPA_WPA2` | `5` (int) | WPA/WPA2 mixed mode |
| `STAT_IDLE` | `0` (int) | Interface idle |
| `STAT_SCANNING` | `1` (int) | Scanning for access points |
| `STAT_CONNECTING` | `2` (int) | Association in progress |
| `STAT_GOT_IP` | `3` (int) | Connected and has IP address |
| `STAT_DISCONNECTED` | `4` (int) | Disconnected |
| `STAT_AUTH_FAIL` | `5` (int) | Authentication failure |
| `STAT_NO_AP_FOUND` | `6` (int) | Target AP not found |
| `STAT_ERROR` | `7` (int) | Generic error |

## Functions

### `get_chipset()`

- **Signature:** `get_chipset()`
- **Parameters:** None.
- **Returns:** `str` — detected WiFi chipset name: `'rtl8852bs'`, `'ap6256'`, `'aic8800'`, or `'stub'`.
- **Errors:** None (returns `'stub'` when no hardware is detected).
- Direct FFI passthrough to `_wlan.chipset()`; useful for capability checks before `scan()`/`connect()`.

### `print_status()`

- **Signature:** `print_status()`
- **Parameters:** None.
- **Returns:** `None` (prints to kernel UART log).
- **Errors:** None.
- Convenience diagnostic; output goes through the kernel's UART logging, not the MicroPython stdout.

## Classes

### `WLAN`

WiFi interface for the RK3588 platform.

#### `__init__(mode=IF_STA)`

- **Signature:** `WLAN(mode=IF_STA)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `mode` | int | `IF_STA` (`0`) | Interface mode: `IF_STA` (station/client) or `IF_AP` (access point) |

- **Returns:** `WLAN` instance.
- **Errors:** None raised in Python; failures surface via `_wlan` native errors.
- The constructor calls `_wlan.init()` and `_wlan.set_mode(mode)` — instantiating the object initializes the native driver.

#### `active(is_active=None)`

- **Signature:** `active(is_active=None)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `is_active` | bool or `None` | `None` | `True` to activate, `False` to deactivate, `None` to query state |

- **Returns:** When `is_active` is `None`, returns `bool` — current active state (the shim calls a `mode` function that the `_wlan` FFI module does not export, so on device this raises AttributeError — PYGUI workstream). Otherwise returns `None`.
- **Errors:** None.
- MicroPython-compatible with `network.WLAN.active()`.

#### `scan()`

- **Signature:** `scan()`
- **Parameters:** None.
- **Returns:** `list` of tuples `(ssid, bssid, channel, rssi, security)` for each visible access point. `security` is a `SEC_*` code.
- **Errors:** None raised in Python; an empty list means no APs found (or hardware absent).
- Direct FFI passthrough to `_wlan.scan()`.

#### `connect(ssid, password=None)`

- **Signature:** `connect(ssid, password=None)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `ssid` | str or bytes | (required) | Network SSID |
| `password` | str or bytes or `None` | `None` | WPA/WEP passphrase; `None` or empty for open networks |

- **Returns:** `bool` — `True` if connection was *initiated* successfully (not necessarily completed; poll `isconnected()` or `status()`).
- **Errors:** None raised in Python.
- `str` inputs are UTF-8 encoded to bytes before the FFI call; `None` password becomes `b''`.

#### `disconnect()`

- **Signature:** `disconnect()`
- **Parameters:** None.
- **Returns:** `None`.
- **Errors:** None.

#### `isconnected()`

- **Signature:** `isconnected()`
- **Parameters:** None.
- **Returns:** `bool` — `True` if connected to an AP and has an IP address.
- **Errors:** None.

#### `status()`

- **Signature:** `status()`
- **Parameters:** None.
- **Returns:** `int` — one of the `STAT_*` codes (`STAT_IDLE` … `STAT_ERROR`).
- **Errors:** None.

#### `ipconfig(key='all')`

- **Signature:** `ipconfig(key='all')`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `key` | str | `'all'` | Selector: `'all'`, `'ip'`, `'gateway'`, `'netmask'`, or `'dns'` |

- **Returns:** For `'all'`, a tuple `(ip, gateway, netmask, dns)` of dotted-quad strings; for the other keys, a single dotted-quad `str`. Octets come from the native `_wlan.network_config()` and are formatted as `a.b.c.d`.
- **Errors:** `ValueError` for an unknown key (`"Unknown ipconfig key: <key>"`).

#### `mac()`

- **Signature:** `mac()`
- **Parameters:** None.
- **Returns:** `bytes` — 6-byte MAC address of the WiFi interface.
- **Errors:** None.

#### `config(param=None)`

- **Signature:** `config(param=None)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `param` | str or `None` | `None` | Parameter name: `'ssid'`, `'mac'`, `'channel'`, or `'rssi'` |

- **Returns:** `'ssid'` → current SSID as `str` (decoded UTF-8), or `None` if not connected; `'mac'` → `bytes`, same as `mac()`; `'channel'` → `None` (**STUB**: native getter not yet implemented, marked TODO); `'rssi'` → `None` (**STUB**: native getter not yet implemented, marked TODO).
- **Errors:** `ValueError` for an unknown param (`"Unknown config param: <param>"`).
- Note: this is a read-only getter — MicroPython's `config()` also supports setting parameters (e.g. `config(ssid=..., password=...)` for AP mode), which this shim does not implement.

#### `__repr__()`

- **Signature:** `__repr__()`
- **Parameters:** None.
- **Returns:** `str` — e.g. `<WLAN mode=STA status=connected>`; mode rendered as `STA`/`AP`, status as a name from `["idle", "scanning", "connecting", "connected", "disconnected", "auth-fail", "no-ap", "error"]`, falling back to `"unknown"` for out-of-range codes.
- **Errors:** None.

## Example

From the module's usage docstring:

```python
import wlan

wifi = wlan.WLAN()            # station mode, initializes the native driver
print(wlan.get_chipset())     # e.g. 'rtl8852bs' or 'stub'
wifi.scan()                   # list of (ssid, bssid, channel, rssi, sec)
wifi.connect('MySSID', 'password')
while not wifi.isconnected():
    pass
print(wifi.ipconfig())        # ('192.168.1.42', '192.168.1.1', '255.255.255.0', '192.168.1.1')
print(wifi.config('ssid'))    # 'MySSID'
```
