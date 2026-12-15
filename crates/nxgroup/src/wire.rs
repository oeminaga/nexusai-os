//! Wire frames between members.
//!
//! ```text
//! 0   4  magic "NXG1"
//! 4   1  version (1)
//! 5   8  first 8 bytes of the declaration hash
//! 13  1  sender's member number
//! 14  1  receiver's member number
//! 15  8  sequence number, little-endian
//! 23  8  sender's session nonce
//! 31  8  receiver's session nonce, as the sender last learned it
//! 39  1  message kind
//! 40  .  message, little-endian fields, exact length
//! end 16 HMAC-SHA-256 over everything before it, truncated
//! ```
//!
//! The declaration hash comes before the tag on purpose: a member built
//! from another declaration is a configuration mistake, worth its own
//! counter, not a forgery.
//!
//! Three rules close what a tag alone leaves open (security review
//! 2026-12-09):
//! - the receiver is named under the tag, so a frame bounced back at its
//!   sender, or passed on to a third member, is refused;
//! - a frame that claims to come from the receiver itself is refused, so
//!   nobody on the network can make a member believe its number is taken;
//! - `Replay` refuses a sequence number that is not higher than the last
//!   one accepted from that sender.
//!
//! The pair key is fixed (derived from the group key), and a receiver's
//! window starts empty when it restarts, so the window alone would let a
//! frame recorded before the restart be replayed after it (security review
//! 2026-12-09).  Version 2 closes that with SESSION NONCES: every member
//! draws a random non-zero nonce when it opens its transport
//! (`Replay::with_nonce`), every frame carries the sender's nonce and the
//! receiver's (both under the tag), and a frame not addressed to the
//! receiver's CURRENT nonce is refused as `Stale`.  A frame recorded in an
//! earlier session of the receiver can never match again.  The sender's
//! nonce of every tag-valid frame is learned (`Replay::peer_nonce`), so a
//! restarted peer is reached after one frame each way; a replayed frame
//! can make the receiver learn an old nonce, which only costs frames until
//! the peer's next one (denial of service, which UDP allows anyway).

use crate::{Entry, EntryKind, MemberId, Msg, ENTRY_MAX, MAX_MEMBERS};

pub const FRAME_MAX: usize = 208;
pub const TAG_LEN: usize = 16;
const HEADER: usize = 39;
const MAGIC: &[u8; 4] = b"NXG1";
const VERSION: u8 = 2;

/// Supplied by the caller; the crate carries no cryptography of its own.
pub trait Platform {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WireError {
    Short,
    Magic,
    Version,
    DeclMismatch,
    Tag,
    BadMsg,
    /// Addressed to another member (a reflected or forwarded frame).
    NotForMe,
    /// Claims to come from the receiver.
    FromSelf,
    /// Sequence number not higher than the last accepted from this sender.
    Replay,
    /// Authentic, but addressed to another session of this receiver (a
    /// frame recorded before it restarted, or a sender that has not yet
    /// learned its nonce).  The sender's nonce was learned anyway.
    Stale,
}

/// This member's session nonce, and per sender: its member number, the
/// highest sequence number accepted, and the nonce it last sent.
pub struct Replay {
    mine: u64,
    last: [(u8, u64, u64); MAX_MEMBERS],
}

impl Replay {
    /// Nonce 0: for tests that do not exercise sessions.
    pub const fn new() -> Self {
        Self::with_nonce(0)
    }

    /// `mine` = this member's nonce for this session: random, non-zero,
    /// drawn every time the transport opens.
    pub const fn with_nonce(mine: u64) -> Self {
        Self {
            mine,
            last: [(0, 0, 0); MAX_MEMBERS],
        }
    }

    pub const fn nonce(&self) -> u64 {
        self.mine
    }

    /// The nonce `peer` last sent (0 = none yet): put it in frames to it.
    pub fn peer_nonce(&self, peer: MemberId) -> u64 {
        self.last
            .iter()
            .find(|s| s.0 == peer.0 && peer.0 != 0)
            .map_or(0, |s| s.2)
    }

    fn slot(&mut self, from: MemberId) -> Option<usize> {
        match self.last.iter().position(|s| s.0 == from.0) {
            Some(i) => Some(i),
            None => {
                let i = self.last.iter().position(|s| s.0 == 0)?;
                self.last[i] = (from.0, 0, 0);
                Some(i)
            }
        }
    }

