//! Security Manager, initiator role, LE Secure Connections only (Core 5.3
//! Vol 3 Part H).
//!
//! Legacy pairing is refused (reason Authentication Requirements) and so is
//! a key shorter than 16 bytes: a legacy short-term key can be recovered by
//! a passive listener, and this stack is meant for devices that carry
//! patient data.  Out-of-band pairing and keypress notifications are not
//! offered.  The only key asked of the peer is its identity (IRK +
//! identity address), so a bonded peer that uses private addresses is
//! recognised again; this host uses its public address and sends no key.
//!
//! One answer per input: at most one PDU and one action (`Out`).

use crate::crypto::{self, ct_eq};
use crate::{rev, Addr, Bond, Crypto, W};

pub const CID: u16 = 0x0006;

mod op {
    pub const PAIRING_REQ: u8 = 0x01;
    pub const PAIRING_RSP: u8 = 0x02;
    pub const CONFIRM: u8 = 0x03;
    pub const RANDOM: u8 = 0x04;
    pub const FAILED: u8 = 0x05;
    pub const IDENT_INFO: u8 = 0x08;
    pub const IDENT_ADDR: u8 = 0x09;
    pub const SECURITY_REQ: u8 = 0x0B;
    pub const PUBLIC_KEY: u8 = 0x0C;
    pub const DHKEY_CHECK: u8 = 0x0D;
}
pub(crate) const SECURITY_REQ: u8 = op::SECURITY_REQ;

/// Pairing Failed reasons (Part H 3.5.5), plus two of our own above 0xF0.
pub mod reason {
    pub const PASSKEY_ENTRY_FAILED: u8 = 0x01;
    pub const AUTH_REQUIREMENTS: u8 = 0x03;
    pub const CONFIRM_VALUE_FAILED: u8 = 0x04;
    pub const ENCRYPTION_KEY_SIZE: u8 = 0x06;
    pub const UNSPECIFIED: u8 = 0x08;
    pub const INVALID_PARAMETERS: u8 = 0x0A;
    pub const DHKEY_CHECK_FAILED: u8 = 0x0B;
    pub const NUMERIC_COMPARISON_FAILED: u8 = 0x0C;
    /// Not on the wire: no answer in 30 s.
    pub const TIMEOUT: u8 = 0xFE;
    /// Not on the wire: the link would not encrypt with the new key.
    pub const ENCRYPTION_FAILED: u8 = 0xFD;
    /// Not on the wire: no random numbers.
    pub const NO_ENTROPY: u8 = 0xFC;
    /// Not on the wire: the identity address the peer sent is not the
    /// address it is connected with, and its address does not resolve with
    /// the key it sent either (2026-12-19, security review).
    pub const IDENTITY_NOT_PROVEN: u8 = 0xFB;
    /// Not on the wire (set by the caller that keeps the bonds): a pairing
    /// is already saved under this identity; it is never replaced silently.
    pub const ALREADY_BONDED: u8 = 0xFA;
    /// Not on the wire (the peer is told `AUTH_REQUIREMENTS`): the caller
    /// wants six digits and the two devices cannot show or type them.
    pub const CODE_REQUIRED: u8 = 0xF9;
    /// Not on the wire (set by the caller that keeps the bonds): no place is
    /// left, and whoever started this pairing may not take another's.
    pub const NO_ROOM: u8 = 0xF8;
    /// Not on the wire (set by the caller that keeps the bonds): its rules
    /// changed while the pairing ran and no longer allow it.
    pub const NOT_ALLOWED: u8 = 0xF7;
}

/// What this device can do during pairing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum IoCap {
    DisplayOnly = 0,
    DisplayYesNo = 1,
    KeyboardOnly = 2,
    NoInputNoOutput = 3,
    KeyboardDisplay = 4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    JustWorks,
    Numeric,
    /// We show six digits, the peer types them.
    PasskeyShow,
    /// The peer shows (or both type) and we type.
    PasskeyInput,
}

