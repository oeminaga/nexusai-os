//! Bluetooth Low Energy central host stack (2026-12-19).
//!
//! Sans-IO and clock-free: the caller hands in every packet the controller
//! sent and the time, and carries out what the stack asks for through
//! [`Io`].  No alloc, no dependencies, no unsafe.  AES-128, P-256 and random
//! numbers come from the caller through [`Crypto`], so the kernel uses its
//! own audited primitives and the host tests use reference crates.
//!
//! What is here: HCI command/event codec and controller bring-up, LE scan,
//! connections as central (up to [`MAX_CONN`]), L2CAP fixed channels, the
//! Security Manager as initiator with LE Secure Connections ONLY (Just
//! Works, Numeric Comparison, Passkey Entry; legacy pairing is refused, as
//! is a key shorter than 16 bytes), bonding, and a GATT client.  `rtl`
//! parses and frames the Realtek controller patch, `usb` recognises a
//! Bluetooth USB function and reassembles its packet streams.
//!
//! What is NOT here: BR/EDR (classic) in any form - no audio, no HID, no
//! serial profile; the peripheral role and a GATT server of our own; LE
//! credit-based channels (refused); signed writes; LE Audio.
//!
//! Every byte from the controller and from a peer is UNTRUSTED: bounded
//! reads, no panics, lengths checked before use.
#![no_std]
#![forbid(unsafe_code)]

pub mod att;
pub mod crypto;
pub mod hci;
mod host;
pub mod rtl;
#[cfg(feature = "sim")]
pub mod sim;
mod smp;
pub mod store;
pub mod usb;

pub use host::{ConnInfo, Env, Host, State};
pub use smp::{reason as smp_reason, IoCap, Method};

/// Connections held at once.
pub const MAX_CONN: usize = 4;
/// Largest ATT MTU this host asks for (and the largest L2CAP frame kept).
pub const ATT_MTU: usize = 247;
/// Longest attribute value (Core 5.3 Vol 3 Part F 3.2.9).
pub const ATT_VALUE_MAX: usize = 512;

/// The four HCI packet kinds, with their UART (H4) indicator values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Pkt {
    Cmd = 1,
    Acl = 2,
    Sco = 3,
    Evt = 4,
}

/// A device address as it is on the wire (least significant byte first)
/// and its type: 0 = public, 1 = random.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Addr {
    pub kind: u8,
    pub bytes: [u8; 6],
}

impl Addr {
    pub const fn new(kind: u8, bytes: [u8; 6]) -> Self {
        Self { kind, bytes }
    }
    /// Most significant byte first, as people write it.
    pub fn display(&self) -> [u8; 6] {
        let mut o = self.bytes;
        o.reverse();
        o
    }
    /// From the written form (most significant byte first).
    pub fn from_display(kind: u8, mut b: [u8; 6]) -> Self {
        b.reverse();
        Self { kind, bytes: b }
    }
    /// A resolvable private address: random, top two bits 01.
    pub fn is_resolvable(&self) -> bool {
        self.kind == 1 && self.bytes[5] & 0xC0 == 0x40
    }
}

/// A 16-bit or 128-bit UUID (128-bit kept in wire order).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Uuid {
    U16(u16),
    U128([u8; 16]),
}

impl Uuid {
    /// Read a UUID of 2 or 16 bytes.
    pub fn parse(b: &[u8]) -> Option<Self> {
        match b.len() {
            2 => Some(Self::U16(u16::from_le_bytes([b[0], b[1]]))),
            16 => {
                let mut u = [0u8; 16];
                u.copy_from_slice(b);
                Some(Self::U128(u))
            }
            _ => None,
        }
    }
}

/// What a bonded peer is remembered by.  `ltk` is in wire order (as HCI
/// LE Start Encryption takes it).  `addr` is the identity address when the
/// peer sent one, else the address it connected with.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Bond {
    pub addr: Addr,
    pub ltk: [u8; 16],
    /// Identity resolving key, wire order; all zero = none.
    pub irk: [u8; 16],
    /// True when the pairing proved who the peer is (Numeric Comparison or
    /// Passkey Entry); false for Just Works.
    pub authenticated: bool,
}

/// AES-128, P-256 and random numbers, supplied by the caller.
pub trait Crypto {
    /// Encrypt one block in place.
    fn aes128(&mut self, key: &[u8; 16], block: &mut [u8; 16]);
    /// Fill `out` from the system generator; false = no entropy, and the
    /// stack then refuses to pair.
    fn random(&mut self, out: &mut [u8]) -> bool;
    /// A fresh key pair: 32-byte private scalar and the public point as
    /// X || Y, all most significant byte first.
    fn p256_keypair(&mut self, sk: &mut [u8; 32], pk: &mut [u8; 64]) -> bool;
    /// The shared X coordinate.  MUST return false when `peer` is not a
    /// point on the curve (CVE-2018-5383 class).
    fn p256_dh(&mut self, sk: &[u8; 32], peer: &[u8; 64], out: &mut [u8; 32]) -> bool;
}

