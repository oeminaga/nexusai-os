# Bluetooth Low Energy

Status, 2026-12-19: the stack runs and is tested on the host and in QEMU
against a simulated controller. On 2026-12-30 the radio of an Orange Pi 5
Plus (RTL8852BE) came up for the first time: hub, patch download and a scan
that heard 17 devices, one run. The same day it connected to a
Mac acting as a heart rate sensor, read a value and received notifications, from
the console and from Python. **Pairing has not been tried on a board** (see "The USB path on the Orange Pi 5 Plus"). Nothing here is qualified by
the Bluetooth SIG and nothing here is a claim of conformance.

## What it is

The device is a BLE **central**: it scans, connects to peripherals (sensors,
scales, cuffs, beacons) and talks GATT to them as a client.

| Part | Where | Tested |
| --- | --- | --- |
| Host stack: HCI, L2CAP, Security Manager, ATT/GATT client | `crates/nxbt` (`no_std`, no allocation, no dependency, no `unsafe`) | host: `make test-bt-host` |
| Simulated controller + one peripheral ("NX-HRM") | `crates/nxbt/src/sim.rs` (feature `sim`) | used by both test layers |
| Realtek patch container and download sequence | `crates/nxbt/src/rtl.rs` | host, incl. the real `rtl8852bu_fw.bin` with `RTL_BT_FW=<file>` |
| USB transport framing (class E0/01/01, event / ACL reassembly) | `crates/nxbt/src/usb.rs` | host |
| Signed policy: which sensors, how strict | `crates/nxmdm/src/bluetooth.rs`, `src/kernel/bt_policy.rs` | host, QEMU: `make test-bt-policy` |
| Service: switch, bonds, pump, blocking calls | `src/kernel/bt_svc.rs` | QEMU: `make test-bt` |
| Console verb `bt` | `src/kernel/bt_cli.rs` | QEMU |
| Python module `bluetooth` | `micropython_port/bluetooth.py`, `src/kernel/bt_ffi.rs` | QEMU |
| USB host-controller path | `src/drivers/bt_usb.rs`, `src/drivers/usb_xhci_tree.rs` | Orange Pi 5 Plus, 2026-12-30 |

Left out on purpose: Bluetooth Classic (audio, HID, serial port), the
peripheral role, LE Audio, extended advertising, L2CAP channels other than
ATT and SMP, a GATT server.

## Security rules

- **LE Secure Connections only.** A device that offers only legacy pairing,
  or a key shorter than 16 bytes, is refused. Pairing methods: Numeric
  Comparison, Passkey Entry (either side shows), Just Works.
- **Just Works is reported as what it is**: the link is encrypted, but
  nothing proved the other end is the device you meant. `bt status` and
  `bt bonds` say "paired without a code" for such a link.
