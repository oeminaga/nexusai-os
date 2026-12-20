//! HCI codec (Core 5.3 Vol 4 Part E): the commands this host sends and the
//! events it reads.  Pure; every read is bounded.

use crate::{le16, Addr, W};

pub mod opcode {
    pub const DISCONNECT: u16 = 0x0406;
    pub const SET_EVENT_MASK: u16 = 0x0C01;
    pub const RESET: u16 = 0x0C03;
    pub const READ_LOCAL_VERSION: u16 = 0x1001;
    pub const READ_BD_ADDR: u16 = 0x1009;
    pub const LE_SET_EVENT_MASK: u16 = 0x2001;
    pub const LE_READ_BUFFER_SIZE: u16 = 0x2002;
    pub const LE_SET_SCAN_PARAMS: u16 = 0x200B;
    pub const LE_SET_SCAN_ENABLE: u16 = 0x200C;
    pub const LE_CREATE_CONN: u16 = 0x200D;
    pub const LE_CREATE_CONN_CANCEL: u16 = 0x200E;
    pub const LE_CONN_UPDATE: u16 = 0x2013;
    pub const LE_START_ENCRYPTION: u16 = 0x2019;
    pub const LE_LTK_NEG_REPLY: u16 = 0x201B;
    pub const READ_BUFFER_SIZE: u16 = 0x1005;
}

pub mod evt {
    pub const DISCONNECT_COMPLETE: u8 = 0x05;
    pub const ENCRYPTION_CHANGE: u8 = 0x08;
    pub const CMD_COMPLETE: u8 = 0x0E;
    pub const CMD_STATUS: u8 = 0x0F;
    pub const HARDWARE_ERROR: u8 = 0x10;
    pub const NUM_COMPLETED_PACKETS: u8 = 0x13;
    pub const KEY_REFRESH_COMPLETE: u8 = 0x30;
    pub const LE_META: u8 = 0x3E;
    pub const LE_CONN_COMPLETE: u8 = 0x01;
    pub const LE_ADV_REPORT: u8 = 0x02;
    pub const LE_CONN_UPDATE_COMPLETE: u8 = 0x03;
    pub const LE_LTK_REQUEST: u8 = 0x05;
}

/// Disconnection Complete, Encryption Change, Hardware Error, Encryption
/// Key Refresh Complete, LE Meta.
pub const EVENT_MASK: u64 = (1 << 4) | (1 << 7) | (1 << 15) | (1 << 47) | (1 << 61);
/// Connection Complete, Advertising Report, Connection Update Complete,
/// Long Term Key Request.
pub const LE_EVENT_MASK: u64 = 0x17;

/// Longest command this host builds (header + LE Start Encryption).
pub const CMD_MAX: usize = 3 + 28;

/// One command: opcode, parameter length, parameters.
pub fn cmd(opcode: u16, params: &[u8]) -> ([u8; CMD_MAX], usize) {
    let mut w = W::<CMD_MAX>::new();
    w.u16(opcode).u8(params.len() as u8).put(params);
    (w.b, if w.ok { w.n } else { 0 })
}

pub fn le_scan_params(active: bool) -> [u8; 7] {
    // interval 60 ms, window 30 ms (units of 0.625 ms), public own
    // address, accept all.
    [active as u8, 0x60, 0x00, 0x30, 0x00, 0x00, 0x00]
}

pub fn le_create_conn(peer: &Addr) -> [u8; 25] {
    let mut w = W::<25>::new();
    w.u16(0x0060).u16(0x0030); // scan interval / window
    w.u8(0).u8(peer.kind & 1).put(&peer.bytes).u8(0); // no filter list; own = public
    w.u16(24).u16(40); // 30..50 ms connection interval
    w.u16(0).u16(500); // latency 0, supervision 5 s
    w.u16(0).u16(0);
    w.b
}

pub fn le_conn_update(handle: u16, min: u16, max: u16, latency: u16, timeout: u16) -> [u8; 14] {
    let mut w = W::<14>::new();
    w.u16(handle)
        .u16(min)
        .u16(max)
        .u16(latency)
        .u16(timeout)
        .u16(0)
        .u16(0);
    w.b
}

pub fn le_start_encryption(handle: u16, ltk_wire: &[u8; 16]) -> [u8; 28] {
    let mut w = W::<28>::new();
    // Secure Connections keys use Rand = 0 and EDIV = 0.
    w.u16(handle).put(&[0; 8]).u16(0).put(ltk_wire);
    w.b
}

