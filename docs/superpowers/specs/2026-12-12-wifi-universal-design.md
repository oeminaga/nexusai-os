# Wi-Fi for all major vendors — design, step 1

Date: 2026-12-12. Status: direction approved by the owner 2026-12-12 ("y" to
the four-step order below); this text itself is not yet reviewed. Nothing
here is built. Vendor and chip facts in section 3 are from the author's
knowledge of the chip families and their Linux drivers and were NOT checked
against current datasheets - verify each row before it becomes a plan.

## 1. Intent

The owner asked for Wi-Fi "as a universal driver" covering all major
vendors. No standard is shared by Wi-Fi chips, so one driver cannot do it.
What can be universal is the architecture: one Wi-Fi device interface, one
supplicant, one firmware store, a small number of chip-family backends, and
one USB Ethernet class driver that covers every chip we never write a
backend for.

This document designs STEP 1 only and fixes the interfaces the later steps
plug into.

## 2. What exists today

- `src/kernel/net.rs` drives exactly one NIC, chosen at COMPILE time:
  `type NicDevice` is `net_gmac_rk3588::GmacNet` on the 5B and
  `net_virtio::VirtioNet` everywhere else. The contract is informal:
  `probe()`, a public `mac`, `send_frame`, `recv_frame`, `ETH_MTU`.
- `src/drivers/wifi_rk3588.rs` (2,357 lines, feature `wifi-rk3588`): SDIO
  CMD52/CMD53 scaffold for RTL8852BS / AP6256 / AIC8800, a WPA2-PSK
  handshake scaffold with its own `pbkdf2_sha1` / `prf_sha1`, and
  detection-only for the 5B's PCIe AP6275P. No frame has ever moved. Console
  `wifi status|scan|connect`; `wifi configure` is kept out of history.
- `src/drivers/usb_xhci.rs`: enumeration, HID interrupt IN, and a bulk /
  isochronous IN streaming path that serves UVC only. There is no general
  bulk OUT path and no class-driver registration.
- `src/kernel/usb_cdc_acm.rs`: pure recognition leaf for CDC ACM (serial),
  no glue.
- No PCIe host driver on RK3588.
- Crates already in the tree: `hmac`, `sha1`, `pbkdf2`, `aes`, `aes-gcm`,
  `p256`.
- QEMU offers `usb-net` (CDC-ECM) on `qemu-xhci`, so the class driver can be
  tested without a board.

## 3. Vendors and the route for each

| Vendor | Typical parts | Kind | Buses | Route |
|---|---|---|---|---|
| Broadcom / Infineon / Synaptics | AP6256, AP6275P (5B), CYW43455 (Raspberry Pi) | FullMAC | SDIO, PCIe, USB | native backend (steps 2, 3) |
| NXP (ex-Marvell) | 88W8997, IW416, IW61x | FullMAC | SDIO, PCIe, USB | native backend (step 4) |
| AIC Semi | AIC8800 | FullMAC | SDIO, USB | native backend (step 4) |
| Espressif | ESP32 hosted firmware | FullMAC-like | SPI, SDIO, UART | native backend, later |
| Microchip, Silicon Labs | WILC1000/3000, WF200 | FullMAC | SPI, SDIO | native backend, later |
| Realtek | RTL8822CS, RTL8852BS/BE, most USB dongles | SoftMAC | SDIO, PCIe, USB | bridge only |
| MediaTek | MT7921/MT7922, MT76xx | SoftMAC with offload | PCIe, USB, SDIO | bridge only |
| Qualcomm Atheros | QCA9377, QCA6174, WCN68xx | SoftMAC, heavy firmware | SDIO, PCIe, USB | bridge only |
| Intel | AX200/AX210, BE200 | SoftMAC | PCIe | bridge only |
| Texas Instruments | WiLink 8, CC33xx | SoftMAC | SDIO | bridge only |

FullMAC: the chip firmware scans, associates and usually runs the WPA
handshake; the host sends commands and exchanges Ethernet frames. SoftMAC:
the host runs the 802.11 layer (aggregation, rate control, power save). A
native SoftMAC stack is OUT OF SCOPE for every step: it costs more than all
of the rest together. "Bridge only" = the USB Ethernet class driver of this
step, or a Wi-Fi bridge on the wired port.

## 4. The four steps

1. Runtime NIC selection, Wi-Fi device interface, supplicant (WPA2-PSK),
   USB Ethernet class driver. THIS DOCUMENT.
