# WiFi driver design note for Orange Pi 5 (RK3588) — scaffold

## Overview
Design note for the RK3588 WiFi scaffold (`src/drivers/wifi_rk3588.rs`: "WPA2-PSK 4-way handshake scaffold"). It has no working data path, is not integrated with the IP stack, and the Orange Pi 5B's AP6275P is PCIe-attached, which this SDIO scaffold does not drive.

## Implementation Summary

### 1. Hardware Driver (`src/drivers/wifi_rk3588.rs`)
- **Chipset Support**: RTL8852BS, AP6256 (BCM43456), AIC8800
- **Hardware Interface**: SDIO3 bus (0xFE2D_0000), GPIO4 power control
- **Features**:
  - Power management (GPIO4_C2 for WiFi_REG_ON)
  - SDIO3 initialization
  - Chipset auto-detection via device ID
  - AP scanning (scaffold ready for firmware integration)
  - WPA/WPA2/WPA3 connection handling
  - Network configuration (IP/gateway/netmask/DNS)
  - MAC address management
  - Status reporting

### 2. Python WLAN Module (`micropython_port/wlan.py`)
- **MicroPython-compatible API** following ESP32/ESP8266 pattern:
  ```python
  from wlan import WLAN, IF_STA, IF_AP

  # Initialize WiFi in station mode
  wifi = WLAN(IF_STA)

  # Scan for networks
  networks = wifi.scan()  # [(ssid, bssid, channel, rssi, security), ...]

  # Connect to AP
  wifi.connect("MyNetwork", "password")

  # Check connection
  if wifi.isconnected():
      config = wifi.ipconfig('all')
      print(f"IP: {config['ip']}, Gateway: {config['gateway']}")

  # Get MAC address
  mac = wifi.mac()  # Returns 6 bytes
  ```

### 3. Native Module Integration
- **C FFI Bridge** (`micropython_port/nexusai_mp.c`):
  - Module `_wlan` with 11 native functions
  - Functions: `init`, `set_mode`, `scan`, `connect`, `disconnect`, `status`, `is_connected`, `network_config`, `mac_address`, `chipset`, `print_status`

- **Rust FFI Implementation** (`src/kernel/python.rs`):
  - 11 `#[no_mangle] extern "C"` functions
  - Feature-gated with `#[cfg(feature = "wifi-rk3588")]`
  - Stub implementations for non-RK3588 platforms

### 4. Build System Integration
- ✓ **Cargo.toml**: Added `wifi-rk3588 = []` feature flag
- ✓ **gen_headers.py**: Added `('wlan.py', 'wlan_src')` to MODULES list
- ✓ **Makefile**: Added `$(BUILD)/wlan_src.h` dependency
- ✓ **nexusai_mp.c**:
  - `#include "wlan_src.h"`
  - Added `wlan` to `mp_import_stat()` and `mp_lexer_new_from_file()`
  - Full `_wlan` native module registration with `MP_REGISTER_MODULE`

### 5. Files Modified/Created

**Created:**
- `src/drivers/wifi_rk3588.rs` (552 lines)
- `micropython_port/wlan.py` (203 lines)
- `tests/python/test_cv2_smoke.py` (152 lines, cv2 test suite)

**Modified:**
- `Cargo.toml`: Added wifi-rk3588 feature
- `src/drivers/mod.rs`: Added `pub mod wifi_rk3588`
- `src/kernel/python.rs`: Added 11 WiFi FFI functions (+300 lines)
- `micropython_port/gen_headers.py`: Added wlan to MODULES
- `micropython_port/Makefile`: Added wlan_src.h dependency
- `micropython_port/nexusai_mp.c`: Added wlan include, import hooks, and native module (+200 lines)

## Current Status

No Wi-Fi network has been joined with this code on any board. The items below
describe what is compiled in, not a working connection.

- ✅ **Build**: Compiles successfully (release mode)
- ✅ **Embedding**: `wlan_src.h` generated in MicroPython build
- ✅ **Python API**: WLAN class importable via `from wlan import WLAN`
- ✅ **Native Module**: `_wlan` registered with MicroPython runtime
- ⚠️ **Firmware**: Vendor firmware blob integration deferred (scaffold ready)

## Testing