/// A parsed event.  Slices point into the packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Evt<'a> {
    CmdComplete {
        opcode: u16,
        ret: &'a [u8],
    },
    CmdStatus {
        opcode: u16,
        status: u8,
    },
    Disconnect {
        status: u8,
        handle: u16,
        reason: u8,
    },
    Encryption {
        status: u8,
        handle: u16,
        on: bool,
    },
    Completed(&'a [u8]),
    HardwareError(u8),
    LeConn {
        status: u8,
        handle: u16,
        role: u8,
        peer: Addr,
    },
    LeAdv(&'a [u8]),
    LeConnUpdate {
        status: u8,
        handle: u16,
    },
    LeLtkRequest {
        handle: u16,
    },
    Other(u8),
}

/// Parse one event packet (code, length, parameters).
pub fn parse_event(p: &[u8]) -> Option<Evt<'_>> {
    let code = *p.first()?;
    let len = *p.get(1)? as usize;
    let b = p.get(2..2 + len)?;
    Some(match code {
        evt::CMD_COMPLETE => Evt::CmdComplete {
            opcode: le16(b, 1)?,
            ret: b.get(3..)?,
        },
        evt::CMD_STATUS => Evt::CmdStatus {
            status: *b.first()?,
            opcode: le16(b, 2)?,
        },
        evt::DISCONNECT_COMPLETE => Evt::Disconnect {
            status: *b.first()?,
            handle: le16(b, 1)? & 0x0FFF,
            reason: *b.get(3)?,
        },
        evt::ENCRYPTION_CHANGE => Evt::Encryption {
            status: *b.first()?,
            handle: le16(b, 1)? & 0x0FFF,
            on: *b.get(3)? != 0,
        },
        evt::KEY_REFRESH_COMPLETE => Evt::Encryption {
            status: *b.first()?,
            handle: le16(b, 1)? & 0x0FFF,
            on: true,
        },
        evt::NUM_COMPLETED_PACKETS => {
            let n = *b.first()? as usize;
            Evt::Completed(b.get(1..1 + n * 4)?)
        }
        evt::HARDWARE_ERROR => Evt::HardwareError(*b.first()?),
        evt::LE_META => match *b.first()? {
            evt::LE_CONN_COMPLETE => {
                let mut a = [0u8; 6];
                a.copy_from_slice(b.get(6..12)?);
                Evt::LeConn {
                    status: *b.get(1)?,
                    handle: le16(b, 2)? & 0x0FFF,
                    role: *b.get(4)?,
                    peer: Addr::new(*b.get(5)? & 1, a),
                }
            }
            evt::LE_ADV_REPORT => Evt::LeAdv(b.get(1..)?),
            evt::LE_CONN_UPDATE_COMPLETE => Evt::LeConnUpdate {
                status: *b.get(1)?,
                handle: le16(b, 2)? & 0x0FFF,
            },
            evt::LE_LTK_REQUEST => Evt::LeLtkRequest {
                handle: le16(b, 1)? & 0x0FFF,
            },
            _ => Evt::Other(code),
        },
        _ => Evt::Other(code),
    })
}

/// One report of an LE Advertising Report event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AdvReport<'a> {
    pub kind: u8,
    pub addr: Addr,
    pub data: &'a [u8],
    pub rssi: i8,
}

/// Walk the reports of one event body (`num_reports` first).
pub struct AdvIter<'a> {
    left: u8,
    b: &'a [u8],
}

impl<'a> AdvIter<'a> {
    pub fn new(body: &'a [u8]) -> Self {
        match body.split_first() {
            Some((&n, rest)) => Self { left: n, b: rest },
            None => Self { left: 0, b: &[] },
        }
    }
}

impl<'a> Iterator for AdvIter<'a> {
    type Item = AdvReport<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let b = self.b;
        let len = *b.get(8)? as usize;
        let data = b.get(9..9 + len)?;
        let rssi = *b.get(9 + len)? as i8;
        let mut a = [0u8; 6];
        a.copy_from_slice(b.get(2..8)?);
        let r = AdvReport {
            kind: b[0],
            addr: Addr::new(b[1] & 1, a),
            data,
            rssi,
        };
        self.b = &b[10 + len..];
        Some(r)
    }
}

/// ACL header: handle, packet boundary flag (0 = start from the host,
/// 1 = continuation, 2 = start from the controller), data length.
pub fn acl_header(p: &[u8]) -> Option<(u16, u8, usize)> {
    let h = le16(p, 0)?;
    Some((h & 0x0FFF, ((h >> 12) & 3) as u8, le16(p, 2)? as usize))
}
