//! Redundancy group transport (2026-12-09): every group message is one
//! authenticated UDP datagram on port 7411 (`nxgroup::wire`), sent on each
//! declared path of the peer (address, then second address).  The second
//! copy is dropped by the receiver's replay window, so two paths cost
//! nothing but the bandwidth.
//!
//! KEYS — a group key, set once per device by an Admin (`group key`), never
//! baked into an image.  Each pair of members uses
//! HMAC(group key, "nxgroup pair v1" | low id | high id | declaration hash),
//! so a frame for one pair is no use on another.  Whoever holds the group
//! key can speak for any member: it is the group's shared secret, and the
//! frames are authenticated, not encrypted (they carry terms, indices and
//! small configuration records, never patient data).
//!
//! SEQUENCE — high 32 bits = this member's join epoch (stored, +1 at every
//! join), low 32 bits = a counter.  A restarted sender therefore starts
//! above everything it sent before.  A lost epoch file restarts at a low
//! value and peers drop its frames until they restart: shown in `group
//! status` as replay refusals.
//!
//! SESSION — the pair keys are fixed and the replay window starts empty at
//! every open, so a frame recorded before this member restarted would pass
//! both (security review 2026-12-09).  Every open draws a random non-zero
//! session nonce; frames carry the sender's and the receiver's nonce under
//! the tag (`nxgroup::wire` version 2), and a frame not made for this
//! session is refused (`stale` in the counters).  The first frame to a
//! restarted peer is refused once while the nonces are learned.
//!
//! RECEIVE — the network stack calls `on_udp` from its poll, which can be
//! anywhere; it only copies the datagram into a bounded queue (`try_lock`,
//! dropped and counted when full).  `group_svc::pump` drains it.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use nxgroup::decl::Decl;
use nxgroup::wire::{self, Platform, Replay, WireError, FRAME_MAX};
use nxgroup::{MemberId, Msg};
use spin::Mutex;

pub const PORT: u16 = 7411;
const RX_MAX: usize = 64;
const KEY_PATH: &str = "/etc/agentic/group/key.bin";
const EPOCH_PATH: &str = "/etc/agentic/group/epoch.bin";

static RX: Mutex<VecDeque<([u8; 4], Vec<u8>)>> = Mutex::new(VecDeque::new());
static RX_DROPPED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

struct KernelHmac;

impl Platform for KernelHmac {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut msg = Vec::with_capacity(FRAME_MAX);
        for p in parts {
            msg.extend_from_slice(p);
        }
        super::crypto::hmac_sha256(key, &msg)
    }
}

#[derive(Default, Clone, Copy)]
pub struct Counters {
    pub sent: u32,
    pub send_failed: u32,
    pub received: u32,
    pub tag: u32,
    pub decl_mismatch: u32,
    pub replay: u32,
    /// Authentic frames made for another session of this member (recorded
    /// before a restart, or a peer that had not yet learned the nonce).
    pub stale: u32,
    pub not_for_me: u32,
    pub bad: u32,
    pub wrong_address: u32,
}

struct Peer {
    id: MemberId,
    addrs: [Option<[u8; 4]>; 2],
    key: [u8; 32],
}

pub struct Net {
    me: MemberId,
    decl_hash: [u8; 32],
    peers: Vec<Peer>,
    epoch: u32,
    counter: u32,
    replay: Replay,
    pub counters: Counters,
}