2. Broadcom FullMAC backend over SDIO (needs a real SDIO host path and a
   board with an SDIO module; the 5B has none).
3. RK3588 PCIe host driver, then the Broadcom backend over PCIe for the 5B's
   AP6275P. The PCIe host driver also unblocks the SSD collector
   (`io_store_dev.rs`).
4. NXP and AIC8800 backends; WPA3-SAE and 802.1X / EAP-TLS in the
   supplicant.

## 5. Step 1 design

### 5.1 Runtime NIC selection (`net_dev.rs`, pure leaf + `net.rs` change)

`net.rs` stops naming one driver type. A small object-safe trait replaces
the informal contract:

```
trait NetDev {
    fn mac(&self) -> [u8; 6];
    fn mtu(&self) -> usize;
    fn link(&mut self) -> LinkState;      // Down | Up { mbps: Option<u32> }
    fn send_frame(&mut self, frame: &[u8]) -> bool;
    fn recv_frame(&mut self, buf: &mut [u8]) -> Option<usize>;
}
```

- Existing drivers (`GmacNet`, `VirtioNet`) implement it unchanged in
  behaviour.
- ONE active interface at a time in step 1. No routing between interfaces,
  no bonding. Selection policy lives in a pure function
  (`net_dev::choose(candidates, saved) -> Choice`): wired with link wins,
  else the saved choice, else the first present. Host-tested.
- `ETH_MTU` stays a constant equal to the largest backend MTU (1500); the
  per-device `mtu()` only ever lowers it.
- The DHCP lease, ARP table and open connections are dropped on a switch;
  the interaction log gets one `net-switch` row. A switch never happens
  with a medical listener connection open unless the operator typed it.
- Console: `net use <wired|usb0|wlan0|auto>`, `net status` names the active
  device. Operator-only (agent origin refused), audited `net/interface`
  ConfigChange.

Risk: `net.rs` is the path every listener and the SSH server use. The
change is mechanical (`net.device.send_frame` call sites keep their shape)
and is gated by the existing QEMU network tests (`test-cli`, `test-sftp`,
`test-medical-e2e`) plus the 5B wired check before anything else lands.

### 5.2 USB Ethernet class driver

Pure leaves (host-tested, fuzzed):

- `usb_cdc_net.rs`: descriptor recognition for CDC-ECM (class 02/06/00) and
  CDC-NCM (02/0D/00), the Ethernet functional descriptor (MAC string index,
  max segment size), the NCM parameter block, NTB16 framing: build one
  transfer block from queued frames, parse a received block into frames with
  every offset and length checked against the block. Stable refusal codes
  `UN01`..; fuzz target `usb_ncm_block`.
- RNDIS is recognised and NAMED but not driven in step 1 (it is the default
  of many Android tethers; add it only if a device the owner needs has no
  ECM/NCM mode).

Glue:

- `usb_xhci.rs` gains a general bulk IN/OUT endpoint pair per claimed
  interface (the UVC ring code is the model; bulk OUT is new) and an
  interrupt IN endpoint for the CDC notification (link up/down, speed).
- `drivers/net_usb.rs` implements `NetDev` on top. Polled from the main
  loop like the other NICs; no module code in the ISR.
- Unplug: link goes Down, the interface stays selected and reports
  `no device`; replug of the SAME device (vendor, product, MAC) resumes; a
  different one needs the operator (`net use`), like `sensor-changed`.
- Feature `net-usb`, default-off until a board run; in no board bundle at
  first.

The bridge is an UNTRUSTED network segment: nothing changes in TLS, mTLS,
the firewall or zero-trust policy. The Wi-Fi key lives in the bridge, never
on the device; joining a network is configured on the bridge.

### 5.3 Wi-Fi device interface (`wifi_dev.rs`)

Fixed now so steps 2-4 only add backends:

```
trait WifiDev: NetDev {
    fn caps(&self) -> WifiCaps;            // bands, WPA offload, SAE offload
    fn scan(&mut self, out: &mut ScanList) -> Result<(), WifiErr>;
    fn join(&mut self, net: &JoinParams) -> Result<(), WifiErr>;
    fn leave(&mut self);
    fn state(&mut self) -> WifiState;      // Idle | Joining | Keys | Up | Failed(code)
    fn set_keys(&mut self, keys: &LinkKeys) -> Result<(), WifiErr>;
    fn set_country(&mut self, cc: [u8; 2]) -> Result<(), WifiErr>;
}
```

