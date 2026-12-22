//! USB hub class and xHCI "device behind a hub" rules (2026-12-19) - pure.
//!
//! The xHCI driver knew only devices on a root port.  The Bluetooth half of
//! the Orange Pi 5 Plus' M.2 card is a full-speed device on downstream port 1
//! of the board's Genesys GL3523 hub, whose USB 2 half sits on a root port of
//! the DWC3 xHCI at 0xFC400000 (schematic V1.3.1 sheets 6 and 25, checked
//! 2026-12-19; `reports/Orange Pi 5 Plus Bluetooth USB facts.md`).  Reaching
//! it needs three things the controller glue (`usb_xhci_tree.rs`) builds from
//! the rules here:
//!   * the hub class requests of USB 2.0 chapter 11.24 (hub descriptor, port
//!     power, port reset, port status and its change bits);
//!   * the slot context of a hub (Hub flag, number of ports, TT think time -
//!     xHCI 1.2 section 6.2.2, set with Configure Endpoint as section 4.6.6
//!     says) and of a device behind one (route string, and for a low/full
//!     speed device behind a high-speed hub the hub's slot id and port as
//!     its transaction translator);
//!   * a bulk OUT endpoint context (the driver only had IN endpoints).
//!
//! No register, no allocation, no dependency: host-tested by the inline
//! tests, mounted by `tests/kernel_unit_tests.rs`.  Nothing here has run
//! against silicon - the bit positions are the specification's as read.

/// xHCI port speed ids (PORTSC bits 13:10 and slot context bits 23:20).
pub const SPEED_FULL: u8 = 1;
pub const SPEED_LOW: u8 = 2;
pub const SPEED_HIGH: u8 = 3;
pub const SPEED_SUPER: u8 = 4;

/// `bDeviceClass` of a hub.
pub const CLASS_HUB: u8 = 9;

/// Hub class feature selectors (USB 2.0 table 11-17).
pub const PORT_RESET: u16 = 4;
pub const PORT_POWER: u16 = 8;
pub const C_PORT_CONNECTION: u16 = 16;
pub const C_PORT_ENABLE: u16 = 17;
pub const C_PORT_RESET: u16 = 20;

/// One control request: `bmRequestType`, `bRequest`, `wValue`, `wIndex`,
/// `wLength`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Req {
    pub bm: u8,
    pub req: u8,
    pub val: u16,
    pub idx: u16,
    pub len: u16,
}

/// `GET_DESCRIPTOR(hub)`: class request to the device, descriptor type 0x29.
pub const fn get_hub_descriptor(len: u16) -> Req {
    Req {
        bm: 0xA0,
        req: 6,
        val: 0x2900,
        idx: 0,
        len,
    }
}

/// `SET_FEATURE` on a port (1-based).
pub const fn set_port_feature(port: u8, feature: u16) -> Req {
    Req {
        bm: 0x23,
        req: 3,
        val: feature,
        idx: port as u16,
        len: 0,
    }
}

/// `CLEAR_FEATURE` on a port (1-based).
pub const fn clear_port_feature(port: u8, feature: u16) -> Req {
    Req {
        bm: 0x23,
        req: 1,
        val: feature,
        idx: port as u16,
        len: 0,
    }
}

/// `GET_STATUS` of a port: four bytes, `wPortStatus` then `wPortChange`.
pub const fn get_port_status(port: u8) -> Req {
    Req {
        bm: 0xA3,
        req: 0,
        val: 0,
        idx: port as u16,
        len: 4,
    }
}

/// What the hub descriptor says that the driver uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HubDesc {
    /// Downstream ports (1..=15 accepted: the route string has four bits).
    pub ports: u8,
    /// Time from port power to power good, in milliseconds (the descriptor
    /// counts in 2 ms steps); never under 100 ms, as Linux' hub driver does.
    pub power_good_ms: u16,
    /// TT think time code, `wHubCharacteristics` bits 6:5 (0 = 8 FS bit
    /// times ... 3 = 32); meaningful for a high-speed hub only.
    pub think_time: u8,
}

/// Parse a hub descriptor (USB 2.0 table 11-13).  `None` = not one, cut
/// short, or a port count the route string cannot name.
pub fn parse_hub_descriptor(d: &[u8]) -> Option<HubDesc> {
    if d.len() < 7 || d[0] < 7 || d[1] != 0x29 {
        return None;
    }
    let ports = d[2];
    if ports == 0 || ports > 15 {
        return None;
    }
    let chars = u16::from_le_bytes([d[3], d[4]]);
    let good = u16::from(d[5]) * 2;
    Some(HubDesc {
        ports,
        power_good_ms: if good < 100 { 100 } else { good },
        think_time: ((chars >> 5) & 0x3) as u8,
    })
}

