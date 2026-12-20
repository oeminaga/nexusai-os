//! A Bluetooth controller on USB (Core 5.3 Vol 4 Part B): recognising the
//! function in a configuration descriptor and putting its packet streams
//! back together.
//!
//! Commands leave as a class request on the control endpoint, events
//! arrive on an interrupt endpoint and data moves on two bulk endpoints.
//! A packet may be spread over several transfers; the length in its own
//! header says where it ends.  Every byte is from an UNTRUSTED device.

use crate::le16;

/// Wireless controller / RF controller / Bluetooth.
pub const CLASS: (u8, u8, u8) = (0xE0, 0x01, 0x01);
/// The class request that carries one HCI command: host-to-device, class,
/// to the device; bRequest 0, wValue 0, wIndex 0.
pub const CMD_REQUEST_TYPE: u8 = 0x20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Endpoints {
    pub iface: u8,
    pub evt_in: u8,
    pub evt_mps: u16,
    pub evt_interval: u8,
    pub acl_in: u8,
    pub acl_in_mps: u16,
    pub acl_out: u8,
    pub acl_out_mps: u16,
}

/// Find the controller's main interface (alternate setting 0 with one
/// interrupt IN and a bulk pair).  Realtek combo modules present it as
/// class E0/01/01 like every standard controller.
pub fn find(cfg: &[u8]) -> Option<Endpoints> {
    let mut at = 0usize;
    let mut cur: Option<Endpoints> = None;
    let done = |e: &Endpoints| e.evt_in != 0 && e.acl_in != 0 && e.acl_out != 0;
    while at + 2 <= cfg.len() {
        let len = cfg[at] as usize;
        if len < 2 || at + len > cfg.len() {
            break;
        }
        let d = &cfg[at..at + len];
        match d[1] {
            0x04 if len >= 9 => {
                if let Some(e) = cur.filter(done) {
                    return Some(e);
                }
                cur = ((d[5], d[6], d[7]) == CLASS && d[3] == 0).then_some(Endpoints {
                    iface: d[2],
                    evt_in: 0,
                    evt_mps: 0,
                    evt_interval: 0,
                    acl_in: 0,
                    acl_in_mps: 0,
                    acl_out: 0,
                    acl_out_mps: 0,
                });
            }
            0x05 if len >= 7 => {
                if let Some(e) = cur.as_mut() {
                    let (addr, kind) = (d[2], d[3] & 3);
                    let mps = le16(d, 4).unwrap_or(0) & 0x07FF;
                    match (kind, addr & 0x80 != 0) {
                        (3, true) if e.evt_in == 0 => {
                            e.evt_in = addr;
                            e.evt_mps = mps;
                            e.evt_interval = d[6];
                        }
                        (2, true) if e.acl_in == 0 => {
                            e.acl_in = addr;
                            e.acl_in_mps = mps;
                        }
                        (2, false) if e.acl_out == 0 => {
                            e.acl_out = addr;
                            e.acl_out_mps = mps;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        at += len;
    }
    cur.filter(done)
        .filter(|e| e.evt_mps != 0 && e.acl_in_mps != 0 && e.acl_out_mps != 0)
}

pub const ASM_MAX: usize = 4 + 1021;

/// Puts one stream (events or data) back together from transfers.
pub struct Asm {
    acl: bool,
    buf: [u8; ASM_MAX],
    n: usize,
    pub dropped: u32,
}

impl Asm {
    pub const fn events() -> Self {
        Self {
            acl: false,
            buf: [0; ASM_MAX],
            n: 0,
            dropped: 0,
        }
    }
    pub const fn data() -> Self {
        Self {
            acl: true,
            buf: [0; ASM_MAX],
            n: 0,
            dropped: 0,
        }
    }
    pub fn reset(&mut self) {
        self.n = 0;
    }

    fn want(&self) -> Option<usize> {
        if self.acl {
            (self.n >= 4).then(|| 4 + u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize)
        } else {
            (self.n >= 2).then(|| 2 + self.buf[1] as usize)
        }
    }

    /// Add what one transfer delivered; a whole packet comes back once its
    /// last byte is in.  Bytes past the end of a packet, or a packet
    /// longer than any controller sends, drop the stream to its start.
    pub fn push(&mut self, chunk: &[u8]) -> Option<&[u8]> {
        if self.n + chunk.len() > ASM_MAX {
            self.n = 0;
            self.dropped += 1;
            return None;
        }
        self.buf[self.n..self.n + chunk.len()].copy_from_slice(chunk);
        self.n += chunk.len();
        let want = self.want()?;
        if want > ASM_MAX || self.n > want {
            self.n = 0;
            self.dropped += 1;
            return None;
        }
        if self.n < want {
            return None;
        }
        self.n = 0;
        Some(&self.buf[..want])
    }
}