/// Part H table 2.8, Secure Connections column, from the initiator's side.
pub fn method(mitm: bool, ours: u8, theirs: u8) -> Method {
    use Method::*;
    if !mitm || ours > 4 || theirs > 4 {
        return JustWorks;
    }
    const T: [[Method; 5]; 5] = [
        // responder:  DisplayOnly  DisplayYesNo  KeyboardOnly  NoIO       KeyboardDisplay
        [JustWorks, JustWorks, PasskeyShow, JustWorks, PasskeyShow], // DisplayOnly
        [JustWorks, Numeric, PasskeyShow, JustWorks, Numeric],       // DisplayYesNo
        [
            PasskeyInput,
            PasskeyInput,
            PasskeyInput,
            JustWorks,
            PasskeyInput,
        ], // KeyboardOnly
        [JustWorks, JustWorks, JustWorks, JustWorks, JustWorks],     // NoInputNoOutput
        [PasskeyInput, Numeric, PasskeyShow, JustWorks, Numeric],    // KeyboardDisplay
    ];
    T[ours as usize][theirs as usize]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Act {
    None,
    Confirm(u32),
    ShowPasskey(u32),
    AskPasskey,
    /// Start link encryption with this key (wire order).
    Encrypt([u8; 16]),
    Paired(Bond),
    Failed(u8),
}

pub(crate) struct Out {
    pub pdu: W<65>,
    pub act: Act,
}

impl Out {
    fn none() -> Self {
        Self {
            pdu: W::new(),
            act: Act::None,
        }
    }
    fn fail(reason: u8) -> Self {
        let mut o = Self::none();
        if reason < 0xF0 {
            o.pdu.u8(op::FAILED).u8(reason);
        }
        o.act = Act::Failed(reason);
        o
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Idle,
    WaitRsp,
    WaitPk,
    WaitPasskey,
    WaitConfirm,
    WaitRandom,
    WaitUser,
    WaitDhCheck,
    WaitEnc,
    WaitKeys,
}

pub(crate) struct Smp {
    st: St,
    io: u8,
    method: Method,
    auth: u8,
    peer_iocap: [u8; 3],
    sk: [u8; 32],
    pk: [u8; 64],
    peer_pk: [u8; 64],
    dh: [u8; 32],
    na: [u8; 16],
    nb: [u8; 16],
    peer_confirm: [u8; 16],
    passkey: u32,
    round: u8,
    mackey: [u8; 16],
    ltk: [u8; 16],
    a: [u8; 7],
    b: [u8; 7],
    peer: Addr,
    keys_left: u8,
    irk: [u8; 16],
    id_addr: Option<Addr>,
    pub deadline: u64,
    need_code: bool,
}

const TIMEOUT_MS: u64 = 30_000;
const AUTH_BOND: u8 = 0x01;
const AUTH_MITM: u8 = 0x04;
const AUTH_SC: u8 = 0x08;
const DIST_ID: u8 = 0x02;

impl Smp {
    pub const fn new() -> Self {
        Self {
            st: St::Idle,
            io: 3,
            method: Method::JustWorks,
            auth: 0,
            peer_iocap: [0; 3],
            sk: [0; 32],
            pk: [0; 64],
            peer_pk: [0; 64],
            dh: [0; 32],
            na: [0; 16],
            nb: [0; 16],
            peer_confirm: [0; 16],
            passkey: 0,
            round: 0,
            mackey: [0; 16],
            ltk: [0; 16],
            a: [0; 7],
            b: [0; 7],
            peer: Addr::new(0, [0; 6]),
            keys_left: 0,
            irk: [0; 16],
            id_addr: None,
            deadline: 0,
            need_code: false,
        }
    }

    pub fn busy(&self) -> bool {
        self.st != St::Idle
    }

    pub fn method(&self) -> Method {
        self.method
    }

    /// Forget every secret of a pairing that ended.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn authenticated(&self) -> bool {
        self.method != Method::JustWorks
    }

    fn iocap(&self) -> [u8; 3] {
        [self.auth, 0, self.io]
    }

    /// Send the Pairing Request.
    /// `need_code`: end it when it comes to a method without six digits.
    pub fn start(&mut self, io: IoCap, need_code: bool, own: &Addr, peer: &Addr, now: u64) -> Out {
        self.reset();
        self.need_code = need_code;
        self.io = io as u8;
        self.auth = AUTH_BOND
            | AUTH_SC
            | if io == IoCap::NoInputNoOutput {
                0
            } else {
                AUTH_MITM
            };
        self.a = crypto::addr7(own);
        self.b = crypto::addr7(peer);
        self.peer = *peer;
        self.st = St::WaitRsp;
        self.deadline = now + TIMEOUT_MS;
        let mut o = Out::none();
        o.pdu
            .put(&[op::PAIRING_REQ, self.io, 0, self.auth, 16, 0, DIST_ID]);
        o
    }

    fn passkey_r(&self) -> [u8; 16] {
        let mut r = [0u8; 16];
        if matches!(self.method, Method::PasskeyShow | Method::PasskeyInput) {
            r[12..].copy_from_slice(&self.passkey.to_be_bytes());
        }
        r
    }

    fn pkx(&self) -> [u8; 32] {
        let mut x = [0u8; 32];
        x.copy_from_slice(&self.pk[..32]);
        x
    }
    fn peer_pkx(&self) -> [u8; 32] {
        let mut x = [0u8; 32];
        x.copy_from_slice(&self.peer_pk[..32]);
        x
    }

    /// One passkey round: a fresh nonce and its confirm value.
    fn passkey_round(&mut self, c: &mut dyn Crypto) -> Out {
        if !c.random(&mut self.na) {
            return Out::fail(reason::NO_ENTROPY);
        }
        let bit = ((self.passkey >> self.round) & 1) as u8;
        let ca = crypto::f4(c, &self.pkx(), &self.peer_pkx(), &self.na, 0x80 | bit);
        let mut o = Out::none();
        o.pdu.u8(op::CONFIRM).put(&rev(ca));
        self.st = St::WaitConfirm;
        o
    }

    /// The numbers agree (or it is Just Works): send our DHKey check.
    fn dh_check(&mut self, c: &mut dyn Crypto) -> Out {
        let (mac, ltk) = crypto::f5(c, &self.dh, &self.na, &self.nb, &self.a, &self.b);
        self.mackey = mac;
        self.ltk = ltk;
        // Ea uses rb; for every method this stack runs ra == rb.
        let r = self.passkey_r();
        let ea = crypto::f6(
            c,
            &mac,
            &self.na,
            &self.nb,
            &r,
            &self.iocap(),
            &self.a,
            &self.b,
        );
        let mut o = Out::none();
        o.pdu.u8(op::DHKEY_CHECK).put(&rev(ea));
        self.st = St::WaitDhCheck;
        o
    }

    /// The operator's answer to Numeric Comparison.
    pub fn confirm(&mut self, yes: bool, c: &mut dyn Crypto) -> Out {
        if self.st != St::WaitUser {
            return Out::none();
        }
        if !yes {
            self.st = St::Idle;
            return Out::fail(reason::NUMERIC_COMPARISON_FAILED);
        }
        self.dh_check(c)
    }

    /// The six digits the peer shows.
    pub fn passkey(&mut self, digits: u32, c: &mut dyn Crypto) -> Out {
        if self.st != St::WaitPasskey {
            return Out::none();
        }
        if digits > 999_999 {
            self.st = St::Idle;
            return Out::fail(reason::PASSKEY_ENTRY_FAILED);
        }
        self.passkey = digits;
        self.round = 0;
        self.passkey_round(c)
    }

    /// The controller's verdict on the encryption we asked for.
    pub fn on_encrypted(&mut self, ok: bool) -> Out {
        if self.st != St::WaitEnc {
            return Out::none();
        }
        if !ok {
            self.st = St::Idle;
            return Out::fail(reason::ENCRYPTION_FAILED);
        }
        if self.keys_left == 0 {
            return self.finish();
        }
        self.st = St::WaitKeys;
        Out::none()
    }

    fn finish(&mut self) -> Out {
        let bond = Bond {
            addr: self.id_addr.unwrap_or(self.peer),
            ltk: rev(self.ltk),
            irk: self.irk,
            authenticated: self.authenticated(),
        };
        let mut o = Out::none();
        o.act = Act::Paired(bond);
        self.reset();
        o
    }

    pub fn timed_out(&mut self, now: u64) -> bool {
        if self.st != St::Idle && now >= self.deadline {
            self.reset();
            return true;
        }
        false
    }

    pub fn on_pdu(&mut self, p: &[u8], c: &mut dyn Crypto, now: u64) -> Out {
        let Some((&code, body)) = p.split_first() else {
            return Out::none();
        };
        if self.st == St::Idle {
            return Out::none();
        }
        if code == op::FAILED {
            let r = body.first().copied().unwrap_or(reason::UNSPECIFIED);
            self.reset();
            let mut o = Out::none();
            o.act = Act::Failed(r);
            return o;
        }
        self.deadline = now + TIMEOUT_MS;
        let o = self.step(code, body, c);
        if matches!(o.act, Act::Failed(_)) {
            self.reset();
        }
        o
    }

    fn step(&mut self, code: u8, body: &[u8], c: &mut dyn Crypto) -> Out {
        match (self.st, code) {
            (St::WaitRsp, op::PAIRING_RSP) => {
                if body.len() != 6 {
                    return Out::fail(reason::INVALID_PARAMETERS);
                }
                let (io, auth, keysize, rdist) = (body[0], body[2], body[3], body[5]);
                if auth & AUTH_SC == 0 {
                    return Out::fail(reason::AUTH_REQUIREMENTS);
                }
                if keysize != 16 {
                    return Out::fail(reason::ENCRYPTION_KEY_SIZE);
                }
                self.peer_iocap = [auth, body[1], io];
                self.method = method((self.auth | auth) & AUTH_MITM != 0, self.io, io);
                // Before any key exists (2026-12-29, Bluetooth policy).
                if self.need_code && self.method == Method::JustWorks {
                    let mut o = Out::fail(reason::AUTH_REQUIREMENTS);
                    o.act = Act::Failed(reason::CODE_REQUIRED);
                    return o;
                }
                self.keys_left = rdist & DIST_ID;
                if !c.p256_keypair(&mut self.sk, &mut self.pk) {
                    return Out::fail(reason::NO_ENTROPY);
                }
                let mut o = Out::none();
                o.pdu.u8(op::PUBLIC_KEY);
                o.pdu.put(&rev(self.pkx()));
                let mut y = [0u8; 32];
                y.copy_from_slice(&self.pk[32..]);
                o.pdu.put(&rev(y));
                self.st = St::WaitPk;
                o
            }
            (St::WaitPk, op::PUBLIC_KEY) => {
                if body.len() != 64 {
                    return Out::fail(reason::INVALID_PARAMETERS);
                }
                for i in 0..32 {
                    self.peer_pk[i] = body[31 - i];
                    self.peer_pk[32 + i] = body[63 - i];
                }
                // A peer that reflects our own key, or sends a point off
                // the curve, would learn or fix the shared secret.
                if self.peer_pk == self.pk || !c.p256_dh(&self.sk, &self.peer_pk, &mut self.dh) {
                    return Out::fail(reason::DHKEY_CHECK_FAILED);
                }
                match self.method {
                    Method::JustWorks | Method::Numeric => {
                        self.st = St::WaitConfirm;
                        Out::none()
                    }
                    Method::PasskeyShow => {
                        let mut r = [0u8; 4];
                        if !c.random(&mut r) {
                            return Out::fail(reason::NO_ENTROPY);
                        }
                        // 2^32 mod 10^6 leaves a bias below 1e-3 per value;
                        // accepted for a six-digit one-time code.
                        self.passkey = u32::from_le_bytes(r) % 1_000_000;
                        self.round = 0;
                        let mut o = self.passkey_round(c);
                        if o.act == Act::None {
                            o.act = Act::ShowPasskey(self.passkey);
                        }
                        o
                    }
                    Method::PasskeyInput => {
                        self.st = St::WaitPasskey;
                        let mut o = Out::none();
                        o.act = Act::AskPasskey;
                        o
                    }
                }
            }
            (St::WaitConfirm, op::CONFIRM) => {
                if body.len() != 16 {
                    return Out::fail(reason::INVALID_PARAMETERS);
                }
                for i in 0..16 {
                    self.peer_confirm[i] = body[15 - i];
                }
                if matches!(self.method, Method::JustWorks | Method::Numeric)
                    && !c.random(&mut self.na)
                {
                    return Out::fail(reason::NO_ENTROPY);
                }
                let mut o = Out::none();
                o.pdu.u8(op::RANDOM).put(&rev(self.na));
                self.st = St::WaitRandom;
                o
            }
            (St::WaitRandom, op::RANDOM) => {
                if body.len() != 16 {
                    return Out::fail(reason::INVALID_PARAMETERS);
                }
                for i in 0..16 {
                    self.nb[i] = body[15 - i];
                }
                let passkey = matches!(self.method, Method::PasskeyShow | Method::PasskeyInput);
                let z = if passkey {
                    0x80 | ((self.passkey >> self.round) & 1) as u8
                } else {
                    0
                };
                let want = crypto::f4(c, &self.peer_pkx(), &self.pkx(), &self.nb, z);
                if !ct_eq(&want, &self.peer_confirm) {
                    return Out::fail(reason::CONFIRM_VALUE_FAILED);
                }
                match self.method {
                    Method::JustWorks => self.dh_check(c),
                    Method::Numeric => {
                        let d = crypto::g2(c, &self.pkx(), &self.peer_pkx(), &self.na, &self.nb);
                        self.st = St::WaitUser;
                        let mut o = Out::none();
                        o.act = Act::Confirm(d);
                        o
                    }
                    _ => {
                        self.round += 1;
                        if self.round < 20 {
                            self.passkey_round(c)
                        } else {
                            self.dh_check(c)
                        }
                    }
                }
            }
            (St::WaitDhCheck, op::DHKEY_CHECK) => {
                if body.len() != 16 {
                    return Out::fail(reason::INVALID_PARAMETERS);
                }
                let mut eb = [0u8; 16];
                for i in 0..16 {
                    eb[i] = body[15 - i];
                }
                let r = self.passkey_r();
                let want = crypto::f6(
                    c,
                    &self.mackey,
                    &self.nb,
                    &self.na,
                    &r,
                    &self.peer_iocap,
                    &self.b,
                    &self.a,
                );
                if !ct_eq(&want, &eb) {
                    return Out::fail(reason::DHKEY_CHECK_FAILED);
                }
                self.st = St::WaitEnc;
                let mut o = Out::none();
                o.act = Act::Encrypt(rev(self.ltk));
                o
            }
            (St::WaitKeys, op::IDENT_INFO) if body.len() == 16 => {
                self.irk.copy_from_slice(body);
                Out::none()
            }
            (St::WaitKeys, op::IDENT_ADDR) if body.len() == 7 => {
                let mut a = [0u8; 6];
                a.copy_from_slice(&body[1..]);
                // An all-zero identity address means "none" in practice.
                if a != [0; 6] {
                    // The identity is a CLAIM by the peer, and the bond is
                    // stored under it.  Accept it only when the link backs
                    // it: it is the address the peer is connected with, or
                    // the peer's private address resolves with the key it
                    // just sent.  Anything else could name another device.
                    let id = Addr::new(body[0] & 1, a);
                    let resolves = crate::crypto::irk_matches(c, &self.irk, &self.peer);
                    if id != self.peer && !resolves {
                        return Out::fail(reason::IDENTITY_NOT_PROVEN);
                    }
                    self.id_addr = Some(id);
                }
                self.keys_left = 0;
                self.finish()
            }
            // Anything out of order ends the pairing: no state is skipped.
            _ => Out::fail(reason::UNSPECIFIED),
        }
    }
}