/// A decoded `GET_STATUS(port)` answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PortStatus {
    pub connected: bool,
    pub enabled: bool,
    pub resetting: bool,
    pub powered: bool,
    /// xHCI speed id of the attached device (valid once enabled).
    pub speed: u8,
    pub c_connection: bool,
    pub c_enable: bool,
    pub c_reset: bool,
}

/// Decode the four status bytes of a USB 2 hub port (tables 11-21, 11-22).
pub fn parse_port_status(d: &[u8]) -> Option<PortStatus> {
    if d.len() < 4 {
        return None;
    }
    let st = u16::from_le_bytes([d[0], d[1]]);
    let ch = u16::from_le_bytes([d[2], d[3]]);
    let speed = if st & (1 << 9) != 0 {
        SPEED_LOW
    } else if st & (1 << 10) != 0 {
        SPEED_HIGH
    } else {
        SPEED_FULL
    };
    Some(PortStatus {
        connected: st & 1 != 0,
        enabled: st & (1 << 1) != 0,
        resetting: st & (1 << 4) != 0,
        powered: st & (1 << 8) != 0,
        speed,
        c_connection: ch & 1 != 0,
        c_enable: ch & (1 << 1) != 0,
        c_reset: ch & (1 << 4) != 0,
    })
}

/// Is a port reset over, and did it leave the port usable?
/// `None` = still running.
pub fn reset_outcome(s: &PortStatus) -> Option<bool> {
    if s.resetting || !s.c_reset {
        return None;
    }
    Some(s.connected && s.enabled)
}

/// Route string of a device on `port` of a hub that itself sits on a root
/// port (tier 1): the port number in the lowest nibble (xHCI 8.9).  Deeper
/// tiers are not supported by the glue, so nothing else is built here.
pub const fn route_tier1(port: u8) -> u32 {
    (port & 0xF) as u32
}

/// Does a device of `child_speed` behind a hub of `hub_speed` need the hub
/// as its transaction translator?
pub const fn needs_tt(hub_speed: u8, child_speed: u8) -> bool {
    hub_speed == SPEED_HIGH && (child_speed == SPEED_FULL || child_speed == SPEED_LOW)
}

/// Slot context of a device behind a tier-1 hub, for Address Device.
///
/// word0 19:0 route string, 23:20 speed, 31:27 context entries;
/// word1 23:16 root hub port number;
/// word2 7:0 TT hub slot id, 15:8 TT port number (only when `needs_tt`).
pub fn child_slot_context(
    hub_slot: u8,
    hub_speed: u8,
    hub_port: u8,
    root_port: u8,
    child_speed: u8,
    context_entries: u8,
) -> [u32; 8] {
    let mut w = [0u32; 8];
    w[0] = route_tier1(hub_port)
        | ((u32::from(child_speed) & 0xF) << 20)
        | ((u32::from(context_entries) & 0x1F) << 27);
    w[1] = u32::from(root_port) << 16;
    if needs_tt(hub_speed, child_speed) {
        w[2] = u32::from(hub_slot) | (u32::from(hub_port) << 8);
    }
    w
}

/// Turn a device's slot context (as the controller holds it) into the input
/// slot context that declares it a hub: Hub flag (word0 bit 26), number of
/// ports (word1 31:24), TT think time (word2 17:16, high-speed hubs only).
/// Multi-TT (word0 bit 25) is left off: the hub stays on its single-TT
/// interface setting.
pub fn hub_slot_context(mut slot: [u32; 8], hub_speed: u8, d: &HubDesc) -> [u32; 8] {
    slot[0] = (slot[0] & !(1 << 25)) | (1 << 26);
    slot[1] = (slot[1] & 0x00FF_FFFF) | (u32::from(d.ports) << 24);
    slot[2] &= !(0x3 << 16);
    if hub_speed == SPEED_HIGH {
        slot[2] |= (u32::from(d.think_time) & 0x3) << 16;
    }
    // Word 3 (device address, slot state) is the controller's: zero on input.
    slot[3] = 0;
    slot
}

/// Replace the Context Entries field (word0 31:27) of a slot context.
pub fn with_context_entries(mut slot: [u32; 8], entries: u8) -> [u32; 8] {
    slot[0] = (slot[0] & 0x07FF_FFFF) | ((u32::from(entries) & 0x1F) << 27);
    slot[3] = 0;
    slot
}