fn on_udp(_dst_port: u16, src: [u8; 4], payload: &[u8]) {
    if payload.len() > FRAME_MAX {
        return;
    }
    match RX.try_lock() {
        Some(mut q) if q.len() < RX_MAX => q.push_back((src, payload.to_vec())),
        _ => {
            RX_DROPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

pub fn rx_dropped() -> u32 {
    RX_DROPPED.load(core::sync::atomic::Ordering::Relaxed)
}

/// The stored group key, if an Admin set one.
pub fn load_key() -> Option<[u8; 32]> {
    let mut buf = [0u8; 33];
    let n = super::fs::read_file_path(KEY_PATH, &mut buf).ok()?;
    (n == 32).then(|| {
        let mut k = [0u8; 32];
        k.copy_from_slice(&buf[..32]);
        k
    })
}

pub fn save_key(key: &[u8; 32]) -> Result<(), super::fs::FsError> {
    let _ = super::fs::create_dir_path("/etc");
    let _ = super::fs::create_dir_path("/etc/agentic");
    let _ = super::fs::create_dir_path("/etc/agentic/group");
    super::fs::upsert_file_path(KEY_PATH, key).map(|_| ())
}

/// Next join epoch, stored before it is used.
fn next_epoch() -> u32 {
    let mut buf = [0u8; 4];
    let last = match super::fs::read_file_path(EPOCH_PATH, &mut buf) {
        Ok(4) => u32::from_le_bytes(buf),
        _ => 0,
    };
    let next = last.wrapping_add(1).max(1);
    let _ = super::fs::upsert_file_path(EPOCH_PATH, &next.to_le_bytes());
    next
}

impl Net {
    /// From a file-writing origin only (reads the key, stores the epoch).
    /// `None` = no group key on this device.
    pub fn open(decl: &Decl, me: MemberId, decl_hash: [u8; 32]) -> Option<Self> {
        let group_key = load_key()?;
        let mut peers = Vec::new();
        for i in 0..decl.member_count() {
            let Some(m) = decl.member(i) else { continue };
            if m.id == me {
                continue;
            }
            let (lo, hi) = if m.id.0 < me.0 {
                (m.id.0, me.0)
            } else {
                (me.0, m.id.0)
            };
            let mut info = Vec::with_capacity(64);
            info.extend_from_slice(b"nxgroup pair v1");
            info.push(lo);
            info.push(hi);
            info.extend_from_slice(&decl_hash);
            peers.push(Peer {
                id: m.id,
                addrs: [Some(m.ipv4), m.ipv4_second],
                key: super::crypto::hmac_sha256(&group_key, &info),
            });
        }
        super::net::register_udp_listener(PORT, on_udp);
        // Random and never 0 (0 = "not learned yet" on the wire).
        let mut nonce = [0u8; 8];
        let session = loop {
            super::rng::getrandom(&mut nonce);
            let n = u64::from_le_bytes(nonce);
            if n != 0 {
                break n;
            }
        };
        Some(Self {
            me,
            decl_hash,
            peers,
            epoch: next_epoch(),
            counter: 0,
            replay: Replay::with_nonce(session),
            counters: Counters::default(),
        })
    }

    pub fn close(&self) {
        super::net::unregister_udp_listener(PORT);
    }

    pub fn send(&mut self, to: MemberId, msg: &Msg) -> bool {
        let Some(p) = self.peers.iter().find(|p| p.id == to) else {
            return false;
        };
        self.counter = self.counter.wrapping_add(1);
        let seq = (u64::from(self.epoch) << 32) | u64::from(self.counter);
        let mut frame = [0u8; FRAME_MAX];
        let n = wire::encode(
            &KernelHmac,
            &p.key,
            &self.decl_hash,
            self.me,
            to,
            seq,
            [self.replay.nonce(), self.replay.peer_nonce(to)],
            msg,
            &mut frame,
        );
        let mut any = false;
        for a in p.addrs.iter().flatten() {
            any |= super::net::udp_send_nowait(PORT, *a, PORT, &frame[..n]);
        }
        if any {
            self.counters.sent = self.counters.sent.saturating_add(1);
        } else {
            self.counters.send_failed = self.counters.send_failed.saturating_add(1);
        }
        any
    }

    /// Decoded messages waiting, oldest first.
    pub fn receive(&mut self, out: &mut Vec<(MemberId, Msg)>) {
        let batch: Vec<([u8; 4], Vec<u8>)> = match RX.try_lock() {
            Some(mut q) => q.drain(..).collect(),
            None => return,
        };
        for (src, frame) in batch {
            let c = &mut self.counters;
            let Some(claimed) = wire::peek_from(&frame) else {
                c.bad = c.bad.saturating_add(1);
                continue;
            };
            let Some(p) = self.peers.iter().find(|p| p.id == claimed) else {
                c.not_for_me = c.not_for_me.saturating_add(1);
                continue;
            };
            if !p.addrs.iter().flatten().any(|a| *a == src) {
                c.wrong_address = c.wrong_address.saturating_add(1);
                continue;
            }
            match wire::decode(
                &KernelHmac,
                &p.key,
                &self.decl_hash,
                self.me,
                &mut self.replay,
                &frame,
            ) {
                Ok((from, _seq, msg)) => {
                    c.received = c.received.saturating_add(1);
                    out.push((from, msg));
                }
                // Includes the copy that came by the second path.
                Err(WireError::Replay) => c.replay = c.replay.saturating_add(1),
                Err(WireError::Tag) => c.tag = c.tag.saturating_add(1),
                Err(WireError::Stale) => c.stale = c.stale.saturating_add(1),
                Err(WireError::DeclMismatch) => {
                    c.decl_mismatch = c.decl_mismatch.saturating_add(1);
                }
                Err(WireError::NotForMe | WireError::FromSelf) => {
                    c.not_for_me = c.not_for_me.saturating_add(1);
                }
                Err(_) => c.bad = c.bad.saturating_add(1),
            }
        }
    }
}
