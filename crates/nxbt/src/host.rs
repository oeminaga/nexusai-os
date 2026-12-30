//! The host: controller bring-up, scan, connections, L2CAP fixed channels,
//! the GATT client and the glue to the Security Manager.
//!
//! One HCI command is outstanding at a time; ATT is one request at a time
//! per connection (the protocol's own rule).  Outgoing L2CAP frames wait
//! in a per-connection buffer and leave as the controller's LE buffers
//! free up (Number Of Completed Packets).

use crate::att::{self, err, op};
use crate::hci::{self, opcode, Evt};
use crate::smp::{self, Act, Smp};
use crate::{
    le16, Addr, Bond, Crypto, Event, Gatt, Io, IoCap, Pkt, Refused, Uuid, ATT_MTU, ATT_VALUE_MAX,
    MAX_CONN, W,
};

const RX_MAX: usize = 4 + ATT_MTU + 16;
const TX_MAX: usize = 1100;
const CMD_Q: usize = 8;
const CMD_TIMEOUT_MS: u64 = 2_000;
const ATT_TIMEOUT_MS: u64 = 30_000;
const SIG_CID: u16 = 0x0005;
const ACL_FRAG_MAX: usize = 251;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    Starting,
    Ready,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnInfo {
    pub handle: u16,
    pub addr: Addr,
    pub encrypted: bool,
    pub authenticated: bool,
    pub mtu: u16,
    pub pairing: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GOp {
    Idle,
    Mtu,
    Services {
        next: u16,
    },
    Chars {
        next: u16,
        end: u16,
    },
    Descs {
        next: u16,
        end: u16,
    },
    Read {
        handle: u16,
        offset: u16,
    },
    Write {
        handle: u16,
    },
    LongWrite {
        handle: u16,
        offset: u16,
        sent: u16,
        exec: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EncWhy {
    None,
    Bond(bool),
    Pairing,
}

struct Conn {
    used: bool,
    handle: u16,
    peer: Addr,
    encrypted: bool,
    authenticated: bool,
    enc: EncWhy,
    mtu: u16,
    rx: [u8; RX_MAX],
    rx_len: usize,
    rx_skip: bool,
    tx: [u8; TX_MAX],
    tx_off: usize,
    tx_len: usize,
    /// Bytes of the frame at `tx_off` already handed to the controller.
    tx_sent: usize,
    outstanding: u16,
    gop: GOp,
    att_deadline: u64,
    wbuf: [u8; ATT_VALUE_MAX],
    wlen: u16,
    smp: Smp,
}

impl Conn {
    const fn new() -> Self {
        Self {
            used: false,
            handle: 0,
            peer: Addr::new(0, [0; 6]),
            encrypted: false,
            authenticated: false,
            enc: EncWhy::None,
            mtu: 23,
            rx: [0; RX_MAX],
            rx_len: 0,
            rx_skip: false,
            tx: [0; TX_MAX],
            tx_off: 0,
            tx_len: 0,
            tx_sent: 0,
            outstanding: 0,
            gop: GOp::Idle,
            att_deadline: 0,
            wbuf: [0; ATT_VALUE_MAX],
            wlen: 0,
            smp: Smp::new(),
        }
    }

    /// Queue one L2CAP frame; false when the buffer is full.
    fn push(&mut self, cid: u16, payload: &[u8]) -> bool {
        let need = 4 + payload.len();
        if self.tx_off + self.tx_len + need > TX_MAX {
            // Move what is waiting to the front once.
            self.tx
                .copy_within(self.tx_off..self.tx_off + self.tx_len, 0);
            self.tx_off = 0;
            if self.tx_len + need > TX_MAX {
                return false;
            }
        }
        let at = self.tx_off + self.tx_len;
        self.tx[at..at + 2].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        self.tx[at + 2..at + 4].copy_from_slice(&cid.to_le_bytes());
        self.tx[at + 4..at + need].copy_from_slice(payload);
        self.tx_len += need;
        true
    }
}

pub struct Host {
    state: State,
    step: u8,
    addr: Addr,
    io_cap: IoCap,
    cmdq: [([u8; hci::CMD_MAX], u8); CMD_Q],
    cmd_head: usize,
    cmd_n: usize,
    pending: Option<u16>,
    cmd_deadline: u64,
    le_len: usize,
    le_total: u16,
    le_free: u16,
    scanning: bool,
    connecting: bool,
    enc_conn: Option<u8>,
    conns: [Conn; MAX_CONN],
}

/// What a call may use: the caller's I/O, its crypto and the time.
pub struct Env<'a> {
    pub io: &'a mut dyn Io,
    pub crypto: &'a mut dyn Crypto,
    pub now_ms: u64,
}

impl Host {
    pub const fn new(io_cap: IoCap) -> Self {
        const C: Conn = Conn::new();
        Self {
            state: State::Off,
            step: 0,
            addr: Addr::new(0, [0; 6]),
            io_cap,
            cmdq: [([0; hci::CMD_MAX], 0); CMD_Q],
            cmd_head: 0,
            cmd_n: 0,
            pending: None,
            cmd_deadline: 0,
            le_len: 27,
            le_total: 0,
            le_free: 0,
            scanning: false,
            connecting: false,
            enc_conn: None,
            conns: [C; MAX_CONN],
        }
    }

    pub fn state(&self) -> State {
        self.state
    }
    pub fn addr(&self) -> Addr {
        self.addr
    }
    pub fn scanning(&self) -> bool {
        self.scanning
    }
    pub fn connecting(&self) -> bool {
        self.connecting
    }
    pub fn set_io_cap(&mut self, io: IoCap) {
        self.io_cap = io;
    }

    pub fn conn(&self, i: u8) -> Option<ConnInfo> {
        let c = self.conns.get(i as usize).filter(|c| c.used)?;
        Some(ConnInfo {
            handle: c.handle,
            addr: c.peer,
            encrypted: c.encrypted,
            authenticated: c.authenticated,
            mtu: c.mtu,
            pairing: c.smp.busy(),
        })
    }

    /// No GATT procedure is running on this connection.
    pub fn gatt_idle(&self, conn: u8) -> bool {
        self.conns
            .get(conn as usize)
            .is_some_and(|c| c.used && c.gop == GOp::Idle)
    }

    /// Forget everything (the transport went away or is being restarted).
    /// Pairing secrets in progress are wiped.
    pub fn stop(&mut self) {
        let io = self.io_cap;
        *self = Self::new(io);
    }

    /// Bring the controller up: Reset first.
    pub fn start(&mut self, env: &mut Env) {
        self.stop();
        self.state = State::Starting;
        self.queue(opcode::RESET, &[]);
        self.kick(env);
    }

    // ── Commands ────────────────────────────────────────────────────────────

    fn queue(&mut self, opcode: u16, params: &[u8]) -> bool {
        if self.cmd_n == CMD_Q {
            return false;
        }
        let (b, n) = hci::cmd(opcode, params);
        if n == 0 {
            return false;
        }
        self.cmdq[(self.cmd_head + self.cmd_n) % CMD_Q] = (b, n as u8);
        self.cmd_n += 1;
        true
    }

    fn kick(&mut self, env: &mut Env) {
        if self.pending.is_some() || self.cmd_n == 0 {
            return;
        }
        let (b, n) = self.cmdq[self.cmd_head];
        self.cmd_head = (self.cmd_head + 1) % CMD_Q;
        self.cmd_n -= 1;
        self.pending = Some(u16::from_le_bytes([b[0], b[1]]));
        self.cmd_deadline = env.now_ms + CMD_TIMEOUT_MS;
        env.io.send(Pkt::Cmd, &b[..n as usize]);
    }

    fn fail(&mut self, opcode: u16, status: u8, env: &mut Env) {
        self.stop();
        self.state = State::Failed;
        env.io.event(Event::Failed { opcode, status });
    }

    fn cmd_done(&mut self, opcode: u16, status: u8, ret: &[u8], env: &mut Env) {
        if self.pending == Some(opcode) {
            self.pending = None;
        }
        if self.state == State::Starting {
            if status != 0 {
                return self.fail(opcode, status, env);
            }
            self.init_step(opcode, ret, env);
        } else {
            match opcode {
                opcode::LE_SET_SCAN_ENABLE if status != 0 => self.scanning = false,
                opcode::LE_CREATE_CONN if status != 0 => {
                    self.connecting = false;
                    env.io.event(Event::ConnectFailed { status });
                }
                opcode::LE_START_ENCRYPTION if status != 0 => {
                    if let Some(ci) = self.enc_conn.take() {
                        self.enc_result(ci, status, false, env);
                    }
                }
                _ => {}
            }
        }
        self.kick(env);
    }

    fn init_step(&mut self, done: u16, ret: &[u8], env: &mut Env) {
        match done {
            opcode::RESET => {
                self.queue(opcode::READ_BD_ADDR, &[]);
            }
            opcode::READ_BD_ADDR => {
                let Some(a) = ret.get(1..7) else {
                    return self.fail(done, 0xFF, env);
                };
                self.addr.bytes.copy_from_slice(a);
                self.queue(opcode::LE_READ_BUFFER_SIZE, &[]);
            }
            opcode::LE_READ_BUFFER_SIZE => {
                let len = le16(ret, 1).unwrap_or(0) as usize;
                let num = ret.get(3).copied().unwrap_or(0) as u16;
                if len == 0 || num == 0 {
                    // No dedicated LE buffers: the BR/EDR ones are shared.
                    self.queue(opcode::READ_BUFFER_SIZE, &[]);
                } else {
                    self.set_buffers(len, num);
                    self.queue(opcode::SET_EVENT_MASK, &hci::EVENT_MASK.to_le_bytes());
                }
            }
            opcode::READ_BUFFER_SIZE => {
                let len = le16(ret, 1).unwrap_or(0) as usize;
                let num = le16(ret, 4).unwrap_or(0);
                if len < 27 || num == 0 {
                    return self.fail(done, 0xFF, env);
                }
                self.set_buffers(len, num);
                self.queue(opcode::SET_EVENT_MASK, &hci::EVENT_MASK.to_le_bytes());
            }
            opcode::SET_EVENT_MASK => {
                self.queue(opcode::LE_SET_EVENT_MASK, &hci::LE_EVENT_MASK.to_le_bytes());
            }
            opcode::LE_SET_EVENT_MASK => {
                self.state = State::Ready;
                env.io.event(Event::Ready { addr: self.addr });
            }
            _ => {}
        }
        let _ = self.step;
    }

    fn set_buffers(&mut self, len: usize, num: u16) {
        self.le_len = len.clamp(27, ACL_FRAG_MAX);
        self.le_total = num;
        self.le_free = num;
    }

    // ── Requests ────────────────────────────────────────────────────────────

    fn ready(&self) -> Result<(), Refused> {
        if self.state == State::Ready {
            Ok(())
        } else {
            Err(Refused::NotReady)
        }
    }

    fn q(&mut self, opcode: u16, params: &[u8], env: &mut Env) -> Result<(), Refused> {
        if !self.queue(opcode, params) {
            return Err(Refused::Busy);
        }
        self.kick(env);
        Ok(())
    }

    /// Start or stop scanning.  Active scanning also asks for scan
    /// responses (the device name is often only there).
    pub fn scan(&mut self, on: bool, active: bool, env: &mut Env) -> Result<(), Refused> {
        self.ready()?;
        if on == self.scanning {
            return Ok(());
        }
        if on {
            if self.cmd_n + 2 > CMD_Q {
                return Err(Refused::Busy);
            }
            self.queue(opcode::LE_SET_SCAN_PARAMS, &hci::le_scan_params(active));
        }
        self.scanning = on;
        // Duplicate filtering on: one report per device and scan.
        self.q(opcode::LE_SET_SCAN_ENABLE, &[on as u8, 1], env)
    }

    /// Connect as central.  A running scan is stopped first.
    pub fn connect(&mut self, peer: &Addr, env: &mut Env) -> Result<(), Refused> {
        self.ready()?;
        if self.connecting {
            return Err(Refused::Busy);
        }
        if !self.conns.iter().any(|c| !c.used) {
            return Err(Refused::NoSlot);
        }
        if self.cmd_n + 2 > CMD_Q {
            return Err(Refused::Busy);
        }
        if self.scanning {
            self.scanning = false;
            self.queue(opcode::LE_SET_SCAN_ENABLE, &[0, 0]);
        }
        self.connecting = true;
        self.q(opcode::LE_CREATE_CONN, &hci::le_create_conn(peer), env)
    }

    /// Give up a connection attempt; the answer is `ConnectFailed`.
    pub fn connect_cancel(&mut self, env: &mut Env) -> Result<(), Refused> {
        self.ready()?;
        if !self.connecting {
            return Err(Refused::BadState);
        }
        self.q(opcode::LE_CREATE_CONN_CANCEL, &[], env)
    }

    fn ci(&self, conn: u8) -> Result<usize, Refused> {
        match self.conns.get(conn as usize) {
            Some(c) if c.used => Ok(conn as usize),
            _ => Err(Refused::NoSuchConn),
        }
    }

    pub fn disconnect(&mut self, conn: u8, env: &mut Env) -> Result<(), Refused> {
        let i = self.ci(conn)?;
        let h = self.conns[i].handle.to_le_bytes();
        // Reason 0x13: remote user terminated connection.
        self.q(opcode::DISCONNECT, &[h[0], h[1], 0x13], env)
    }

    /// Pair and bond (LE Secure Connections).
    /// `need_code`: refuse a pairing that would show or ask for no digits.
    pub fn pair(&mut self, conn: u8, need_code: bool, env: &mut Env) -> Result<(), Refused> {
        let i = self.ci(conn)?;
        if self.conns[i].smp.busy() || self.conns[i].enc != EncWhy::None {
            return Err(Refused::Busy);
        }
        let (own, peer) = (self.addr, self.conns[i].peer);
        let o = self.conns[i]
            .smp
            .start(self.io_cap, need_code, &own, &peer, env.now_ms);
        self.smp_out(i, o, env);
        Ok(())
    }

    pub fn pair_confirm(&mut self, conn: u8, yes: bool, env: &mut Env) -> Result<(), Refused> {
        let i = self.ci(conn)?;
        let o = self.conns[i].smp.confirm(yes, env.crypto);
        self.smp_out(i, o, env);
        Ok(())
    }

    pub fn pair_passkey(&mut self, conn: u8, digits: u32, env: &mut Env) -> Result<(), Refused> {
        let i = self.ci(conn)?;
        let o = self.conns[i].smp.passkey(digits, env.crypto);
        self.smp_out(i, o, env);
        Ok(())
    }

    /// Encrypt the link with a stored bond.
    pub fn encrypt(&mut self, conn: u8, bond: &Bond, env: &mut Env) -> Result<(), Refused> {
        let i = self.ci(conn)?;
        if self.conns[i].encrypted || self.conns[i].enc != EncWhy::None || self.enc_conn.is_some() {
            return Err(Refused::Busy);
        }
        self.start_enc(i, &bond.ltk, EncWhy::Bond(bond.authenticated), env)
    }

    fn start_enc(
        &mut self,
        i: usize,
        ltk: &[u8; 16],
        why: EncWhy,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let p = hci::le_start_encryption(self.conns[i].handle, ltk);
        self.conns[i].enc = why;
        self.enc_conn = Some(i as u8);
        self.q(opcode::LE_START_ENCRYPTION, &p, env)
            .inspect_err(|_| {
                self.conns[i].enc = EncWhy::None;
                self.enc_conn = None;
            })
    }

    // ── GATT client ─────────────────────────────────────────────────────────

    fn att_begin(&mut self, conn: u8) -> Result<usize, Refused> {
        let i = self.ci(conn)?;
        if self.conns[i].gop != GOp::Idle {
            return Err(Refused::Busy);
        }
        Ok(i)
    }

    fn att_req(&mut self, i: usize, pdu: &[u8], gop: GOp, env: &mut Env) -> Result<(), Refused> {
        let c = &mut self.conns[i];
        if pdu.len() > c.mtu as usize {
            return Err(Refused::TooLong);
        }
        if !c.push(att::CID, pdu) {
            return Err(Refused::Busy);
        }
        c.gop = gop;
        c.att_deadline = env.now_ms + ATT_TIMEOUT_MS;
        self.pump(env);
        Ok(())
    }

    fn send_group_req(&mut self, i: usize, next: u16, env: &mut Env) -> Result<(), Refused> {
        let mut w = W::<7>::new();
        w.u8(op::READ_GROUP_REQ)
            .u16(next)
            .u16(0xFFFF)
            .u16(att::uuid::PRIMARY_SERVICE);
        self.att_req(i, w.bytes(), GOp::Services { next }, env)
    }
    fn send_type_req(
        &mut self,
        i: usize,
        next: u16,
        end: u16,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let mut w = W::<7>::new();
        w.u8(op::READ_TYPE_REQ)
            .u16(next)
            .u16(end)
            .u16(att::uuid::CHARACTERISTIC);
        self.att_req(i, w.bytes(), GOp::Chars { next, end }, env)
    }
    fn send_info_req(
        &mut self,
        i: usize,
        next: u16,
        end: u16,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let mut w = W::<5>::new();
        w.u8(op::FIND_INFO_REQ).u16(next).u16(end);
        self.att_req(i, w.bytes(), GOp::Descs { next, end }, env)
    }
    fn send_read(
        &mut self,
        i: usize,
        handle: u16,
        offset: u16,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let mut w = W::<5>::new();
        if offset == 0 {
            w.u8(op::READ_REQ).u16(handle);
        } else {
            w.u8(op::READ_BLOB_REQ).u16(handle).u16(offset);
        }
        self.att_req(i, w.bytes(), GOp::Read { handle, offset }, env)
    }
    fn send_prep(
        &mut self,
        i: usize,
        handle: u16,
        offset: u16,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let c = &self.conns[i];
        let n = (c.wlen - offset).min(c.mtu - 5);
        let mut w = W::<{ ATT_MTU }>::new();
        w.u8(op::PREP_WRITE_REQ).u16(handle).u16(offset);
        w.put(&c.wbuf[offset as usize..(offset + n) as usize]);
        let gop = GOp::LongWrite {
            handle,
            offset,
            sent: n,
            exec: false,
        };
        self.att_req(i, &w.b[..w.n], gop, env)
    }

    pub fn discover_services(&mut self, conn: u8, env: &mut Env) -> Result<(), Refused> {
        let i = self.att_begin(conn)?;
        self.send_group_req(i, 1, env)
    }

    pub fn discover_characteristics(
        &mut self,
        conn: u8,
        start: u16,
        end: u16,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let i = self.att_begin(conn)?;
        if start == 0 || start > end {
            return Err(Refused::BadState);
        }
        self.send_type_req(i, start, end, env)
    }

    pub fn discover_descriptors(
        &mut self,
        conn: u8,
        start: u16,
        end: u16,
        env: &mut Env,
    ) -> Result<(), Refused> {
        let i = self.att_begin(conn)?;
        if start == 0 || start > end {
            return Err(Refused::BadState);
        }
        self.send_info_req(i, start, end, env)
    }

    /// Read a value; long values are followed to their end (512 bytes).
    pub fn read(&mut self, conn: u8, handle: u16, env: &mut Env) -> Result<(), Refused> {
        let i = self.att_begin(conn)?;
        self.send_read(i, handle, 0, env)
    }

    /// Write with a response; a value longer than one packet goes as a
    /// prepared write whose echoes are checked before it is executed.
    pub fn write(
        &mut self,
        conn: u8,
        handle: u16,
        data: &[u8],
        env: &mut Env,
    ) -> Result<(), Refused> {
        let i = self.att_begin(conn)?;
        if data.len() > ATT_VALUE_MAX {
            return Err(Refused::TooLong);
        }
        if data.len() + 3 <= self.conns[i].mtu as usize {
            let mut w = W::<{ ATT_MTU }>::new();
            w.u8(op::WRITE_REQ).u16(handle).put(data);
            return self.att_req(i, &w.b[..w.n], GOp::Write { handle }, env);
        }
        self.conns[i].wbuf[..data.len()].copy_from_slice(data);
        self.conns[i].wlen = data.len() as u16;
        self.send_prep(i, handle, 0, env)
    }

    /// Write without a response (one packet at most).
    pub fn write_command(
        &mut self,
        conn: u8,
        handle: u16,
        data: &[u8],
        env: &mut Env,
    ) -> Result<(), Refused> {
        let i = self.ci(conn)?;
        let c = &mut self.conns[i];
        if data.len() + 3 > c.mtu as usize {
            return Err(Refused::TooLong);
        }
        let mut w = W::<{ ATT_MTU }>::new();
        w.u8(op::WRITE_CMD).u16(handle).put(data);
        if !c.push(att::CID, &w.b[..w.n]) {
            return Err(Refused::Busy);
        }
        self.pump(env);
        Ok(())
    }

    // ── Time ────────────────────────────────────────────────────────────────

    /// Call a few times a second: timeouts and waiting data.
    pub fn tick(&mut self, env: &mut Env) {
        if let Some(opc) = self.pending {
            if env.now_ms >= self.cmd_deadline {
                // A controller that stops answering commands is gone.
                return self.fail(opc, 0xFF, env);
            }
        }
        for i in 0..MAX_CONN {
            if !self.conns[i].used {
                continue;
            }
            if self.conns[i].smp.timed_out(env.now_ms) {
                env.io.event(Event::PairingFailed {
                    conn: i as u8,
                    reason: smp::reason::TIMEOUT,
                });
            }
            if self.conns[i].gop != GOp::Idle && env.now_ms >= self.conns[i].att_deadline {
                // Part F 3.3.3: after a transaction timeout no more ATT on
                // this bearer - the link is dropped.
                self.conns[i].gop = GOp::Idle;
                let ev = Gatt::Error {
                    handle: 0,
                    code: err::TIMEOUT,
                };
                env.io.event(Event::Gatt { conn: i as u8, ev });
                let _ = self.disconnect(i as u8, env);
            }
        }
        self.pump(env);
        self.kick(env);
    }

    fn pump(&mut self, env: &mut Env) {
        let mut pkt = [0u8; 4 + ACL_FRAG_MAX];
        for c in self.conns.iter_mut().filter(|c| c.used) {
            while self.le_free > 0 && c.tx_len > 0 {
                let frame = 4 + u16::from_le_bytes([c.tx[c.tx_off], c.tx[c.tx_off + 1]]) as usize;
                let n = (frame - c.tx_sent).min(self.le_len);
                let pb: u16 = if c.tx_sent == 0 { 0 } else { 1 };
                pkt[..2].copy_from_slice(&(c.handle | (pb << 12)).to_le_bytes());
                pkt[2..4].copy_from_slice(&(n as u16).to_le_bytes());
                let at = c.tx_off + c.tx_sent;
                pkt[4..4 + n].copy_from_slice(&c.tx[at..at + n]);
                env.io.send(Pkt::Acl, &pkt[..4 + n]);
                self.le_free -= 1;
                c.outstanding += 1;
                c.tx_sent += n;
                if c.tx_sent == frame {
                    c.tx_off += frame;
                    c.tx_len -= frame;
                    c.tx_sent = 0;
                    if c.tx_len == 0 {
                        c.tx_off = 0;
                    }
                }
            }
        }
    }

    // ── Packets from the controller ─────────────────────────────────────────

    pub fn on_packet(&mut self, kind: Pkt, data: &[u8], env: &mut Env) {
        if self.state == State::Off || self.state == State::Failed {
            return;
        }
        match kind {
            Pkt::Evt => self.on_event(data, env),
            Pkt::Acl => self.on_acl(data, env),
            _ => {}
        }
        self.pump(env);
    }

    fn by_handle(&self, handle: u16) -> Option<usize> {
        self.conns.iter().position(|c| c.used && c.handle == handle)
    }

    fn on_event(&mut self, data: &[u8], env: &mut Env) {
        let Some(ev) = hci::parse_event(data) else {
            return;
        };
        match ev {
            Evt::CmdComplete { opcode, ret } => {
                let status = ret.first().copied().unwrap_or(0);
                self.cmd_done(opcode, status, ret, env);
            }
            Evt::CmdStatus { opcode, status } => self.cmd_done(opcode, status, &[], env),
            Evt::HardwareError(code) => self.fail(0, code, env),
            Evt::Completed(list) => {
                for e in list.chunks_exact(4) {
                    let h = u16::from_le_bytes([e[0], e[1]]) & 0x0FFF;
                    let n = u16::from_le_bytes([e[2], e[3]]);
                    if let Some(i) = self.by_handle(h) {
                        let n = n.min(self.conns[i].outstanding);
                        self.conns[i].outstanding -= n;
                        self.le_free = (self.le_free + n).min(self.le_total);
                    }
                }
            }
            Evt::LeAdv(body) if self.state == State::Ready => {
                for r in hci::AdvIter::new(body) {
                    env.io.event(Event::Adv {
                        addr: r.addr,
                        rssi: r.rssi,
                        // ADV_IND and ADV_DIRECT_IND.
                        connectable: r.kind <= 1,
                        data: r.data,
                    });
                }
            }
            Evt::LeConn {
                status,
                handle,
                role,
                peer,
            } => self.on_conn(status, handle, role, peer, env),
            Evt::Disconnect {
                status: 0,
                handle,
                reason,
            } => {
                if let Some(i) = self.by_handle(handle) {
                    self.le_free = (self.le_free + self.conns[i].outstanding).min(self.le_total);
                    if self.enc_conn == Some(i as u8) {
                        self.enc_conn = None;
                    }
                    self.conns[i] = Conn::new();
                    env.io.event(Event::Disconnected {
                        conn: i as u8,
                        reason,
                    });
                }
            }
            Evt::Encryption { status, handle, on } => {
                if let Some(i) = self.by_handle(handle) {
                    if self.enc_conn == Some(i as u8) {
                        self.enc_conn = None;
                    }
                    self.enc_result(i as u8, status, on, env);
                }
            }
            Evt::LeLtkRequest { handle } => {
                // Only a peripheral is asked for a key; we are never one.
                let _ = self.queue(opcode::LE_LTK_NEG_REPLY, &handle.to_le_bytes());
                self.kick(env);
            }
            _ => {}
        }
    }

    fn on_conn(&mut self, status: u8, handle: u16, role: u8, peer: Addr, env: &mut Env) {
        self.connecting = false;
        if status != 0 {
            return env.io.event(Event::ConnectFailed { status });
        }
        let slot = self.conns.iter().position(|c| !c.used);
        let (Some(i), 0) = (slot, role) else {
            // No room, or the controller made us a peripheral: drop it.
            let h = handle.to_le_bytes();
            let _ = self.queue(opcode::DISCONNECT, &[h[0], h[1], 0x13]);
            self.kick(env);
            return env.io.event(Event::ConnectFailed { status: 0xFF });
        };
        self.conns[i] = Conn::new();
        self.conns[i].used = true;
        self.conns[i].handle = handle;
        self.conns[i].peer = peer;
        env.io.event(Event::Connected {
            conn: i as u8,
            addr: peer,
        });
        let mut w = W::<3>::new();
        w.u8(op::MTU_REQ).u16(ATT_MTU as u16);
        let _ = self.att_req(i, w.bytes(), GOp::Mtu, env);
        if let Some(b) = env.io.bond(&peer) {
            let _ = self.encrypt(i as u8, &b, env);
        }
    }

    fn enc_result(&mut self, ci: u8, status: u8, on: bool, env: &mut Env) {
        let i = ci as usize;
        let why = core::mem::replace(&mut self.conns[i].enc, EncWhy::None);
        let ok = status == 0 && on;
        // Whatever was asked for: a link that was encrypted no longer counts
        // as that, a repeated pairing that failed included.
        if !ok && self.conns[i].encrypted {
            self.conns[i].encrypted = false;
            self.conns[i].authenticated = false;
            env.io.event(Event::EncryptionLost { conn: ci });
        }
        match why {
            EncWhy::Bond(auth) => {
                if ok {
                    self.conns[i].encrypted = true;
                    self.conns[i].authenticated = auth;
                    env.io.event(Event::Encrypted {
                        conn: ci,
                        authenticated: auth,
                    });
                } else {
                    env.io.event(Event::BondRefused { conn: ci, status });
                }
            }
            EncWhy::Pairing => {
                if ok {
                    let auth = self.conns[i].smp.method() != smp::Method::JustWorks;
                    self.conns[i].encrypted = true;
                    self.conns[i].authenticated = auth;
                    env.io.event(Event::Encrypted {
                        conn: ci,
                        authenticated: auth,
                    });
                }
                let o = self.conns[i].smp.on_encrypted(ok);
                self.smp_out(i, o, env);
            }
            EncWhy::None => {}
        }
    }

    fn smp_out(&mut self, i: usize, o: smp::Out, env: &mut Env) {
        if o.pdu.n > 0 {
            self.conns[i].push(smp::CID, o.pdu.bytes());
        }
        let conn = i as u8;
        match o.act {
            Act::None => {}
            Act::Confirm(digits) => env.io.event(Event::PairingConfirm { conn, digits }),
            Act::ShowPasskey(digits) => env.io.event(Event::PasskeyShow { conn, digits }),
            Act::AskPasskey => env.io.event(Event::PasskeyAsk { conn }),
            Act::Encrypt(ltk) => {
                if self.enc_conn.is_some() || self.start_enc(i, &ltk, EncWhy::Pairing, env).is_err()
                {
                    self.conns[i].smp.reset();
                    let reason = smp::reason::ENCRYPTION_FAILED;
                    env.io.event(Event::PairingFailed { conn, reason });
                }
            }
            Act::Paired(bond) => env.io.event(Event::Paired { conn, bond }),
            Act::Failed(reason) => env.io.event(Event::PairingFailed { conn, reason }),
        }
        self.pump(env);
    }

    fn on_acl(&mut self, data: &[u8], env: &mut Env) {
        let Some((handle, pb, len)) = hci::acl_header(data) else {
            return;
        };
        let Some(body) = data.get(4..4 + len) else {
            return;
        };
        let Some(i) = self.by_handle(handle) else {
            return;
        };
        let c = &mut self.conns[i];
        match pb {
            2 | 0 => {
                c.rx_len = 0;
                c.rx_skip = false;
            }
            1 if c.rx_len > 0 || c.rx_skip => {}
            _ => return,
        }
        if c.rx_skip {
            return;
        }
        if c.rx_len + body.len() > RX_MAX {
            // Larger than anything this host negotiates: drop the frame.
            c.rx_len = 0;
            c.rx_skip = true;
            return;
        }
        c.rx[c.rx_len..c.rx_len + body.len()].copy_from_slice(body);
        c.rx_len += body.len();
        if c.rx_len < 4 {
            return;
        }
        let want = 4 + u16::from_le_bytes([c.rx[0], c.rx[1]]) as usize;
        if want > RX_MAX || c.rx_len > want {
            c.rx_len = 0;
            c.rx_skip = true;
            return;
        }
        if c.rx_len < want {
            return;
        }
        let frame = c.rx;
        c.rx_len = 0;
        let cid = u16::from_le_bytes([frame[2], frame[3]]);
        let payload = &frame[4..want];
        match cid {
            att::CID => self.on_att(i, payload, env),
            smp::CID => self.on_smp(i, payload, env),
            SIG_CID => self.on_sig(i, payload, env),
            _ => {}
        }
    }

    fn on_smp(&mut self, i: usize, p: &[u8], env: &mut Env) {
        if p.first() == Some(&smp::SECURITY_REQ) && !self.conns[i].smp.busy() {
            // The peer asks for security.  A stored bond is used; a new
            // pairing is the operator's decision, never the peer's.
            if !self.conns[i].encrypted && self.conns[i].enc == EncWhy::None {
                let peer = self.conns[i].peer;
                match env.io.bond(&peer) {
                    Some(b) => {
                        let _ = self.encrypt(i as u8, &b, env);
                    }
                    None => env.io.event(Event::SecurityRequest { conn: i as u8 }),
                }
            }
            return;
        }
        let o = self.conns[i].smp.on_pdu(p, env.crypto, env.now_ms);
        self.smp_out(i, o, env);
    }

    fn on_sig(&mut self, i: usize, p: &[u8], env: &mut Env) {
        let (Some(&code), Some(&id)) = (p.first(), p.get(1)) else {
            return;
        };
        let body = p.get(4..).unwrap_or(&[]);
        let mut w = W::<14>::new();
        match code {
            // Connection Parameter Update Request.
            0x12 => {
                let v = |o| le16(body, o).unwrap_or(0);
                let (min, max, lat, to) = (v(0), v(2), v(4), v(6));
                let ok = body.len() == 8
                    && (6..=3200).contains(&min)
                    && (min..=3200).contains(&max)
                    && lat <= 499
                    && (10..=3200).contains(&to)
                    // Supervision timeout (10 ms units) must exceed
                    // (1 + latency) * interval * 2 (1.25 ms units).
                    && u32::from(to) * 4 > (1 + u32::from(lat)) * u32::from(max);
                let h = self.conns[i].handle;
                let ok = ok
                    && self.queue(
                        opcode::LE_CONN_UPDATE,
                        &hci::le_conn_update(h, min, max, lat, to),
                    );
                w.u8(0x13).u8(id).u16(2).u16(!ok as u16);
                self.kick(env);
            }
            // LE Credit Based Connection Request: no such channels here.
            0x14 => {
                w.u8(0x15)
                    .u8(id)
                    .u16(10)
                    .u16(0)
                    .u16(0)
                    .u16(0)
                    .u16(0)
                    .u16(0x0002);
            }
            // Responses and credits need no answer.
            0x01 | 0x13 | 0x15 | 0x16 => return,
            // Command Reject: command not understood.
            _ => {
                w.u8(0x01).u8(id).u16(2).u16(0);
            }
        }
        self.conns[i].push(SIG_CID, w.bytes());
    }

    // ── ATT ─────────────────────────────────────────────────────────────────

    fn gatt_ev(&self, i: usize, ev: Gatt, env: &mut Env) {
        env.io.event(Event::Gatt { conn: i as u8, ev });
    }

    fn gatt_end(&mut self, i: usize, ev: Gatt, env: &mut Env) {
        self.conns[i].gop = GOp::Idle;
        self.gatt_ev(i, ev, env);
    }

    fn on_att(&mut self, i: usize, p: &[u8], env: &mut Env) {
        let Some((&code, b)) = p.split_first() else {
            return;
        };
        let gop = self.conns[i].gop;
        let bad = Gatt::Error {
            handle: 0,
            code: err::MALFORMED,
        };
        match (code, gop) {
            (op::NOTIFY, _) | (op::INDICATE, _) => {
                let (Some(handle), Some(data)) = (le16(b, 0), b.get(2..)) else {
                    return;
                };
                if code == op::INDICATE {
                    self.conns[i].push(att::CID, &[op::CONFIRM]);
                    self.gatt_ev(i, Gatt::Indication { handle, data }, env);
                } else {
                    self.gatt_ev(i, Gatt::Notification { handle, data }, env);
                }
            }
            (op::MTU_REQ, _) => {
                // The peer's own exchange: answer; the smaller value rules.
                let peer = le16(b, 0).unwrap_or(23);
                let mut w = W::<3>::new();
                w.u8(op::MTU_RSP).u16(ATT_MTU as u16);
                self.conns[i].push(att::CID, w.bytes());
                self.conns[i].mtu = peer.clamp(23, ATT_MTU as u16);
            }
            (op::MTU_RSP, GOp::Mtu) => {
                let mtu = le16(b, 0).unwrap_or(23).clamp(23, ATT_MTU as u16);
                self.conns[i].mtu = mtu;
                self.gatt_end(i, Gatt::Mtu(mtu), env);
            }
            (op::ERROR_RSP, g) if g != GOp::Idle => {
                let handle = le16(b, 1).unwrap_or(0);
                let code = b.get(3).copied().unwrap_or(err::MALFORMED);
                let end_of_list = code == err::ATTRIBUTE_NOT_FOUND
                    && matches!(
                        g,
                        GOp::Services { .. } | GOp::Chars { .. } | GOp::Descs { .. }
                    );
                let end_of_value = matches!(g, GOp::Read { offset, .. } if offset > 0)
                    && matches!(code, err::ATTRIBUTE_NOT_LONG | err::INVALID_OFFSET);
                let ev = match g {
                    // A peer without the request keeps the default MTU.
                    GOp::Mtu => Gatt::Mtu(23),
                    _ if end_of_list || end_of_value => Gatt::Done,
                    _ => Gatt::Error { handle, code },
                };
                self.gatt_end(i, ev, env);
            }
            (op::READ_GROUP_RSP, GOp::Services { next }) => {
                let n = b.first().copied().unwrap_or(0) as usize;
                let list = b.get(1..).unwrap_or(&[]);
                if !(n == 6 || n == 20) || list.is_empty() || list.len() % n != 0 {
                    return self.gatt_end(i, bad, env);
                }
                let mut last = 0u16;
                let mut floor = next;
                for e in list.chunks_exact(n) {
                    let (start, end) = (le16(e, 0).unwrap_or(0), le16(e, 2).unwrap_or(0));
                    let Some(uuid) = Uuid::parse(&e[4..]) else {
                        continue;
                    };
                    // Handles must move forward, or a peer could loop us.
                    if start < floor || end < start {
                        return self.gatt_end(i, bad, env);
                    }
                    self.gatt_ev(i, Gatt::Service { start, end, uuid }, env);
                    last = end;
                    floor = end.saturating_add(1);
                }
                self.conns[i].gop = GOp::Idle;
                if last == 0xFFFF || self.send_group_req(i, last + 1, env).is_err() {
                    self.gatt_end(i, Gatt::Done, env);
                }
            }
            (op::READ_TYPE_RSP, GOp::Chars { next, end }) => {
                let n = b.first().copied().unwrap_or(0) as usize;
                let list = b.get(1..).unwrap_or(&[]);
                if !(n == 7 || n == 21) || list.is_empty() || list.len() % n != 0 {
                    return self.gatt_end(i, bad, env);
                }
                let mut last = 0u16;
                let mut floor = next;
                for e in list.chunks_exact(n) {
                    let decl = le16(e, 0).unwrap_or(0);
                    let Some(uuid) = Uuid::parse(&e[5..]) else {
                        continue;
                    };
                    if decl < floor {
                        return self.gatt_end(i, bad, env);
                    }
                    let value = le16(e, 3).unwrap_or(0);
                    self.gatt_ev(
                        i,
                        Gatt::Characteristic {
                            decl,
                            value,
                            props: e[2],
                            uuid,
                        },
                        env,
                    );
                    last = decl;
                    floor = decl.saturating_add(1);
                }
                self.conns[i].gop = GOp::Idle;
                if last >= end || self.send_type_req(i, last + 1, end, env).is_err() {
                    self.gatt_end(i, Gatt::Done, env);
                }
            }
            (op::FIND_INFO_RSP, GOp::Descs { next, end }) => {
                let n = match b.first() {
                    Some(1) => 4,
                    Some(2) => 18,
                    _ => return self.gatt_end(i, bad, env),
                };
                let list = b.get(1..).unwrap_or(&[]);
                if list.is_empty() || list.len() % n != 0 {
                    return self.gatt_end(i, bad, env);
                }
                let mut last = 0u16;
                let mut floor = next;
                for e in list.chunks_exact(n) {
                    let handle = le16(e, 0).unwrap_or(0);
                    let Some(uuid) = Uuid::parse(&e[2..]) else {
                        continue;
                    };
                    if handle < floor {
                        return self.gatt_end(i, bad, env);
                    }
                    self.gatt_ev(i, Gatt::Descriptor { handle, uuid }, env);
                    last = handle;
                    floor = handle.saturating_add(1);
                }
                self.conns[i].gop = GOp::Idle;
                if last >= end || self.send_info_req(i, last + 1, end, env).is_err() {
                    self.gatt_end(i, Gatt::Done, env);
                }
            }
            (op::READ_RSP, GOp::Read { handle, offset })
            | (op::READ_BLOB_RSP, GOp::Read { handle, offset }) => {
                let room = ATT_VALUE_MAX - offset as usize;
                let data = &b[..b.len().min(room)];
                self.gatt_ev(
                    i,
                    Gatt::Value {
                        handle,
                        offset,
                        data,
                    },
                    env,
                );
                let full = b.len() + 1 == self.conns[i].mtu as usize;
                let at = offset + data.len() as u16;
                self.conns[i].gop = GOp::Idle;
                if !full
                    || at as usize >= ATT_VALUE_MAX
                    || self.send_read(i, handle, at, env).is_err()
                {
                    self.gatt_end(i, Gatt::Done, env);
                }
            }
            (op::WRITE_RSP, GOp::Write { handle }) => {
                self.gatt_ev(i, Gatt::Written { handle }, env);
                self.gatt_end(i, Gatt::Done, env);
            }
            (
                op::PREP_WRITE_RSP,
                GOp::LongWrite {
                    handle,
                    offset,
                    sent,
                    exec: false,
                },
            ) => {
                // The peer echoes what it queued; anything else is cancelled.
                let c = &self.conns[i];
                let want = &c.wbuf[offset as usize..(offset + sent) as usize];
                let same = le16(b, 0) == Some(handle)
                    && le16(b, 2) == Some(offset)
                    && b.get(4..) == Some(want);
                let at = offset + sent;
                let wlen = c.wlen;
                self.conns[i].gop = GOp::Idle;
                if same && at < wlen {
                    if self.send_prep(i, handle, at, env).is_err() {
                        self.gatt_end(i, bad, env);
                    }
                } else {
                    let gop = GOp::LongWrite {
                        handle,
                        offset,
                        sent,
                        exec: true,
                    };
                    // Flags: 1 = write what was queued, 0 = cancel.
                    let _ = self.att_req(i, &[op::EXEC_WRITE_REQ, same as u8], gop, env);
                    if !same {
                        self.conns[i].wlen = 0;
                    }
                }
            }
            (
                op::EXEC_WRITE_RSP,
                GOp::LongWrite {
                    handle, exec: true, ..
                },
            ) => {
                if self.conns[i].wlen == 0 {
                    return self.gatt_end(i, bad, env);
                }
                self.conns[i].wlen = 0;
                self.gatt_ev(i, Gatt::Written { handle }, env);
                self.gatt_end(i, Gatt::Done, env);
            }
            // A request from the peer: this host serves no attributes.
            (0x04 | 0x06 | 0x08 | 0x0A | 0x0C | 0x0E | 0x10 | 0x12 | 0x16 | 0x18 | 0x20, _) => {
                let mut w = W::<5>::new();
                w.u8(op::ERROR_RSP).u8(code).u16(le16(b, 0).unwrap_or(0));
                w.u8(err::REQUEST_NOT_SUPPORTED);
                self.conns[i].push(att::CID, w.bytes());
            }
            _ => {}
        }
    }
}