- Station mode only. No access point, no monitor mode, no concurrent
  STA+AP: a medical device does not offer a network.
- EAPOL frames (EtherType 0x888E) are delivered to the supplicant, never to
  the IP stack, and data frames are dropped until `state() == Up`.
- No backend exists in step 1. A test-only `WifiDev` (feature
  `fault-injection`, QEMU only) that plays a fixed access point is what the
  supplicant and console are tested against.

### 5.4 Supplicant (`wifi_supp.rs`, pure leaf)

- WPA2-PSK only in step 1: PMK = PBKDF2-HMAC-SHA1 (the `pbkdf2` crate, not
  the hand-written copy in `wifi_rk3588.rs`), PTK derivation, the 4-way
  handshake as a sans-IO state machine (frame in, frame/keys out, `now_ms`
  passed in), group-key update, replay counter, MIC check in constant time,
  key material zeroized.
- WEP, TKIP and open networks are refused. WPA2 with AES-CCMP is the floor.
- Chips that run the handshake in firmware get the PMK through `set_keys`
  and the state machine is skipped; the decision comes from `caps()`.
- Host tests against published IEEE 802.11i test vectors for the PMK/PTK
  and a recorded handshake.
- WPA3-SAE and EAP-TLS are step 4. Until then the console says plainly that
  an enterprise network is not supported.

### 5.5 Credentials and console

- `wifi status|scan|join <ssid>|leave|forget <ssid>|country <cc>`. The
  passphrase is asked on its own line with echo off; it never appears in
  history, the console tee, the interaction log or an audit row.
- Stored as the PMK, not the passphrase, in `/etc/agentic/wifi.conf`
  (`end`-terminated, kernel-write-only path), which is only as protected as
  the filesystem key: with the default per-boot random key the network must
  be re-entered after a reboot. That is stated at `wifi join`.
- Operator-only; agent origin refused; audited `net/wifi` ConfigChange
  (SSID and result, never the key).
- The old `wifi connect <ssid> <password>` form is removed (a secret on the
  command line).

### 5.6 Firmware store (interface only in step 1)

`/opt/nxfirmware/<vendor>/<file>` with a signed manifest (NXSC, the
device's ConfigVerify key) carrying each blob's sha256 and licence id. A
backend asks the store for a blob by name and gets nothing unless the hash
matches. No blob is ever compiled into the kernel image (GPL-2.0-only
kernel, vendor-licensed firmware as separate files). Step 1 ships the
parser and its tests; no blob.

## 6. What step 1 does NOT give

- No native Wi-Fi chip works. Wi-Fi is reachable only through a USB
  Ethernet bridge (or a bridge on the RJ45 port, which needs no code).
- The 5B's built-in AP6275P stays detection-only until step 3.
- Ordinary USB Wi-Fi dongles (Realtek, MediaTek) do not work and are not
  planned.

## 7. Compliance and evidence

- New UCF control entries for the wireless interface and the credential
  store (ids to be assigned in `docs/compliance/UCF.md`, then
  `ucf_export.py --emit`).
- A radio is a new external surface: interaction-log hook with identifiers
  and counts only (BSSID, channel, result), per the LOG-007 rule.
- Regulatory domain is configuration, default "world-safe" channels until
  `wifi country` is set.
- A product with a radio needs wireless coexistence evidence for the
  medical file; that is an owner item, not code.

## 8. Tests

- Host: `net_dev` choice table; `usb_cdc_net` descriptors and NTB framing
  (+ fuzz); `wifi_supp` vectors and handshake; firmware manifest parser.
- QEMU: `make test-net-usb` - `qemu-xhci` + `usb-net`: enumerate, DHCP over
  the USB interface, SSH in, unplug/replug, `net use` refusal from agent
  origin. `make test-wifi-supp` - the test-only access point: join, wrong
  passphrase, group rekey, passphrase absent from every log.
- Board: 5B with a USB Ethernet bridge on the USB 3 port; wired regression
  first. Gate file `docs/evidence/board/2026-12-12-net-usb-g1.md`.

## 9. Open questions for the owner

1. RNDIS: is there a specific bridge or phone that must work and has no
   ECM/NCM mode?
2. Is re-entering the Wi-Fi passphrase after every reboot acceptable under
   the default per-boot filesystem key, or should Wi-Fi require the
   provisioned-key build?
3. Is enterprise Wi-Fi (EAP-TLS) needed before step 2, i.e. should it move
   from step 4 into step 1?
