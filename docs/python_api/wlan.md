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
present. On the Orange Pi 5 Plus (2026-12-20) the same class drives the
RTL8852BE station that the console's `wifi` verbs use: `connect()` waits and
raises `JoinError` with a plain reason, and `info()` reports the state.
`config('ssid'|'channel'|'rssi')` read it; they are `None` on other radios.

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
| `SEC_WPA_WPA2` / `SEC_WPA2_WPA3` | `5` (int) | Mixed mode (on the 5 Plus: WPA2/WPA3) |
| `SEC_ENTERPRISE` | `6` (int) | 802.1X; join from the console (`wifi enterprise`) |
| `SEC_UNSUPPORTED` | `7` (int) | A mode the station does not join |
| `PHASES` | tuple of str | Station phases reported by `info()` |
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

#### `connect(ssid, password=None, wait=True, timeout=30)`

- **Signature:** `connect(ssid, password=None, wait=True, timeout=30, save=False)`
- **Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `ssid` | str or bytes | (required) | Network name |
| `password` | str or bytes or `None` | `None` | Password; `None` or empty for an open network |
| `wait` | bool | `True` | Return only once the device is online; `False` only starts the join |
| `timeout` | number | `30` | Seconds to wait (60 at most) |
| `save` | bool | `False` | Join this network again after every restart (since 2026-12-30; saved once the join worked, with `wait=False` after `wait()`). `forget()` removes it and returns `True` when one was saved |

- **Returns:** `True` once online (`wait=True`) or once the join was started (`wait=False`).
- **Errors:** `OSError` when the join cannot be started (no radio, a name or password of the wrong length, or the script is not allowed: joining needs the `Wifi` capability, which scripts run from the console hold since 2026-12-30 and a signed app gets with `wifi` in its manifest, and a script acting for the agent may leave and join a network since 2026-12-30, with a password only while no remote model is in use, never with `save=True`). `JoinError` when `wait=True` and the device did not get online.
- On the Orange Pi 5 Plus this drives the RTL8852BE station (board-unverified). The password is kept in memory only, unless `save=True`: then it is in a file only the kernel reads. Saving from a script is not tested on a board.

#### `wait(timeout=30)`

- **Returns:** `True` once online. Raises `JoinError` otherwise.
- Follows a join started with `connect(..., wait=False)`. The kernel runs the network and the DHCP client while it waits; a loop of `time.sleep()` does not get an address.

#### `info()`

- **Returns:** `dict` on the Orange Pi 5 Plus, `None` on other radios. Keys: `phase` (one of `wlan.PHASES`), `online` (joined and has an address), and while joined `ssid`, `bssid`, `channel`, `rssi`, `security`.
- Read-only; allowed for a script acting for the agent.

### `JoinError`

Subclass of `OSError`. `str(e)` is a sentence saying why the join did not work and what to try (the same text the console prints). `e.code` is `1` (joined, no address), `2` (failed) or `3` (timed out).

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
