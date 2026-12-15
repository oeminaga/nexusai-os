//! Single-producer / single-consumer UDP reply mailbox (2026-09-29, SVC —
//! core-kernel-v02, networking-17).
//!
//! WHY: DNS, NTP and the DHCP renewal pulled raw frames off the NIC RX ring
//! themselves (`net::recv_raw_ethernet_frame`) and re-injected what was not
//! theirs, so during every lookup the ring had two owners and no TCP flush,
//! RTO or listener poll ran (dhcp.rs even warned "do NOT call `net::poll()`
//! here").  Now `net::poll` is the only drainer: a client ARMS a slot for its
//! local UDP port, net.rs OFFERS each IPv4/UDP frame to the mailbox before
//! its listener dispatch, and the client TAKES the frame from its wait loop.
//!
//! Concurrency: `offer` runs on core 0 inside `net::poll`; `arm`/`take`/
//! `disarm` run on the client's core (the SMP agent worker resolves DNS on
//! core 3).  A slot's `state` is the only handshake: the producer writes the
//! frame and publishes FULL (Release); the consumer observes FULL (Acquire),
//! copies, publishes EMPTY.  The buffer is never written while FULL.  A
//! frame in flight across a disarm/re-arm can surface under the new port;
//! every consumer re-validates ports/ids (dhcp `parse_reply` xid,
//! `check_udp_reply` dst port), so that race is harmless.
//!
//! Leaf module (`core` only) — host-mounted by `tests/kernel_unit_tests.rs`.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU8, AtomicUsize, Ordering};

pub const MAILBOX_SLOTS: usize = 4;
/// Largest Ethernet frame kept (`ETH_MTU` is 1514 on both NIC backends).
pub const MAILBOX_FRAME_MAX: usize = 1536;

const STATE_EMPTY: u8 = 0;
const STATE_FULL: u8 = 1;

#[allow(clippy::declare_interior_mutable_const)]
const PORT_INIT: AtomicU16 = AtomicU16::new(0);
#[allow(clippy::declare_interior_mutable_const)]
const STATE_INIT: AtomicU8 = AtomicU8::new(STATE_EMPTY);
#[allow(clippy::declare_interior_mutable_const)]
const LEN_INIT: AtomicUsize = AtomicUsize::new(0);

pub struct FrameMailbox {
    ports: [AtomicU16; MAILBOX_SLOTS],
    state: [AtomicU8; MAILBOX_SLOTS],
    lens: [AtomicUsize; MAILBOX_SLOTS],
    frames: [UnsafeCell<[u8; MAILBOX_FRAME_MAX]>; MAILBOX_SLOTS],
    dropped: AtomicU32,
}

// Safety: see module doc — a slot buffer is written only by the producer
// while state == EMPTY and read only by the consumer while state == FULL.
unsafe impl Sync for FrameMailbox {}

impl FrameMailbox {
    pub const fn new() -> Self {
        Self {
            ports: [PORT_INIT; MAILBOX_SLOTS],
            state: [STATE_INIT; MAILBOX_SLOTS],
            lens: [LEN_INIT; MAILBOX_SLOTS],
            frames: [
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
                UnsafeCell::new([0; MAILBOX_FRAME_MAX]),
            ],
            dropped: AtomicU32::new(0),
        }
    }

    fn slot_of(&self, port: u16) -> Option<usize> {
        if port == 0 {
            return None;
        }
        (0..MAILBOX_SLOTS).find(|&i| self.ports[i].load(Ordering::Acquire) == port)
    }

    /// Claim a slot for `port` (idempotent).  False when port is 0 or all
    /// slots are taken.
    pub fn arm(&self, port: u16) -> bool {
        if port == 0 {
            return false;
        }
        if self.slot_of(port).is_some() {
            return true;
        }
        for i in 0..MAILBOX_SLOTS {
            if self.ports[i]
                .compare_exchange(0, port, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.state[i].store(STATE_EMPTY, Ordering::Release);
                return true;
            }
        }
        false
    }

    pub fn disarm(&self, port: u16) {
        if let Some(i) = self.slot_of(port) {
            self.ports[i].store(0, Ordering::Release);
            self.state[i].store(STATE_EMPTY, Ordering::Release);
        }
    }