    fn learn(&mut self, from: MemberId, nonce: u64) {
        if let Some(i) = self.slot(from) {
            self.last[i].2 = nonce;
        }
    }

    /// False = refuse.  A table with no room refuses too: the declaration
    /// has at most `MAX_MEMBERS` members, so that sender is not one.
    /// Never reset within a session: a peer that restarts keeps raising
    /// its sequence (its join epoch is the high half).
    fn accept(&mut self, from: MemberId, seq: u64) -> bool {
        let Some(slot) = self.slot(from) else {
            return false;
        };
        if seq <= self.last[slot].1 {
            return false;
        }
        self.last[slot].1 = seq;
        true
    }
}

impl Default for Replay {
    fn default() -> Self {
        Self::new()
    }
}

/// The sender a frame CLAIMS, before any check: only to pick the key.
pub fn peek_from(frame: &[u8]) -> Option<MemberId> {
    frame.get(13).copied().filter(|v| *v != 0).map(MemberId)
}

struct W<'a> {
    buf: &'a mut [u8; FRAME_MAX],
    n: usize,
}

impl W<'_> {
    fn u8(&mut self, v: u8) {
        self.buf[self.n] = v;
        self.n += 1;
    }
    fn u64(&mut self, v: u64) {
        self.buf[self.n..self.n + 8].copy_from_slice(&v.to_le_bytes());
        self.n += 8;
    }
    fn bytes(&mut self, v: &[u8]) {
        self.buf[self.n..self.n + v.len()].copy_from_slice(v);
        self.n += v.len();
    }
}

/// Returns the frame length.  Every message fits `FRAME_MAX` by
/// construction (checked by the tests with the longest entry).
/// `nonces` = [the sender's session nonce, the receiver's as last learned
/// (`Replay::peer_nonce`)].
// Nine plain values, each needed and none optional; a wrapper struct would
// only move them.
#[allow(clippy::too_many_arguments)]
pub fn encode(
    p: &dyn Platform,
    key: &[u8; 32],
    decl_hash: &[u8; 32],
    from: MemberId,
    to: MemberId,
    seq: u64,
    nonces: [u64; 2],
    msg: &Msg,
    out: &mut [u8; FRAME_MAX],
) -> usize {
    let mut w = W { buf: out, n: 0 };
    w.bytes(MAGIC);
    w.u8(VERSION);
    w.bytes(&decl_hash[..8]);
    w.u8(from.0);
    w.u8(to.0);
    w.u64(seq);
    w.u64(nonces[0]);
    w.u64(nonces[1]);
    match *msg {
        Msg::Heartbeat {
            term,
            commit,
            stamp,
        } => {
            w.u8(1);
            w.u64(term);
            w.u64(commit);
            w.u64(stamp);
        }
        Msg::HeartbeatAck { term, stamp } => {
            w.u8(2);
            w.u64(term);
            w.u64(stamp);
        }
        Msg::VoteReq {
            term,
            last_index,
            last_term,
            pre,
        } => {
            w.u8(3);
            w.u64(term);
            w.u64(last_index);
            w.u64(last_term);
            w.u8(u8::from(pre));
        }
        Msg::VoteAck { term, granted, pre } => {
            w.u8(4);
            w.u64(term);
            w.u8(u8::from(granted));
            w.u8(u8::from(pre));
        }
        Msg::Append {
            term,
            prev_index,
            prev_term,
            commit,
            entry,
        } => {
            w.u8(5);
            w.u64(term);
            w.u64(prev_index);
            w.u64(prev_term);
            w.u64(commit);
            w.u8(u8::from(entry.is_some()));
            if let Some(e) = entry {
                let len = (e.len as usize).min(ENTRY_MAX);
                w.u64(e.term);
                w.u64(e.index);
                w.u8(e.kind as u8);
                w.u8(len as u8);
                w.bytes(&e.body[..len]);
            }
        }
        Msg::AppendAck { term, index, ok } => {
            w.u8(6);
            w.u64(term);
            w.u64(index);
            w.u8(u8::from(ok));
        }
    }
    let n = w.n;
    let tag = p.hmac_sha256(key, &[&out[..n]]);
    out[n..n + TAG_LEN].copy_from_slice(&tag[..TAG_LEN]);
    n + TAG_LEN
}

struct R<'a> {
    b: &'a [u8],
}

