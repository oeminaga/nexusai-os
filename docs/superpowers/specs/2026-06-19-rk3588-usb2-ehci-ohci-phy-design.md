# RK3588 USB2 Host: U2 PHY bring-up + OHCI + EHCI — Design

- **Date:** 2026-06-19
- **Status:** Approved (design); pending implementation plan
- **Board:** Orange Pi 5B (RK3588S), bare-metal NexusAI kernel
- **Related:** `usb_hid_rk3588_2026_06_17` memory; `docs/superpowers/plans/2026-06-17-rk3588-usb-hid-keyboard-mouse.md`; existing `src/drivers/usb_xhci.rs`

## 1. Problem & motivation

USB keyboard/mouse work on the **USB-C / `usb3-otg0`** port (xHCI, `0xFC000000`),
which was brought up on 2026-06-17. They do **not** work on any **Type-A** port.
A boot log (2026-06-19) with a keyboard in the **blue USB3.0 Type-A** port shows
the root cause:

```
u2phy2: phy_sus=0x...0D20 utmi=0x0 linestate=0
u2phy3: phy_sus=0x...0D20 utmi=0x0 linestate=0
usb-host2 (blue Type-A): init OK ports=2  port0/port1 no-connect
xhci (host2): enable_slot cc=1 slot=1  -> no connected port found
```

The host USB2 PHY (`u2phy2`/`u2phy3`) is **not sensing devices**, so no controller
on the Type-A side ever sees a connect. The blue port already has a working driver
(xHCI `host2`); it fails *only* because the PHY does not deliver a connect.

The front **USB2.0-only Type-A** ports are an **EHCI + OHCI companion** pair
(confirmed in `src/kernel/memory.rs:164-181`):

| Controller | Base | Speeds |
|---|---|---|
| `host0` EHCI | `0xFC80_0000` | high-speed (480 Mbps) |
| `host0` OHCI | `0xFC84_0000` | low/full-speed (1.5 / 12 Mbps) |
| `host1` EHCI | `0xFC88_0000` | high-speed |
| `host1` OHCI | `0xFC8C_0000` | low/full-speed |

(OHCI bases corrected 2026-09-07 to match mainline `rk3588-base.dtsi` —
each controller owns a 0x40000 window; the table previously listed
EHCI+0x4000, which lands inside the EHCI region and left the OHCI driver
reading an NDP of 0.)

A HID keyboard/mouse is low- or full-speed (the known dongle VID `0x413D`
PID `0x2114` is **Low-speed**), so on the front ports it is the **OHCI**
companion that enumerates it — **EHCI alone cannot**. EHCI is still required for
high-speed devices on those ports and to route non-HS ports to the companion.

## 2. Goals / non-goals

