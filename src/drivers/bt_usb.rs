//! USB transport for a Bluetooth controller (2026-12-19).  First board run
//! 2026-12-30 (5 Plus): commands, events and the patch download work; data
//! packets (a connection) have never been sent on a board.
//!
//! The Bluetooth half of the Orange Pi 5 Plus' RTL8852BE M.2 card is a
//! full-speed USB device (0bda:b85b, class E0/01/01).  Where it sits was
//! settled from the board's schematic (V1.3.1, sheets 6 and 25) on
//! 2026-12-19: downstream port 1 of the on-board Genesys GL3523 hub, whose
//! USB 2 half is on a root port of the DWC3 xHCI at 0xFC400000.  The hub is
//! powered by GPIO3_B7 (`vcc5v0_usb20` in the mainline device tree, driven
//! by `usb2phy_rk3588::enable_host_port_supplies` on a `bt-usb` build).
//! GPIO0_C5 is the card's Bluetooth enable (M.2 pin 54) per the schematic,
//! but no upstream device tree names it, so the board table does not carry
//! it and this kernel does not drive it: the pad's reset pull-up is what
//! keeps the radio enabled.  If the board shows no device on the hub port,
//! that line is the first thing to measure.
//!
//! The host-controller side is `usb_xhci_tree.rs` (hub, the device behind
//! it, its three endpoints).  This file is the seam to `kernel/bt_svc.rs`:
//!   * `send`: a command goes out as a class control request, data on the
//!     bulk OUT endpoint - both wait for their completion;
//!   * what the controller sends arrives here in USB-packet-sized pieces
//!     (`on_chunk`, called by the xHCI pump), is put back together by
//!     `nxbt::usb::Asm` and queued whole for `recv`.

use nxbt::usb::{Asm, ASM_MAX};
use nxbt::Pkt;
use spin::Mutex;

/// Whole packets waiting for `recv`.
const QUEUE: usize = 8;

struct Slot {
    kind: Pkt,
    len: usize,
    data: [u8; ASM_MAX],
}

struct Rx {
    evt: Asm,
    acl: Asm,
    q: [Slot; QUEUE],
    head: usize,
    count: usize,
    /// Packets dropped because `recv` was not keeping up.
    overruns: u32,
}

const EMPTY: Slot = Slot {
    kind: Pkt::Evt,
    len: 0,
    data: [0; ASM_MAX],
};

static RX: Mutex<Rx> = Mutex::new(Rx {
    evt: Asm::events(),
    acl: Asm::data(),
    q: [EMPTY; QUEUE],
    head: 0,
    count: 0,
    overruns: 0,
});

impl Rx {
    fn clear(&mut self) {
        self.evt.reset();
        self.acl.reset();
        self.head = 0;
        self.count = 0;
    }
}

/// A controller was taken: start both streams from their beginning.
pub(crate) fn on_attached() {
    if let Some(mut rx) = RX.try_lock() {
        rx.clear();
    }
}

/// The controller left (unplugged, hub gone, endpoint given up).
pub(crate) fn on_gone() {
    if let Some(mut rx) = RX.try_lock() {
        rx.clear();
    }
}

/// One USB packet's worth of an incoming stream.  Never blocks: this runs
/// inside the xHCI pump.
pub(crate) fn on_chunk(is_event: bool, chunk: &[u8]) {
    let Some(mut guard) = RX.try_lock() else {
        return;
    };
    let rx = &mut *guard;
    let (asm, kind) = if is_event {
        (&mut rx.evt, Pkt::Evt)
    } else {
        (&mut rx.acl, Pkt::Acl)
    };
    let Some(pkt) = asm.push(chunk) else {
        return;
    };
    if rx.count == QUEUE {
        rx.overruns = rx.overruns.saturating_add(1);
        return;
    }
    let at = (rx.head + rx.count) % QUEUE;
    let slot = &mut rx.q[at];
    slot.kind = kind;
    slot.len = pkt.len();
    slot.data[..pkt.len()].copy_from_slice(pkt);
    rx.count += 1;
}

/// Is a Bluetooth controller enumerated?
pub fn present() -> bool {
    crate::drivers::usb_xhci::bt_identity().is_some()
}

/// Its USB vendor id (0x0BDA = Realtek: needs the patch before HCI Reset).
pub fn vendor() -> u16 {
    crate::drivers::usb_xhci::bt_identity().map_or(0, |(vid, _)| vid)
}

/// Send one whole HCI packet: a command as a class control request on
/// endpoint 0, ACL data on the bulk OUT endpoint.
pub fn send(kind: Pkt, data: &[u8]) -> bool {
    match kind {
        Pkt::Cmd => crate::drivers::usb_xhci::bt_send_command(data),
        Pkt::Acl => crate::drivers::usb_xhci::bt_send_acl(data),
        _ => false,
    }
}

/// One whole reassembled HCI packet, when there is one.
pub fn recv(out: &mut [u8]) -> Option<(Pkt, usize)> {
    // The Bluetooth pump may run where no other USB pump does.
    crate::drivers::usb_xhci::poll();
    let mut rx = RX.try_lock()?;
    if rx.count == 0 {
        return None;
    }
    let at = rx.head;
    let (kind, len) = (rx.q[at].kind, rx.q[at].len);
    rx.head = (at + 1) % QUEUE;
    rx.count -= 1;
    if len > out.len() {
        return None;
    }
    out[..len].copy_from_slice(&rx.q[at].data[..len]);
    Some((kind, len))
}

/// (stream resets of the event assembler, of the data assembler, packets
/// dropped at a full queue) - for `bt status`.
pub fn rx_trouble() -> (u32, u32, u32) {
    match RX.try_lock() {
        Some(rx) => (rx.evt.dropped, rx.acl.dropped, rx.overruns),
        None => (0, 0, 0),
    }
}
