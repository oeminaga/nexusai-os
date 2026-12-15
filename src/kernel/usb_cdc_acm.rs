//! USB serial framework, part 1 (2026-11-30, sensor sources): recognising a
//! USB serial device and building its control requests.
//!
//! Pure leaf: no USB stack, no I/O, `core` only, so it is host-tested and
//! every byte it reads comes from an UNTRUSTED device (bounded walks, no
//! panics).  The xHCI glue that claims the interface and moves the bulk
//! data is NOT built yet; it plugs in as one more `sensor_svc::Link`.
//!
//! What is supported is the standard class only: CDC ACM (USB CDC 1.2,
//! PSTN 1.2 - communications interface class 0x02 subclass 0x02 plus a data
//! interface class 0x0A with one bulk IN and one bulk OUT endpoint).  That
//! is what a microcontroller with native USB presents (the usual choice for
//! a new sensor) and it needs no vendor code.
//!
//! USB-to-serial bridge chips (CP210x, FTDI, CH34x, PL2303) are vendor
//! specific.  They are RECOGNISED, so the operator is told what is plugged
//! in and why it does not work, but deliberately not driven: their baud
//! setup is undocumented vendor protocol that cannot be verified here.
#![allow(dead_code)]

/// Class codes (USB-IF).
const CLASS_COMM: u8 = 0x02;
const SUBCLASS_ACM: u8 = 0x02;
const CLASS_CDC_DATA: u8 = 0x0A;
const DESC_INTERFACE: u8 = 0x04;
const DESC_ENDPOINT: u8 = 0x05;
const EP_XFER_MASK: u8 = 0x03;
const EP_BULK: u8 = 0x02;
const EP_INTERRUPT: u8 = 0x03;

/// The interfaces and endpoints of a CDC ACM function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcmInfo {
    /// Communications interface: the target of the class requests.
    pub comm_if: u8,
    pub data_if: u8,
    /// Bulk IN endpoint address (bit 7 set) and its max packet size.
    pub ep_in: u8,
    pub mps_in: u16,
    /// Bulk OUT endpoint address and its max packet size.
    pub ep_out: u8,
    pub mps_out: u16,
    /// Interrupt IN notification endpoint, if the device has one.
    pub ep_notify: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// A standard CDC ACM serial port: supported.
    Acm(AcmInfo),
    /// A vendor-specific USB-to-serial bridge: recognised, not driven.
    Bridge(&'static str),
    NotSerial,
}

/// Bridge chips by vendor / product id (their public ids).
pub fn bridge_name(vid: u16, pid: u16) -> Option<&'static str> {
    match (vid, pid) {
        (0x10C4, 0xEA60 | 0xEA70) => Some("Silicon Labs CP210x"),
        (0x0403, 0x6001 | 0x6010 | 0x6011 | 0x6014 | 0x6015) => Some("FTDI"),
        (0x1A86, 0x7523 | 0x5523 | 0x55D4) => Some("WCH CH34x"),
        (0x067B, 0x2303 | 0x23A3) => Some("Prolific PL2303"),
        _ => None,
    }
}

/// Classify a device from its configuration descriptor (the whole
/// `wTotalLength` blob) and its ids.
pub fn probe(cfg: &[u8], vid: u16, pid: u16) -> Probe {
    if let Some(a) = find_acm(cfg) {
        return Probe::Acm(a);
    }
    match bridge_name(vid, pid) {
        Some(n) => Probe::Bridge(n),
        None => Probe::NotSerial,
    }
}

fn find_acm(cfg: &[u8]) -> Option<AcmInfo> {
    let mut comm_if: Option<u8> = None;
    let mut notify: Option<u8> = None;
    // The data interface being collected: (number, in, out).
    let mut data: Option<(u8, Option<(u8, u16)>, Option<(u8, u16)>)> = None;
    let mut done: Option<(u8, (u8, u16), (u8, u16))> = None;
    // Which kind of interface the endpoints that follow belong to.
    #[derive(PartialEq)]
    enum In {
        Other,
        Comm,
        Data,
    }
    let mut cur = In::Other;
    let mut at = 0usize;
    while at + 2 <= cfg.len() {
        let len = usize::from(cfg[at]);
        if len < 2 || at + len > cfg.len() {
            break; // malformed: stop, keep what was complete
        }
        let d = &cfg[at..at + len];
        match d[1] {
            DESC_INTERFACE if len >= 9 => {
                // Alternate settings other than 0 are not used.
                let (num, alt, class, sub) = (d[2], d[3], d[5], d[6]);
                cur = if alt != 0 {
                    In::Other
                } else if class == CLASS_COMM && sub == SUBCLASS_ACM {
                    if comm_if.is_none() {
                        comm_if = Some(num);
                    }
                    In::Comm
                } else if class == CLASS_CDC_DATA && done.is_none() {
                    data = Some((num, None, None));
                    In::Data
                } else {
                    In::Other
                };
            }
            DESC_ENDPOINT if len >= 7 => {
                let (addr, attr) = (d[2], d[3]);
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x07FF;
                let is_in = addr & 0x80 != 0;
                match cur {
                    In::Comm if attr & EP_XFER_MASK == EP_INTERRUPT && is_in => {
                        if notify.is_none() {
                            notify = Some(addr);
                        }
                    }
                    In::Data if attr & EP_XFER_MASK == EP_BULK && mps != 0 => {
                        if let Some((num, i, o)) = data.as_mut() {
                            if is_in && i.is_none() {
                                *i = Some((addr, mps));
                            } else if !is_in && o.is_none() {
                                *o = Some((addr, mps));
                            }
                            if let (Some(i), Some(o)) = (*i, *o) {
                                done = Some((*num, i, o));
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        at += len;
    }
    let (data_if, (ep_in, mps_in), (ep_out, mps_out)) = done?;
    Some(AcmInfo {
        comm_if: comm_if?,
        data_if,
        ep_in,
        mps_in,
        ep_out,
        mps_out,
        ep_notify: notify,
    })
}

/// An 8-byte SETUP packet.
pub type Setup = [u8; 8];

/// `SET_LINE_CODING` (PSTN 6.3.10): SETUP + the 7-byte line coding for
/// `baud`, 8 data bits, no parity, 1 stop bit.
pub fn set_line_coding(comm_if: u8, baud: u32) -> (Setup, [u8; 7]) {
    let b = baud.to_le_bytes();
    (
        [0x21, 0x20, 0, 0, comm_if, 0, 7, 0],
        [b[0], b[1], b[2], b[3], 0, 0, 8],
    )
}

/// `SET_CONTROL_LINE_STATE` (PSTN 6.3.12).  Many devices send nothing until
/// DTR is asserted.
pub fn set_control_line_state(comm_if: u8, dtr: bool, rts: bool) -> Setup {
    [
        0x21,
        0x22,
        u8::from(dtr) | (u8::from(rts) << 1),
        0,
        comm_if,
        0,
        0,
        0,
    ]
}