- **Off** until the site's signed management profile says `bluetooth on` (no
  sign-in at the device; [mdm.md](mdm.md#bluetooth)) or, on a device without such a
  profile, an Admin types `bt on --by <admin> <password> <code>`.
  The choice is saved in `/etc/agentic/bt/bt.conf`. `make flash BT=1` bakes
  "on" for a device whose files do not survive a reboot.
- **Who may do what**

  | Action | Who |
  | --- | --- |
  | `bt status`, `devices`, `bonds` | anyone at a console, and the agent |
  | scan, connect, list, read, write, notifications | the operator at the local console; a device script with the `Bluetooth` capability while Bluetooth is on (console scripts hold it, a signed app needs the `bluetooth` grant); since 2026-12-30 the agent too, at the local console and in a script it wrote, but only on connections it opened itself (all but scan and the lists need autonomy `full` or a typed yes; a value is withheld from it while a remote model is in use); never a remote session |
  | `bt on`, `bt off`, `bt forget` | Admin sign-in at the local console; never the agent. An app with `bluetooth-manage` can do the same from Python |
  | `bt pair` with a sign-in | Admin at the local console |
  | `bt confirm`, `bt passkey`, and `bt pair` without a sign-in | a line a person types at the local console; never a command file or `watch`. Since 2026-12-30 also the agent, for a device it connected itself, with the rights of an app (under a signed policy: what staff may pair) and never with a sign-in. Nobody compares digits the agent confirms: such a pairing is saved as "paired without a code", and where a signed policy needs a code a person types `bt confirm`. Refused while a remote model is in use |

- **A signed policy changes that table.** A management profile can list the
  site's sensors and set a level (`high`, `standard`, `basic`). Staff then pair
  a listed sensor with `bt pair <c>`, without a sign-in; at `high` nothing else
  can be used at all, also not by an Admin. `bt status` shows the policy, and a
  refusal says `refused by policy` with the reason. Levels, limits and how to
  introduce it: [mdm.md](mdm.md#bluetooth). A device without a policy works as
  described here.
- **A link that loses its encryption** no longer counts as paired, a repeated
  pairing that fails included.

- A new pairing is always the operator's act. A peripheral that asks for
  security without a saved pairing only causes a console notice. A saved
  pairing the peripheral no longer accepts is reported and never replaced
  silently.
- **A saved pairing is never replaced.** The identity a device names
  during pairing is its own claim. It is accepted only when it is the
  address the device is connected with, or the device's private address
  resolves with the key it sent; and when a pairing is already saved under
  that identity, the new one is dropped, the link is closed and the
  operator decides with `bt forget`.
- **Keys.** Saved pairings (link keys) are in `/etc/agentic/bt/bonds.db`, a
  kernel-only file: no console verb, SFTP session or script reads it. Under
  the default per-boot file-system key the file does not survive a reboot,
  so pairings are then per boot.
- **Logs.** `on`, `off`, pairing results and `forget` are audit rows
  (`bluetooth/switch`, `bluetooth/bond`) holding a fixed word, never an
  address or a value. The interaction log gets one row per link event.
  Values read from a device and notifications are printed without the
  console log copy and are never audited: a sensor value may be patient
  data. Names from the air have their control characters replaced before
  they are printed.
- The 30-second ATT and pairing timeouts of the specification drop the link.

A reading that arrives over Bluetooth has **no path into the vitals bus or
any alarm**. Connecting a medical sensor this way is future work with its
own review (the sensor-source rules: unverified origin, never an alarm).

## Console

```
bt on --by lab <password> <code>
bt scan 5
bt connect #1                      (or an address aa:bb:cc:dd:ee:ff)
bt services 0
bt chars 0
bt read 0 3
bt pair 0 --by lab <password> <code>
bt confirm 0 yes                   (when both devices show the same six digits)
bt subscribe 0 7                   (7 = the 2902 descriptor after the characteristic)
bt notes
bt forget aa:bb:cc:dd:ee:ff --by lab <password> <code>
bt off --by lab <password> <code>
```

`<c>` is the connection number `bt status` shows. Up to 2 connections,
8 saved pairings, 32 scan results, 64 waiting notifications (older ones are
dropped and counted).

## Python

Start with [Use Bluetooth from Python](bluetooth-python.md): step by step, with two
example apps. All functions: [module reference](../python_api/bluetooth.md). A script can scan, connect, read, write
and receive notifications while Bluetooth is on. Since 2026-12-30 an app can also
switch the radio, pair and forget a pairing (right `bluetooth-manage` for a signed
app); the agent and a script it wrote can scan, connect, read, write and pair a
device they connected, but never switch the radio or forget a pairing, and under a signed policy
an app pairs only what staff may pair.

## Build features

| Feature | Meaning |
| --- | --- |
| `bluetooth` | stack + service + `bt` verb + Python module; no transport by itself |
| `bt-sim` | QEMU bench: the simulated controller as the transport. Refuses to build with `soc-rk3588` |
| `bt-usb` | USB controller transport + the embedded Realtek patch. In no Cargo board bundle; added by the 5 Plus image recipes |

`make stage-rtl8852bu-fw` fetches the patch file from linux-firmware into
`.state/rtl_bt/` and checks its sha256; it is never committed. A `bt-usb`
build without it reports "this image carries no patch for the controller".

## The USB path on the Orange Pi 5 Plus

One board run, 2026-12-30: hub with 4 ports, `0bda:b85b` on hub port 1, 259
commands sent (patch included), none failed, 17 devices in a 10 s scan, none
with a name. It worked after the USB 2 PHY of this port was taken out of
power-down (SIDDQ, `usb2phy_rk3588::bring_up_otg`); before that the xHCI
reported no connected port.

Connecting, same day, with a Mac as the sensor: 13 of 13 connects worked, all
28 heart rate values of one run arrived. The Mac took 0.96 to 1.94 s for its
first answer after a connect; the kernel waited 2 s, so the first request was
sometimes refused as busy. It now waits as long as the stack does (30 s without
an answer end the link); this change is tested in QEMU only (`fault inject
bt-sim-slow <ms>`). The Mac closed links that stayed idle for a few seconds.

With no hub found, `bt status` prints the hub
supply, the PHY power bit and the line state.

Where the controller sits was read from the board's
schematic (V1.3.1) and from logs of the board's own Linux on 2026-12-19;
the sources are in `reports/Orange Pi 5 Plus Bluetooth USB facts.md`.

- The M.2 card's USB pair is downstream port 1 of the on-board Genesys
  GL3523 hub. The hub's USB 2 half is on a root port of the xHCI at
  0xFC400000. The Bluetooth half of the card is a full-speed device,
  `0bda:b85b`.
- The hub has no power until GPIO3_B7 is high. The mainline device tree
  names that pin `vcc5v0_usb20`; a `bt-usb` build switches it on at boot
  (`usb2phy_rk3588::enable_host_port_supplies`, from the board table).
- GPIO0_C5 is the card's Bluetooth enable in the schematic. No upstream
  device tree names it, so the board table does not carry it and the kernel
  does not drive it; the pad's reset pull-up keeps the radio enabled. If the
  hub answers and its port 1 stays empty, measure this line first.

What runs, in order:

1. `drivers/usb_xhci.rs` finds a hub on the root port and hands it to
   `drivers/usb_xhci_tree.rs`, which declares it a hub to the controller,
   powers its ports and resets a port that holds a device. The rules (hub
   requests, port status bits, slot contexts) are the pure, host-tested
   `drivers/usb_hub_logic.rs`.
2. The device behind the hub gets its own slot, routed through the hub, with
   the hub as its transaction translator. For a Bluetooth controller three
   endpoints are opened: events in, data in, data out.
3. `drivers/bt_usb.rs` sends commands as class control requests and data on
   the bulk OUT endpoint, and puts what arrives back into whole packets.
4. `bt on` then loads the Realtek patch (`nxbt::rtl`). The command sequence
   follows Linux `btrtl.c` as read on 2026-12-19: chip check, ROM version,
   key id (`61 fc 05 10 a4 ad 00 b0`; the older `0d` form is tried when the
   chip refuses the new one), then the download in 252-byte parts.

On the board, `bt status` prints two `bt: usb:` lines: whether a hub was
found, whether a controller is on it, and counts of what was sent and
received. The boot log names each step (`xhci: hub with N ports`,
`xhci: hub port 1 device`, `bluetooth controller on hub port 1`).

Build: `make flash BOARD=orangepi-5-plus`. The 5 Plus images carry the `bt-usb`
feature and the patch file by default; `BT=0` leaves them out (`bt status` then
says "this build has no Bluetooth"). The radio still starts off until a
signed profile or an Admin (`bt on`) switches it on; `BT=1` bakes it on.

## What is missing

1. **A run on the board.** The USB path is written (see "The USB path on
   the Orange Pi 5 Plus" below) and has never met the hardware; QEMU has no
   USB Bluetooth device to stand in for it. `bt-usb` is in no Cargo board
   bundle; the 5 Plus image recipes add it (owner decision 2026-12-19), so
   that card is where the first board log comes from.
2. **Devices behind a hub in general.** The hub code carries exactly one
   device, and only a Bluetooth controller. A keyboard, mouse or camera
   plugged into a hub is named on the console and left alone.
3. Other boards: the 5B and 5 Ultra modules talk HCI over a UART and need
   their own patch download (Broadcom); not started.
4. Resolvable private addresses are resolved for saved pairings; the device
   itself uses its public address (no own-address privacy).
5. No Bluetooth SIG qualification, no radio regulatory work.