impl R<'_> {
    fn u8(&mut self) -> Result<u8, WireError> {
        let (&v, rest) = self.b.split_first().ok_or(WireError::BadMsg)?;
        self.b = rest;
        Ok(v)
    }
    fn u64(&mut self) -> Result<u64, WireError> {
        let (head, rest) = self.b.split_first_chunk::<8>().ok_or(WireError::BadMsg)?;
        self.b = rest;
        Ok(u64::from_le_bytes(*head))
    }
    fn flag(&mut self) -> Result<bool, WireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::BadMsg),
        }
    }
}

/// Constant-time comparison: a tag check must not tell how many leading
/// bytes were right.
fn same(a: &[u8], b: &[u8]) -> bool {
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    a.len() == b.len() && d == 0
}

pub fn decode(
    p: &dyn Platform,
    key: &[u8; 32],
    decl_hash: &[u8; 32],
    me: MemberId,
    replay: &mut Replay,
    frame: &[u8],
) -> Result<(MemberId, u64, Msg), WireError> {
    if frame.len() < HEADER + 1 + TAG_LEN || frame.len() > FRAME_MAX {
        return Err(WireError::Short);
    }
    if &frame[..4] != MAGIC {
        return Err(WireError::Magic);
    }
    if frame[4] != VERSION {
        return Err(WireError::Version);
    }
    if frame[5..13] != decl_hash[..8] {
        return Err(WireError::DeclMismatch);
    }
    let (signed, tag) = frame.split_at(frame.len() - TAG_LEN);
    let want = p.hmac_sha256(key, &[signed]);
    if !same(tag, &want[..TAG_LEN]) {
        return Err(WireError::Tag);
    }
    let from = MemberId(signed[13]);
    let mut seq = [0u8; 8];
    seq.copy_from_slice(&signed[15..23]);
    let seq = u64::from_le_bytes(seq);
    if signed[14] != me.0 {
        return Err(WireError::NotForMe);
    }
    if from == me {
        return Err(WireError::FromSelf);
    }
    let mut r = R {
        b: &signed[HEADER..],
    };
    let msg = match r.u8()? {
        1 => Msg::Heartbeat {
            term: r.u64()?,
            commit: r.u64()?,
            stamp: r.u64()?,
        },
        2 => Msg::HeartbeatAck {
            term: r.u64()?,
            stamp: r.u64()?,
        },
        3 => Msg::VoteReq {
            term: r.u64()?,
            last_index: r.u64()?,
            last_term: r.u64()?,
            pre: r.flag()?,
        },
        4 => Msg::VoteAck {
            term: r.u64()?,
            granted: r.flag()?,
            pre: r.flag()?,
        },
        5 => {
            let term = r.u64()?;
            let prev_index = r.u64()?;
            let prev_term = r.u64()?;
            let commit = r.u64()?;
            let entry = if r.flag()? {
                let term = r.u64()?;
                let index = r.u64()?;
                let kind = EntryKind::from_u8(r.u8()?).ok_or(WireError::BadMsg)?;
                let len = r.u8()?;
                if len as usize > ENTRY_MAX || r.b.len() != len as usize {
                    return Err(WireError::BadMsg);
                }
                let mut body = [0u8; ENTRY_MAX];
                body[..len as usize].copy_from_slice(r.b);
                r.b = &[];
                Some(Entry {
                    term,
                    index,
                    kind,
                    len,
                    body,
                })
            } else {
                None
            };
            Msg::Append {
                term,
                prev_index,
                prev_term,
                commit,
                entry,
            }
        }
        6 => Msg::AppendAck {
            term: r.u64()?,
            index: r.u64()?,
            ok: r.flag()?,
        },
        _ => return Err(WireError::BadMsg),
    };
    if !r.b.is_empty() || from.0 == 0 {
        return Err(WireError::BadMsg);
    }
    let word = |at: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&signed[at..at + 8]);
        u64::from_le_bytes(b)
    };
    // Authentic: learn the sender's nonce, then refuse a frame made for
    // another session of this receiver.
    replay.learn(from, word(23));
    if word(31) != replay.nonce() {
        return Err(WireError::Stale);
    }
    // Last, so that only a frame accepted in full moves the window.
    if !replay.accept(from, seq) {
        return Err(WireError::Replay);
    }
    Ok((from, seq, msg))
}
