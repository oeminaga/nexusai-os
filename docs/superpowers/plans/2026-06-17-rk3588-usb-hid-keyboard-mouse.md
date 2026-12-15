# RK3588 USB-HID Keyboard & Mouse Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make USB keyboards and mice work on RK3588 (Orange Pi 5 family) by bringing up the DWC3/xHCI host controller, enumerating a HID boot-protocol device, and feeding its events into the existing input ring buffers the rest of the OS already consumes.

**Architecture:** A new `src/drivers/usb_xhci.rs` operates the Synopsys xHCI host inside the already-coded DWC3 glue (`usb_dwc3::init()`). A new `src/drivers/usb_hid.rs` parses USB descriptors and decodes HID boot reports. All controller data structures (DCBAA, command ring, event ring, device/input contexts, transfer rings) are `static`, page/64-byte aligned, and DMA-visible because kernel memory is identity-mapped (VA==PA). Decoded key/mouse events are injected into `virtio_input`'s existing `KEY_RING` and mouse state, so GUI/console consumers are unchanged. The driver is polled from the main loop's `task_console_io`, mirroring `virtio_input::poll()`. IRQ-driven completion is a deferred optional phase.

**Tech Stack:** Rust `no_std`, AArch64 bare metal, xHCI 1.2 spec, USB 2.0 HID boot protocol, RK3588 TRM §14 (USB).

## Global Constraints