**Goals**
- Bring up the host U2 PHY (`u2phy2`/`u2phy3`) so a device on any Type-A port is
  sensed (`linestate != 0` and the controller's root-hub PORTSC shows connect).
- Add an **OHCI** host driver for the front USB2.0 Type-A ports (LS/FS HID).
- Add an **EHCI** host driver for the front ports (HS devices + companion routing).
- Reuse the existing `usb_hid` decode and `virtio_input` injection unchanged.
- Keep each controller's state independent so no port clobbers another.

**Non-goals**
- USB hubs / multi-tier topology (single device per port initially — YAGNI).
- Isochronous / bulk transfer classes beyond what HID needs (interrupt + control).
- Hot-plug after boot (enumeration is boot-time, matching the xHCI path).
- Any QEMU/HVF support (RK3588-hardware-only; `#[cfg]`-excluded there).

## 3. Approach decision

**Port from authoritative references; do not write from scratch.** This matches
how `usb_xhci.rs` was ported from U-Boot `xhci*.c`, and the standing project rule
(`feedback_use_existing_resources`: study refs, port + verify numerically/by spec,
never guess for driver/protocol code).

| Unit | Primary reference | Spec |
|---|---|---|
| Host PHY | Rockchip `drivers/phy/rockchip/phy-rockchip-inno-usb2.c` rk3588 **host** `port_cfg` | RK3588 TRM, USB2PHY-GRF |
| OHCI | U-Boot `drivers/usb/host/ohci-hcd.c` + `ohci.h` | OpenHCI 1.0a |
| EHCI | U-Boot `drivers/usb/host/ehci-hcd.c` + `ehci.h` | EHCI 1.0 |
| In-tree pattern | `src/drivers/usb_xhci.rs` (MMIO, static DMA buffers, cache flush, poll, injection) | — |

## 4. Architecture & components

### 4.1 `src/drivers/usb2phy_rk3588.rs` (extend `bring_up_host`)
Replace the current unverified host sequence (its own comment admits the
detection-enable / UTMI-status offsets were not verified) with the real rk3588
host `port_cfg`: ref-clock gate, APB + PHY-core resets, suspend-clear, **squelch /
disconnect-detection threshold tuning**, and the **correct UTMI-status register
offset** (current read returns `0x0` — suspect wrong offset). Resolve whether the
**blue port's USB2 lines mux to `u2phy2` or `u2phy3`**. Success signal:
`linestate != 0` with a device present, corroborated by a controller root-hub
PORTSC connect.

### 4.2 `src/drivers/usb_ohci.rs` (new)
HCCA + Endpoint Descriptor / Transfer Descriptor lists, root-hub port poll,
control-transfer enumeration, periodic interrupt-ED polling. Decodes via
`usb_hid` and injects via `virtio_input`. Single active HID per controller
("first port with a device wins"). Probes `host0` and `host1` OHCI bases.

### 4.3 `src/drivers/usb_ehci.rs` (new)
Async (QH/qTD) + periodic schedules, port reset, **CONFIGFLAG + Port Owner**
hand-off of non-high-speed ports to the OHCI companion, high-speed enumeration.
Probes `host0` and `host1` EHCI bases.

### 4.4 `src/drivers/usb_enum.rs` (new — shared enumeration)
Extract the enumeration state machine currently inlined in
`usb_xhci::start_and_enable_slot` (GET_DESCRIPTOR(device) → GET config(9) →
GET config(full) → SET_CONFIGURATION → `usb_hid::find_hid_interfaces` →
per-endpoint configure → GET_DESCRIPTOR(HID report) → SET_PROTOCOL/SET_IDLE for
boot ifaces) behind a minimal `ControlTransfer` trait (`control_in`, `control_out`)
so xHCI, EHCI, and OHCI share one tested implementation instead of three copies.
xHCI is refactored to use it (behavior-preserving) so all three stay in lock-step.

## 5. Data flow & integration

Each controller mirrors the proven xHCI lifecycle:
- `start_and_enumerate(base, uart)` once in `kmain` (after the existing xHCI calls).
- `poll()` in the main loop (next to `usb_xhci::poll()` at `main.rs:390`).

`kmain` wiring order: host-PHY bring-up (Phase A — the existing `bring_up_host`
call site, with its sequence corrected by this work) → host2 xHCI (existing) →
OHCI host0/host1 → EHCI host0/host1. All decode → `usb_hid` →
`virtio_input::inject_key` / `inject_mouse` → `KEY_RING` / mouse state, identical
to xHCI, so console + GUI consume input with zero changes.

Each controller keeps **independent static state** in its own module, so the
singleton-clobber bug class (one controller zeroing another's shared rings — fixed
in xHCI on 2026-06-19) cannot occur across controllers.

## 6. Error handling, gating, memory

- Gated behind `ENABLE_USB_DWC3` and the board features; no QEMU/HVF code path.
- DMA descriptors and transfer buffers use the existing static-aligned +
  cache-flush pattern from `usb_xhci.rs` (no allocator on the USB hot path).
- Control-transfer STALLs must not wedge the control endpoint (lesson already
  learned on the xHCI EP0 path).
- A controller that finds no device must leave shared/global state clean (no
  half-initialized controller left running on shared resources).

## 7. Testing strategy

- **Host-testable (added to `tests/kernel_unit_tests.rs`, alongside the current
  953):** OHCI ED/TD and EHCI QH/qTD field-layout builders verified bit-for-bit
  against OpenHCI / EHCI specs; port-speed-decode and EHCI→OHCI companion-routing
  logic; the shared `usb_enum` state-machine transitions; reuse of already-tested
  `usb_hid` decoders.
- **Hardware-only (Orange Pi 5B serial):** PHY `linestate`, controller start,
  enumeration, live keystrokes and mouse motion. Verified per phase. Each phase
  has an explicit serial "win" signal.

## 8. Phasing (one spec, sequenced delivery)

- **Phase A — Host U2 PHY.** Win: blue-port keyboard enumerates via existing xHCI
  (`u2phy{2,3} linestate!=0`; `usb-host2 port CONNECTED`; keystrokes echo).
- **Phase B — OHCI.** Win: LS/FS keyboard/mouse in a front Type-A port echoes.
- **Phase C — EHCI.** Win: high-speed device enumerates on a front port; LS/FS
  device on the same port is correctly handed to OHCI and still works.

## 9. Risks / open unknowns (resolved during planning)

1. **Exact rk3588 host-PHY register sequence** — the #1 risk; gates A, B, C.
   Mitigation: port `phy-rockchip-inno-usb2.c` host `port_cfg` + TRM; verify on HW.
2. **Blue-port USB2 PHY muxing** (`u2phy2` vs `u2phy3`) — affects which PHY
   unblocks the current keyboard. Resolve from DT/TRM.
3. **EHCI↔OHCI port-ownership model on RK3588** — separate IP blocks at distinct
   bases vs the classic shared-port handoff; determines CONFIGFLAG / Port Owner
   handling. Resolve from TRM + U-Boot rk3588 usage.
4. **DMA coherence** for OHCI/EHCI descriptor lists — reuse xHCI cache-flush
   discipline; verify ordering on HW.

## 10. Success criteria

- A low-speed HID keyboard works on the **blue USB3.0 Type-A** port (Phase A) and
  on a **front USB2.0 Type-A** port (Phase B), with keystrokes reaching the
  console/GUI through the unchanged `virtio_input` path.
- A high-speed device enumerates on a front port and LS/FS hand-off to OHCI works
  (Phase C).
- New pure-logic builders/state-machine are covered by host tests; the full suite
  stays green (currently 953).
