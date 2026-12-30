//! A virtual controller with ONE simulated peripheral (feature `sim`).
//!
//! For the host tests and the QEMU bench transport: it answers the HCI
//! commands the host sends, advertises a heart-rate sensor named
//! "NX-HRM", serves a small attribute table and runs the Security Manager
//! as RESPONDER.  The responder is written separately from the host's
//! initiator (they share only the toolbox in `crypto`, which is checked
//! against the specification's sample data), so the two sides check each
//! other.  It is not a model of any real controller's timing.
//!
//! Attribute table:
//!   1  service 0x1800        2/3  device name (read)
//!   4  service 0x180D        5/6  heart rate measurement (notify), 7 CCCD
//!                            8/9  body sensor location (read)
//!   10 service SIM_SERVICE   11/12 record (read, write; 300 bytes; needs
//!                                  an encrypted link)

use crate::att::{err, op};
use crate::crypto;
use crate::hci::{evt, opcode};
use crate::{le16, rev, Addr, Crypto, Pkt, Uuid, W};

pub const SIM_SERVICE: [u8; 16] = [
    0x01, 0x00, 0x74, 0x62, 0x78, 0x6E, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x5A, 0x4E, 0x00, 0x00,
];
pub const SIM_RECORD: [u8; 16] = [
    0x02, 0x00, 0x74, 0x62, 0x78, 0x6E, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0x5A, 0x4E, 0x00, 0x00,
];
pub const HOST_ADDR: [u8; 6] = [0x55, 0x44, 0x33, 0x22, 0x11, 0x00];
pub const PEER_ADDR: [u8; 6] = [0x01, 0x00, 0x00, 0xEE, 0xFF, 0xC0];
pub const PEER_IRK: [u8; 16] = [
    0x9B, 0x7D, 0x39, 0x0A, 0xA6, 0x10, 0x10, 0x34, 0x05, 0xAD, 0xC8, 0x57, 0xA3, 0x34, 0x02, 0xEC,
];
const HANDLE: u16 = 0x0040;
const Q: usize = 8192;
const FRAG: usize = 27;
const RECORD_MAX: usize = 512;

#[derive(Clone, Copy)]
pub struct Cfg {
    /// The peripheral's pairing IO capability (0..=4).
    pub io: u8,
    /// The six digits the peripheral shows when it is the one displaying.
    pub passkey: u32,
    /// Answer a pairing request WITHOUT Secure Connections.
    pub legacy: bool,
    /// Offer a 7-byte key.
    pub short_key: bool,
    /// Advertise and connect with a resolvable private address.
    pub private: bool,
    /// ATT MTU the peripheral offers.
    pub mtu: u16,
    /// Answer the MTU request only after this time.  0 = at once; a Mac took
    /// up to 1.9 s after each connect (board, 2026-12-30).
    pub mtu_delay_ms: u32,
    /// Name SOMEONE ELSE's address as its identity when keys are
    /// distributed (a device trying to take another one's saved pairing).
    pub fake_identity: bool,
}

