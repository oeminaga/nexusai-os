//! USB gadget descriptors and EP0 SETUP decoder for the NexusAI MTP device
//! (2026-11-16, USB MTP board transport plan 3 Task 3; feature `usb-mtp`).
//! Pure leaf, host-tested in `tests/usb_gadget_desc_tests.rs`; the DWC3
//! device-mode driver (Task 5) feeds it 8-byte SETUP packets and executes the
//! returned `Ep0` action.
//!
//! Sources: USB 2.0 spec §9.4 (standard requests) and §9.6 (descriptor field
//! order: device, configuration, interface, endpoint, device_qualifier,
//! other_speed_configuration); USB Still Image Class / MTP 1.1 (class 6,
//! subclass 1, protocol 1; class requests 0x64 Cancel, 0x66 Device Reset,
//! 0x67 Get Device Status); Microsoft OS 1.0 Descriptors Specification (the
//! `MSFT100` string at index 0xEE carries the vendor code, and the extended
//! compat ID feature descriptor, wIndex 0x0004, names the `MTP` compatible ID
//! so Windows binds its in-box MTP driver with no INF install).
//!
//! The board is self-powered and never draws from the PC: bmAttributes 0xC0,
//! bMaxPower 0.  The serial string is the caller's (`Identity::serial`); this
//! module never derives it.

extern crate alloc;
use alloc::vec::Vec;

/// pid.codes test VID/PID; a production PID is an open item (handbook).
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;
pub const EP_OUT: u8 = 0x01;
pub const EP_IN: u8 = 0x81;
pub const EP_INT: u8 = 0x82;
/// MS OS 1.0 bMS_VendorCode returned in the MSFT100 string.
pub const MS_VENDOR_CODE: u8 = 0x01;

const STR_MFR: &str = "NexusAI";
const STR_PRODUCT: &str = "NexusAI Recordings";
const STR_IFACE: &str = "MTP";

/// Which USB function the gadget presents (2026-11-21, read-only drive plan
/// Task 4): `Msc` = Bulk-Only mass storage (class 08/06/50, the emulated
/// exFAT stick), `Mtp` = the original MTP device.  One function per
/// configuration; the caller picks it at gadget start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Function {
    Msc,
    Mtp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    High,
    Full,
}

pub struct Identity<'a> {
    pub serial: &'a str,
}

/// bcdDevice per function (2026-11-21, read-only drive final review):
/// both functions share VID/PID and serial (a production PID is an open
/// operator item), so a Windows PC that once bound the board as MTP (WPD
/// driver + the cached MS OS 0xEE answer, keyed by VID/PID/bcdDevice) would
/// keep that binding when the same identity comes back as class 08/06/50.
/// A different bcdDevice for mass storage makes it a new device to Windows.
/// MTP keeps 1.00 (its bytes are unchanged since plan 3).
const fn bcd_device(f: Function) -> u16 {
    match f {
        Function::Mtp => 0x0100,
        Function::Msc => 0x0200,
    }
}

/// Device descriptor, USB 2.0 §9.6.1.
#[must_use]
pub fn device(_id: &Identity, f: Function) -> [u8; 18] {
    let bcd = bcd_device(f);
    [
        18,
        1,
        0x00,
        0x02, // bLength, DEVICE, bcdUSB 2.00
        0,
        0,
        0,
        64, // class/sub/proto per interface, bMaxPacketSize0
        (VID & 0xFF) as u8,
        (VID >> 8) as u8,
        (PID & 0xFF) as u8,
        (PID >> 8) as u8,
        (bcd & 0xFF) as u8,
        (bcd >> 8) as u8, // bcdDevice (`bcd_device`)
        1,
        2,
        3,
        1, // iManufacturer, iProduct, iSerialNumber, bNumConfigurations
    ]
}

/// Device qualifier, §9.6.2: the other-speed view of a 64-byte-EP0 device.
#[must_use]
pub fn qualifier() -> [u8; 10] {
    [10, 6, 0x00, 0x02, 0, 0, 0, 64, 1, 0]
}