- **Target build:** `make build-orangepi-5-ultra` (i.e. `cargo build --target aarch64-unknown-none --features board-orangepi-5-ultra`). Module is gated behind `any(feature="usb-host", feature="board-orangepi-5-ultra", feature="board-orangepi-ai-station")` — match `usb_dwc3`'s gate exactly.
- **Host tests:** `cargo test-host` (alias for `cargo test --target aarch64-apple-darwin`). Pure-logic tests live in `tests/kernel_unit_tests.rs` and reimplement kernel logic locally (the `[[bin]]` crate can't be imported). Keep reimplementations bit-identical to the kernel.
- **No heap on the hot path.** All xHCI structures are `static mut` aligned arrays. `alloc_zeroed` is permitted only at one-time init if a structure is too large for a `static` (it isn't, here — prefer `static`).
- **DMA correctness is mandatory.** RK3588 DWC3 is NOT guaranteed cache-coherent. Before the controller reads a structure you wrote, call `crate::arch::aarch64::clean_data_cache_range(start, end)`. After the controller writes a structure (event ring, device context, report buffers), call `crate::arch::aarch64::flush_data_cache_range(start, end)` before reading it. Always `dsb sy` (these helpers already issue `DSB SY`).
- **Identity mapping:** use the pointer's address as its DMA address. `crate::kernel::memory::virt_to_phys(va)` exists and returns the VA on this kernel; call it anyway at the seams so a future non-identity mapping is a one-line change, not a hunt.
- **Scope (MVP):** boot-protocol keyboard (HID subclass 1, protocol 1) and boot-protocol mouse (protocol 2) only; single device; single controller (`usb3-otg0` first); polled completion; no hub support; no generic report-descriptor parsing; no isochronous/bulk.
- **Preconditions before any hardware task:** the read-only `usb_dwc3::diagnostic()` (already merged) must show the target controller `present` with a `CONNECTED` port when the device is plugged in. If it shows `ABSENT`, stop — that is a clock/PHY/reset problem, not an enumeration problem, and must be fixed first (see Appendix A).
- **Keycodes:** the OS consumes Linux evdev keycodes (`virtio_input`'s `KEY_A=30`, etc.). USB HID sends HID Usage IDs (`0x04`=a). A translation table is required.
- **Commit style:** end commit messages with the repo's `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>` trailer. Work on `main` (no feature branches) per project convention; `cargo fmt` before each commit.
- **Verification reality:** Phase 1 tasks are fully host-tested. Phases 2–6 touch real MMIO and CANNOT be host-tested; their "test" step is building clean + reading the serial console on a real Orange Pi 5 with a USB keyboard/mouse attached. Mark each such deliverable HARDWARE-UNVERIFIED in its commit body until the user confirms on-silicon.

---

## File Structure

- **Create `src/drivers/usb_xhci.rs`** — xHCI host operation: ring types + cycle-bit enqueue, TRB encode/decode, controller start (DCBAA/cmd ring/event ring), port reset, command issue + event wait, slot/input/device context builders, control + interrupt transfers. Pure-logic helpers (TRB codec, ring math, context builders) are `pub` so the host test file can mirror them.
- **Create `src/drivers/usb_hid.rs`** — USB descriptor parsing (device/config/interface/endpoint/HID), HID boot keyboard + mouse report decode (with key-rollover diffing against the previous report), HID Usage→evdev keycode map. All pure logic — fully host-tested.
- **Create `src/drivers/usb.rs`** — thin top-level coordinator: `init()` (calls `usb_dwc3::init()` then `usb_xhci` bring-up then enumerate), `poll()` (drains interrupt transfers → `usb_hid` decode → input injection), and the optional `handle_xhci_irq()`. This is what `main.rs` and `interrupts.rs` call.
- **Modify `src/drivers/mod.rs`** — register the three new modules under the same `cfg` gate as `usb_dwc3`.
- **Modify `src/drivers/virtio_input.rs`** — expose `pub fn inject_key(code: u16, pressed: bool)` and `pub fn inject_mouse(dx: i32, dy: i32, buttons: u8)` so the USB path reuses the existing ring/state.
- **Modify `src/main.rs`** — after the existing `usb_dwc3::diagnostic()` call, add `drivers::usb::init(&mut uart)`; in `task_console_io` add `drivers::usb::poll()` next to `virtio_input::poll()`.
- **Modify `src/kernel/interrupts.rs`** (Phase 6 only) — route the xHCI SPI to `drivers::usb::handle_xhci_irq()`.
- **Modify `tests/kernel_unit_tests.rs`** — host tests for every pure-logic helper.

---

## Phase 1 — Pure-logic foundation (host-tested, zero hardware)

This phase is fully mergeable and valuable on its own: it produces and proves every byte-level codec the hardware phases depend on, with no board required.

### Task 1: TRB encode/decode + ring enqueue with cycle bit

**Files:**
- Create: `src/drivers/usb_xhci.rs`
- Modify: `src/drivers/mod.rs` (register module under the `usb_dwc3` cfg gate)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  - `#[repr(C, align(16))] pub struct Trb { pub param: u64, pub status: u32, pub control: u32 }`
  - `pub const TRB_TYPE_NORMAL: u32 = 1; TRB_TYPE_SETUP: u32 = 2; TRB_TYPE_DATA: u32 = 3; TRB_TYPE_STATUS: u32 = 4; TRB_TYPE_LINK: u32 = 6; TRB_TYPE_ENABLE_SLOT: u32 = 9; TRB_TYPE_ADDRESS_DEVICE: u32 = 11; TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12; TRB_TYPE_TRANSFER_EVENT: u32 = 32; TRB_TYPE_COMMAND_COMPLETION: u32 = 33; TRB_TYPE_PORT_STATUS_CHANGE: u32 = 34;`
  - `pub fn trb_type(control: u32) -> u32` → `(control >> 10) & 0x3F`
  - `pub fn trb_set_type(control: u32, ty: u32) -> u32`
  - `pub fn trb_cycle(control: u32) -> bool` → `control & 1 != 0`
  - `pub fn event_completion_code(status: u32) -> u8` → `(status >> 24) as u8` (1 = SUCCESS)
  - `pub fn event_slot_id(control: u32) -> u8` → `(control >> 24) as u8`
  - `pub struct Ring { pub enqueue: usize, pub cycle: bool, pub size: usize }` with `pub fn advance(&mut self) -> bool` returning the cycle bit to write and toggling at wraparound (last slot is a Link TRB, so wrap happens at `size - 1`).

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`)

```rust
#[cfg(test)]
mod usb_xhci_trb {
    // Mirror of src/drivers/usb_xhci.rs TRB/ring helpers.
    fn trb_type(control: u32) -> u32 { (control >> 10) & 0x3F }
    fn trb_set_type(control: u32, ty: u32) -> u32 { (control & !(0x3F << 10)) | ((ty & 0x3F) << 10) }
    fn trb_cycle(control: u32) -> bool { control & 1 != 0 }
    fn event_completion_code(status: u32) -> u8 { (status >> 24) as u8 }
    fn event_slot_id(control: u32) -> u8 { (control >> 24) as u8 }

    struct Ring { enqueue: usize, cycle: bool, size: usize }
    impl Ring {
        fn advance(&mut self) -> bool {
            let c = self.cycle;
            self.enqueue += 1;
            if self.enqueue >= self.size - 1 {
                self.enqueue = 0;
                self.cycle = !self.cycle;
            }
            c
        }
    }

    #[test]
    fn trb_type_roundtrip() {
        let ctrl = trb_set_type(0, 32);
        assert_eq!(trb_type(ctrl), 32);
        assert_eq!(trb_set_type(0xFFFF_FFFF, 6) >> 10 & 0x3F, 6);
    }
    #[test]
    fn event_fields_decode() {
        let status = 1u32 << 24; // SUCCESS
        let control = 5u32 << 24; // slot 5
        assert_eq!(event_completion_code(status), 1);
        assert_eq!(event_slot_id(control), 5);
    }
    #[test]
    fn ring_wraps_and_toggles_cycle_at_link_slot() {
        let mut r = Ring { enqueue: 0, cycle: true, size: 4 }; // 3 usable + 1 link
        assert_eq!(r.advance(), true); assert_eq!(r.enqueue, 1);
        assert_eq!(r.advance(), true); assert_eq!(r.enqueue, 2);
        assert_eq!(r.advance(), true); // hits size-1 → wrap
        assert_eq!(r.enqueue, 0);
        assert_eq!(r.cycle, false);    // cycle toggled
        assert_eq!(r.advance(), false);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host usb_xhci_trb`
Expected: FAIL to compile (module not yet in test file) → after pasting, PASS for the mirror. (The mirror passing confirms the spec; Step 3 makes the kernel match it.)

- [ ] **Step 3: Write minimal implementation** in `src/drivers/usb_xhci.rs`

```rust
//! xHCI host controller operation for RK3588 DWC3. See plan
//! docs/superpowers/plans/2026-06-17-rk3588-usb-hid-keyboard-mouse.md.
#![allow(dead_code)]

#[repr(C, align(16))]
#[derive(Copy, Clone, Default)]
pub struct Trb {
    pub param: u64,
    pub status: u32,
    pub control: u32,
}

pub const TRB_TYPE_NORMAL: u32 = 1;
pub const TRB_TYPE_SETUP: u32 = 2;
pub const TRB_TYPE_DATA: u32 = 3;
pub const TRB_TYPE_STATUS: u32 = 4;
pub const TRB_TYPE_LINK: u32 = 6;
pub const TRB_TYPE_ENABLE_SLOT: u32 = 9;
pub const TRB_TYPE_ADDRESS_DEVICE: u32 = 11;
pub const TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12;
pub const TRB_TYPE_TRANSFER_EVENT: u32 = 32;
pub const TRB_TYPE_COMMAND_COMPLETION: u32 = 33;
pub const TRB_TYPE_PORT_STATUS_CHANGE: u32 = 34;

pub const CC_SUCCESS: u8 = 1;
pub const CC_SHORT_PACKET: u8 = 13;

#[inline]
pub fn trb_type(control: u32) -> u32 { (control >> 10) & 0x3F }
#[inline]
pub fn trb_set_type(control: u32, ty: u32) -> u32 { (control & !(0x3F << 10)) | ((ty & 0x3F) << 10) }
#[inline]
pub fn trb_cycle(control: u32) -> bool { control & 1 != 0 }
#[inline]
pub fn event_completion_code(status: u32) -> u8 { (status >> 24) as u8 }
#[inline]
pub fn event_slot_id(control: u32) -> u8 { (control >> 24) as u8 }

/// Producer-side ring cursor. The last slot of every ring holds a Link TRB
/// pointing back to slot 0, so usable slots are `[0, size-1)`.
pub struct Ring {
    pub enqueue: usize,
    pub cycle: bool,
    pub size: usize,
}

impl Ring {
    pub fn advance(&mut self) -> bool {
        let c = self.cycle;
        self.enqueue += 1;
        if self.enqueue >= self.size - 1 {
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        c
    }
}
```

And in `src/drivers/mod.rs`, next to the `usb_dwc3` declaration:

```rust
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_xhci;
```

- [ ] **Step 4: Run tests + bare-metal build**

Run: `cargo test-host usb_xhci_trb`
Expected: PASS (3 tests)
Run: `cargo build --target aarch64-unknown-none --features board-orangepi-5-ultra 2>&1 | tail -2`
Expected: `Finished` (no errors)

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add src/drivers/usb_xhci.rs src/drivers/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(usb): xHCI TRB codec + cycle-bit ring enqueue (host-tested)"
```

---

### Task 2: USB standard descriptor parsing

**Files:**
- Create: `src/drivers/usb_hid.rs`
- Modify: `src/drivers/mod.rs` (register `usb_hid` under the same cfg gate)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  - `pub struct DeviceDesc { pub max_packet0: u8, pub vendor: u16, pub product: u16, pub num_configs: u8 }`
  - `pub fn parse_device_desc(buf: &[u8]) -> Option<DeviceDesc>` (bLength≥18, bDescriptorType==1)
  - `pub struct InterfaceInfo { pub iface_num: u8, pub class: u8, pub subclass: u8, pub protocol: u8, pub ep_in_addr: u8, pub ep_in_interval: u8, pub ep_in_max_packet: u16 }`
  - `pub fn find_hid_boot_interface(config: &[u8]) -> Option<InterfaceInfo>` — walks the configuration descriptor's TLV stream, returns the first interface with class==3 (HID), subclass==1 (boot), protocol in {1,2}, plus its interrupt-IN endpoint (bmAttributes&3==3, addr&0x80!=0).
  - `pub const HID_PROTOCOL_KEYBOARD: u8 = 1; pub const HID_PROTOCOL_MOUSE: u8 = 2;`

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod usb_hid_descriptors {
    // Mirror of src/drivers/usb_hid.rs parsing.
    struct DeviceDesc { max_packet0: u8, vendor: u16, product: u16, num_configs: u8 }
    fn parse_device_desc(b: &[u8]) -> Option<DeviceDesc> {
        if b.len() < 18 || b[0] < 18 || b[1] != 1 { return None; }
        Some(DeviceDesc {
            max_packet0: b[7],
            vendor: u16::from_le_bytes([b[8], b[9]]),
            product: u16::from_le_bytes([b[10], b[11]]),
            num_configs: b[17],
        })
    }
    struct InterfaceInfo { iface_num: u8, class: u8, subclass: u8, protocol: u8,
        ep_in_addr: u8, ep_in_interval: u8, ep_in_max_packet: u16 }
    fn find_hid_boot_interface(cfg: &[u8]) -> Option<InterfaceInfo> {
        let mut i = 0usize;
        let mut cur: Option<InterfaceInfo> = None;
        while i + 2 <= cfg.len() {
            let len = cfg[i] as usize;
            if len == 0 || i + len > cfg.len() { break; }
            let dtype = cfg[i + 1];
            if dtype == 0x04 && len >= 9 {
                let class = cfg[i + 5]; let subclass = cfg[i + 6]; let protocol = cfg[i + 7];
                if class == 3 && subclass == 1 && (protocol == 1 || protocol == 2) {
                    cur = Some(InterfaceInfo { iface_num: cfg[i + 2], class, subclass, protocol,
                        ep_in_addr: 0, ep_in_interval: 0, ep_in_max_packet: 0 });
                } else { cur = None; }
            } else if dtype == 0x05 && len >= 7 {
                if let Some(ref mut info) = cur {
                    let addr = cfg[i + 2]; let attr = cfg[i + 3];
                    if addr & 0x80 != 0 && attr & 0x03 == 0x03 {
                        info.ep_in_addr = addr;
                        info.ep_in_max_packet = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]);
                        info.ep_in_interval = cfg[i + 6];
                        return cur;
                    }
                }
            }
            i += len;
        }
        None
    }

    #[test]
    fn device_desc_parses() {
        let mut b = [0u8; 18];
        b[0] = 18; b[1] = 1; b[7] = 64; b[8] = 0xC0; b[9] = 0x46; b[17] = 1;
        let d = parse_device_desc(&b).unwrap();
        assert_eq!(d.max_packet0, 64);
        assert_eq!(d.vendor, 0x46C0);
        assert_eq!(d.num_configs, 1);
    }
    #[test]
    fn finds_boot_keyboard_interface_and_ep() {
        // config(9) + interface(9, HID boot kbd) + hid(9) + endpoint(7, int IN)
        let cfg = [
            9,2, 34,0, 1,1,0,0x80,50,
            9,4, 0,0,1,3,1,1,0,
            9,0x21, 0x11,1,0,1,0x22,63,0,
            7,5, 0x81,0x03,8,0,10,
        ];
        let info = find_hid_boot_interface(&cfg).unwrap();
        assert_eq!(info.protocol, 1);
        assert_eq!(info.ep_in_addr, 0x81);
        assert_eq!(info.ep_in_max_packet, 8);
        assert_eq!(info.ep_in_interval, 10);
    }
    #[test]
    fn rejects_non_hid() {
        let cfg = [9,2,18,0,1,1,0,0x80,50, 9,4,0,0,1,8,6,80,0];
        assert!(find_hid_boot_interface(&cfg).is_none());
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host usb_hid_descriptors`
Expected: PASS for the mirror once pasted (proves the spec).

- [ ] **Step 3: Write minimal implementation** in `src/drivers/usb_hid.rs` — port the mirror functions verbatim into the kernel module (same names, same logic, `pub`), with the structs and constants from the Interfaces block. Register the module in `mod.rs` under the cfg gate.

- [ ] **Step 4: Run tests + build**

Run: `cargo test-host usb_hid_descriptors` → PASS (3)
Run: `cargo build --target aarch64-unknown-none --features board-orangepi-5-ultra 2>&1 | tail -2` → `Finished`

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add src/drivers/usb_hid.rs src/drivers/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(usb): USB descriptor parsing + HID boot-interface finder (host-tested)"
```

---

### Task 3: HID boot keyboard report decode + key-rollover diff

**Files:**
- Modify: `src/drivers/usb_hid.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  - `pub fn hid_usage_to_evdev(usage: u8) -> Option<u16>` — maps HID keyboard usage IDs to Linux evdev keycodes (a–z, 0–9, Enter, Esc, Backspace, Tab, Space, modifiers). Returns `None` for unmapped usages.
  - `pub struct KeyDiff { pub code: u16, pub pressed: bool }`
  - `pub fn diff_keyboard_report(prev: &[u8; 8], cur: &[u8; 8], out: &mut [KeyDiff; 14]) -> usize` — compares two 8-byte boot keyboard reports (byte 0 = modifier bitmap, bytes 2..8 = up to 6 key usages) and emits press/release evdev events into `out`, returning the count. Modifier bits map to LEFTCTRL/SHIFT/ALT/META (evdev 29/42/56/125 and the right-side variants).

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod usb_hid_keyboard {
    fn hid_usage_to_evdev(u: u8) -> Option<u16> {
        Some(match u {
            0x04..=0x1D => 30u16 + (u - 0x04) as u16 * 0, // placeholder; real map below
            _ => return None,
        })
    }
    // Real mirror used by the assertions:
    fn map(u: u8) -> Option<u16> {
        // Letters a..z = usage 0x04..0x1D → evdev a=30,b=48,... use a table.
        const LETTERS: [u16; 26] = [30,48,46,32,18,33,34,35,23,36,37,38,50,49,24,25,16,19,31,20,22,47,17,45,21,44];
        const DIGITS: [u16; 10]  = [11,2,3,4,5,6,7,8,9,10]; // 1..9,0 → evdev
        match u {
            0x04..=0x1D => Some(LETTERS[(u - 0x04) as usize]),
            0x1E..=0x26 => Some(DIGITS[(u - 0x1E) as usize]),  // 1..9
            0x27 => Some(DIGITS[9]),                            // 0
            0x28 => Some(28), // Enter
            0x29 => Some(1),  // Esc
            0x2A => Some(14), // Backspace
            0x2B => Some(15), // Tab
            0x2C => Some(57), // Space
            _ => None,
        }
    }
    struct KeyDiff { code: u16, pressed: bool }
    fn diff_keyboard_report(prev: &[u8;8], cur: &[u8;8], out: &mut [KeyDiff;14]) -> usize {
        const MODS: [(u8,u16);8] = [(0,29),(1,42),(2,56),(3,125),(4,97),(5,54),(6,100),(7,126)];
        let mut n = 0;
        for &(bit, ev) in MODS.iter() {
            let was = prev[0] & (1<<bit) != 0; let now = cur[0] & (1<<bit) != 0;
            if was != now { out[n] = KeyDiff { code: ev, pressed: now }; n += 1; }
        }
        for &u in cur[2..8].iter().filter(|&&u| u >= 0x04) {
            if !prev[2..8].contains(&u) { if let Some(ev) = map(u) { out[n]=KeyDiff{code:ev,pressed:true}; n+=1; } }
        }
        for &u in prev[2..8].iter().filter(|&&u| u >= 0x04) {
            if !cur[2..8].contains(&u) { if let Some(ev) = map(u) { out[n]=KeyDiff{code:ev,pressed:false}; n+=1; } }
        }
        n
    }

    #[test]
    fn maps_letters_and_enter() {
        assert_eq!(map(0x04), Some(30)); // a
        assert_eq!(map(0x28), Some(28)); // Enter
        assert_eq!(map(0x00), None);
    }
    #[test]
    fn press_then_release_single_key() {
        let mut out: [KeyDiff;14] = core::array::from_fn(|_| KeyDiff{code:0,pressed:false});
        let zero = [0u8;8];
        let press = [0,0,0x04,0,0,0,0,0];
        let n = diff_keyboard_report(&zero, &press, &mut out);
        assert_eq!(n, 1); assert_eq!(out[0].code, 30); assert!(out[0].pressed);
        let n = diff_keyboard_report(&press, &zero, &mut out);
        assert_eq!(n, 1); assert_eq!(out[0].code, 30); assert!(!out[0].pressed);
    }
    #[test]
    fn modifier_press() {
        let mut out: [KeyDiff;14] = core::array::from_fn(|_| KeyDiff{code:0,pressed:false});
        let n = diff_keyboard_report(&[0u8;8], &[0x02,0,0,0,0,0,0,0], &mut out);
        assert_eq!(n, 1); assert_eq!(out[0].code, 42); assert!(out[0].pressed); // LEFTSHIFT
    }
}
```

- [ ] **Step 2: Run test** → PASS for mirror. `cargo test-host usb_hid_keyboard`

- [ ] **Step 3: Implement** `hid_usage_to_evdev` (use the `map` table from the mirror — promote to the real function name) and `diff_keyboard_report` in `usb_hid.rs`, `pub`, identical logic.

- [ ] **Step 4: Run** `cargo test-host usb_hid_keyboard` → PASS (3); build → `Finished`.

- [ ] **Step 5: Commit**

```bash
cargo fmt && git add src/drivers/usb_hid.rs tests/kernel_unit_tests.rs
git commit -m "feat(usb): HID boot-keyboard report decode + evdev keymap (host-tested)"
```

---

### Task 4: HID boot mouse report decode

**Files:**
- Modify: `src/drivers/usb_hid.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  - `pub struct MouseMove { pub dx: i32, pub dy: i32, pub buttons: u8 }`
  - `pub fn decode_boot_mouse(buf: &[u8]) -> Option<MouseMove>` — boot mouse report: byte 0 = button bitmap (bit0 left, bit1 right, bit2 middle), byte 1 = dx (signed 8-bit), byte 2 = dy (signed 8-bit). Returns `None` if `buf.len() < 3`.

- [ ] **Step 1: Write the failing test**

```rust
#[cfg(test)]
mod usb_hid_mouse {
    struct MouseMove { dx: i32, dy: i32, buttons: u8 }
    fn decode_boot_mouse(b: &[u8]) -> Option<MouseMove> {
        if b.len() < 3 { return None; }
        Some(MouseMove { dx: b[1] as i8 as i32, dy: b[2] as i8 as i32, buttons: b[0] & 0x07 })
    }
    #[test]
    fn decodes_negative_delta_and_buttons() {
        let m = decode_boot_mouse(&[0x01, 0xFF, 0x05]).unwrap();
        assert_eq!(m.dx, -1); assert_eq!(m.dy, 5); assert_eq!(m.buttons, 1);
    }
    #[test]
    fn rejects_short() { assert!(decode_boot_mouse(&[0,0]).is_none()); }
}
```

- [ ] **Step 2: Run** → PASS for mirror.
- [ ] **Step 3: Implement** `decode_boot_mouse` in `usb_hid.rs`, `pub`.
- [ ] **Step 4: Run** `cargo test-host usb_hid_mouse` → PASS (2); build → `Finished`.
- [ ] **Step 5: Commit**

```bash
cargo fmt && git add src/drivers/usb_hid.rs tests/kernel_unit_tests.rs
git commit -m "feat(usb): HID boot-mouse report decode (host-tested)"
```

---

### Task 5: Slot / Input / Endpoint context builders + control-transfer TRB builders

**Files:**
- Modify: `src/drivers/usb_xhci.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  - `pub fn ep0_max_packet_for_speed(speed: u8) -> u16` — Low=8, Full=8 (re-read after first descriptor), High=64, Super=512. (Port speed values match `usb_dwc3`: 1=Full,2=Low,3=High,4=Super.)
  - `pub fn build_input_control_context(add_flags: u32) -> [u32; 8]` — Input Control Context: word 1 = Add Context flags (`A0`=bit0 slot, `A1`=bit1 EP0, etc.).
  - `pub fn build_slot_context(route: u32, speed: u8, root_port: u8, context_entries: u8) -> [u32; 8]` — word0 bits[31:27]=context_entries, bits[23:20]=speed, route in [19:0]; word1 bits[31:24]=root hub port number.
  - `pub fn build_ep0_context(tr_dequeue_phys: u64, max_packet: u16, cycle: bool) -> [u32; 8]` — EP type=Control(4), CErr=3, max packet size in [31:16] of word1, TR dequeue pointer with DCS=cycle.
  - `pub fn build_interrupt_in_context(tr_dequeue_phys: u64, max_packet: u16, interval: u8, cycle: bool) -> [u32; 8]` — EP type=Interrupt IN(7), CErr=3, interval in word0[23:16], max packet, TR dequeue|DCS.
  - `pub fn build_setup_trb(bm_request_type: u8, b_request: u8, w_value: u16, w_index: u16, w_length: u16, cycle: bool, trt: u32) -> Trb`
  - `pub fn build_data_trb(buf_phys: u64, len: u16, dir_in: bool, cycle: bool) -> Trb`
  - `pub fn build_status_trb(dir_in: bool, cycle: bool, ioc: bool) -> Trb`
  - `pub fn build_normal_trb(buf_phys: u64, len: u16, cycle: bool, ioc: bool) -> Trb`

- [ ] **Step 1: Write the failing test** (mirror the bit-packing; assert a few representative fields)

```rust
#[cfg(test)]
mod usb_xhci_contexts {
    const TRB_SETUP: u32 = 2; const TRB_DATA: u32 = 3; const TRB_STATUS: u32 = 4; const TRB_NORMAL: u32 = 1;
    fn set_type(c: u32, t: u32) -> u32 { (c & !(0x3F<<10)) | ((t&0x3F)<<10) }
    fn ep0_max_packet_for_speed(s: u8) -> u16 { match s { 3 => 64, 4 => 512, _ => 8 } }

    fn build_slot_context(route: u32, speed: u8, root_port: u8, ce: u8) -> [u32;8] {
        let mut w = [0u32;8];
        w[0] = (route & 0xFFFFF) | ((speed as u32 & 0xF) << 20) | ((ce as u32 & 0x1F) << 27);
        w[1] = (root_port as u32) << 24;
        w
    }
    fn build_setup_trb_control(cycle: bool, trt: u32) -> u32 {
        // IDT=1 (bit6), TRT in [17:16], type=Setup, cycle in bit0
        let mut c = 0u32; c |= 1<<6; c |= (trt & 0x3) << 16; c = set_type(c, TRB_SETUP);
        if cycle { c |= 1; } c
    }

    #[test]
    fn ep0_mps_by_speed() {
        assert_eq!(ep0_max_packet_for_speed(3), 64); // High
        assert_eq!(ep0_max_packet_for_speed(2), 8);  // Low
        assert_eq!(ep0_max_packet_for_speed(4), 512);// Super
    }
    #[test]
    fn slot_context_packs_speed_port_entries() {
        let s = build_slot_context(0, 3, 1, 1);
        assert_eq!((s[0] >> 20) & 0xF, 3);   // speed High
        assert_eq!((s[0] >> 27) & 0x1F, 1);  // context entries
        assert_eq!((s[1] >> 24) & 0xFF, 1);  // root port 1
    }
    #[test]
    fn setup_trb_control_word() {
        let c = build_setup_trb_control(true, 3); // IN data stage
        assert_eq!((c >> 10) & 0x3F, TRB_SETUP);
        assert_eq!(c & 1, 1);
        assert_eq!(c & (1<<6), 1<<6);  // IDT
        assert_eq!((c >> 16) & 0x3, 3);
    }
}
```

- [ ] **Step 2: Run** → PASS for mirror.
- [ ] **Step 3: Implement** all builders in `usb_xhci.rs`, `pub`, matching the bit layouts above and the xHCI 1.2 spec (§6.2 contexts, §6.4 TRBs). Note `[u32; 8]` covers both 32-byte and 64-byte context sizes — when HCCPARAMS1.CSZ==1 (64-byte contexts) the driver must stride by 16 u32 between contexts; record that the *builder* returns the 8 meaningful words and the *placement* code (Task 8) handles stride.
- [ ] **Step 4: Run** `cargo test-host usb_xhci_contexts` → PASS (3); build → `Finished`.
- [ ] **Step 5: Commit**

```bash
cargo fmt && git add src/drivers/usb_xhci.rs tests/kernel_unit_tests.rs
git commit -m "feat(usb): xHCI slot/EP context + control-transfer TRB builders (host-tested)"
```

---

## Phase 2 — xHCI controller bring-up (HARDWARE-VERIFIED)

From here, "test" means: build clean, flash/boot the Orange Pi 5, read the serial console. Each task adds serial logging proving its step. No host test can cover MMIO ordering against real silicon.

### Task 6: Static xHCI structures + controller start

**Files:**
- Modify: `src/drivers/usb_xhci.rs`
- Modify: `src/drivers/usb_dwc3.rs` (expose `op_base()` and `pub fn base(&self) -> usize`)

**Interfaces:**
- Produces:
  - `pub struct Xhci { base: usize, op_base: usize, run_base: usize, db_base: usize, ctx_size: usize, max_slots: u8 }`
  - `pub fn start(controller: &usb_dwc3::Dwc3Controller, uart: &mut crate::drivers::uart::Uart) -> Option<Xhci>`

- [ ] **Step 1: Add static structures** to `usb_xhci.rs`:

```rust
const CMD_RING_SIZE: usize = 16;
const EVENT_RING_SIZE: usize = 16;
const EP0_RING_SIZE: usize = 16;
const INT_RING_SIZE: usize = 16;
const MAX_SLOTS_USED: usize = 1; // MVP: one device

#[repr(C, align(64))]
struct DcbaaTable { ptrs: [u64; 16] } // index 0 = scratchpad array
#[repr(C, align(64))]
struct TrbRing { trbs: [Trb; CMD_RING_SIZE] }
#[repr(C, align(64))]
struct Erst { entries: [u64; 2 * 1] } // {ring base lo/hi, size, rsvd} packed as 2 u64 per entry... use a struct

static mut DCBAA: DcbaaTable = DcbaaTable { ptrs: [0; 16] };
static mut CMD_RING: TrbRing = TrbRing { trbs: [Trb { param:0,status:0,control:0 }; CMD_RING_SIZE] };
static mut EVENT_RING: [Trb; EVENT_RING_SIZE] = [Trb { param:0,status:0,control:0 }; EVENT_RING_SIZE];
#[repr(C, align(64))]
struct ErstEntry { ring_base: u64, ring_size: u32, rsvd: u32 }
static mut ERST: [ErstEntry; 1] = [ErstEntry { ring_base:0, ring_size:0, rsvd:0 }];
#[repr(C, align(64))]
struct DeviceContext { words: [u32; 32 * 16] } // up to 32 contexts * 16 u32 (64-byte stride)
static mut DEV_CTX: DeviceContext = DeviceContext { words: [0; 32*16] };
#[repr(C, align(64))]
struct InputContext { words: [u32; 33 * 16] }
static mut INPUT_CTX: InputContext = InputContext { words: [0; 33*16] };
static mut EP0_RING: [Trb; EP0_RING_SIZE] = [Trb { param:0,status:0,control:0 }; EP0_RING_SIZE];
static mut INT_RING: [Trb; INT_RING_SIZE] = [Trb { param:0,status:0,control:0 }; INT_RING_SIZE];
// Scratchpad: array of page pointers + the pages themselves.
#[repr(C, align(4096))]
struct ScratchPages { pages: [[u8; 4096]; 8] }
static mut SCRATCH_ARRAY: [u64; 8] = [0; 8];
static mut SCRATCH_PAGES: ScratchPages = ScratchPages { pages: [[0; 4096]; 8] };
```

- [ ] **Step 2: Implement `start()`** — the controller was already reset by `usb_dwc3::init()` (call it first in Task 9). `start()`:
  1. Read `CAPLENGTH`→`op_base`, `RTSOFF`→`run_base`, `DBOFF`→`db_base`, `HCCPARAMS1.CSZ`→`ctx_size` (64 or 32), `HCSPARAMS1.MaxSlots`→`max_slots`, `HCSPARAMS2` Max Scratchpad Buffers (bits [31:27]<<5 | [25:21]).
  2. Write `CONFIG.MaxSlotsEn = max_slots`.
  3. If scratchpad count > 0: fill `SCRATCH_ARRAY[i] = &SCRATCH_PAGES.pages[i]`, clean its cache, set `DCBAA.ptrs[0] = &SCRATCH_ARRAY`.
  4. Set `DCBAAP = &DCBAA` (op_base + 0x30, 64-bit), clean cache.
  5. Init command ring: write a Link TRB at `CMD_RING.trbs[CMD_RING_SIZE-1]` → `&CMD_RING.trbs[0]` with TC (toggle cycle) bit set; clean cache; set `CRCR = &CMD_RING | RCS(1)`.
  6. Init event ring: `ERST[0] = { &EVENT_RING, EVENT_RING_SIZE }`; clean cache; runtime interrupter 0 regs at `run_base + 0x20`: `ERSTSZ=1`, `ERDP=&EVENT_RING`, `ERSTBA=&ERST`, `IMOD=0`, `IMAN` keep IE=0 for polled MVP.
  7. `USBCMD.RUN=1`; wait `USBSTS.HCH==0` (timeout via `wait_cycles`).
  8. Log each value over UART (`base`, `op_base`, `max_slots`, `ctx_size`, scratchpad count, post-RUN `USBSTS`).
  Return `Xhci { ... }` with `enqueue` cursors held in module statics or in the struct.

- [ ] **Step 3: Build** `cargo build --target aarch64-unknown-none --features board-orangepi-5-ultra` → `Finished`.

- [ ] **Step 4: On-hardware verify** (after Task 9 wires `init()`): boot, confirm serial shows `usb xhci: started maxslots=N ctxsz=64 usbsts=0x...` with HCH clear. Mark commit HARDWARE-UNVERIFIED until the user confirms.

- [ ] **Step 5: Commit**

```bash
cargo fmt && git add src/drivers/usb_xhci.rs src/drivers/usb_dwc3.rs
git commit -m "feat(usb): xHCI static rings/contexts + controller start sequence (HARDWARE-UNVERIFIED)"
```

---

### Task 7: Command issue + event-ring poll, and port reset

**Files:**
- Modify: `src/drivers/usb_xhci.rs`

**Interfaces:**
- Produces:
  - `fn ring_doorbell(&self, slot: u8, target: u8)` — write `db_base + slot*4 = target`.
  - `fn submit_command(&mut self, trb: Trb, uart) -> Option<(u8 /*cc*/, u8 /*slot*/)>` — enqueue on command ring, ring doorbell 0, poll event ring for a Command Completion event (flush cache on EVENT_RING before reading; match cycle bit; advance `ERDP`).
  - `pub fn reset_port(&mut self, port_idx: usize, uart) -> Option<u8 /*speed*/>` — set `PORTSC.PR`, wait `PR` clears + `PED` set, read speed field. **SPEED-CODE SEAM (from Phase 1 final review):** return the RAW PORTSC speed code (bits[13:10]) as `u8` here, and feed that raw `u8` directly to `ep0_max_packet_for_speed` / `build_slot_context`. Do NOT route through `usb_dwc3::decode_portsc` → `UsbSpeed` enum, which discards the raw code. The numeric encodings already agree (`usb_dwc3` `SPEED_FULL=1,LOW=2,HIGH=3,SUPER=4` == the codes the xHCI builders branch on), so reading PORTSC speed directly as `u8` is correct and avoids needing a `UsbSpeed→u8` converter.

- [ ] **Step 1: Implement** command enqueue using `Ring::advance` from Task 1 (the command ring cursor); doorbell; event poll loop with `flush_data_cache_range(&EVENT_RING start, end)` each iteration, `trb_cycle` match against the consumer cycle state, `event_completion_code`/`event_slot_id` decode; bounded by `wait_cycles` timeout. Implement `reset_port` per xHCI §4.19.5 (note: USB3 ports auto-advance to Enabled; USB2 ports require the PR write).

- [ ] **Step 2: Build** → `Finished`.

- [ ] **Step 3: On-hardware verify** (after Task 8/9): serial shows `usb: port N reset speed=High` and an `ENABLE_SLOT cc=1 slot=1` line.

- [ ] **Step 4: Commit**

```bash
cargo fmt && git add src/drivers/usb_xhci.rs
git commit -m "feat(usb): xHCI command issue + event poll + port reset (HARDWARE-UNVERIFIED)"
```

---

### Task 8: Device enumeration (Enable Slot → Address Device → descriptors)

**Files:**
- Modify: `src/drivers/usb_xhci.rs`
- Modify: `src/drivers/usb_hid.rs` (consume descriptors via Task 2/3/4 parsers)

**Interfaces:**
- Produces:
  - `fn control_in(&mut self, slot: u8, bm: u8, req: u8, val: u16, idx: u16, buf: &mut [u8], uart) -> Option<usize>` — Setup/Data(IN)/Status(OUT) TRBs on EP0 ring, doorbell `slot, target=1` (EP0 = DCI 1), poll for Transfer Event, flush `buf` cache after.
  - `fn control_out(&mut self, slot: u8, bm: u8, req: u8, val: u16, idx: u16, uart) -> bool` — for SET_CONFIGURATION/SET_PROTOCOL/SET_IDLE.
  - `pub fn enumerate(&mut self, port_idx: usize, uart) -> Option<EnumeratedDevice>` where `pub struct EnumeratedDevice { pub slot: u8, pub iface: usb_hid::InterfaceInfo, pub ep_in_dci: u8 }`.

- [ ] **Step 1: Implement `enumerate`** in order:
  1. `reset_port` → speed.
  2. `ENABLE_SLOT` command → slot id.
  3. Place output Device Context at `&DEV_CTX` with `ctx_size` stride; `DCBAA.ptrs[slot] = &DEV_CTX`; clean cache.
  4. Build Input Context (`build_input_control_context(A0|A1)`, `build_slot_context`, `build_ep0_context(&EP0_RING, ep0_max_packet_for_speed(speed), cycle=1)`) into `&INPUT_CTX` with stride; init EP0 ring Link TRB; clean caches.
  5. `ADDRESS_DEVICE` command (param=&INPUT_CTX, slot) → cc==1.
  6. `control_in(GET_DESCRIPTOR device, 8 bytes)` → real `max_packet0`; if it differs from the assumed value, rebuild EP0 context + re-`ADDRESS_DEVICE` (or `EVALUATE_CONTEXT`).
  7. `control_in(GET_DESCRIPTOR device, 18 bytes)` → `parse_device_desc`.
  8. `control_in(GET_DESCRIPTOR config, 9 bytes)` → read `wTotalLength`; `control_in(config, wTotalLength)` → `find_hid_boot_interface`.
  9. Log VID/PID, interface protocol (kbd/mouse), EP IN addr/interval.
  Return `EnumeratedDevice`.

- [ ] **Step 2: Build** → `Finished`.

- [ ] **Step 3: On-hardware verify:** serial shows `usb: device VID=046d PID=c52b proto=mouse epin=0x81 mps=8`.

- [ ] **Step 4: Commit**

```bash
cargo fmt && git add src/drivers/usb_xhci.rs src/drivers/usb_hid.rs
git commit -m "feat(usb): xHCI enumeration to HID boot interface (HARDWARE-UNVERIFIED)"
```

---

### Task 9: Configure interrupt endpoint + top-level `usb::init`/`poll` + input injection

**Files:**
- Create: `src/drivers/usb.rs`
- Modify: `src/drivers/mod.rs` (register `usb` under the cfg gate)
- Modify: `src/drivers/virtio_input.rs` (expose injection API)
- Modify: `src/main.rs` (call `usb::init`, add `usb::poll` to `task_console_io`)

**Interfaces:**
- Produces:
  - In `virtio_input.rs`: `pub fn inject_key(code: u16, pressed: bool)` (wraps the existing private `push_key_event` + `KEY_STATE` bitmap update under `KEY_INPUT_LOCK`); `pub fn inject_mouse(dx: i32, dy: i32, buttons: u8)` (updates the `MOUSE` static: clamp `x+dx`/`y+dy` to `screen_w/h`, set `buttons`, `has_events=true`).
  - In `usb_xhci.rs`: `pub fn configure_hid_endpoint(&mut self, dev: &EnumeratedDevice, uart) -> bool` (CONFIGURE_ENDPOINT with `build_interrupt_in_context`), `pub fn queue_interrupt_in(&mut self, dev, buf_phys, len)`, `pub fn poll_interrupt(&mut self, dev, buf: &mut [u8]) -> Option<usize>`.
  - In `usb.rs`: `pub fn init(uart: &mut crate::drivers::uart::Uart)`, `pub fn poll()`.

- [ ] **Step 1: Expose injection** in `virtio_input.rs`:

```rust
/// Inject a key event from a non-virtio source (USB-HID) into the shared ring.
pub fn inject_key(code: u16, pressed: bool) {
    let _g = KEY_INPUT_LOCK.lock();
    // mirror push_key_event's KEY_STATE bookkeeping then ring push:
    push_key_event(code, pressed);
}
/// Inject a relative mouse movement + button state from USB-HID.
pub fn inject_mouse(dx: i32, dy: i32, buttons: u8) {
    unsafe {
        let m = &mut *core::ptr::addr_of_mut!(MOUSE);
        m.x = (m.x as i32 + dx).clamp(0, m.screen_w as i32 - 1) as usize;
        m.y = (m.y as i32 + dy).clamp(0, m.screen_h as i32 - 1) as usize;
        m.buttons = buttons;
        m.has_events = true;
    }
}
```

(Adjust field names to the actual `MouseState`/`MOUSE` definition at virtio_input.rs:313-339; if `push_key_event` is not reachable, copy its body.)

- [ ] **Step 2: Implement `usb.rs`** holding a `static mut` `Option<(Xhci, EnumeratedDevice)>` plus a `static mut [u8; 8]` report buffer and a `prev` keyboard report. `init()`: for `usb3_otg0()` (then otg1/host0/host1 as fallback) call `usb_dwc3::Dwc3Controller::init()`, then `usb_xhci::start()`, `enumerate()`, `configure_hid_endpoint()`, `queue_interrupt_in()`; store state; log result. `poll()`: if `poll_interrupt()` returns a report, dispatch by `iface.protocol`: keyboard → `diff_keyboard_report(prev,cur,&mut out)` → `inject_key` per diff, save `prev=cur`; mouse → `decode_boot_mouse` → `inject_mouse`; then re-`queue_interrupt_in`.

- [ ] **Step 3: Wire `main.rs`** — after the `usb_dwc3::diagnostic(&mut uart)` call:

```rust
#[cfg(any(feature="usb-host", feature="board-orangepi-5-ultra", feature="board-orangepi-ai-station"))]
drivers::usb::init(&mut uart);
```

and in `task_console_io` (main.rs:372-384), after `drivers::virtio_input::poll();`:

```rust
#[cfg(any(feature="usb-host", feature="board-orangepi-5-ultra", feature="board-orangepi-ai-station"))]
drivers::usb::poll();
```

- [ ] **Step 4: Build + host tests** — `cargo build --target aarch64-unknown-none --features board-orangepi-5-ultra` → `Finished`; `cargo test-host` → all prior tests still PASS.

- [ ] **Step 5: On-hardware verify (the real acceptance test):** boot the Orange Pi 5 with a USB keyboard and mouse attached. Type at the login/console — characters appear. Move the mouse — the GUI cursor moves. Serial shows per-event debug lines. THIS is the definition of done for the feature.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add src/drivers/usb.rs src/drivers/usb_xhci.rs src/drivers/virtio_input.rs src/drivers/mod.rs src/main.rs
git commit -m "feat(usb): HID endpoint config + poll loop + input injection — USB keyboard/mouse (HARDWARE-UNVERIFIED)"
```

---

## Phase 3 — Optional: IRQ-driven completion (deferred)

### Task 10: Route xHCI interrupt through GIC (only if polling latency is a problem)

**Files:**
- Modify: `src/drivers/usb_xhci.rs` (set `IMAN.IE=1`, `USBCMD.INTE=1`), `src/drivers/usb.rs` (`pub fn handle_xhci_irq()`), `src/kernel/interrupts.rs` (dispatch), `src/kernel/interrupts.rs::init_irq_routing` (`gic::enable_irq(USB_XHCI_IRQ_ID, 0x40)`).

**Interfaces:**
- Consumes: `crate::drivers::gic::enable_irq(irq_id: u32, priority: u8)`; dispatch pattern in `irq_current_el_spx_handler()` (interrupts.rs:70-89).
- Produces: `pub const USB_XHCI_IRQ_ID: u32 = <RK3588 SPI for usb3-otg0>;` (resolve from the RK3588 TRM interrupt map / device tree — do NOT guess; log `UNKNOWN_IRQ_LAST` to discover it empirically if needed).

- [ ] **Step 1:** Add the IRQ constant (verified against TRM/DT), enable it in `init_irq_routing`, add the dispatch case calling `usb::handle_xhci_irq()`, set `IE`/`INTE`. `handle_xhci_irq` services the event ring (same logic as `poll_interrupt`) and clears `IMAN.IP` + advances `ERDP` with the EHB bit.
- [ ] **Step 2:** Build → `Finished`.
- [ ] **Step 3:** On-hardware: events still arrive with `usb::poll()` removed from the main loop (now IRQ-driven). Confirm no missed/duplicated keystrokes.
- [ ] **Step 4:** Commit `feat(usb): IRQ-driven xHCI event servicing (HARDWARE-UNVERIFIED)`.

---

## Appendix A — If `diagnostic()` shows controllers ABSENT

The MVP assumes the DWC3/xHCI controllers respond. If `usb_dwc3::diagnostic()` prints `ABSENT` for the port you're using, enumeration cannot start. Likely causes, in order:
1. **USB PHY not powered/clocked** — RK3588 USB2/USB3 PHYs need GRF (General Register File) configuration + dedicated PHY clocks beyond `cru_rk3588::enable_all_peripherals()`. This is a separate PHY bring-up task (USB2 PHY: `USBDPPHY`/`U2PHY` GRF regs; USB3 needs the Combo PHY). Verify against the Rockchip vendor U-Boot USB init.
2. **VBUS not enabled** — host-mode ports must drive 5V VBUS; may require a GPIO/regulator poke.
3. **Controller held in reset** — check CRU soft-reset registers for the USB controllers.

This appendix is a flag, not a plan: if hit, write a focused "RK3588 USB PHY bring-up" spec/plan before continuing Phase 2.

## Appendix B — Self-review notes

- Spec coverage: keyboard (Tasks 3, 8, 9), mouse (Tasks 4, 8, 9), enumeration (Task 8), controller (Tasks 6–7), injection/wiring (Task 9), optional IRQ (Task 10). DMA/cache constraints threaded through every hardware task. Diagnostic precondition covered by the already-merged `diagnostic()` + Appendix A.
- Types consistent across tasks: `Trb`, `Ring`, `InterfaceInfo`, `EnumeratedDevice`, `Xhci`, `inject_key`/`inject_mouse` used with the same signatures where produced and consumed.
- Known unknowns (intentionally flagged, not placeholders): exact RK3588 xHCI SPI IRQ number (Task 10, resolve from TRM), and USB PHY bring-up (Appendix A, only if ABSENT).