impl Cfg {
    pub const fn new() -> Self {
        Self {
            io: 3,
            passkey: 123_456,
            legacy: false,
            short_key: false,
            private: false,
            mtu: 64,
            mtu_delay_ms: 0,
            fake_identity: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ps {
    Idle,
    WaitPk,
    WaitConfirm,
    WaitRandom,
    WaitDhCheck,
    Done,
}

pub struct Sim {
    pub cfg: Cfg,
    q: [u8; Q],
    q_head: usize,
    q_len: usize,
    scanning: bool,
    adv_due: bool,
    connected: bool,
    pub encrypted: bool,
    peer: Addr,
    mtu: u16,
    now_ms: u64,
    mtu_due: Option<u64>,
    rx: [u8; 600],
    rx_len: usize,
    pub cccd: u16,
    record: [u8; RECORD_MAX],
    record_len: usize,
    prep: [u8; RECORD_MAX],
    prep_len: usize,
    prep_handle: u16,
    last_notify: u64,
    pub notifies: u32,
    // Responder pairing state (most significant byte first, like `crypto`).
    ps: Ps,
    init_iocap: [u8; 3],
    our_iocap: [u8; 3],
    passkey_method: bool,
    passkey: Option<u32>,
    held_confirm: bool,
    round: u8,
    sk: [u8; 32],
    pk: [u8; 64],
    peer_pk: [u8; 64],
    dh: [u8; 32],
    na: [u8; 16],
    nb: [u8; 16],
    ca: [u8; 16],
    ltk: Option<[u8; 16]>,
    send_keys: bool,
    pub ltk_asked: u32,
}

impl Sim {
    pub fn new(cfg: Cfg) -> Self {
        let mut record = [0u8; RECORD_MAX];
        for (i, b) in record.iter_mut().enumerate().take(300) {
            *b = (i % 251) as u8;
        }
        Self {
            cfg,
            q: [0; Q],
            q_head: 0,
            q_len: 0,
            scanning: false,
            adv_due: false,
            connected: false,
            encrypted: false,
            peer: Addr::new(0, PEER_ADDR),
            mtu: 23,
            now_ms: 0,
            mtu_due: None,
            rx: [0; 600],
            rx_len: 0,
            cccd: 0,
            record,
            record_len: 300,
            prep: [0; RECORD_MAX],
            prep_len: 0,
            prep_handle: 0,
            last_notify: 0,
            notifies: 0,
            ps: Ps::Idle,
            init_iocap: [0; 3],
            our_iocap: [0; 3],
            passkey_method: false,
            passkey: None,
            held_confirm: false,
            round: 0,
            sk: [0; 32],
            pk: [0; 64],
            peer_pk: [0; 64],
            dh: [0; 32],
            na: [0; 16],
            nb: [0; 16],
            ca: [0; 16],
            ltk: None,
            send_keys: false,
            ltk_asked: 0,
        }
    }

    pub fn record(&self) -> &[u8] {
        &self.record[..self.record_len]
    }

    /// The address the peripheral is seen with.
    pub fn peer_addr(&self) -> Addr {
        self.peer
    }

    /// Forget the peripheral's side of the bond (a factory-reset sensor).
    pub fn forget_bond(&mut self) {
        self.ltk = None;
    }

    // ── Queue towards the host ──────────────────────────────────────────────

    fn emit(&mut self, kind: Pkt, data: &[u8]) {
        let need = 3 + data.len();
        if self.q_len + need > Q {
            return;
        }
        let mut at = (self.q_head + self.q_len) % Q;
        let hdr = [kind as u8, data.len() as u8, (data.len() >> 8) as u8];
        for &b in hdr.iter().chain(data.iter()) {
            self.q[at] = b;
            at = (at + 1) % Q;
        }
        self.q_len += need;
    }

    /// The next packet for the host.
    pub fn pop(&mut self, out: &mut [u8]) -> Option<(Pkt, usize)> {
        if self.q_len < 3 {
            return None;
        }
        let g = |s: &Self, i: usize| s.q[(s.q_head + i) % Q];
        let kind = if g(self, 0) == Pkt::Evt as u8 {
            Pkt::Evt
        } else {
            Pkt::Acl
        };
        let n = g(self, 1) as usize | (g(self, 2) as usize) << 8;
        for (i, o) in out.iter_mut().enumerate().take(n) {
            *o = g(self, 3 + i);
        }
        self.q_head = (self.q_head + 3 + n) % Q;
        self.q_len -= 3 + n;
        Some((kind, n.min(out.len())))
    }

    fn event(&mut self, code: u8, params: &[u8]) {
        let mut w = W::<260>::new();
        w.u8(code).u8(params.len() as u8).put(params);
        let (b, n) = (w.b, w.n);
        self.emit(Pkt::Evt, &b[..n]);
    }

    fn complete(&mut self, opcode: u16, ret: &[u8]) {
        let mut w = W::<64>::new();
        w.u8(1).u16(opcode).put(ret);
        let (b, n) = (w.b, w.n);
        self.event(evt::CMD_COMPLETE, &b[..n]);
    }

    fn status(&mut self, opcode: u16, status: u8) {
        let o = opcode.to_le_bytes();
        self.event(evt::CMD_STATUS, &[status, 1, o[0], o[1]]);
    }

    fn l2cap(&mut self, cid: u16, payload: &[u8]) {
        let mut f = W::<600>::new();
        f.u16(payload.len() as u16).u16(cid).put(payload);
        let mut first = true;
        for chunk in f.b[..f.n].chunks(FRAG) {
            let mut p = W::<{ 4 + FRAG }>::new();
            p.u16(HANDLE | if first { 2 << 12 } else { 1 << 12 })
                .u16(chunk.len() as u16)
                .put(chunk);
            let (b, n) = (p.b, p.n);
            self.emit(Pkt::Acl, &b[..n]);
            first = false;
        }
    }

    // ── Time ────────────────────────────────────────────────────────────────

    pub fn tick(&mut self, now_ms: u64, c: &mut dyn Crypto) {
        self.now_ms = now_ms;
        if self.connected && self.mtu_due.is_some_and(|due| now_ms >= due) {
            self.mtu_due = None;
            let m = self.cfg.mtu.to_le_bytes();
            self.l2cap(4, &[op::MTU_RSP, m[0], m[1]]);
        }
        if self.scanning && self.adv_due && !self.connected {
            self.adv_due = false;
            if self.cfg.private {
                let mut prand = [0x40u8, 0x12, 0x34];
                let mut r = [0u8; 2];
                if c.random(&mut r) {
                    prand[1] = r[0];
                    prand[2] = r[1];
                }
                let h = crypto::ah(c, &rev(PEER_IRK), &prand);
                self.peer = Addr::from_display(1, [prand[0], prand[1], prand[2], h[0], h[1], h[2]]);
            }
            // ADV_IND: flags, 16-bit service list (0x180D), complete name.
            let ad = [
                2, 0x01, 0x06, 3, 0x03, 0x0D, 0x18, 7, 0x09, b'N', b'X', b'-', b'H', b'R', b'M',
            ];
            let mut w = W::<64>::new();
            w.u8(evt::LE_ADV_REPORT)
                .u8(1)
                .u8(0)
                .u8(self.peer.kind)
                .put(&self.peer.bytes);
            w.u8(ad.len() as u8).put(&ad).u8(0xC4); // -60 dBm
            let (b, n) = (w.b, w.n);
            self.event(evt::LE_META, &b[..n]);
        }
        if self.connected && self.cccd & 1 != 0 && now_ms >= self.last_notify + 1000 {
            self.last_notify = now_ms;
            self.notifies += 1;
            // Flags 0 (8-bit value), 60 + a small ramp.
            let bpm = 60 + (self.notifies % 5) as u8;
            self.l2cap(4, &[op::NOTIFY, 6, 0, 0x00, bpm]);
        }
    }

    // ── Packets from the host ───────────────────────────────────────────────

    pub fn from_host(&mut self, kind: Pkt, data: &[u8], c: &mut dyn Crypto) {
        match kind {
            Pkt::Cmd => self.on_cmd(data),
            Pkt::Acl => self.on_acl(data, c),
            _ => {}
        }
    }

    fn on_cmd(&mut self, d: &[u8]) {
        let Some(opc) = le16(d, 0) else { return };
        let p = d.get(3..).unwrap_or(&[]);
        match opc {
            opcode::RESET => {
                let cfg = self.cfg;
                let ltk = self.ltk;
                *self = Self::new(cfg);
                self.ltk = ltk;
                self.complete(opc, &[0]);
            }
            opcode::READ_BD_ADDR => {
                let mut r = [0u8; 7];
                r[1..].copy_from_slice(&HOST_ADDR);
                self.complete(opc, &r);
            }
            // 27-byte packets, four of them: forces fragmentation and flow
            // control in every test.
            opcode::LE_READ_BUFFER_SIZE => self.complete(opc, &[0, FRAG as u8, 0, 4]),
            opcode::SET_EVENT_MASK | opcode::LE_SET_EVENT_MASK | opcode::LE_SET_SCAN_PARAMS => {
                self.complete(opc, &[0])
            }
            opcode::LE_SET_SCAN_ENABLE => {
                self.scanning = p.first() == Some(&1);
                self.adv_due = self.scanning;
                self.complete(opc, &[0]);
            }
            opcode::LE_CREATE_CONN => {
                self.status(opc, 0);
                if p.get(6..12) == Some(&self.peer.bytes[..]) && !self.connected {
                    self.connected = true;
                    self.encrypted = false;
                    self.mtu = 23;
                    self.mtu_due = None;
                    self.cccd = 0;
                    self.ps = Ps::Idle;
                    let mut w = W::<19>::new();
                    w.u8(evt::LE_CONN_COMPLETE)
                        .u8(0)
                        .u16(HANDLE)
                        .u8(0)
                        .u8(self.peer.kind);
                    w.put(&self.peer.bytes).u16(24).u16(0).u16(500).u8(0);
                    let b = w.b;
                    self.event(evt::LE_META, &b);
                }
            }
            opcode::LE_CREATE_CONN_CANCEL => {
                self.complete(opc, &[0]);
                let mut b = [0u8; 19];
                b[0] = evt::LE_CONN_COMPLETE;
                b[1] = 0x02; // unknown connection identifier
                self.event(evt::LE_META, &b);
            }
            opcode::DISCONNECT => {
                self.status(opc, 0);
                if self.connected {
                    self.connected = false;
                    let h = HANDLE.to_le_bytes();
                    self.event(evt::DISCONNECT_COMPLETE, &[0, h[0], h[1], 0x16]);
                }
            }
            opcode::LE_CONN_UPDATE => {
                self.status(opc, 0);
                let h = HANDLE.to_le_bytes();
                let b = [
                    evt::LE_CONN_UPDATE_COMPLETE,
                    0,
                    h[0],
                    h[1],
                    24,
                    0,
                    0,
                    0,
                    0xF4,
                    1,
                ];
                self.event(evt::LE_META, &b);
            }
            opcode::LE_START_ENCRYPTION => {
                self.status(opc, 0);
                self.ltk_asked += 1;
                let h = HANDLE.to_le_bytes();
                let good = match (self.ltk, p.get(12..28)) {
                    (Some(k), Some(got)) => rev(k)[..] == *got,
                    _ => false,
                };
                if good {
                    self.encrypted = true;
                    self.event(evt::ENCRYPTION_CHANGE, &[0, h[0], h[1], 1]);
                    if self.send_keys {
                        self.send_keys = false;
                        let mut w = W::<17>::new();
                        w.u8(0x08).put(&PEER_IRK);
                        let b = w.b;
                        self.l2cap(6, &b);
                        let mut w = W::<8>::new();
                        if self.cfg.fake_identity {
                            w.u8(0x09).u8(0).put(&[0x99, 0x88, 0x77, 0x66, 0x55, 0x44]);
                        } else {
                            w.u8(0x09).u8(0).put(&PEER_ADDR);
                        }
                        let b = w.b;
                        self.l2cap(6, &b);
                    }
                } else {
                    // PIN or key missing.
                    self.event(evt::ENCRYPTION_CHANGE, &[0x06, h[0], h[1], 0]);
                }
            }
            _ => self.complete(opc, &[0x01]), // unknown HCI command
        }
    }

    fn on_acl(&mut self, d: &[u8], c: &mut dyn Crypto) {
        let (Some(h), Some(len)) = (le16(d, 0), le16(d, 2)) else {
            return;
        };
        let Some(body) = d.get(4..4 + len as usize) else {
            return;
        };
        if !self.connected || h & 0x0FFF != HANDLE {
            return;
        }
        // Every packet frees its buffer at once.
        let hb = HANDLE.to_le_bytes();
        self.event(evt::NUM_COMPLETED_PACKETS, &[1, hb[0], hb[1], 1, 0]);
        if (h >> 12) & 3 != 1 {
            self.rx_len = 0;
        }
        if self.rx_len + body.len() > self.rx.len() {
            self.rx_len = 0;
            return;
        }
        self.rx[self.rx_len..self.rx_len + body.len()].copy_from_slice(body);
        self.rx_len += body.len();
        if self.rx_len < 4 {
            return;
        }
        let want = 4 + u16::from_le_bytes([self.rx[0], self.rx[1]]) as usize;
        if self.rx_len < want {
            return;
        }
        let f = self.rx;
        self.rx_len = 0;
        match u16::from_le_bytes([f[2], f[3]]) {
            4 => self.on_att(&f[4..want]),
            6 => self.on_smp(&f[4..want], c),
            _ => {}
        }
    }

    // ── Attribute server ────────────────────────────────────────────────────

    fn att_err(&mut self, req: u8, handle: u16, code: u8) {
        let h = handle.to_le_bytes();
        self.l2cap(4, &[op::ERROR_RSP, req, h[0], h[1], code]);
    }

    fn attr_type(h: u16) -> Option<Uuid> {
        Some(match h {
            1 | 4 | 10 => Uuid::U16(0x2800),
            2 | 5 | 8 | 11 => Uuid::U16(0x2803),
            3 => Uuid::U16(0x2A00),
            6 => Uuid::U16(0x2A37),
            7 => Uuid::U16(0x2902),
            9 => Uuid::U16(0x2A38),
            12 => Uuid::U128(SIM_RECORD),
            _ => return None,
        })
    }

    /// The value of attribute `h`, or an ATT error.
    fn attr_value(&self, h: u16, out: &mut W<RECORD_MAX>) -> Result<(), u8> {
        match h {
            1 => out.u16(0x1800),
            4 => out.u16(0x180D),
            10 => out.put(&SIM_SERVICE),
            2 => out.u8(0x02).u16(3).u16(0x2A00),
            5 => out.u8(0x10).u16(6).u16(0x2A37),
            8 => out.u8(0x02).u16(9).u16(0x2A38),
            11 => out.u8(0x0A).u16(12).put(&SIM_RECORD),
            3 => out.put(b"NX-HRM"),
            6 => return Err(err::READ_NOT_PERMITTED),
            7 => out.u16(self.cccd),
            9 => out.u8(1), // chest
            12 if !self.encrypted => return Err(err::INSUFFICIENT_ENCRYPTION),
            12 => out.put(&self.record[..self.record_len]),
            _ => return Err(err::INVALID_HANDLE),
        };
        Ok(())
    }

    fn on_att(&mut self, p: &[u8]) {
        let Some((&code, b)) = p.split_first() else {
            return;
        };
        let mtu = self.mtu as usize;
        let v = |o| le16(b, o).unwrap_or(0);
        let mut w = W::<600>::new();
        match code {
            op::MTU_REQ => {
                self.mtu = v(0).min(self.cfg.mtu).max(23);
                if self.cfg.mtu_delay_ms > 0 {
                    self.mtu_due = Some(self.now_ms + u64::from(self.cfg.mtu_delay_ms));
                    return;
                }
                w.u8(op::MTU_RSP).u16(self.cfg.mtu);
            }
            op::READ_GROUP_REQ => {
                let (start, end) = (v(0), v(2));
                const SVC: [(u16, u16); 3] = [(1, 3), (4, 9), (10, 0xFFFF)];
                let mut n = 0u8;
                for &(s, e) in SVC.iter().filter(|x| x.0 >= start && x.0 <= end) {
                    let mut val = W::<RECORD_MAX>::new();
                    let _ = self.attr_value(s, &mut val);
                    let len = 4 + val.n as u8;
                    if n == 0 {
                        n = len;
                        w.u8(op::READ_GROUP_RSP).u8(len);
                    }
                    if len != n || w.n + len as usize > mtu {
                        break;
                    }
                    w.u16(s).u16(e).put(val.bytes());
                }
                if n == 0 {
                    return self.att_err(code, start, err::ATTRIBUTE_NOT_FOUND);
                }
            }
            op::READ_TYPE_REQ => {
                let (start, end) = (v(0), v(2));
                let mut n = 0u8;
                for h in start..=end.min(12) {
                    if Self::attr_type(h) != Some(Uuid::U16(0x2803)) {
                        continue;
                    }
                    let mut val = W::<RECORD_MAX>::new();
                    let _ = self.attr_value(h, &mut val);
                    let len = 2 + val.n as u8;
                    if n == 0 {
                        n = len;
                        w.u8(op::READ_TYPE_RSP).u8(len);
                    }
                    if len != n || w.n + len as usize > mtu {
                        break;
                    }
                    w.u16(h).put(val.bytes());
                }
                if n == 0 {
                    return self.att_err(code, start, err::ATTRIBUTE_NOT_FOUND);
                }
            }
            op::FIND_INFO_REQ => {
                let (start, end) = (v(0), v(2));
                let mut fmt = 0u8;
                for h in start..=end.min(12) {
                    let Some(t) = Self::attr_type(h) else {
                        continue;
                    };
                    let f = if matches!(t, Uuid::U16(_)) { 1 } else { 2 };
                    if fmt == 0 {
                        fmt = f;
                        w.u8(op::FIND_INFO_RSP).u8(f);
                    }
                    if f != fmt || w.n + if f == 1 { 4 } else { 18 } > mtu {
                        break;
                    }
                    w.u16(h).uuid(&t);
                }
                if fmt == 0 {
                    return self.att_err(code, start, err::ATTRIBUTE_NOT_FOUND);
                }
            }
            op::READ_REQ | op::READ_BLOB_REQ => {
                let off = if code == op::READ_BLOB_REQ {
                    v(2) as usize
                } else {
                    0
                };
                let mut val = W::<RECORD_MAX>::new();
                if let Err(e) = self.attr_value(v(0), &mut val) {
                    return self.att_err(code, v(0), e);
                }
                if off > val.n {
                    return self.att_err(code, v(0), err::INVALID_OFFSET);
                }
                w.u8(code + 1).put(&val.b[off..val.n.min(off + mtu - 1)]);
            }
            op::WRITE_REQ | op::WRITE_CMD => {
                let data = b.get(2..).unwrap_or(&[]);
                let r = match v(0) {
                    7 if data.len() == 2 => {
                        self.cccd = u16::from_le_bytes([data[0], data[1]]);
                        Ok(())
                    }
                    12 if !self.encrypted => Err(err::INSUFFICIENT_ENCRYPTION),
                    12 if data.len() <= RECORD_MAX => {
                        self.record[..data.len()].copy_from_slice(data);
                        self.record_len = data.len();
                        Ok(())
                    }
                    _ => Err(err::WRITE_NOT_PERMITTED),
                };
                if code == op::WRITE_CMD {
                    return;
                }
                match r {
                    Ok(()) => w.u8(op::WRITE_RSP),
                    Err(e) => return self.att_err(code, v(0), e),
                };
            }
            op::PREP_WRITE_REQ => {
                let data = b.get(4..).unwrap_or(&[]);
                let off = v(2) as usize;
                if v(0) != 12 {
                    return self.att_err(code, v(0), err::WRITE_NOT_PERMITTED);
                }
                if !self.encrypted {
                    return self.att_err(code, v(0), err::INSUFFICIENT_ENCRYPTION);
                }
                if off != self.prep_len || off + data.len() > RECORD_MAX {
                    return self.att_err(code, v(0), err::INVALID_OFFSET);
                }
                self.prep[off..off + data.len()].copy_from_slice(data);
                self.prep_len += data.len();
                self.prep_handle = v(0);
                w.u8(op::PREP_WRITE_RSP).put(b);
            }
            op::EXEC_WRITE_REQ => {
                if b.first() == Some(&1) && self.prep_handle == 12 {
                    self.record[..self.prep_len].copy_from_slice(&self.prep[..self.prep_len]);
                    self.record_len = self.prep_len;
                }
                self.prep_len = 0;
                self.prep_handle = 0;
                w.u8(op::EXEC_WRITE_RSP);
            }
            op::CONFIRM | op::MTU_RSP | op::ERROR_RSP => return,
            _ => return self.att_err(code, 0, err::REQUEST_NOT_SUPPORTED),
        }
        let (bb, n) = (w.b, w.n);
        self.l2cap(4, &bb[..n]);
    }

    // ── Security Manager, responder ─────────────────────────────────────────

    /// The digits typed at the peripheral (when the central shows them).
    pub fn enter_passkey(&mut self, digits: u32, c: &mut dyn Crypto) {
        self.passkey = Some(digits);
        if self.held_confirm {
            self.held_confirm = false;
            self.answer_confirm(c);
        }
    }

    fn smp_fail(&mut self, reason: u8) {
        self.ps = Ps::Idle;
        self.l2cap(6, &[0x05, reason]);
    }

    fn x(k: &[u8; 64]) -> [u8; 32] {
        let mut x = [0u8; 32];
        x.copy_from_slice(&k[..32]);
        x
    }

    fn bit(&self) -> u8 {
        0x80 | ((self.passkey.unwrap_or(0) >> self.round) & 1) as u8
    }

    fn r(&self) -> [u8; 16] {
        let mut r = [0u8; 16];
        if self.passkey_method {
            r[12..].copy_from_slice(&self.passkey.unwrap_or(0).to_be_bytes());
        }
        r
    }

    fn answer_confirm(&mut self, c: &mut dyn Crypto) {
        c.random(&mut self.nb);
        let cb = crypto::f4(
            c,
            &Self::x(&self.pk),
            &Self::x(&self.peer_pk),
            &self.nb,
            self.bit(),
        );
        let mut w = W::<17>::new();
        w.u8(0x03).put(&rev(cb));
        let b = w.b;
        self.l2cap(6, &b);
        self.ps = Ps::WaitRandom;
    }

    fn on_smp(&mut self, p: &[u8], c: &mut dyn Crypto) {
        let Some((&code, b)) = p.split_first() else {
            return;
        };
        let a_host = crypto::addr7(&Addr::new(0, HOST_ADDR));
        let a_peer = crypto::addr7(&self.peer);
        match (code, self.ps) {
            (0x01, _) if b.len() == 6 => {
                let mitm = if self.cfg.io == 3 { 0 } else { 0x04 };
                let auth = 0x01 | mitm | if self.cfg.legacy { 0 } else { 0x08 };
                let size = if self.cfg.short_key { 7 } else { 16 };
                self.init_iocap = [b[2], b[1], b[0]];
                self.our_iocap = [auth, 0, self.cfg.io];
                let m = crate::smp::method((b[2] | auth) & 0x04 != 0, b[0], self.cfg.io);
                self.passkey_method =
                    matches!(m, crate::Method::PasskeyShow | crate::Method::PasskeyInput);
                // We know the digits when we are the one showing them.
                self.passkey = (m == crate::Method::PasskeyInput).then_some(self.cfg.passkey);
                self.round = 0;
                self.held_confirm = false;
                self.send_keys = b[5] & 0x02 != 0;
                self.l2cap(6, &[0x02, self.cfg.io, 0, auth, size, 0, b[5] & 0x02]);
                self.ps = Ps::WaitPk;
            }
            (0x0C, Ps::WaitPk) if b.len() == 64 => {
                for i in 0..32 {
                    self.peer_pk[i] = b[31 - i];
                    self.peer_pk[32 + i] = b[63 - i];
                }
                if !c.p256_keypair(&mut self.sk, &mut self.pk)
                    || !c.p256_dh(&self.sk, &self.peer_pk, &mut self.dh)
                {
                    return self.smp_fail(0x0B);
                }
                let mut w = W::<65>::new();
                let mut y = [0u8; 32];
                y.copy_from_slice(&self.pk[32..]);
                w.u8(0x0C).put(&rev(Self::x(&self.pk))).put(&rev(y));
                let bb = w.b;
                self.l2cap(6, &bb);
                if self.passkey_method {
                    self.ps = Ps::WaitConfirm;
                } else {
                    c.random(&mut self.nb);
                    let cb =
                        crypto::f4(c, &Self::x(&self.pk), &Self::x(&self.peer_pk), &self.nb, 0);
                    let mut w = W::<17>::new();
                    w.u8(0x03).put(&rev(cb));
                    let bb = w.b;
                    self.l2cap(6, &bb);
                    self.ps = Ps::WaitRandom;
                }
            }
            (0x03, Ps::WaitConfirm) if b.len() == 16 => {
                for i in 0..16 {
                    self.ca[i] = b[15 - i];
                }
                if self.passkey.is_none() {
                    self.held_confirm = true;
                } else {
                    self.answer_confirm(c);
                }
            }
            (0x04, Ps::WaitRandom) if b.len() == 16 => {
                for i in 0..16 {
                    self.na[i] = b[15 - i];
                }
                if self.passkey_method {
                    let want = crypto::f4(
                        c,
                        &Self::x(&self.peer_pk),
                        &Self::x(&self.pk),
                        &self.na,
                        self.bit(),
                    );
                    if want != self.ca {
                        return self.smp_fail(0x04);
                    }
                }
                let mut w = W::<17>::new();
                w.u8(0x04).put(&rev(self.nb));
                let bb = w.b;
                self.l2cap(6, &bb);
                self.round += 1;
                self.ps = if self.passkey_method && self.round < 20 {
                    Ps::WaitConfirm
                } else {
                    Ps::WaitDhCheck
                };
            }
            (0x0D, Ps::WaitDhCheck) if b.len() == 16 => {
                let mut ea = [0u8; 16];
                for i in 0..16 {
                    ea[i] = b[15 - i];
                }
                let (mac, ltk) = crypto::f5(c, &self.dh, &self.na, &self.nb, &a_host, &a_peer);
                let r = self.r();
                let want = crypto::f6(
                    c,
                    &mac,
                    &self.na,
                    &self.nb,
                    &r,
                    &self.init_iocap,
                    &a_host,
                    &a_peer,
                );
                if want != ea {
                    return self.smp_fail(0x0B);
                }
                let eb = crypto::f6(
                    c,
                    &mac,
                    &self.nb,
                    &self.na,
                    &r,
                    &self.our_iocap,
                    &a_peer,
                    &a_host,
                );
                let mut w = W::<17>::new();
                w.u8(0x0D).put(&rev(eb));
                let bb = w.b;
                self.l2cap(6, &bb);
                self.ltk = Some(ltk);
                self.ps = Ps::Done;
            }
            (0x05, _) => self.ps = Ps::Idle,
            _ => self.smp_fail(0x08),
        }
    }
}