`wifi-rk3588` is not a default feature. The RK3588 board bundles enable it
(for example `board-orangepi-5b`). On the 5B the calls below only report that
the module was detected: there is no data path (see *Orange Pi 5B OEM module*).

```bash
# Build with WiFi support
cargo build --release --target aarch64-unknown-none --features board-orangepi-5b

# Test in Python REPL
python
>>> from wlan import WLAN, IF_STA
>>> wifi = WLAN(IF_STA)
>>> networks = wifi.scan()
>>> print(f"Found {len(networks)} networks")
>>> wifi.connect("TestNetwork", "password")
>>> wifi.isconnected()
```

## Architecture

```
┌─────────────────────────────────────────────┐
│  Python Layer (wlan.py)                     │
│  ├─ WLAN class (scan, connect, ipconfig)    │
│  └─ Calls _wlan native module               │
└──────────────────┬──────────────────────────┘
                   │ FFI
┌──────────────────▼──────────────────────────┐
│  Native Module (_wlan in nexusai_mp.c)       │
│  ├─ root_wlan_* extern "C" functions      │
│  └─ MicroPython object marshalling          │
└──────────────────┬──────────────────────────┘
                   │ Rust FFI
┌──────────────────▼──────────────────────────┐
│  Rust WiFi Driver (wifi_rk3588.rs)          │
│  ├─ SDIO3 hardware control                  │
│  ├─ GPIO power management                   │
│  ├─ Chipset auto-detection                  │
│  └─ WPA supplicant logic (scaffold)         │
└──────────────────┬──────────────────────────┘
                   │ MMIO
┌──────────────────▼──────────────────────────┐
│  RK3588 Hardware                             │
│  ├─ SDIO3 Controller (0xFE2D_0000)          │
│  ├─ GPIO4 (0xFEC5_0000) - WiFi power        │
│  └─ WiFi Chipset (RTL8852BS/AP6256/AIC8800) │
└─────────────────────────────────────────────┘
```

## Supported Chipsets

| Chipset | Standard | Interface | Vendor | Status |
|---------|----------|-----------|--------|--------|
| RTL8852BS | WiFi 5 + BT 5.0 | SDIO | Realtek | Detected |
| AP6256 | WiFi 5 + BT 5.0 | SDIO | Ampak/Broadcom | Detected |
| AIC8800 | WiFi 4 + BT | SDIO | AI-Thinker | Detected |
| AP6275P (BCM43752) | WiFi 6 + BT 5.0 | **PCIe** (pcie@fe190000) | Ampak/Broadcom | Detected — data path pending |

### Orange Pi 5B OEM module (AP6275P)

The 5B's soldered-on WiFi is **PCIe-attached** (5B DTS `wifi@0,0` under
`pcie@fe190000` "pcie2x1l2", compatible `pci14e4,449d` = Broadcom BCM43752
FullMAC) — it is NOT on SDIO3, so the SDIO data path in this driver does not
apply to it. `probe_chipset()` detects it by bringing up the PCIe1L2 root
complex clocks/LTSSM (`cru_rk3588::enable_pcie1l2`) and polling for link-up;
`wifi scan`/`wifi connect` report "detected but FullMAC data path not
implemented" rather than pushing SDIO frames at a bus the module is not on.
The previous hardcoded fallback in `sdio_read_device_id()` (claiming an
RTL8852BS whenever the CIS walk failed — i.e. always, on a 5B) has been
removed: an empty SDIO bus now honestly reports "no hardware".

Remaining work for full AP6275P support: RK3588 DWC root-complex driver
(iATU, MSI, combphy init), BCM43752 firmware + NVRAM download, and the
brcmfmac-class FullMAC command/data protocol.

## Future Enhancements
1. **Vendor Firmware Integration**: Load RTL8852BS/AP6256 firmware blobs
2. **WPA Supplicant**: Full 4-way handshake implementation
3. **AP Mode**: Hotspot functionality with DHCP server
4. **AP6275P FullMAC stack**: PCIe RC driver + BCM43752 firmware protocol (see above)
5. **Power Saving**: Implement 802.11 power save modes
6. **Wake-on-WLAN**: GPIO interrupt handling

## References
- RK3588 TRM: SDIO3 controller registers (Chapter 15)
- RTL8852BS datasheet: Realtek WiFi 5 combo module
- ESP32 MicroPython: network.WLAN API compatibility