/// Configuration (or, with `other`, OTHER_SPEED_CONFIGURATION type 7 whose
/// bulk packet sizes belong to the opposite speed), §9.6.3.  MTP: 9 + 9 +
/// 3*7 = 39.  Mass storage (BOT 1.0 §4.1): one interface (08/06/50), bulk OUT
/// + bulk IN, no interrupt endpoint: 9 + 9 + 2*7 = 32.
#[must_use]
pub fn config(speed: Speed, other: bool, f: Function) -> Vec<u8> {
    let effective_high = (speed == Speed::High) != other;
    let bulk: u16 = if effective_high { 512 } else { 64 };
    let (b0, b1) = ((bulk & 0xFF) as u8, (bulk >> 8) as u8);
    let total: u8 = if f == Function::Msc { 32 } else { 39 };
    let mut v = Vec::with_capacity(usize::from(total));
    // bNumInterfaces 1, bConfigurationValue 1, iConfiguration 0,
    // self-powered, bMaxPower 0.
    v.extend_from_slice(&[9, if other { 7 } else { 2 }, total, 0, 1, 1, 0, 0xC0, 0]);
    match f {
        Function::Mtp => {
            // Interface 0 alt 0: 3 endpoints, MTP (still image 6/1/1), iInterface 4.
            v.extend_from_slice(&[9, 4, 0, 0, 3, 6, 1, 1, 4]);
            v.extend_from_slice(&[7, 5, EP_OUT, 2, b0, b1, 0]);
            v.extend_from_slice(&[7, 5, EP_IN, 2, b0, b1, 0]);
            // Event endpoint: interrupt, 64 B, bInterval 6.
            v.extend_from_slice(&[7, 5, EP_INT, 3, 64, 0, 6]);
        }
        Function::Msc => {
            // Interface 0 alt 0: 2 endpoints, mass storage / SCSI transparent
            // command set / Bulk-Only, no interface string (string 4 is "MTP").
            v.extend_from_slice(&[9, 4, 0, 0, 2, 0x08, 0x06, 0x50, 0]);
            v.extend_from_slice(&[7, 5, EP_OUT, 2, b0, b1, 0]);
            v.extend_from_slice(&[7, 5, EP_IN, 2, b0, b1, 0]);
        }
    }
    v
}