    pub fn is_armed(&self, port: u16) -> bool {
        self.slot_of(port).is_some()
    }

    /// Producer (`net::poll`).  Returns true when an armed slot for `dst_port`
    /// consumed the frame (stored, or dropped because full/oversize) — the
    /// caller must then NOT dispatch it to UDP listeners.
    pub fn offer(&self, dst_port: u16, frame: &[u8]) -> bool {
        let Some(i) = self.slot_of(dst_port) else {
            return false;
        };
        if frame.len() > MAILBOX_FRAME_MAX || self.state[i].load(Ordering::Acquire) == STATE_FULL {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        // Safety: state == EMPTY — the consumer is not reading this buffer.
        unsafe {
            (&mut *self.frames[i].get())[..frame.len()].copy_from_slice(frame);
        }
        self.lens[i].store(frame.len(), Ordering::Relaxed);
        self.state[i].store(STATE_FULL, Ordering::Release);
        true
    }

    /// Consumer.  Copies the pending frame (truncated to `out`) and frees
    /// the slot for the next one.
    pub fn take(&self, port: u16, out: &mut [u8]) -> Option<usize> {
        let i = self.slot_of(port)?;
        if self.state[i].load(Ordering::Acquire) != STATE_FULL {
            return None;
        }
        let n = self.lens[i].load(Ordering::Relaxed).min(out.len());
        // Safety: state == FULL — the producer does not write this buffer
        // until we publish EMPTY below.
        unsafe {
            out[..n].copy_from_slice(&(&*self.frames[i].get())[..n]);
        }
        self.state[i].store(STATE_EMPTY, Ordering::Release);
        Some(n)
    }

    pub fn dropped(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed)
    }
}

// ── Reply validation (moved out of dns::poll_udp_response, 2026-09-29) ─────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UdpReplyExpect {
    pub local_port: u16,
    pub src_ip: [u8; 4],
    pub src_port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UdpReplyVerdict {
    Accept {
        payload_off: usize,
        payload_len: usize,
    },
    /// Reason strings are audit resource names (`dns::audit_dns_drop`).
    Reject(&'static str),
}

/// Validate an Ethernet/IPv4/UDP reply against the query we sent.  The
/// expected source port is now a parameter: the old DNS-only filter
/// required port 53, which silently rejected NTP (port 123) on real LANs.
pub fn check_udp_reply(frame: &[u8], exp: UdpReplyExpect) -> UdpReplyVerdict {
    const ETH: usize = 14;
    const IPH: usize = 20;
    const UDPH: usize = 8;
    if frame.len() < ETH + IPH + UDPH {
        return UdpReplyVerdict::Reject("udp_reply_short");
    }
    if u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
        return UdpReplyVerdict::Reject("udp_reply_not_ipv4");
    }
    let ip = &frame[ETH..];
    let ihl = usize::from(ip[0] & 0x0F) * 4;
    if ihl < IPH || frame.len() < ETH + ihl + UDPH {
        return UdpReplyVerdict::Reject("udp_reply_short");
    }
    if ip[9] != 17 {
        return UdpReplyVerdict::Reject("udp_reply_not_udp");
    }
    let src_ip = [ip[12], ip[13], ip[14], ip[15]];
    // Exact source IP and port, no QEMU-slirp relaxation (NET 2026-09-29:
    // resolvers come from DHCP, so on QEMU we query 10.0.2.3 directly).
    if src_ip != exp.src_ip {
        return UdpReplyVerdict::Reject("dns_src_ip_mismatch");
    }
    let udp_off = ETH + ihl;
    let udp = &frame[udp_off..];
    let sport = u16::from_be_bytes([udp[0], udp[1]]);
    let dport = u16::from_be_bytes([udp[2], udp[3]]);
    if sport != exp.src_port {
        return UdpReplyVerdict::Reject("dns_src_port_invalid");
    }
    if dport != exp.local_port {
        return UdpReplyVerdict::Reject("udp_reply_dst_port");
    }
    let udp_len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    if udp_len < UDPH || udp_off + udp_len > frame.len() {
        return UdpReplyVerdict::Reject("udp_reply_len");
    }
    UdpReplyVerdict::Accept {
        payload_off: udp_off + UDPH,
        payload_len: udp_len - UDPH,
    }
}