/// What the stack asks the caller to do.
pub trait Io {
    /// Hand one whole HCI packet (without an indicator byte) to the
    /// controller.
    fn send(&mut self, kind: Pkt, data: &[u8]);
    /// Something happened.
    fn event(&mut self, ev: Event<'_>);
    /// The stored bond for a peer, when there is one.  `addr` is the
    /// address the peer connected with; an implementation resolves a
    /// private address with [`crypto::irk_matches`].
    fn bond(&mut self, addr: &Addr) -> Option<Bond>;
}

/// GATT client results.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gatt<'a> {
    Mtu(u16),
    Service {
        start: u16,
        end: u16,
        uuid: Uuid,
    },
    Characteristic {
        decl: u16,
        value: u16,
        props: u8,
        uuid: Uuid,
    },
    Descriptor {
        handle: u16,
        uuid: Uuid,
    },
    /// Part of a value being read, at `offset`.
    Value {
        handle: u16,
        offset: u16,
        data: &'a [u8],
    },
    Written {
        handle: u16,
    },
    Notification {
        handle: u16,
        data: &'a [u8],
    },
    Indication {
        handle: u16,
        data: &'a [u8],
    },
    /// The running procedure finished.
    Done,
    /// The running procedure ended with an ATT error code (`att::err`), or
    /// 0xFF for no answer in 30 s.
    Error {
        handle: u16,
        code: u8,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event<'a> {
    /// The controller is up; its public address.
    Ready {
        addr: Addr,
    },
    /// The controller did not answer or refused a bring-up command.
    Failed {
        opcode: u16,
        status: u8,
    },
    Adv {
        addr: Addr,
        rssi: i8,
        connectable: bool,
        data: &'a [u8],
    },
    Connected {
        conn: u8,
        addr: Addr,
    },
    ConnectFailed {
        status: u8,
    },
    Disconnected {
        conn: u8,
        reason: u8,
    },
    /// Numeric Comparison: show the six digits; answer with
    /// `Host::pair_confirm`.
    PairingConfirm {
        conn: u8,
        digits: u32,
    },
    /// Passkey Entry, the peer types: show these six digits.
    PasskeyShow {
        conn: u8,
        digits: u32,
    },
    /// Passkey Entry, the peer shows: answer with `Host::pair_passkey`.
    PasskeyAsk {
        conn: u8,
    },
    Paired {
        conn: u8,
        bond: Bond,
    },
    PairingFailed {
        conn: u8,
        reason: u8,
    },
    /// The link is encrypted (after pairing or with a stored bond).
    Encrypted {
        conn: u8,
        authenticated: bool,
    },
    /// The link is no longer encrypted; an earlier `Encrypted` does not hold.
    EncryptionLost {
        conn: u8,
    },
    /// A stored bond was refused by the peer (key missing): the caller
    /// decides whether to forget it; the stack never pairs again by itself.
    BondRefused {
        conn: u8,
        status: u8,
    },
    /// The peer asks to be paired and no bond is stored: the operator
    /// decides (`Host::pair`); nothing happens by itself.
    SecurityRequest {
        conn: u8,
    },
    Gatt {
        conn: u8,
        ev: Gatt<'a>,
    },
}

/// Why a request was not taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    NotReady,
    Busy,
    NoSuchConn,
    TooLong,
    NoSlot,
    NotEncrypted,
    NoEntropy,
    BadState,
}

// ── Small byte helpers (bounded; never panic) ───────────────────────────────

pub(crate) fn le16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(off)?, *b.get(off + 1)?]))
}

/// A fixed buffer that is written front to back and drops what does not
/// fit (`ok` goes false).
pub(crate) struct W<const N: usize> {
    pub b: [u8; N],
    pub n: usize,
    pub ok: bool,
}

impl<const N: usize> W<N> {
    pub fn new() -> Self {
        Self {
            b: [0; N],
            n: 0,
            ok: true,
        }
    }
    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.put(&[v])
    }
    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.put(&v.to_le_bytes())
    }
    pub fn put(&mut self, s: &[u8]) -> &mut Self {
        if self.n + s.len() <= N {
            self.b[self.n..self.n + s.len()].copy_from_slice(s);
            self.n += s.len();
        } else {
            self.ok = false;
        }
        self
    }
    #[cfg(any(feature = "sim", test))]
    pub fn uuid(&mut self, u: &Uuid) -> &mut Self {
        match u {
            Uuid::U16(v) => self.u16(*v),
            Uuid::U128(b) => self.put(b),
        }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

pub(crate) fn rev<const N: usize>(mut a: [u8; N]) -> [u8; N] {
    a.reverse();
    a
}