/// Bulk OUT endpoint context (xHCI 6.2.3): EP type 2, `CErr` 3, max packet
/// size, dequeue pointer with the cycle bit, average TRB length.
pub fn bulk_out_context(tr_dequeue_phys: u64, max_packet: u16, cycle: bool) -> [u32; 8] {
    let mut w = [0u32; 8];
    w[1] = (2 << 3) | (3 << 1) | (u32::from(max_packet) << 16);
    w[2] = (tr_dequeue_phys as u32 & !0xF) | u32::from(cycle);
    w[3] = (tr_dequeue_phys >> 32) as u32;
    w[4] = u32::from(max_packet);
    w
}

/// Device context index of an endpoint address (xHCI 4.5.1).
pub const fn dci(ep_addr: u8) -> u8 {
    (ep_addr & 0x0F) * 2 + ((ep_addr >> 7) & 1)
}

/// Bytes a completed IN transfer delivered: the armed length less the
/// event's residual (status bits 23:0), never more than was armed.
pub fn received(armed: usize, event_status: u32) -> usize {
    armed.saturating_sub((event_status & 0x00FF_FFFF) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    // GL3523-style USB 2 hub descriptor: 4 ports, per-port power switching,
    // TT think time code 1 (16 FS bit times), 100 ms to power good.
    const HUB: [u8; 9] = [9, 0x29, 4, 0x29, 0x00, 50, 100, 0x00, 0xFF];

    #[test]
    fn hub_descriptor_is_read() {
        let d = parse_hub_descriptor(&HUB).unwrap();
        assert_eq!(d.ports, 4);
        assert_eq!(d.power_good_ms, 100);
        assert_eq!(d.think_time, 1);
    }

    #[test]
    fn hub_descriptor_refusals_and_floor() {
        assert!(parse_hub_descriptor(&HUB[..6]).is_none());
        let mut d = HUB;
        d[1] = 0x2A; // a SuperSpeed hub descriptor is another layout
        assert!(parse_hub_descriptor(&d).is_none());
        d = HUB;
        d[2] = 0;
        assert!(parse_hub_descriptor(&d).is_none());
        d[2] = 16; // the route string has four bits per tier
        assert!(parse_hub_descriptor(&d).is_none());
        d = HUB;
        d[5] = 1; // 2 ms stated: the 100 ms floor applies
        assert_eq!(parse_hub_descriptor(&d).unwrap().power_good_ms, 100);
        d[5] = 200;
        assert_eq!(parse_hub_descriptor(&d).unwrap().power_good_ms, 400);
    }

    #[test]
    fn requests_have_the_class_bytes() {
        assert_eq!(
            get_hub_descriptor(9),
            Req {
                bm: 0xA0,
                req: 6,
                val: 0x2900,
                idx: 0,
                len: 9
            }
        );
        let p = set_port_feature(3, PORT_POWER);
        assert_eq!((p.bm, p.req, p.val, p.idx, p.len), (0x23, 3, 8, 3, 0));
        let c = clear_port_feature(1, C_PORT_RESET);
        assert_eq!((c.bm, c.req, c.val, c.idx, c.len), (0x23, 1, 20, 1, 0));
        let s = get_port_status(2);
        assert_eq!((s.bm, s.req, s.val, s.idx, s.len), (0xA3, 0, 0, 2, 4));
    }

    #[test]
    fn port_status_bits() {
        // Powered, connected, enabled, full speed; connection changed.
        let s = parse_port_status(&[0x03, 0x01, 0x01, 0x00]).unwrap();
        assert!(s.connected && s.enabled && s.powered && !s.resetting);
        assert_eq!(s.speed, SPEED_FULL);
        assert!(s.c_connection && !s.c_reset && !s.c_enable);
        // Low speed (bit 9) and high speed (bit 10).
        assert_eq!(
            parse_port_status(&[0x03, 0x03, 0, 0]).unwrap().speed,
            SPEED_LOW
        );
        assert_eq!(
            parse_port_status(&[0x03, 0x05, 0, 0]).unwrap().speed,
            SPEED_HIGH
        );
        assert!(parse_port_status(&[0, 0, 0]).is_none());
    }

    #[test]
    fn reset_outcome_waits_for_the_change_bit() {
        let running = parse_port_status(&[0x11, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(reset_outcome(&running), None);
        // Reset bit already clear but the change bit not yet set.
        let early = parse_port_status(&[0x03, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(reset_outcome(&early), None);
        let done = parse_port_status(&[0x03, 0x01, 0x10, 0x00]).unwrap();
        assert_eq!(reset_outcome(&done), Some(true));
        // The device left during the reset.
        let gone = parse_port_status(&[0x00, 0x01, 0x11, 0x00]).unwrap();
        assert_eq!(reset_outcome(&gone), Some(false));
    }

    #[test]
    fn child_behind_a_high_speed_hub_names_its_translator() {
        // Full-speed device on port 1 of the hub in slot 1 on root port 1.
        let w = child_slot_context(1, SPEED_HIGH, 1, 1, SPEED_FULL, 1);
        assert_eq!(w[0] & 0xFFFFF, 1, "route string = hub port");
        assert_eq!((w[0] >> 20) & 0xF, u32::from(SPEED_FULL));
        assert_eq!(w[0] >> 27, 1);
        assert_eq!((w[1] >> 16) & 0xFF, 1, "root port of the hub");
        assert_eq!(w[1] >> 24, 0, "number of ports is a hub's field");
        assert_eq!(w[2] & 0xFF, 1, "TT hub slot id");
        assert_eq!((w[2] >> 8) & 0xFF, 1, "TT port number");
    }

    #[test]
    fn no_translator_without_a_speed_step() {
        // A high-speed device behind a high-speed hub, and a full-speed
        // device behind a full-speed hub, talk at the hub's own speed.
        assert_eq!(child_slot_context(2, SPEED_HIGH, 3, 2, SPEED_HIGH, 1)[2], 0);
        assert_eq!(child_slot_context(2, SPEED_FULL, 3, 2, SPEED_FULL, 1)[2], 0);
        assert!(needs_tt(SPEED_HIGH, SPEED_LOW));
        assert!(!needs_tt(SPEED_SUPER, SPEED_FULL));
        let w = child_slot_context(2, SPEED_HIGH, 3, 2, SPEED_HIGH, 1);
        assert_eq!(w[0] & 0xFFFFF, 3);
        assert_eq!((w[1] >> 16) & 0xFF, 2);
    }

    #[test]
    fn hub_slot_context_keeps_the_device_fields() {
        // What the controller holds for an addressed high-speed device on
        // root port 1: route 0, speed 3, one context entry, address 1.
        let held = [(3 << 20) | (1 << 27), 1 << 16, 0, 0x0800_0001, 0, 0, 0, 0];
        let d = parse_hub_descriptor(&HUB).unwrap();
        let w = hub_slot_context(held, SPEED_HIGH, &d);
        assert_ne!(w[0] & (1 << 26), 0, "Hub flag");
        assert_eq!(w[0] & (1 << 25), 0, "single TT");
        assert_eq!((w[0] >> 20) & 0xF, 3);
        assert_eq!(w[0] >> 27, 1);
        assert_eq!(w[1] >> 24, 4, "number of ports");
        assert_eq!((w[1] >> 16) & 0xFF, 1, "root port kept");
        assert_eq!((w[2] >> 16) & 0x3, 1, "think time");
        assert_eq!(w[3], 0, "address and state are not ours to write");
        // A full-speed hub has no translator, so no think time.
        let fs = hub_slot_context(held, SPEED_FULL, &d);
        assert_eq!((fs[2] >> 16) & 0x3, 0);
    }

    #[test]
    fn context_entries_replaced_only() {
        let held = [0x0830_0001, 0x0001_0000, 0x0000_0101, 7, 0, 0, 0, 0];
        let w = with_context_entries(held, 5);
        assert_eq!(w[0] >> 27, 5);
        assert_eq!(w[0] & 0x07FF_FFFF, held[0] & 0x07FF_FFFF);
        assert_eq!(w[1], held[1]);
        assert_eq!(w[2], held[2]);
        assert_eq!(w[3], 0);
    }

    #[test]
    fn bulk_out_context_fields() {
        let w = bulk_out_context(0x1_2345_6780, 64, true);
        assert_eq!((w[1] >> 3) & 0x7, 2, "EP type bulk OUT");
        assert_eq!((w[1] >> 1) & 0x3, 3, "CErr");
        assert_eq!(w[1] >> 16, 64);
        assert_eq!(w[2], 0x2345_6781);
        assert_eq!(w[3], 1);
        assert_eq!(w[4] & 0xFFFF, 64);
        assert_eq!(bulk_out_context(0x1000, 64, false)[2], 0x1000);
    }

    #[test]
    fn dci_and_received() {
        assert_eq!(dci(0x81), 3);
        assert_eq!(dci(0x02), 4);
        assert_eq!(dci(0x82), 5);
        assert_eq!(dci(0x00), 0); // EP0 is DCI 1 by definition, not by this rule
        assert_eq!(received(256, 0x0D00_00F0), 16);
        assert_eq!(received(64, 0x0100_0000), 64);
        assert_eq!(received(16, 0x0100_0040), 0);
    }
}