fn utf16_string(s: &str) -> Vec<u8> {
    let mut v = alloc::vec![0u8, 3];
    for u in s.encode_utf16() {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v[0] = v.len().min(255) as u8;
    v
}

/// String descriptors, §9.6.7.  0 = LANGID (US English), 1 manufacturer,
/// 2 product, 3 serial, 4 interface, 0xEE = MS OS 1.0 `MSFT100` (UTF-16LE,
/// then bMS_VendorCode and a pad byte, 18 bytes).
#[must_use]
pub fn string(index: u8, id: &Identity) -> Option<Vec<u8>> {
    match index {
        0 => Some(alloc::vec![4, 3, 0x09, 0x04]),
        1 => Some(utf16_string(STR_MFR)),
        2 => Some(utf16_string(STR_PRODUCT)),
        3 => Some(utf16_string(id.serial)),
        4 => Some(utf16_string(STR_IFACE)),
        0xEE => {
            let mut v = utf16_string("MSFT100");
            v.extend_from_slice(&[MS_VENDOR_CODE, 0]);
            v[0] = v.len() as u8;
            Some(v)
        }
        _ => None,
    }
}

/// MS OS 1.0 extended compat ID feature descriptor (40 bytes): one function,
/// interface 0, compatibleID `MTP`.
#[must_use]
pub fn ms_compat_id() -> [u8; 40] {
    let mut d = [0u8; 40];
    d[0] = 40; // dwLength (LE)
    d[4] = 0x00; // bcdVersion 0x0100
    d[5] = 0x01;
    d[6] = 0x04; // wIndex 0x0004 = extended compat ID
    d[8] = 1; // bCount; 7 reserved bytes follow
    d[16] = 0; // bFirstInterfaceNumber; d[17] reserved
    d[18..21].copy_from_slice(b"MTP"); // compatibleID, 8 bytes NUL-padded
    d
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

#[must_use]
pub fn parse_setup(b: &[u8; 8]) -> Setup {
    Setup {
        request_type: b[0],
        request: b[1],
        value: u16::from_le_bytes([b[2], b[3]]),
        index: u16::from_le_bytes([b[4], b[5]]),
        length: u16::from_le_bytes([b[6], b[7]]),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ep0 {
    In(Vec<u8>),
    Status,
    SetAddress(u8),
    SetConfig(u8),
    ClearHalt(u8),
    MtpCancel,
    MtpReset,
    MtpStatus,
    /// Bulk-Only Mass Storage Reset (BOT 1.0 §3.1: 0x21, 0xFF, wLength 0).
    MscReset,
    Stall,
}

fn reply(mut v: Vec<u8>, s: &Setup) -> Ep0 {
    v.truncate(usize::from(s.length));
    Ep0::In(v)
}

/// Decide the EP0 action for one SETUP packet (USB 2.0 §9.4).  `configured`
/// is true after SET_CONFIGURATION(1): GET_INTERFACE / SET_INTERFACE are
/// STALLed before that, GET_CONFIGURATION reports 0 / 1 accordingly.  IN
/// replies are cut to wLength.  Class requests and the MS OS descriptors
/// belong to the active function `f`; anything not listed STALLs.
#[must_use]
pub fn decide(s: &Setup, speed: Speed, id: &Identity, configured: bool, f: Function) -> Ep0 {
    let mtp = f == Function::Mtp;
    match (s.request_type, s.request) {
        (0x80, 6) => {
            let idx = (s.value & 0xFF) as u8;
            match (s.value >> 8) as u8 {
                1 if idx == 0 => reply(device(id, f).to_vec(), s),
                2 if idx == 0 => reply(config(speed, false, f), s),
                // MS OS string 0xEE exists only for MTP (Windows would otherwise
                // probe vendor requests on a mass-storage device).
                3 if idx == 0xEE && !mtp => Ep0::Stall,
                3 => string(idx, id).map_or(Ep0::Stall, |v| reply(v, s)),
                6 if idx == 0 => reply(qualifier().to_vec(), s),
                7 if idx == 0 => reply(config(speed, true, f), s),
                _ => Ep0::Stall,
            }
        }
        (0x00, 5) => Ep0::SetAddress((s.value & 0x7F) as u8),
        (0x00, 9) if s.value <= 1 => Ep0::SetConfig(s.value as u8),
        // Self-powered, no remote wakeup; interface/endpoint status is 0.
        (0x80, 0) => reply(alloc::vec![1, 0], s),
        (0x81 | 0x82, 0) => reply(alloc::vec![0, 0], s),
        (0x80, 8) => reply(alloc::vec![u8::from(configured)], s),
        (0x02, 1) if s.value == 0 => Ep0::ClearHalt((s.index & 0xFF) as u8),
        (0x81, 10) if configured => reply(alloc::vec![0], s),
        (0x01, 11) if configured && s.value == 0 => Ep0::Status,
        (0x21, 0x64) if mtp => Ep0::MtpCancel,
        (0x21, 0x66) if mtp => Ep0::MtpReset,
        (0xA1, 0x67) if mtp => Ep0::MtpStatus,
        // BOT 1.0 §3.1 Mass Storage Reset, §3.2 Get Max LUN (one LUN: 0):
        // wValue 0 and wIndex = interface 0, the reset without a data stage;
        // anything else is a request error (2026-11-22).
        (0x21, 0xFF) if !mtp && s.value == 0 && s.index == 0 && s.length == 0 => Ep0::MscReset,
        (0xA1, 0xFE) if !mtp && s.value == 0 && s.index == 0 => reply(alloc::vec![0], s),
        // MS OS 1.0: device (0xC0) or interface (0xC1) recipient.
        (0xC0 | 0xC1, 1) if mtp && s.index == 4 => reply(ms_compat_id().to_vec(), s),
        _ => Ep0::Stall,
    }
}
